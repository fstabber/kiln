//! Local attachments and previews. Image loading never uses a URL client.

mod video;

pub(crate) mod image_lightbox;
pub(crate) mod image_save;

use crate::assets;
use crate::theme::Theme;
use crate::tooltip::tip;
use base64::{engine::general_purpose::STANDARD, Engine};
use gpui::{
    div, img, prelude::*, px, size, App, Asset, Bounds, Context, RenderImage, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use kiln_core::{Attachment, AttachmentContent};
use resvg::{tiny_skia, usvg};
use std::cell::RefCell;
use std::collections::{hash_map::DefaultHasher, VecDeque};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TEXT_LIMIT: usize = 64 * 1024;
const IMAGE_LIMIT: usize = 5 * 1024 * 1024;
const IMAGE_SOURCE_LIMIT: usize = 20 * 1024 * 1024;
const DOCUMENT_LIMIT: usize = 10 * 1024 * 1024;
pub const TOTAL_LIMIT: usize = 20 * 1024 * 1024;
pub const COUNT_LIMIT: usize = 8;
/// Pasted text from this size on becomes an attachment instead of filling the draft.
pub const LARGE_PASTE: usize = 32 * 1024;
/// The longest message the composer holds.
pub const MESSAGE_LIMIT: usize = 128 * 1024;
pub const PASTED_TEXT_LIMIT: usize = 1024 * 1024;
const PREVIEW_LIMIT: usize = 10 * 1024 * 1024;
const THUMBNAIL_SIDE: u32 = 64;
/// Decode enough pixels for both draft and sent thumbnails on Retina screens.
const TILE_SIDE: u32 = 224;

fn read(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let metadata = path.metadata().map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("Choose a regular file.".into());
    }
    if metadata.len() > limit as u64 {
        return Err(format!("File exceeds {} MiB.", limit / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|err| err.to_string())?;
    if bytes.len() > limit {
        return Err("File exceeds the size limit.".into());
    }
    Ok(bytes)
}

pub fn attach_file(path: &Path) -> Result<Attachment, String> {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let bytes = read(path, IMAGE_SOURCE_LIMIT)?;
    if bytes.starts_with(b"%PDF-") {
        if bytes.len() > DOCUMENT_LIMIT {
            return Err("PDFs can be up to 10 MiB.".into());
        }
        return Ok(Attachment {
            name,
            content: AttachmentContent::Document {
                mime: "application/pdf".into(),
                base64: STANDARD.encode(&bytes).into(),
            },
        });
    }
    if image::guess_format(&bytes).is_ok() {
        return attach_image(name, &bytes);
    }
    const UNSUPPORTED: &str = "Choose a UTF-8 text file, a supported image, or a PDF.";
    let text = std::str::from_utf8(&bytes).map_err(|_| UNSUPPORTED)?;
    if text.contains('\0') {
        return Err(UNSUPPORTED.into());
    }
    if bytes.len() > TEXT_LIMIT {
        return Err("Text files can be up to 64 KiB.".into());
    }
    Ok(Attachment {
        name,
        content: AttachmentContent::Text(text.into()),
    })
}

/// Pasted text as a text attachment, named from where it starts.
pub fn pasted_text(text: &str) -> Attachment {
    let start = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let name = match start.char_indices().nth(32) {
        Some((end, _)) => format!("{}…", &start[..end]),
        None if start.is_empty() => "Pasted text".into(),
        None => start.to_owned(),
    };
    Attachment { name, content: AttachmentContent::Text(text.into()) }
}

/// Save PDF attachments in the thread's scratch directory and name their
/// paths in the prompt, for agents that cannot take PDFs as input.
pub fn save_documents(scratch: &Path, prompt: &str, attachments: &[Attachment]) -> Result<String, String> {
    use std::fmt::Write;
    let mut prompt = prompt.to_owned();
    for attachment in attachments {
        let AttachmentContent::Document { base64, .. } = &attachment.content else { continue };
        let bytes = STANDARD.decode(&**base64).map_err(|_| "Invalid PDF attachment data.")?;
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        // A folder per file keeps the original name without overwriting another PDF.
        let dir = scratch.join("attachments").join(format!("{:016x}", hasher.finish()));
        let name = Path::new(&attachment.name).file_name().unwrap_or("attachment.pdf".as_ref());
        let path = dir.join(name);
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, &bytes))
            .map_err(|err| format!("Could not save {} for the agent: {err}", attachment.name))?;
        let _ = write!(prompt, "\n\nAttached PDF {:?} is saved at {}", attachment.name, path.display());
    }
    Ok(prompt)
}

fn image_info(bytes: &[u8]) -> Result<(ImageFormat, &'static str), String> {
    let format = image::guess_format(bytes).map_err(|_| "Unrecognized image format.")?;
    let mime = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Bmp | ImageFormat::Tiff => "image/png",
        _ => return Err("Supported images are PNG, JPEG, GIF, WebP, BMP and TIFF.".into()),
    };
    Ok((format, mime))
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<image::DynamicImage, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|err| format!("Could not decode image: {err}"))
}

pub fn attach_image(name: String, bytes: &[u8]) -> Result<Attachment, String> {
    if bytes.len() > IMAGE_SOURCE_LIMIT {
        return Err("Choose an image up to 20 MiB.".into());
    }
    let (format, _) = image_info(bytes)?;
    if bytes.len() <= IMAGE_LIMIT && !matches!(format, ImageFormat::Bmp | ImageFormat::Tiff) {
        return snapshot_image(name, bytes, IMAGE_LIMIT);
    }
    if format == ImageFormat::Gif {
        return Err("Animated GIFs can be up to 5 MiB.".into());
    }

    let image = decode(bytes, format)?;
    let (output_format, mime) = match format {
        ImageFormat::Jpeg => (ImageFormat::Jpeg, "image/jpeg"),
        _ => (ImageFormat::Png, "image/png"),
    };
    let encode = |image: &image::DynamicImage| -> Result<Vec<u8>, String> {
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, output_format).map_err(|err| err.to_string())?;
        Ok(output.into_inner())
    };
    let mut fitted = if bytes.len() <= IMAGE_LIMIT {
        encode(&image)?
    } else {
        encode(&image.thumbnail(image.width().min(2048), image.height().min(2048)))?
    };
    if fitted.len() > IMAGE_LIMIT {
        // RGBA8 at this resolution fits the attachment limit even for noisy screenshots.
        let reduced = image.thumbnail(image.width().min(1024), image.height().min(1024)).into_rgba8();
        fitted = encode(&image::DynamicImage::ImageRgba8(reduced))?;
    }
    if fitted.len() > IMAGE_LIMIT {
        return Err("Could not fit the image within 5 MiB.".into());
    }
    Ok(Attachment {
        name,
        content: AttachmentContent::Image { mime: mime.into(), base64: STANDARD.encode(fitted).into() },
    })
}

fn snapshot_image(name: String, bytes: &[u8], limit: usize) -> Result<Attachment, String> {
    if bytes.len() > limit {
        return Err(format!(
            "Images can be up to {} MiB.",
            limit / (1024 * 1024)
        ));
    }
    let (format, mime) = image_info(bytes)?;
    let image = decode(bytes, format)?;
    let mut converted = Cursor::new(Vec::new());
    let bytes = if matches!(format, ImageFormat::Bmp | ImageFormat::Tiff) {
        image
            .write_to(&mut converted, ImageFormat::Png)
            .map_err(|err| err.to_string())?;
        converted.get_ref().as_slice()
    } else {
        bytes
    };
    if bytes.len() > limit {
        return Err("Image exceeds the size limit after conversion to PNG.".into());
    }
    Ok(Attachment {
        name,
        content: AttachmentContent::Image {
            mime: mime.into(),
            base64: STANDARD.encode(bytes).into(),
        },
    })
}

pub fn generated_image(path: &Path, checkout: &Path, scratch: &Path) -> Result<Attachment, String> {
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|home| PathBuf::from(home).join(".codex")));
    let path = reply_image_path(Some(checkout), scratch, path)
        .or_else(|| scoped_path(&codex_home?.join("generated_images"), path))
        .ok_or("The generated image is missing or outside the checkout, thread scratch directory, and Codex image folder.")?;
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    snapshot_image(name, &read(&path, PREVIEW_LIMIT)?, PREVIEW_LIMIT)
}

pub fn scoped_path(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let path = root.join(path).canonicalize().ok()?;
    path.starts_with(&root).then_some(path)
}

pub fn scratch_root(dir: &Path) -> Option<PathBuf> {
    if dir.symlink_metadata().ok()?.is_dir() {
        dir.canonicalize().ok()
    } else {
        None
    }
}

fn reply_image_path(checkout: Option<&Path>, scratch: &Path, path: &Path) -> Option<PathBuf> {
    let checkout = checkout.and_then(|root| root.canonicalize().ok());
    let target = if path.is_absolute() {
        path.canonicalize().ok()?
    } else {
        checkout.as_ref()?.join(path).canonicalize().ok()?
    };
    let scratch_parent = scratch.parent().and_then(|dir| dir.canonicalize().ok());
    // Even an enclosing checkout cannot expose another thread's scratch files.
    if scratch_parent.is_some_and(|parent| target.starts_with(parent)) {
        let scratch = scratch_root(scratch)?;
        return ((path.is_absolute() || checkout.as_ref() == Some(&scratch)) && target.starts_with(scratch))
            .then_some(target);
    }
    checkout.is_some_and(|root| target.starts_with(root)).then_some(target)
}

pub fn link_path(target: &str) -> Option<PathBuf> {
    let target = target
        .strip_prefix("sandbox:")
        .or_else(|| {
            target
                .strip_prefix("file://")
                .filter(|path| path.starts_with('/'))
        })
        .unwrap_or(target);
    // A Windows drive path: `C:\x`, `C:/x`, `/C:/x` (from `file:///C:/x`) or
    // the verbatim form `\\?\C:\x`, which Markdown may unescape to `\?\C:\x`.
    let target = target
        .strip_prefix("\\\\?\\")
        .or_else(|| target.strip_prefix("\\?\\"))
        .unwrap_or(target);
    let unrooted = target.strip_prefix('/').unwrap_or(target).as_bytes();
    let drive = unrooted.len() > 2
        && unrooted[0].is_ascii_alphabetic()
        && unrooted[1] == b':'
        && matches!(unrooted[2], b'/' | b'\\');
    let (drive, target) = if drive {
        let rest = target.strip_prefix('/').unwrap_or(target);
        (&rest[..2], &rest[2..])
    } else {
        ("", target)
    };
    let path = target.split('#').next()?;
    let path = path
        .split_once(':')
        .map_or(Some(path), |(name, location)| {
            location
                .split(':')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .then_some(name)
        })?;
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    (!path.is_empty() && !path.starts_with("//")).then(|| PathBuf::from(format!("{drive}{path}")))
}

#[derive(Clone)]
pub enum Picture {
    Local { checkout: Option<PathBuf>, scratch: PathBuf, path: PathBuf },
    Embedded { data: Arc<str>, hash: u64 },
}

impl Picture {
    pub fn embedded(data: Arc<str>) -> Self {
        let mut hasher = DefaultHasher::new();
        data.hash(&mut hasher);
        Self::Embedded {
            data,
            hash: hasher.finish(),
        }
    }
}

impl Hash for Picture {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Local { checkout, scratch, path } => {
                checkout.hash(state);
                scratch.hash(state);
                path.hash(state);
            }
            Self::Embedded { hash, .. } => hash.hash(state),
        }
    }
}

pub(crate) struct DecodePicture;
pub(crate) struct DecodeThumbnail;
struct DecodeTile;

impl Asset for DecodeTile {
    type Source = Picture;
    type Output = Result<Arc<RenderImage>, String>;

    fn load(source: Picture, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        cx.background_executor().spawn(async move { decode_picture(source, Some(TILE_SIDE)) })
    }
}

impl Asset for DecodeThumbnail {
    type Source = Picture;
    type Output = Result<Arc<RenderImage>, String>;

    fn load(source: Picture, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        cx.background_executor().spawn(async move { decode_picture(source, Some(THUMBNAIL_SIDE)) })
    }
}

impl Asset for DecodePicture {
    type Source = Picture;
    type Output = Result<Arc<RenderImage>, String>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        cx.background_executor().spawn(async move { decode_picture(source, None) })
    }
}

fn decode_picture(source: Picture, thumbnail_side: Option<u32>) -> Result<Arc<RenderImage>, String> {
    let (bytes, local_extension) = match source {
        Picture::Local { checkout, scratch, path } => {
            let resolved = reply_image_path(checkout.as_deref(), &scratch, &path)
                .ok_or("Image is missing or outside the checkout and thread scratch directory.")?;
            if video::is_video(&resolved) {
                let metadata = resolved.metadata().map_err(|err| err.to_string())?;
                if !metadata.is_file() || metadata.len() > 100 * 1024 * 1024 {
                    return Err("Video must be a regular file of at most 100 MB.".into());
                }
                return video::decode(&resolved);
            }
            let extension = path.extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
            (read(&resolved, PREVIEW_LIMIT)?, extension)
        }
        Picture::Embedded { data, .. } => {
            if data.len() > PREVIEW_LIMIT.div_ceil(3) * 4 {
                return Err("Image exceeds the preview limit.".into());
            }
            (STANDARD.decode(&*data).map_err(|_| "Invalid image data.")?, None)
        }
    };
    let mut pixels = match local_extension.as_deref() {
        Some("svg") => svg(&bytes, thumbnail_side.unwrap_or(2048))
            .ok_or("Could not decode SVG image.")?,
        extension => {
            let format = if extension == Some("ico") && matches!(image::guess_format(&bytes), Ok(ImageFormat::Ico)) {
                ImageFormat::Ico
            } else {
                image_info(&bytes)?.0
            };
            if format == ImageFormat::Gif && thumbnail_side.is_none() {
                return decode_animation(&bytes);
            }
            let image = decode(&bytes, format)?;
            match thumbnail_side {
                Some(side) if image.width().max(image.height()) > side => image.thumbnail(side, side).into_rgba8(),
                _ => image.into_rgba8(),
            }
        }
    };
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

// Bound the accumulated composited frames as well as the decoder's working memory.
fn decode_animation(bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    const MEMORY_LIMIT: u64 = 128 * 1024 * 1024;
    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
        .map_err(|err| format!("Could not decode GIF: {err}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MEMORY_LIMIT);
    decoder.set_limits(limits).map_err(|err| err.to_string())?;
    let mut frames = Vec::new();
    let mut allocated = 0u64;
    for frame in decoder.into_frames() {
        let mut frame = frame.map_err(|err| format!("Could not decode GIF: {err}"))?;
        allocated += frame.buffer().as_raw().len() as u64;
        if allocated > MEMORY_LIMIT || frames.len() >= 1000 {
            return Err("GIF exceeds the animation preview limit.".into());
        }
        for pixel in frame.buffer_mut().as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        frames.push(frame);
    }
    if frames.is_empty() {
        return Err("GIF contains no frames.".into());
    }
    Ok(Arc::new(RenderImage::new(frames)))
}

#[derive(IntoElement)]
struct PreviewPicture {
    picture: Picture,
    label: String,
    theme: Theme,
    id: SharedString,
}

impl RenderOnce for PreviewPicture {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let status = |text: String| {
            div()
                .text_sm()
                .text_color(self.theme.muted)
                .child(text)
                .into_any_element()
        };
        let image = match window.use_asset::<DecodePicture>(&self.picture, cx) {
            Some(Ok(image)) => image,
            Some(Err(error)) => return status(format!("{} · {error}", self.label)),
            None => return status(format!("Loading {}…", self.label)),
        };
        let dimensions = image.size(0).map(|pixels| px(u32::from(pixels) as f32));
        // Leave room for the sidebar, transcript padding, and nested Markdown.
        let width = (window.viewport_size().width - px(344.)).clamp(px(60.), px(660.));
        let height = px(260.);
        let scale = (width / dimensions.width).min(height / dimensions.height);
        let image = img(image)
            .id("preview-animation")
            .object_fit(gpui::ObjectFit::Fill)
            .w(dimensions.width * scale)
            .h(dimensions.height * scale)
            .max_w_full();
        let Self { picture, label, theme, id } = self;
        let menu = (label.clone(), picture.clone());
        div()
            .id(id)
            .self_start()
            .cursor_pointer()
            .rounded_md()
            .overflow_hidden()
            .tooltip(tip("Open image viewer", theme))
            .child(image)
            .on_mouse_down(gpui::MouseButton::Right, move |event, window, cx| {
                image_save::open_menu(menu.0.clone(), menu.1.clone(), event.position, window, cx)
            })
            .on_click(move |_, window, cx| {
                image_lightbox::open(label.clone(), picture.clone(), window, cx)
            })
            .into_any_element()
    }
}

pub fn inline(picture: Picture, label: String, id: SharedString, theme: Theme) -> impl IntoElement {
    PreviewPicture {
        picture,
        label,
        theme,
        id,
    }
}

pub fn preview_attachment(attachment: &Attachment, theme: Theme, window: &mut Window, cx: &mut App) {
    match &attachment.content {
        AttachmentContent::Text(text) => open_text_preview(attachment.name.clone(), text.clone(), theme, cx),
        AttachmentContent::Image { base64, .. } => {
            image_lightbox::open(attachment.name.clone(), Picture::embedded(base64.clone()), window, cx)
        }
        AttachmentContent::Document { .. } | AttachmentContent::Visualization { .. } => {}
    }
}

fn open_text_preview(title: String, text: Arc<str>, theme: Theme, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(920.), px(660.)), cx);
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone().into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |_, cx| {
            cx.new(|_| TextPreview { text, theme })
        },
    );
}

struct TextPreview {
    text: Arc<str>,
    theme: Theme,
}

impl Render for TextPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("attachment-text")
            .size_full()
            .overflow_scroll()
            .p_4()
            .text_sm()
            .font_family(crate::theme::MONO)
            .bg(theme.card)
            .text_color(theme.text)
            .child(SharedString::from(self.text.clone()))
    }
}

pub(crate) fn svg(bytes: &[u8], max_side: u32) -> Option<RgbaImage> {
    let options = usvg::Options {
        // An SVG may name other files. Only what it embeds is drawn.
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            ..Default::default()
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(bytes, &options).ok()?;
    let size = tree.size();
    let scale = max_side as f32 / size.width().max(size.height());
    let fit = |side: f32| ((side * scale).round() as u32).clamp(1, max_side);
    let mut canvas = tiny_skia::Pixmap::new(fit(size.width()), fit(size.height()))?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut canvas.as_mut());
    let mut pixels = RgbaImage::from_raw(canvas.width(), canvas.height(), canvas.take())?;
    pixels.pixels_mut().for_each(|p| straighten(&mut p.0));
    Some(pixels)
}

/// Undo premultiplied alpha.
pub(crate) fn straighten(pixel: &mut [u8; 4]) {
    let alpha = u32::from(pixel[3]);
    if alpha > 0 {
        pixel[..3].iter_mut().for_each(|c| {
            *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
        });
    }
}

thread_local! {
    // Hashing an image's data every frame is slow, so pictures are kept per data.
    // Holding the data keeps its address from being reused by another image.
    static ATTACHMENT_PICTURES: RefCell<VecDeque<(Arc<str>, Picture)>> = const { RefCell::new(VecDeque::new()) };
}

fn attachment_picture(data: &Arc<str>) -> Picture {
    ATTACHMENT_PICTURES.with_borrow_mut(|cache| {
        if let Some((_, picture)) = cache.iter().find(|(cached, _)| Arc::ptr_eq(cached, data)) {
            return picture.clone();
        }
        if cache.len() >= COUNT_LIMIT * 2 {
            cache.pop_front();
        }
        let picture = Picture::embedded(data.clone());
        cache.push_back((data.clone(), picture.clone()));
        picture
    })
}

#[cfg(feature = "preview")]
pub(crate) fn warm_attachment_tiles(attachments: &[Attachment], cx: &mut App) -> bool {
    attachments.iter().all(|attachment| match &attachment.content {
        AttachmentContent::Image { base64, .. } => cx.fetch_asset::<DecodeTile>(&attachment_picture(base64)).is_some(),
        _ => true,
    })
}

/// A thumbnail for an image, or the file's icon and name while composing.
#[derive(IntoElement)]
pub(crate) struct AttachmentTile {
    id: SharedString,
    attachment: Attachment,
    theme: Theme,
    layout: AttachmentTileLayout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttachmentTileLayout {
    Draft,
    Sent,
    Standalone,
}

impl AttachmentTile {
    pub fn draft(id: impl Into<SharedString>, attachment: &Attachment, theme: Theme) -> Self {
        Self { id: id.into(), attachment: attachment.clone(), theme, layout: AttachmentTileLayout::Draft }
    }

    pub fn sent(id: impl Into<SharedString>, attachment: &Attachment, theme: Theme, standalone: bool) -> Self {
        let layout = if standalone { AttachmentTileLayout::Standalone } else { AttachmentTileLayout::Sent };
        Self { layout, ..Self::draft(id, attachment, theme) }
    }
}

impl RenderOnce for AttachmentTile {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, attachment, theme, layout } = self;
        let standalone = layout == AttachmentTileLayout::Standalone;
        let radius = if standalone { 16. } else { 9. };
        let tile = div().id(id).flex_shrink_0().flex().flex_col().items_center().justify_center().gap_1()
            .max_w_full().rounded(px(radius + 1.)).overflow_hidden().bg(theme.fill).border_1().border_color(theme.border)
            .text_color(theme.muted)
            .tooltip(tip(attachment.name.clone(), theme));
        let picture = match &attachment.content {
            AttachmentContent::Image { base64, .. } => Some(attachment_picture(base64)),
            _ => None,
        };
        let image = picture.as_ref().and_then(|picture| window.use_asset::<DecodeTile>(picture, cx)).and_then(Result::ok);
        let tile = match layout {
            AttachmentTileLayout::Draft => tile.size(px(64.)),
            AttachmentTileLayout::Sent => tile.w(px(101.)).h(px(76.)),
            AttachmentTileLayout::Standalone => {
                let ratio = image.as_ref().map_or(4. / 3., |image| {
                    let size = image.size(0);
                    u32::from(size.width) as f32 / u32::from(size.height) as f32
                });
                tile.w(px((192. * ratio).clamp(64., 320.))).h(px(192.))
            }
        };
        let fit = if standalone { gpui::ObjectFit::Contain } else { gpui::ObjectFit::Cover };
        let tile = match image {
            Some(image) => tile.child(img(image).size_full().rounded(px(radius)).object_fit(fit)),
            None => tile.px_1()
                .child(assets::icon(attachment_icon(&attachment), 16.))
                .child(div().w_full().truncate().text_center().text_size(px(10.)).child(attachment.name.clone())),
        };
        // Kiln has no PDF viewer, so a PDF is only shown.
        if matches!(attachment.content, AttachmentContent::Document { .. }) {
            return tile;
        }
        let tile = tile.cursor_pointer().hover(|h| h.border_color(theme.muted));
        if let Some(picture) = picture {
            let menu = (attachment.name.clone(), picture.clone());
            return tile
                .on_mouse_down(gpui::MouseButton::Right, move |event, window, cx| {
                    image_save::open_menu(menu.0.clone(), menu.1.clone(), event.position, window, cx)
                })
                .on_click(move |_, window, cx| {
                    image_lightbox::open(attachment.name.clone(), picture.clone(), window, cx)
                });
        }
        tile.on_click(move |_, window, cx| preview_attachment(&attachment, theme, window, cx))
    }
}

fn attachment_icon(attachment: &Attachment) -> assets::Icon {
    match attachment.content {
        AttachmentContent::Text(_) | AttachmentContent::Document { .. } => assets::Icon::FileText,
        AttachmentContent::Image { .. } | AttachmentContent::Visualization { .. } => assets::Icon::Image,
    }
}

pub(crate) fn attachment_button(id: String, attachment: &Attachment, theme: Theme) -> gpui::Stateful<gpui::Div> {
    let preview = attachment.clone();
    let icon = attachment_icon(attachment);
    let button = div().id(SharedString::from(id)).flex().items_center().gap_1()
        .rounded_md().px_2().py_1().max_w(px(250.)).text_xs()
        .child(assets::icon(icon, 12.))
        .child(div().min_w_0().truncate().child(attachment.name.clone()));
    // Kiln has no PDF viewer, so a PDF is only named.
    if matches!(attachment.content, AttachmentContent::Document { .. }) {
        return button;
    }
    button.cursor_pointer().hover(|h| h.bg(theme.hover).text_color(theme.text))
        .tooltip(tip("Open attachment preview", theme))
        .on_click(move |_, window, cx| preview_attachment(&preview, theme, window, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_is_named_from_its_start() {
        assert_eq!(pasted_text("\n  error: boom\nmore").name, "error: boom");
        assert_eq!(pasted_text("  \n").name, "Pasted text");
        let long = pasted_text(&"é".repeat(50));
        assert_eq!(long.name, format!("{}…", "é".repeat(32)));
    }

    #[test]
    fn gif_previews_preserve_frames_timing_and_color() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for (color, delay) in [([255, 0, 0, 255], 100), ([0, 0, 255, 255], 250)] {
                encoder.encode_frame(image::Frame::from_parts(
                    RgbaImage::from_pixel(2, 2, image::Rgba(color)),
                    0, 0, image::Delay::from_numer_denom_ms(delay, 1),
                )).unwrap();
            }
        }
        let picture = || Picture::embedded(STANDARD.encode(&bytes).into());
        let animation = decode_picture(picture(), None).unwrap();
        assert_eq!(animation.frame_count(), 2);
        assert_eq!(animation.delay(0).numer_denom_ms(), (100, 1));
        assert_eq!(animation.delay(1).numer_denom_ms(), (250, 1));
        assert_eq!(&animation.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        assert_eq!(&animation.as_bytes(1).unwrap()[..4], &[255, 0, 0, 255]);
        assert_eq!(decode_picture(picture(), Some(64)).unwrap().frame_count(), 1);
        assert!(decode_animation(&bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn draft_images_decode_to_tiles_and_reuse_their_picture() {
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(600, 300).write_to(&mut png, ImageFormat::Png).unwrap();
        let attachment = attach_image("wide.png".into(), png.get_ref()).unwrap();
        let AttachmentContent::Image { base64, .. } = &attachment.content else { panic!("not an image") };
        let tile = decode_picture(attachment_picture(base64), Some(TILE_SIDE)).unwrap();
        assert_eq!((u32::from(tile.size(0).width), u32::from(tile.size(0).height)), (TILE_SIDE, TILE_SIDE / 2));
        let cached = ATTACHMENT_PICTURES.with_borrow(|cache| cache.len());
        attachment_picture(base64);
        assert_eq!(ATTACHMENT_PICTURES.with_borrow(|cache| cache.len()), cached);
    }

    #[test]
    fn image_attachments_capture_bytes_and_reject_invalid_input() {
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 2)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        let attachment = attach_image("Screenshot".into(), &bytes).unwrap();
        let AttachmentContent::Image { mime, base64 } = attachment.content else {
            panic!()
        };
        assert_eq!(mime, "image/png");
        assert_eq!(STANDARD.decode(&*base64).unwrap(), bytes);
        assert!(attach_image("Broken image".into(), &bytes[..8]).is_err());
    }

    #[test]
    fn oversized_screenshots_fit_the_attachment_limit() {
        let mut bmp = Cursor::new(Vec::new());
        let image = image::RgbaImage::from_pixel(1600, 1000, image::Rgba([8, 34, 89, 128]));
        image.write_to(&mut bmp, ImageFormat::Bmp).unwrap();
        assert!(bmp.get_ref().len() > IMAGE_LIMIT);

        let attachment = attach_image("screenshot.bmp".into(), bmp.get_ref()).unwrap();
        let AttachmentContent::Image { mime, base64 } = attachment.content else { panic!("expected an image") };
        assert_eq!(mime, "image/png");
        let fitted = STANDARD.decode(&*base64).unwrap();
        assert!(fitted.len() <= IMAGE_LIMIT);
        assert_eq!(decode(&fitted, ImageFormat::Png).unwrap().width(), 1600);
    }

    #[test]
    fn pdfs_attach_as_documents_and_save_for_agents_without_pdf_input() {
        let dir = std::env::temp_dir().join(format!("kiln-pdf-attachment-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("paper.pdf");
        std::fs::write(&pdf, b"%PDF-1.7\n\x00\xff").unwrap();
        let attachment = attach_file(&pdf).unwrap();
        let AttachmentContent::Document { mime, .. } = &attachment.content else { panic!() };
        assert_eq!(mime, "application/pdf");
        let scratch = dir.join("scratch");
        let prompt = save_documents(&scratch, "Summarize", std::slice::from_ref(&attachment)).unwrap();
        let saved = prompt.rsplit_once(" is saved at ").unwrap().1;
        assert!(Path::new(saved).starts_with(&scratch));
        assert_eq!(std::fs::read(saved).unwrap(), std::fs::read(&pdf).unwrap());
        std::fs::write(dir.join("binary.bin"), b"\xff\xfe").unwrap();
        assert!(attach_file(&dir.join("binary.bin")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_references_recognize_local_paths_only() {
        assert_eq!(link_path("src/main.rs:30:4"), Some("src/main.rs".into()));
        for (target, expected) in [
            ("C:/dir/a.png", "C:/dir/a.png"),
            ("C:\\dir\\a.png", "C:\\dir\\a.png"),
            ("\\?\\C:\\dir\\a.png", "C:\\dir\\a.png"),
            ("\\\\?\\C:\\dir\\a.png", "C:\\dir\\a.png"),
            ("file:///C:/my%20dir/a.rs:30:4", "C:/my dir/a.rs"),
        ] {
            assert_eq!(link_path(target), Some(expected.into()), "{target}");
        }
        assert_eq!(
            link_path("file:///checkout/my%20image.png"),
            Some("/checkout/my image.png".into())
        );
        assert_eq!(
            link_path("sandbox:/checkout/image.png"),
            Some("/checkout/image.png".into())
        );
        assert_eq!(link_path("https://example.com/image.png"), None);
        assert_eq!(link_path("file://server/image.png"), None);
        assert_eq!(link_path("//example.com/image.png"), None);
        assert_eq!(
            link_path("plots/a%23b.png#fragment"),
            Some("plots/a#b.png".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn reply_previews_are_scoped_to_the_checkout_and_scratch_directory() {
        let dir = std::env::temp_dir().join(format!("kiln-scoped-preview-{}", std::process::id()));
        let root = dir.join("checkout");
        let scratch = dir.join("tmp/1");
        let sibling = dir.join("tmp/2");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(root.join("local.png"), "").unwrap();
        let preview = scratch.join("preview.png");
        let sibling_preview = sibling.join("preview.png");
        std::fs::write(&preview, "").unwrap();
        std::fs::write(&sibling_preview, "").unwrap();
        std::fs::write(dir.join("outside.png"), "").unwrap();
        std::os::unix::fs::symlink("../outside.png", root.join("link.png")).unwrap();
        std::os::unix::fs::symlink("../../outside.png", scratch.join("link.png")).unwrap();
        std::os::unix::fs::symlink("../2/preview.png", scratch.join("sibling.png")).unwrap();
        let aliased_scratch = dir.join("tmp/3");
        std::os::unix::fs::symlink("2", &aliased_scratch).unwrap();
        assert_eq!(
            reply_image_path(Some(&root), &scratch, Path::new("local.png")),
            Some(root.canonicalize().unwrap().join("local.png"))
        );
        assert_eq!(
            reply_image_path(Some(&root), &scratch, &preview),
            Some(preview.canonicalize().unwrap())
        );
        assert_eq!(
            reply_image_path(None, &scratch, &preview),
            Some(preview.canonicalize().unwrap())
        );
        assert_eq!(reply_image_path(Some(&dir), &scratch, &sibling_preview), None);
        assert_eq!(reply_image_path(Some(&scratch), &scratch, Path::new("preview.png")), preview.canonicalize().ok());
        assert_eq!(reply_image_path(Some(&scratch), &scratch, Path::new("../2/preview.png")), None);
        assert_eq!(reply_image_path(None, &aliased_scratch, &sibling_preview), None);
        for path in [
            PathBuf::from("preview.png"),
            PathBuf::from("../outside.png"),
            PathBuf::from("link.png"),
            scratch.join("link.png"),
            scratch.join("sibling.png"),
            sibling_preview,
            dir.join("outside.png"),
        ] {
            assert_eq!(reply_image_path(Some(&root), &scratch, &path), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
