//! How this copy of Kiln was installed, and swapping in a downloaded release.

use super::release::{self, Release};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// The largest download accepted, well above any release file.
const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// A macOS app bundle, replaced from the release's zipped bundle.
    Bundle(PathBuf),
    /// Installed per user by the Windows setup, which updates in place.
    Setup,
    /// A Linux AppImage, replaced by the release's AppImage.
    AppImage(PathBuf),
    /// Owned by a system package manager, which does the updating.
    Package,
    /// Unpacked by hand from an archive; Kiln links to the download.
    Unpacked,
}

impl Install {
    /// How this copy was installed. None for builds made outside the release
    /// workflow, such as from source or with Nix, which never check for updates.
    pub fn detect() -> Option<Self> {
        option_env!("KILN_RELEASE")?;
        let exe = std::env::current_exe().ok()?;
        Some(Self::of(&exe, std::env::var_os("APPIMAGE").map(PathBuf::from)))
    }

    fn of(exe: &Path, appimage: Option<PathBuf>) -> Self {
        if cfg!(target_os = "macos") {
            let bundle = exe.ancestors().nth(3).filter(|dir| {
                dir.extension().is_some_and(|ext| ext == "app")
                    && exe.parent().is_some_and(|dir| dir.ends_with("Contents/MacOS"))
            });
            return bundle.map_or(Install::Unpacked, |dir| Install::Bundle(dir.to_path_buf()));
        }
        if cfg!(windows) {
            // Inno Setup leaves its uninstaller beside the files it installed.
            let installed = exe.parent().is_some_and(|dir| dir.join("unins000.exe").is_file());
            return if installed { Install::Setup } else { Install::Unpacked };
        }
        if let Some(path) = appimage {
            return Install::AppImage(path);
        }
        if exe.starts_with("/usr") || exe.starts_with("/opt") {
            return Install::Package;
        }
        Install::Unpacked
    }

    /// Kiln can install a release itself, rather than send the user to one.
    pub fn updates_itself(&self) -> bool {
        self.asset_name(&release::current()).is_some()
    }

    /// The release file this kind of install updates from.
    pub fn asset_name(&self, version: &semver::Version) -> Option<String> {
        let arch = std::env::consts::ARCH;
        match self {
            Install::Bundle(_) => Some(format!("Kiln-{version}-macos-{arch}.app.zip")),
            Install::Setup => Some(format!("Kiln-{version}-windows-{arch}-setup.exe")),
            Install::AppImage(_) => Some(format!("Kiln-{version}-linux-{arch}.AppImage")),
            Install::Package | Install::Unpacked => None,
        }
    }
}

/// What starts the new version once this one quits.
#[derive(Clone, Debug)]
pub struct Restart(Vec<PathBuf>);

impl Restart {
    #[cfg(feature = "preview")]
    pub fn sample() -> Self {
        Self(vec!["/usr/bin/true".into()])
    }

    /// Start the new version, which waits for this process to exit when it would
    /// otherwise share its files. Call just before quitting.
    pub fn spawn(&self) -> io::Result<()> {
        let (program, args) = self.0.split_first().expect("a restart has a program");
        if cfg!(windows) {
            // The setup closes what is left of this process, and starts Kiln when done.
            Command::new(program).args(args).spawn()?;
            return Ok(());
        }
        Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"while kill -0 "$0" 2>/dev/null; do sleep 0.2; done; exec "$@""#)
            .arg(std::process::id().to_string())
            .arg(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(Some(timeout))
        .build()
        .into()
}

/// The newest release above this version, or None when this is the newest.
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{}/releases?per_page=20", release::REPOSITORY);
    let mut response = agent(Duration::from_secs(30))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        // GitHub refuses requests without one; it names nothing about this computer.
        .header("User-Agent", "Kiln")
        .call()
        .map_err(|e| format!("Could not reach GitHub. {e}"))?;
    let json = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Could not read the release list. {e}"))?;
    release::newer(&json, &release::current())
}

fn get(url: &str, into: &mut dyn Write, mut progress: impl FnMut(u64)) -> Result<(), String> {
    let mut response = agent(Duration::from_secs(30 * 60))
        .get(url)
        .header("User-Agent", "Kiln")
        .call()
        .map_err(|e| format!("Could not download the update. {e}"))?;
    let mut reader = response.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    let mut buffer = vec![0; 256 * 1024];
    let mut received = 0;
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|e| format!("Could not download the update. {e}"))?;
        if count == 0 {
            return Ok(());
        }
        into.write_all(&buffer[..count])
            .map_err(|e| format!("Could not save the update. {e}"))?;
        received += count as u64;
        progress(received);
    }
}

fn small(release: &Release, name: &str) -> Result<Vec<u8>, String> {
    let asset = release.asset(name).ok_or_else(|| format!("The release has no {name}."))?;
    let mut bytes = Vec::new();
    get(&asset.browser_download_url, &mut bytes, |_| {})?;
    Ok(bytes)
}

/// Download `release`, check it, and put it where `install` runs from.
/// `progress` hears the bytes received and the total.
pub fn install(
    install: &Install,
    release: &Release,
    progress: impl Fn(u64, u64),
) -> Result<Restart, String> {
    let name = install.asset_name(&release.version).ok_or("Kiln cannot update this install itself.")?;
    let asset = release.asset(&name).ok_or_else(|| format!("The release has no {name}."))?;
    let expected = release::signed_checksum(
        &small(release, release::CHECKSUMS)?,
        &small(release, release::SIGNATURE)?,
        &name,
    )?;
    // Next to the target, so the finished file can be moved into place.
    let dir = match install {
        Install::Bundle(path) | Install::AppImage(path) => path.parent().map(Path::to_path_buf),
        _ => Some(std::env::temp_dir()),
    }
    .ok_or("Kiln's folder is unknown.")?;
    let mut file = tempfile::Builder::new()
        .prefix(".kiln-update-")
        .tempfile_in(&dir)
        .map_err(|e| format!("Could not write to {}. {e}", dir.display()))?;
    let mut hasher = Sha256::new();
    {
        let mut sink = HashingWriter { inner: file.as_file_mut(), hasher: &mut hasher };
        get(&asset.browser_download_url, &mut sink, |received| progress(received, asset.size))?;
    }
    if format!("{:x}", hasher.finalize()) != expected {
        return Err("The download does not match the release's checksum.".into());
    }
    file.as_file().sync_all().map_err(|e| format!("Could not save the update. {e}"))?;
    match install {
        Install::Bundle(app) => replace_bundle(app, file.path()),
        Install::AppImage(path) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| format!("Could not save the update. {e}"))?;
            }
            file.persist(path).map_err(|e| format!("Could not replace {}. {}", path.display(), e.error))?;
            Ok(Restart(vec![path.clone()]))
        }
        Install::Setup => {
            let setup = dir.join(&name);
            file.persist(&setup).map_err(|e| format!("Could not save the update. {}", e.error))?;
            Ok(Restart(vec![
                setup,
                "/SILENT".into(),
                "/SUPPRESSMSGBOXES".into(),
                "/NORESTART".into(),
                "/CLOSEAPPLICATIONS".into(),
            ]))
        }
        Install::Package | Install::Unpacked => unreachable!("no asset for this install"),
    }
}

/// Unpack the zipped bundle beside `app` and swap it in. The running copy keeps
/// its open files, so this is safe while Kiln runs.
fn replace_bundle(app: &Path, zip: &Path) -> Result<Restart, String> {
    let parent = app.parent().ok_or("Kiln's folder is unknown.")?;
    let unpacked = tempfile::Builder::new()
        .prefix(".kiln-update-")
        .tempdir_in(parent)
        .map_err(|e| format!("Could not write to {}. {e}", parent.display()))?;
    let status = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(unpacked.path())
        .status()
        .map_err(|e| format!("Could not unpack the update. {e}"))?;
    let new = unpacked.path().join("Kiln.app");
    if !status.success() || !new.join("Contents/MacOS/kiln").is_file() {
        return Err("The update did not unpack to an app.".into());
    }
    let previous = unpacked.path().join("previous.app");
    std::fs::rename(app, &previous).map_err(|e| {
        format!("Could not replace {}. Move Kiln to your Applications folder and try again. {e}", app.display())
    })?;
    if let Err(e) = std::fs::rename(&new, app) {
        let _ = std::fs::rename(&previous, app);
        return Err(format!("Could not replace {}. {e}", app.display()));
    }
    Ok(Restart(vec!["/usr/bin/open".into(), "-n".into(), app.to_path_buf()]))
}

struct HashingWriter<'a> {
    inner: &'a mut std::fs::File,
    hasher: &'a mut Sha256,
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..count]);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_are_told_apart_by_where_kiln_runs() {
        let version = semver::Version::new(0, 0, 2);
        let arch = std::env::consts::ARCH;
        if cfg!(target_os = "macos") {
            let app = Install::of(Path::new("/Applications/Kiln.app/Contents/MacOS/kiln"), None);
            assert_eq!(app, Install::Bundle("/Applications/Kiln.app".into()));
            assert_eq!(app.asset_name(&version).unwrap(), format!("Kiln-0.0.2-macos-{arch}.app.zip"));
            assert_eq!(Install::of(Path::new("/tmp/kiln"), None), Install::Unpacked);
        }
        if cfg!(target_os = "linux") {
            let image = Install::of(Path::new("/tmp/.mount_Kiln/usr/bin/kiln"), Some("/home/a/Kiln.AppImage".into()));
            assert_eq!(image, Install::AppImage("/home/a/Kiln.AppImage".into()));
            assert_eq!(image.asset_name(&version).unwrap(), format!("Kiln-0.0.2-linux-{arch}.AppImage"));
            assert_eq!(Install::of(Path::new("/usr/bin/kiln"), None), Install::Package);
            assert_eq!(Install::of(Path::new("/home/a/kiln/kiln"), None), Install::Unpacked);
        }
        assert!(Install::Package.asset_name(&version).is_none());
        assert!(!Install::Unpacked.updates_itself());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_zipped_bundle_replaces_the_app_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let make = |root: &Path, text: &str| {
            let exe = root.join("Kiln.app/Contents/MacOS");
            std::fs::create_dir_all(&exe).unwrap();
            std::fs::write(exe.join("kiln"), text).unwrap();
        };
        let app = dir.path().join("Applications/Kiln.app");
        make(&dir.path().join("Applications"), "old");
        make(&dir.path().join("new"), "new");
        let zip = dir.path().join("update.zip");
        let zipped = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(dir.path().join("new/Kiln.app"))
            .arg(&zip)
            .status()
            .unwrap();
        assert!(zipped.success());

        replace_bundle(&app, &zip).unwrap();
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/kiln")).unwrap(), "new");
        // Nothing is left beside the app.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("Applications")).unwrap().collect();
        assert_eq!(left.len(), 1);
        assert!(replace_bundle(&app, &dir.path().join("missing.zip")).is_err());
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/kiln")).unwrap(), "new");
    }
}
