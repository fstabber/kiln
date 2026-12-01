//! Opening a thread's folder in another app: editors, terminals, or the file manager.
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An installed app that can open a folder.
pub struct App {
    pub name: &'static str,
    /// The macOS bundle id, also the key the settings keep.
    pub bundle: &'static str,
    pub icon: Option<Arc<gpui::Image>>,
    /// The executable to launch (Windows); macOS opens by bundle id.
    pub exe: Option<PathBuf>,
}

/// Popular apps, editors first, by display name and bundle id.
#[cfg(target_os = "macos")]
const KNOWN: &[(&str, &str)] = &[
    ("Zed", "dev.zed.Zed"),
    ("Cursor", "com.todesktop.230313mzl4w4u92"),
    ("VS Code", "com.microsoft.VSCode"),
    ("Windsurf", "com.exafunction.windsurf"),
    ("Sublime Text", "com.sublimetext.4"),
    ("Nova", "com.panic.Nova"),
    ("Xcode", "com.apple.dt.Xcode"),
    ("IntelliJ IDEA", "com.jetbrains.intellij"),
    ("RustRover", "com.jetbrains.rustrover"),
    ("WebStorm", "com.jetbrains.WebStorm"),
    ("Android Studio", "com.google.android.studio"),
    ("Ghostty", "com.mitchellh.ghostty"),
    ("iTerm", "com.googlecode.iterm2"),
    ("Warp", "dev.warp.Warp-Stable"),
    ("Terminal", "com.apple.Terminal"),
    ("Finder", "com.apple.finder"),
];

/// Icon size in pixels; drawn at half that in points for sharp Retina output.
#[cfg(target_os = "macos")]
const ICON_PIXELS: u32 = 64;

/// The known apps installed here, in `KNOWN` order. Reads the disk; call off the main thread.
pub fn detect() -> Vec<App> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{c_char, c_void, CString};
        unsafe extern "C" {
            fn kiln_open_in_app_path(bundle: *const c_char) -> *mut c_char;
            fn kiln_open_in_app_icon(path: *const c_char, size: u32, len: *mut usize) -> *mut u8;
            fn kiln_open_in_free(pointer: *mut c_void);
        }
        KNOWN
            .iter()
            .filter_map(|&(name, bundle)| {
                let id = CString::new(bundle).ok()?;
                // SAFETY: the native side returns a malloc'd C string or null, freed below.
                let path = unsafe { kiln_open_in_app_path(id.as_ptr()) };
                if path.is_null() {
                    return None;
                }
                let mut len = 0;
                // SAFETY: `path` is a valid C string; the PNG buffer is malloc'd and `len` long.
                let icon = unsafe {
                    let png = kiln_open_in_app_icon(path, ICON_PIXELS, &mut len);
                    kiln_open_in_free(path.cast());
                    if png.is_null() {
                        None
                    } else {
                        let bytes = std::slice::from_raw_parts(png, len).to_vec();
                        kiln_open_in_free(png.cast());
                        Some(Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes)))
                    }
                };
                Some(App { name, bundle, icon, exe: None })
            })
            .collect()
    }
    #[cfg(windows)]
    {
        detect_windows()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

/// Windows apps: display name, settings key, and where the executable usually lives, as an
/// environment variable plus a path below it.
#[cfg(windows)]
type WindowsApp = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

#[cfg(windows)]
const WINDOWS: &[WindowsApp] = &[
    ("Zed", "win.zed", &[("LOCALAPPDATA", r"Programs\Zed\Zed.exe")]),
    ("Cursor", "win.cursor", &[("LOCALAPPDATA", r"Programs\cursor\Cursor.exe")]),
    ("VS Code", "win.vscode", &[
        ("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"),
        ("ProgramFiles", r"Microsoft VS Code\Code.exe"),
    ]),
    ("Windsurf", "win.windsurf", &[("LOCALAPPDATA", r"Programs\Windsurf\Windsurf.exe")]),
    ("Sublime Text", "win.sublime", &[("ProgramFiles", r"Sublime Text\sublime_text.exe")]),
    ("Windows Terminal", "win.terminal", &[("LOCALAPPDATA", r"Microsoft\WindowsApps\wt.exe")]),
    ("File Explorer", "win.explorer", &[("SystemRoot", "explorer.exe")]),
];

#[cfg(windows)]
fn detect_windows() -> Vec<App> {
    let mut apps: Vec<App> = WINDOWS
        .iter()
        .filter_map(|&(name, bundle, places)| {
            let exe = places.iter().find_map(|(var, rest)| {
                let path = PathBuf::from(std::env::var_os(var)?).join(rest);
                path.is_file().then_some(path)
            })?;
            Some(App { name, bundle, icon: None, exe: Some(exe) })
        })
        .collect();
    let exes: Vec<PathBuf> = apps.iter().filter_map(|app| app.exe.clone()).collect();
    for (app, icon) in apps.iter_mut().zip(windows_icons(&exes)) {
        app.icon = icon;
    }
    apps
}

/// The executables' icons as images, in order, from one hidden PowerShell run. Missing icons
/// are `None`, and so is every icon if PowerShell fails.
#[cfg(windows)]
fn windows_icons(exes: &[PathBuf]) -> Vec<Option<Arc<gpui::Image>>> {
    use base64::Engine;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = "Add-Type -AssemblyName System.Drawing; foreach ($p in ($env:KILN_ICON_EXES -split '[|]')) { \
        try { if ($p -like '*\\wt.exe') { \
        $l = (Get-AppxPackage Microsoft.WindowsTerminal | Select-Object -First 1).InstallLocation; \
        if ($l) { $p = \"$l\\WindowsTerminal.exe\" } } \
        $s = New-Object System.IO.MemoryStream; \
        [System.Drawing.Icon]::ExtractAssociatedIcon($p).ToBitmap().Save($s, [System.Drawing.Imaging.ImageFormat]::Png); \
        [Convert]::ToBase64String($s.ToArray()) } catch { '' } }";

    let none = || vec![None; exes.len()];
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("KILN_ICON_EXES", exes.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("|"))
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(output) = output else { return none() };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    exes.iter()
        .map(|_| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(lines.next()?.trim()).ok()?;
            (!bytes.is_empty()).then(|| Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes)))
        })
        .collect()
}

/// A path without the `\\?\` prefix, which Explorer and most programs reject.
pub fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Shows a folder in Explorer. Opens the folder itself, where gpui's reveal would select it
/// inside its parent, and fails on `\\?\` paths.
#[cfg(windows)]
pub fn reveal(dir: &Path) {
    if let Err(error) = std::process::Command::new("explorer.exe").arg(plain(dir)).spawn() {
        log::warn!("cannot show {}: {error}", dir.display());
    }
}

/// The app folders open in: the chosen one if installed, else the first detected.
pub fn default<'a>(apps: &'a [App], chosen: Option<&str>) -> Option<&'a App> {
    chosen
        .and_then(|bundle| apps.iter().find(|app| app.bundle == bundle))
        .or_else(|| apps.first())
}

pub fn open(app: &App, dir: &Path) {
    if let Some(exe) = &app.exe {
        let mut command = std::process::Command::new(exe);
        if app.bundle == "win.terminal" {
            command.arg("-d");
        }
        if let Err(error) = command.arg(plain(dir)).spawn() {
            log::warn!("cannot open {} in {}: {error}", dir.display(), app.name);
        }
        return;
    }
    if let Err(error) = std::process::Command::new("open").arg("-b").arg(app.bundle).arg(dir).spawn() {
        log::warn!("cannot open {} in {}: {error}", dir.display(), app.name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(bundle: &'static str) -> App {
        App { name: bundle, bundle, icon: None, exe: None }
    }

    #[test]
    fn default_prefers_the_chosen_installed_app() {
        let apps = [app("dev.zed.Zed"), app("com.apple.finder")];
        assert_eq!(default(&apps, Some("com.apple.finder")).unwrap().bundle, "com.apple.finder");
        assert_eq!(default(&apps, Some("com.microsoft.VSCode")).unwrap().bundle, "dev.zed.Zed");
        assert_eq!(default(&apps, None).unwrap().bundle, "dev.zed.Zed");
        assert!(default(&[], None).is_none());
    }
}
