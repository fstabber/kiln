//! Picking a newer release from GitHub's list, and checking its files against
//! the signed checksum list published with it.

use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;

/// Where releases are published.
pub const REPOSITORY: &str = "fstabber/kiln";
/// Signs each release's `SHA256SUMS`; the secret half stays with the release workflow.
const PUBLIC_KEY: &str = "RWT/np2KTzbTPWyT3sQE3YsjMRp2wPPT/sxs4n3r+qK2kXe06OUtP+ZF";
pub const CHECKSUMS: &str = "SHA256SUMS";
pub const SIGNATURE: &str = "SHA256SUMS.minisig";

pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the package version is semver")
}

/// The maturity stage of `version`, shown next to it; a stable release has none.
/// Keep in step with `packaging/stage.sh`.
pub fn stage(version: &Version) -> Option<&'static str> {
    match version.pre.as_str().split('.').next().unwrap_or_default() {
        "alpha" => Some("Alpha"),
        "beta" => Some("Beta"),
        "rc" => Some("Release candidate"),
        "" if version.major == 0 && version.minor == 0 => Some("Pre-alpha"),
        "" if version.major == 0 => Some("Alpha"),
        _ => None,
    }
}

/// The stage of this build.
pub fn channel() -> Option<&'static str> {
    stage(&current())
}

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    /// The release's page, for installs Kiln cannot update itself.
    pub page: String,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    html_url: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// The newest published release above `current`, from the releases API's JSON.
/// Pre-releases count, except for a stable build (1.0 or later, no suffix),
/// which only moves to another stable release.
pub fn newer(json: &[u8], current: &Version) -> Result<Option<Release>, String> {
    let listed: Vec<Listed> =
        serde_json::from_slice(json).map_err(|e| format!("Unexpected release list. {e}"))?;
    let stable = current.major >= 1 && current.pre.is_empty();
    Ok(listed
        .into_iter()
        .filter(|release| !release.draft && !(stable && release.prerelease))
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            if stable && !version.pre.is_empty() {
                return None;
            }
            Some(Release { version, page: release.html_url, assets: release.assets })
        })
        .filter(|release| release.version > *current)
        .max_by(|a, b| a.version.cmp(&b.version)))
}

/// Which release to move to, for installs that update on request, such as Kiln Server.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    /// This exact version; the newest otherwise.
    pub version: Option<Version>,
    /// Consider pre-releases. When `None`, a pre-release build does and a stable one does not.
    pub prerelease: Option<bool>,
    /// Allow a version older than `current`.
    pub allow_downgrade: bool,
}

/// The release `wanted` names from the releases API's JSON: `Ok(None)` when
/// `current` is already it, or newest.
pub fn pick(json: &[u8], current: &Version, wanted: &Wanted) -> Result<Option<Release>, String> {
    let listed: Vec<Listed> =
        serde_json::from_slice(json).map_err(|e| format!("Unexpected release list. {e}"))?;
    let prerelease = wanted.prerelease.unwrap_or(!current.pre.is_empty() || current.major == 0);
    let releases: Vec<Release> = listed
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            Some(Release { version, page: release.html_url, assets: release.assets })
        })
        .collect();
    let found = match &wanted.version {
        Some(version) => Some(
            releases.into_iter().find(|release| release.version == *version)
                .ok_or_else(|| format!("There is no published release {version}."))?,
        ),
        None => releases.into_iter()
            .filter(|release| prerelease || (release.version.pre.is_empty() && release.version.major >= 1))
            .max_by(|a, b| a.version.cmp(&b.version)),
    };
    match found {
        Some(release) if release.version == *current => Ok(None),
        // The newest release of a channel may be older than a build from another one.
        Some(release) if release.version < *current && !wanted.allow_downgrade && wanted.version.is_none() => Ok(None),
        Some(release) if release.version < *current && !wanted.allow_downgrade => Err(format!(
            "{} is older than the installed {current}. Pass --allow-downgrade to install it anyway.",
            release.version
        )),
        other => Ok(other),
    }
}

/// The SHA-256 the signed checksum list gives for `name`.
pub fn signed_checksum(checksums: &[u8], signature: &[u8], name: &str) -> Result<String, String> {
    signed_checksum_with(PUBLIC_KEY, checksums, signature, name)
}

fn signed_checksum_with(
    key: &str,
    checksums: &[u8],
    signature: &[u8],
    name: &str,
) -> Result<String, String> {
    let key = PublicKey::from_base64(key).map_err(|e| format!("Bad update key. {e}"))?;
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(|text| Signature::decode(text).ok())
        .ok_or("The release's signature is unreadable.")?;
    key.verify(checksums, &signature, false)
        .map_err(|_| "The release's checksums are not signed by Kiln.")?;
    std::str::from_utf8(checksums)
        .map_err(|_| "The release's checksums are unreadable.")?
        .lines()
        .find_map(|line| {
            let (hash, file) = line.split_once(char::is_whitespace)?;
            // `sha256sum` marks binary mode with a leading `*`.
            (file.trim_start().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
        })
        .ok_or_else(|| format!("The release's checksums do not list {name}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn listing(tags: &[(&str, bool)]) -> Vec<u8> {
        let releases: Vec<_> = tags
            .iter()
            .map(|(tag, draft)| {
                serde_json::json!({
                    "tag_name": tag,
                    "draft": draft,
                    // As the release workflow publishes them: all but stable 1.0 and later.
                    "prerelease": stage(&Version::parse(&tag[1..]).unwrap_or(Version::new(0, 0, 0))).is_some(),
                    "html_url": format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
                    "assets": [{"name": "SHA256SUMS", "browser_download_url": "https://example.com", "size": 10}],
                })
            })
            .collect();
        serde_json::to_vec(&releases).unwrap()
    }

    #[test]
    fn picks_the_newest_published_release_above_the_current_one() {
        let json = listing(&[("v0.0.3", true), ("v0.0.2", false), ("v0.0.10", false), ("nightly", false)]);
        let newest = newer(&json, &Version::new(0, 0, 1)).unwrap().unwrap();
        assert_eq!(newest.version, Version::new(0, 0, 10));
        assert!(newest.page.ends_with("/v0.0.10"));
        assert!(newest.asset(CHECKSUMS).is_some());
        assert!(newer(&json, &Version::new(0, 0, 10)).unwrap().is_none());
    }

    fn pick(tags: &[&str], current: &str) -> Option<String> {
        let tags: Vec<_> = tags.iter().map(|tag| (*tag, false)).collect();
        newer(&listing(&tags), &Version::parse(current).unwrap()).unwrap().map(|r| r.version.to_string())
    }

    #[test]
    fn pre_releases_order_below_the_release_they_lead_to() {
        let order = ["0.0.9", "0.0.10", "0.1.0", "0.2.0-beta.1", "0.2.0-beta.2", "0.2.0", "1.0.0-rc.1", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0", "1.1.0"];
        let versions: Vec<_> = order.iter().map(|v| Version::parse(v).unwrap()).collect();
        assert!(versions.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn a_pre_release_build_moves_through_release_candidates_to_stable() {
        let tags = ["v0.9.0", "v1.0.0-rc.1", "v1.0.0-rc.2", "v1.0.0-rc.10", "v1.0.0"];
        assert_eq!(pick(&tags, "0.0.3").as_deref(), Some("1.0.0"));
        assert_eq!(pick(&tags[..4], "1.0.0-rc.1").as_deref(), Some("1.0.0-rc.10"));
        assert_eq!(pick(&tags[..4], "1.0.0-rc.10"), None);
        assert_eq!(pick(&tags, "1.0.0-rc.10").as_deref(), Some("1.0.0"));
    }

    #[test]
    fn a_stable_build_ignores_pre_releases() {
        let tags = ["v1.0.0", "v1.1.0-rc.1", "v1.0.1"];
        assert_eq!(pick(&tags, "1.0.0").as_deref(), Some("1.0.1"));
        assert_eq!(pick(&["v1.0.0", "v1.1.0-rc.1"], "1.0.0"), None);
        assert_eq!(pick(&["v1.1.0-rc.1"], "1.0.0"), None);
    }

    #[test]
    fn picking_a_release_for_the_server() {
        let json = listing(&[("v0.2.0", false), ("v0.3.0-beta.1", false), ("v1.0.0", false), ("v1.1.0-rc.1", false)]);
        let pick = |current: &str, wanted: Wanted| {
            super::pick(&json, &Version::parse(current).unwrap(), &wanted).map(|r| r.map(|r| r.version.to_string()))
        };
        assert_eq!(pick("0.2.0", Wanted::default()).unwrap().as_deref(), Some("1.1.0-rc.1"));
        let stable = Wanted { prerelease: Some(false), ..Wanted::default() };
        assert_eq!(pick("0.2.0", stable.clone()).unwrap().as_deref(), Some("1.0.0"));
        assert_eq!(pick("1.0.0", Wanted::default()).unwrap(), None);
        let old = Wanted { version: Some(Version::new(0, 2, 0)), ..Wanted::default() };
        assert!(pick("1.0.0", old.clone()).unwrap_err().contains("--allow-downgrade"));
        let old = Wanted { allow_downgrade: true, ..old };
        assert_eq!(pick("1.0.0", old).unwrap().as_deref(), Some("0.2.0"));
        assert!(pick("1.0.0", Wanted { version: Some(Version::new(9, 0, 0)), ..Wanted::default() }).is_err());
        // Moving from a newer pre-release to the newest stable release is a downgrade.
        assert_eq!(pick("1.1.0-rc.1", stable.clone()).unwrap(), None);
        let back = Wanted { allow_downgrade: true, ..stable };
        assert_eq!(pick("1.1.0-rc.1", back).unwrap().as_deref(), Some("1.0.0"));
    }

    #[test]
    fn stages_follow_the_version() {
        let stage = |v: &str| stage(&Version::parse(v).unwrap());
        assert_eq!(stage("0.0.3"), Some("Pre-alpha"));
        assert_eq!(stage("0.1.0"), Some("Alpha"));
        assert_eq!(stage("0.3.2"), Some("Alpha"));
        assert_eq!(stage("0.4.0-beta.1"), Some("Beta"));
        assert_eq!(stage("1.0.0-rc.1"), Some("Release candidate"));
        assert_eq!(stage("1.0.0"), None);
        assert_eq!(stage("1.2.3"), None);
    }

    #[test]
    fn the_package_version_parses() {
        assert_eq!(current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    // Made with `minisign -G -W` and `minisign -S -m SHA256SUMS` for this test only.
    const TEST_KEY: &str = "RWRgu8dEnKgCj/o+qiQKGiTuEhCf6fUtODGTiwxhLJNngVc6cvLBNjJ2";
    const TEST_SUMS: &str = include_str!("release/testdata/SHA256SUMS");
    const TEST_SIGNATURE: &str = include_str!("release/testdata/SHA256SUMS.minisig");

    #[test]
    fn checksums_are_read_only_when_signed() {
        let sum = signed_checksum_with(TEST_KEY, TEST_SUMS.as_bytes(), TEST_SIGNATURE.as_bytes(), "kiln.AppImage");
        assert_eq!(sum.unwrap(), sum_of(b"kiln\n"));
        let missing = signed_checksum_with(TEST_KEY, TEST_SUMS.as_bytes(), TEST_SIGNATURE.as_bytes(), "other");
        assert!(missing.is_err());
        let tampered = TEST_SUMS.replace('a', "b");
        assert!(signed_checksum_with(TEST_KEY, tampered.as_bytes(), TEST_SIGNATURE.as_bytes(), "kiln.AppImage").is_err());
        assert!(signed_checksum(TEST_SUMS.as_bytes(), TEST_SIGNATURE.as_bytes(), "kiln.AppImage").is_err());
    }

    fn sum_of(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }
}
