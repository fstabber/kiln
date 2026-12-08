//! Saving a shown image to disk with its original bytes.
use super::{image_info, read, reply_image_path, Picture, PREVIEW_LIMIT};
use crate::assets::{self, Icon};
use crate::workspace::{Menu, Workspace};
use base64::{engine::general_purpose::STANDARD, Engine};
use gpui::{
    anchored, deferred, div, prelude::*, px, AnchoredPositionMode, App, Context, Div,
    Pixels, Point, SharedString, Window,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const NOTICE_FOR: Duration = Duration::from_secs(5);

/// The image a right click chose, kept while its menu is open.
pub(crate) struct ImageMenu {
    title: String,
    picture: Picture,
}

/// A short message about the last save, shown until it times out.
pub(crate) struct SaveNotice {
    serial: u64,
    text: SharedString,
}

enum Source {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// Open the image context menu at `position`, from outside the workspace.
pub(crate) fn open_menu(
    title: String,
    picture: Picture,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(workspace) = window.root::<Workspace>().flatten() {
        workspace.update(cx, |this, cx| this.show_image_menu(title, picture, position, cx));
    }
}

/// The file the image is, or its bytes, and the name to suggest for it.
fn resolve(title: &str, picture: &Picture) -> Result<(String, Source), String> {
    match picture {
        Picture::Local { checkout, scratch, path } => {
            let resolved = reply_image_path(checkout.as_deref(), scratch, path)
                .ok_or("The image is missing or outside the checkout and thread scratch directory.")?;
            let name = resolved
                .file_name()
                .map_or_else(|| title.to_string(), |name| name.to_string_lossy().into_owned());
            Ok((name, Source::File(resolved)))
        }
        Picture::Embedded { data, .. } => {
            if data.len() > PREVIEW_LIMIT.div_ceil(3) * 4 {
                return Err("The image exceeds the size limit.".into());
            }
            let bytes = STANDARD.decode(&**data).map_err(|_| "The image data is invalid.")?;
            let extension = image_info(&bytes)
                .ok()
                .and_then(|(format, _)| format.extensions_str().first().copied())
                .unwrap_or("png");
            let name = match Path::new(title).extension() {
                Some(_) if !title.is_empty() => title.to_string(),
                _ => format!("{}.{extension}", if title.is_empty() { "image" } else { title }),
            };
            Ok((name, Source::Bytes(bytes)))
        }
    }
}

fn write(source: Source, destination: &Path) -> Result<(), String> {
    match source {
        Source::File(path) => {
            read(&path, PREVIEW_LIMIT).and_then(|bytes| std::fs::write(destination, bytes).map_err(|e| e.to_string()))
        }
        Source::Bytes(bytes) => std::fs::write(destination, bytes).map_err(|e| e.to_string()),
    }
}

fn start_directory() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    home.map_or_else(
        || PathBuf::from("."),
        |home| Some(home.join("Downloads")).filter(|dir| dir.is_dir()).unwrap_or(home),
    )
}

/// Ask where to save the image and copy it there.
pub(crate) fn save(title: String, picture: Picture, window: &mut Window, cx: &mut App) {
    let Some(workspace) = window.root::<Workspace>().flatten() else { return };
    let weak = workspace.downgrade();
    window
        .spawn(cx, async move |cx| {
            let resolved = cx
                .background_executor()
                .spawn(async move { resolve(&title, &picture) })
                .await;
            let (name, source) = match resolved {
                Ok(resolved) => resolved,
                Err(error) => {
                    let _ = weak.update(cx, |this, cx| this.notify_save(format!("Could not save the image: {error}"), cx));
                    return;
                }
            };
            let chosen = cx.update(|_, cx| cx.prompt_for_new_path(&start_directory(), Some(&name)));
            let Ok(chosen) = chosen else { return };
            let destination = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let _ = weak.update(cx, |this, cx| this.notify_save(format!("Could not open the save dialog: {error}"), cx));
                    return;
                }
            };
            let shown = destination.display().to_string();
            let result = cx
                .background_executor()
                .spawn(async move { write(source, &destination) })
                .await;
            let text = match result {
                Ok(()) => format!("Saved the image to {shown}"),
                Err(error) => format!("Could not save the image: {error}"),
            };
            let _ = weak.update(cx, |this, cx| this.notify_save(text, cx));
        })
        .detach();
}

impl Workspace {
    pub(crate) fn show_image_menu(
        &mut self,
        title: String,
        picture: Picture,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.palette = None;
        self.menu = Some(Menu::Image);
        self.menu_at = position;
        self.image_menu = Some(ImageMenu { title, picture });
        cx.notify();
    }

    pub(crate) fn notify_save(&mut self, text: String, cx: &mut Context<Self>) {
        let serial = self.save_notice.as_ref().map_or(0, |notice| notice.serial) + 1;
        self.save_notice = Some(SaveNotice { serial, text: text.into() });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.save_notice.as_ref().is_some_and(|notice| notice.serial == serial) {
                    this.save_notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The menu a right click on an image opens, at the pointer.
    pub(crate) fn image_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if self.menu != Some(Menu::Image) {
            return None;
        }
        let theme = self.theme;
        let menu = self.menu_surface("image-menu").w(px(156.)).child(
            div()
                .id("image-save")
                .flex()
                .items_center()
                .gap_2()
                .h(px(24.))
                .px_2()
                .rounded_md()
                .text_xs()
                .text_color(theme.text)
                .cursor_pointer()
                .hover(|h| h.bg(theme.hover))
                .child(assets::icon(Icon::Download, 13.).text_color(theme.muted))
                .child("Save image as…")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.menu = None;
                    if let Some(ImageMenu { title, picture }) = this.image_menu.take() {
                        save(title, picture, window, cx);
                    }
                    cx.notify();
                })),
        );
        Some(div().absolute().inset_0().child(self.backdrop(window, cx)).child(
            deferred(
                anchored()
                    .position_mode(AnchoredPositionMode::Window)
                    .position(self.menu_at)
                    .snap_to_window()
                    .child(menu),
            )
            .with_priority(3),
        ))
    }

    /// The message about the last save, at the bottom of the window.
    pub(crate) fn save_notice(&self) -> Option<Div> {
        let notice = self.save_notice.as_ref()?;
        let theme = self.theme;
        Some(
            div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(
                div()
                    .id("image-save-notice")
                    .occlude()
                    .max_w(px(520.))
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.window)
                    .shadow_lg()
                    .text_sm()
                    .child(notice.text.clone()),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

    #[test]
    fn embedded_images_keep_their_name_or_get_their_format_extension() {
        let picture = Picture::embedded(PNG.into());
        let (name, source) = resolve("shot.jpeg", &picture).unwrap();
        assert_eq!(name, "shot.jpeg");
        assert!(matches!(source, Source::Bytes(bytes) if bytes.starts_with(b"\x89PNG")));
        assert_eq!(resolve("Pasted image", &picture).unwrap().0, "Pasted image.png");
    }

    #[test]
    fn saving_reports_a_missing_destination_folder() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = Source::Bytes(vec![1, 2, 3]);
        let error = write(bytes, &dir.path().join("missing").join("a.png")).unwrap_err();
        assert!(!error.is_empty());
        write(Source::Bytes(vec![1, 2, 3]), &dir.path().join("a.png")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("a.png")).unwrap(), [1, 2, 3]);
    }
}
