//! Inspect uncommitted changes and background output from the server checkout.

use super::{button, Client, RemoteServer};
use crate::theme::MONO;
use gpui::{div, list, prelude::*, px, Context, ListAlignment, ListState, SharedString, Task};
use kiln_core::remote::{CheckoutChanges, ThreadDetail};
use ureq::http::StatusCode;

pub(super) struct Review {
    files: Vec<(SharedString, Vec<SharedString>)>,
    selected: usize,
    rows: ListState,
    loading: bool,
    truncated: bool,
    error: Option<String>,
    _load: Task<()>,
}

impl Review {
    #[cfg(feature = "preview")]
    pub(super) fn ready(&self) -> bool {
        !self.loading
    }
}

impl RemoteServer {
    pub(super) fn toggle_checkout_changes(&mut self, thread: u64, cx: &mut Context<Self>) {
        if self.checkout_changes.take().is_none() {
            self.load_checkout_changes(thread, cx);
        }
        cx.notify();
    }

    fn load_checkout_changes(&mut self, thread: u64, cx: &mut Context<Self>) {
        if !self.connected || self.selected != Some(thread) {
            return;
        }
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        let load = cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                let changes =
                    client.get::<CheckoutChanges>(&format!("threads/{thread}/changes"))?;
                let files = changes
                    .files
                    .into_iter()
                    .map(|file| {
                        // The file list already names the file, so the patch
                        // starts at its first hunk. Binary changes have none.
                        let header = file
                            .patch
                            .lines()
                            .position(|line| line.starts_with("@@"))
                            .unwrap_or(0);
                        let lines = file
                            .patch
                            .lines()
                            .skip(header)
                            .map(|line| {
                                if line.len() > 4096 {
                                    SharedString::from(format!(
                                        "{}…",
                                        &line[..line.floor_char_boundary(4096)]
                                    ))
                                } else {
                                    SharedString::from(line)
                                }
                            })
                            .collect();
                        (SharedString::from(file.path), lines)
                    })
                    .collect();
                Ok::<_, super::Error>((files, changes.truncated))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(review) = &mut this.checkout_changes else {
                    return;
                };
                review.loading = false;
                match result {
                    Ok((files, truncated)) => {
                        review.files = files;
                        review.truncated = truncated;
                        review
                            .rows
                            .reset(review.files.first().map_or(0, |(_, lines)| lines.len()));
                    }
                    Err(error) => {
                        review.error = Some(if error.status() == Some(StatusCode::NOT_FOUND) {
                            format!("{error} Check that the server supports checkout changes.")
                        } else {
                            error.to_string()
                        });
                    }
                }
                cx.notify();
            });
        });
        self.checkout_changes = Some(Review {
            files: Vec::new(),
            selected: 0,
            rows: ListState::new(0, ListAlignment::Top, px(160.)),
            loading: true,
            truncated: false,
            error: None,
            _load: load,
        });
        cx.notify();
    }

    pub(super) fn checkout_review(
        &self,
        detail: &ThreadDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let thread = detail.thread.id;
        let Some(review) = &self.checkout_changes else {
            return div();
        };
        let mut files = div()
            .id("server-changed-files")
            .flex_shrink_0()
            .w(px(220.))
            .bg(theme.sidebar)
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(theme.border)
            .p_2();
        for (index, (file, _)) in review.files.iter().enumerate() {
            files = files.child(
                div()
                    .id(("server-changed-file", index))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .font_family(MONO)
                    .truncate()
                    .cursor_pointer()
                    .hover(|row| row.bg(theme.hover))
                    .when(index == review.selected, |row| row.bg(theme.selected))
                    .child(file.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(review) = &mut this.checkout_changes {
                            review.selected = index;
                            review.rows.reset(review.files[index].1.len());
                            cx.notify();
                        }
                    })),
            );
        }
        let entity = cx.entity();
        let patch = list(review.rows.clone(), move |index, _, cx| {
            let line = entity
                .read(cx)
                .checkout_changes
                .as_ref()
                .and_then(|review| review.files.get(review.selected))
                .and_then(|(_, lines)| lines.get(index))
                .cloned()
                .unwrap_or_default();
            let (color, tint) = match line.as_bytes().first() {
                Some(b'+') => (theme.ok, Some(theme.ok)),
                Some(b'-') => (theme.danger, Some(theme.danger)),
                Some(b'@') => (theme.muted, None),
                _ => (theme.text, None),
            };
            div()
                .w_full()
                .px_3()
                .when_some(tint, |row, tint| row.bg(tint.opacity(0.08)))
                .text_xs()
                .font_family(MONO)
                .text_color(color)
                .whitespace_normal()
                .child(line)
                .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .min_w_0();
        let status = if review.loading {
            Some("Loading checkout changes…")
        } else if let Some(error) = &review.error {
            Some(error.as_str())
        } else if review.files.is_empty() {
            Some("No uncommitted changes.")
        } else if review.truncated {
            Some("This preview reached the server’s size limit.")
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .px_6()
                    .py_1p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted)
                            .child("Uncommitted changes"),
                    )
                    .child(
                        button(
                            theme,
                            "refresh-changes",
                            "Refresh",
                            self.connected && !review.loading,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.load_checkout_changes(thread, cx)
                            }),
                        ),
                    ),
            )
            .children(status.map(|message| {
                div()
                    .px_6()
                    .py_2()
                    .text_xs()
                    .text_color(theme.muted)
                    .child(message.to_owned())
            }))
            .when(!review.files.is_empty(), |review| {
                review.child(div().flex().flex_1().min_h_0().child(files).child(patch))
            })
    }

    pub(super) fn background_output(&self, detail: &ThreadDetail) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("server-output")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .max_h(px(180.))
            .overflow_y_scroll()
            .children(detail.background.iter().map(|task| {
                div()
                    .mb_2()
                    .p_2()
                    .rounded_lg()
                    .bg(theme.fill)
                    .text_xs()
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child(task.description.clone()),
                    )
                    .when(!task.output.is_empty(), |row| {
                        row.child(
                            div()
                                .font_family(MONO)
                                .whitespace_normal()
                                .child(task.output.clone()),
                        )
                    })
            }))
    }
}
