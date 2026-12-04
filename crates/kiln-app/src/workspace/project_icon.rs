//! A project's icon file turned into the small picture Kiln draws.

use crate::media::{straighten, svg};
use gpui::RenderImage;
use image::{imageops, Frame, ImageReader, Limits, RgbaImage};
use kiln_agent::project;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

/// Longest side of a prepared icon: twice the size it is drawn at. GPUI shrinks
/// images with plain bilinear filtering, so a larger one would come out jagged.
const SIDE: u32 = 32;
/// Largest picture, in pixels per side, that is decoded.
const MAX_SIDE: u32 = 4096;

/// The icon of the project in `dir`: the `chosen` file, or else the one found in
/// the project. Reads and decodes files, so call it off the UI thread.
pub fn load(dir: &Path, chosen: Option<&Path>) -> Option<Arc<RenderImage>> {
    chosen.and_then(from_file).or_else(|| project::icon(dir, picture))
}

/// The picture in `file`, if it can serve as an icon.
pub fn from_file(file: &Path) -> Option<Arc<RenderImage>> {
    project::icon_file(file, picture)
}

pub(super) fn picture(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut pixels = match image::guess_format(bytes) {
        Ok(_) => raster(bytes)?,
        Err(_) => svg(bytes, SIDE)?,
    };
    // An invisible icon, such as an SVG that is only text, is no icon.
    if pixels.pixels().all(|p| p[3] == 0) {
        return None;
    }
    // GPUI wants blue first.
    pixels.pixels_mut().for_each(|p| p.0.swap(0, 2));
    Some(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
}

/// Whether two icons look the same.
pub fn same(a: &RenderImage, b: &RenderImage) -> bool {
    a.size(0) == b.size(0) && a.as_bytes(0) == b.as_bytes(0)
}

fn raster(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut pixels = reader.decode().ok()?.into_rgba8();
    let (width, height) = pixels.dimensions();
    let longest = width.max(height);
    if longest <= SIDE {
        return Some(pixels);
    }
    // Weigh colors by opacity, or unseen pixels would tint the edges.
    for p in pixels.pixels_mut() {
        let alpha = u16::from(p[3]);
        p.0[..3].iter_mut().for_each(|c| *c = ((u16::from(*c) * alpha + 127) / 255) as u8);
    }
    let fit = |side: u32| (side * SIDE / longest).max(1);
    let mut small =
        imageops::resize(&pixels, fit(width), fit(height), imageops::FilterType::Triangle);
    small.pixels_mut().for_each(|p| straighten(&mut p.0));
    Some(small)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba};
    use std::fs;

    #[test]
    fn prepares_small_pictures_from_png_ico_and_svg() {
        let dir = std::env::temp_dir().join(format!("kiln-picture-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bytes_of = |icon: Arc<RenderImage>| icon.as_bytes(0).unwrap().to_vec();
        let size_of = |icon: &RenderImage| (icon.size(0).width.0, icon.size(0).height.0);

        // Large pictures shrink, keeping their shape; blue comes first.
        let red = RgbaImage::from_pixel(200, 100, Rgba([255, 0, 0, 255]));
        red.save_with_format(dir.join("favicon.png"), ImageFormat::Png).unwrap();
        let icon = load(&dir, None).unwrap();
        assert_eq!(size_of(&icon), (32, 16));
        assert_eq!(bytes_of(icon)[..4], [0, 0, 255, 255]);

        // Small ones are left alone.
        let dot = RgbaImage::from_pixel(16, 16, Rgba([0, 255, 0, 255]));
        dot.save_with_format(dir.join("favicon.ico"), ImageFormat::Ico).unwrap();
        assert_eq!(size_of(&load(&dir, None).unwrap()), (16, 16));

        let square = r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512">
            <rect width="512" height="512" fill="#0000ff"/></svg>"##;
        fs::write(dir.join("favicon.svg"), square).unwrap();
        let icon = load(&dir, None).unwrap();
        assert_eq!(size_of(&icon), (32, 32));
        assert!(same(&icon, &load(&dir, None).unwrap()));
        assert_eq!(bytes_of(icon)[..4], [255, 0, 0, 255]);

        // An SVG cannot pull in another file, which leaves it empty, so the
        // next candidate is used.
        let linking = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <image href="{}" width="32" height="32"/></svg>"#,
            dir.join("favicon.png").display()
        );
        fs::write(dir.join("favicon.svg"), linking).unwrap();
        assert_eq!(size_of(&load(&dir, None).unwrap()), (16, 16));

        // A chosen file wins over the project's own, until it cannot be used.
        let chosen = dir.join("chosen.png");
        let white = RgbaImage::from_pixel(8, 8, Rgba([255; 4]));
        white.save_with_format(&chosen, ImageFormat::Png).unwrap();
        assert_eq!(size_of(&load(&dir, Some(&chosen)).unwrap()), (8, 8));
        fs::remove_file(&chosen).unwrap();
        assert_eq!(size_of(&load(&dir, Some(&chosen)).unwrap()), (16, 16));

        for junk in ["favicon.svg", "favicon.ico", "favicon.png"] {
            fs::write(dir.join(junk), "not a picture").unwrap();
        }
        assert!(load(&dir, None).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
