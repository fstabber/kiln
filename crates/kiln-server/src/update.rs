//! `kiln-server update`: install another release, checked against the
//! release's signed checksums. The server never looks for updates by itself;
//! this command asks GitHub only when it is run.

use crate::sys;
use kiln_core::release::{self, Release, Wanted};
use semver::Version;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_DOWNLOAD: u64 = 256 << 20;

pub struct Options {
    pub version: Option<Version>,
    /// `Some(true)` for pre-releases too, `Some(false)` for stable only.
    pub prerelease: Option<bool>,
    pub allow_downgrade: bool,
    pub yes: bool,
}

pub fn run(options: Options) -> Result<(), String> {
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| format!("Could not find this program: {e}"))?;
    if sys::in_nix_store(&exe) {
        println!("This Kiln Server comes from Nix, which updates it:");
        println!("  nix profile upgrade kiln-server         for a profile install");
        println!("  nix flake update kiln, then rebuild     for NixOS or Home Manager");
        println!("Then restart the server (`kiln-server service restart`, or the NixOS service restarts itself).");
        return Ok(());
    }
    let current = release::current();
    let agent = http();
    let url = format!("https://api.github.com/repos/{}/releases?per_page=50", release::REPOSITORY);
    let listing = get(&agent, &url, 8 << 20)?;
    let wanted = Wanted { version: options.version, prerelease: options.prerelease, allow_downgrade: options.allow_downgrade };
    let Some(release) = release::pick(&listing, &current, &wanted)? else {
        println!("Kiln Server {current} is the newest release of its channel.");
        return Ok(());
    };
    let name = format!("kiln-server-{}-linux-{}.tar.gz", release.version, std::env::consts::ARCH);
    if release.asset(&name).is_none() {
        return Err(format!("Release {} has no {name}. See {}", release.version, release.page));
    }
    let verb = if release.version < current { "Downgrade" } else { "Update" };
    println!("{verb} Kiln Server {current} → {} ({})", release.version, release.page);
    if !options.yes && !sys::confirm("Install it?", true) {
        return Err("Nothing changed.".into());
    }
    let binary = download(&agent, &release, &name)?;
    replace(&exe, &binary)?;
    println!("Installed Kiln Server {} at {}", release.version, exe.display());
    restart(options.yes)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .build()
        .into()
}

fn get(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        // GitHub refuses requests without one; it names nothing about this machine.
        .header("User-Agent", "Kiln Server")
        .call()
        .map_err(|e| format!("Could not fetch {url}: {e}"))?;
    response.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| format!("Could not fetch {url}: {e}"))
}

/// The server program from `name` in `release`, checked against the signed checksums.
fn download(agent: &ureq::Agent, release: &Release, name: &str) -> Result<Vec<u8>, String> {
    let file = |name: &str, limit: u64| {
        let asset = release.asset(name).ok_or_else(|| format!("Release {} has no {name}.", release.version))?;
        get(agent, &asset.browser_download_url, limit)
    };
    let expected = release::signed_checksum(
        &file(release::CHECKSUMS, 1 << 20)?,
        &file(release::SIGNATURE, 64 << 10)?,
        name,
    )?;
    println!("Downloading {name}…");
    let archive = file(name, MAX_DOWNLOAD)?;
    let actual = format!("{:x}", Sha256::digest(&archive));
    if actual != expected {
        return Err(format!("{name} does not match its signed checksum; it was not installed."));
    }
    println!("Signature and checksum ok.");
    extract(&archive)
}

/// The `kiln-server` program inside a release tarball.
fn extract(archive: &[u8]) -> Result<Vec<u8>, String> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().map_err(|e| format!("The archive is unreadable: {e}"))? {
        let mut entry = entry.map_err(|e| format!("The archive is unreadable: {e}"))?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if entry.header().entry_type().is_file()
            && path.file_name().is_some_and(|n| n == "kiln-server") && path.components().count() == 2
        {
            let mut binary = Vec::new();
            entry.read_to_end(&mut binary).map_err(|e| format!("The archive is unreadable: {e}"))?;
            return Ok(binary);
        }
    }
    Err("The archive holds no kiln-server program.".into())
}

/// Put `binary` in place of `exe`. The running server keeps the old file open
/// and runs the new one when it restarts.
fn replace(exe: &Path, binary: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = exe.parent().ok_or("This program has no folder.")?;
    let tmp: PathBuf = dir.join(format!(".kiln-server.update-{}", crate::auth::random_hex::<8>()));
    let denied = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("This account cannot write to {}. Run the update with sudo.", dir.display())
        } else {
            format!("Could not write {}: {e}", tmp.display())
        }
    };
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(&tmp).map_err(denied)?;
    let written = file.write_all(binary).and_then(|()| file.sync_all()).map_err(denied);
    drop(file);
    let result = written.and_then(|()| {
        let check = sys::run(&tmp.to_string_lossy(), &["version"], Duration::from_secs(20));
        if !check.is_ok_and(|output| output.success) {
            return Err("The new program does not run on this machine; nothing was changed.".into());
        }
        std::fs::rename(&tmp, exe).map_err(denied)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn restart(yes: bool) -> Result<(), String> {
    let user = crate::service::state();
    if user.active() {
        if yes || sys::confirm("Restart the service now? Running turns stop and then continue.", true) {
            return crate::service::restart();
        }
        println!("Restart it later with `kiln-server service restart`.");
    } else if Path::new("/etc/systemd/system").join(crate::service::UNIT).exists() {
        println!("Restart the system service to run it: `sudo systemctl restart kiln-server`.");
    } else {
        println!("Restart the server to run the new version.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tarball(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn the_program_is_taken_from_its_folder_in_the_archive() {
        let archive = tarball(&[("kiln-server-1.0.0-linux-x86_64/README.md", b"read me"),
                                ("kiln-server-1.0.0-linux-x86_64/kiln-server", b"\x7fELF")]);
        assert_eq!(extract(&archive).unwrap(), b"\x7fELF");
        assert!(extract(&tarball(&[("other/thing", b"x")])).is_err());
    }
}
