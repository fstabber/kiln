//! Opening a thread's folder in another app: editors, terminals, or the file manager.
use std::path::Path;
use std::sync::Arc;

/// An installed app that can open a folder.
pub struct App {
    pub name: &'static str,
    /// The macOS bundle id, also the key the settings keep.
    pub bundle: &'static str,
    pub icon: Option<Arc<gpui::Image>>,
}

/// Popular apps, editors first, by display name and bundle id.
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
                Some(App { name, bundle, icon })
            })
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// The app folders open in: the chosen one if installed, else the first detected.
pub fn default<'a>(apps: &'a [App], chosen: Option<&str>) -> Option<&'a App> {
    chosen
        .and_then(|bundle| apps.iter().find(|app| app.bundle == bundle))
        .or_else(|| apps.first())
}

pub fn open(app: &App, dir: &Path) {
    if let Err(error) = std::process::Command::new("open").arg("-b").arg(app.bundle).arg(dir).spawn() {
        eprintln!("kiln: cannot open {} in {}: {error}", dir.display(), app.name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(bundle: &'static str) -> App {
        App { name: bundle, bundle, icon: None }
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
