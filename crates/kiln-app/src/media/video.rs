use gpui::RenderImage;
use std::{path::Path, sync::Arc};

pub fn is_video(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        ["mp4", "mov", "m4v", "webm"].iter().any(|video| ext.eq_ignore_ascii_case(video))
    })
}

#[cfg(target_os = "macos")]
pub fn decode(path: &Path) -> Result<Arc<RenderImage>, String> {
    use std::ffi::{c_char, c_void, CString};
    type Frames = Vec<image::Frame>;
    unsafe extern "C" fn receive(context: *mut c_void, bytes: *const u8, len: usize,
        width: u32, height: u32, delay: u32) -> bool {
        // The synchronous native decoder borrows this vector and each pixel buffer
        // only for the duration of the callback; no pointers escape it.
        let frames = unsafe { &mut *context.cast::<Frames>() };
        if width == 0 || height == 0 || width > 384 || height > 384 || frames.len() >= 200
            || len != width as usize * height as usize * 4 || bytes.is_null() {
            return false;
        }
        let pixels = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
        let Some(buffer) = image::RgbaImage::from_raw(width, height, pixels) else { return false; };
        frames.push(image::Frame::from_parts(buffer, 0, 0, image::Delay::from_numer_denom_ms(delay, 1)));
        true
    }
    extern "C" {
        fn kiln_video_preview(path: *const c_char, context: *mut c_void,
            frame: unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, u32, u32) -> bool) -> bool;
    }
    let path = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| "Invalid video path.")?;
    let mut frames = Frames::new();
    let success = unsafe { kiln_video_preview(path.as_ptr(), (&mut frames as *mut Frames).cast(), receive) };
    if !success || frames.is_empty() {
        return Err("Video preview unavailable. Use a system-supported video of up to 60 seconds, or a GIF.".into());
    }
    Ok(Arc::new(RenderImage::new(frames)))
}

#[cfg(not(target_os = "macos"))]
pub fn decode(_: &Path) -> Result<Arc<RenderImage>, String> {
    Err("Video previews are currently available on macOS. Use a GIF on this platform.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_video_extensions_case_insensitively() {
        for name in ["demo.mp4", "DEMO.MOV", "demo.m4v", "demo.webm"] {
            assert!(is_video(Path::new(name)));
        }
        for name in ["demo.gif", "demo.mp4.png", "demo", "https://example.test/video"] {
            assert!(!is_video(Path::new(name)));
        }
    }

    #[test]
    fn missing_video_fails_without_frames() {
        let dir = tempfile::tempdir().unwrap();
        assert!(decode(&dir.path().join("missing.mp4")).is_err());
    }
}
