//! Pull requests attached to local threads and their opt-in status updates.

use super::handoff::{action_button, Style};
use super::*;
use kiln_agent::changes::publish;
use kiln_core::pull_request::{is_pull_request_url, PullRequest};

#[derive(Default)]
pub(super) struct Watch {
    form: Option<(u64, Entity<TextInput>)>,
    refresh: Option<Task<()>>,
    queued: Vec<u64>,
    errors: HashMap<u64, String>,
}

impl Workspace {
    pub(in crate::workspace) fn refresh_pull_requests(
        &mut self,
        requested: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = requested {
            if !self.changes.pull_requests.queued.contains(&id) {
                self.changes.pull_requests.queued.push(id);
            }
        }
        if self.changes.pull_requests.refresh.is_some() {
            return;
        }
        let queued = std::mem::take(&mut self.changes.pull_requests.queued);
        let requests: Vec<_> = self
            .store
            .projects
            .iter()
            .flat_map(|project| {
                let queued = &queued;
                project.threads.iter().filter_map(move |thread| {
                    let pr = thread.pull_request.as_ref()?;
                    if !queued.contains(&thread.id) && (requested.is_some() || !pr.watch) {
                        return None;
                    }
                    Some((
                        thread.id,
                        pr.url.clone(),
                        thread.checkout.dir(&project.dir).to_path_buf(),
                    ))
                })
            })
            .collect();
        if requests.is_empty() {
            return;
        }
        self.changes.pull_requests.refresh = Some(cx.spawn(async move |this, cx| {
            for (id, url, dir) in requests {
                let address = url.clone();
                let result =
                    blocking::unblock(move || publish::read_pull_request(Some(&dir), &address))
                        .await;
                if this
                    .update(cx, |this, cx| {
                        let Some(thread) = this.store.thread_mut(id) else {
                            return;
                        };
                        let Some(pr) = thread.pull_request.as_mut().filter(|pr| pr.url == url)
                        else {
                            return;
                        };
                        match result {
                            Ok(state) => {
                                this.changes.pull_requests.errors.remove(&id);
                                if pr.watch {
                                    for change in state.changes_since(pr.seen.as_ref()) {
                                        thread.messages.push(
                                            Message::notice(format!(
                                                "PR #{} {change}.",
                                                state.number
                                            ))
                                            .at(now()),
                                        );
                                    }
                                }
                                pr.watch &= !state.finished();
                                if pr.seen.as_ref() != Some(&state) {
                                    pr.seen = Some(state);
                                    this.save();
                                    if this.selected == Some(id) {
                                        this.rebuild_transcript(id);
                                    }
                                }
                            }
                            Err(error) => {
                                this.changes
                                    .pull_requests
                                    .errors
                                    .insert(id, error.to_string());
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.changes.pull_requests.refresh = None;
                if !this.changes.pull_requests.queued.is_empty() {
                    this.refresh_pull_requests(None, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn link_pull_request(&mut self, id: u64, url: String, cx: &mut Context<Self>) {
        let url = url.trim().to_owned();
        if !is_pull_request_url(&url) {
            self.changes
                .pull_requests
                .errors
                .insert(id, "Enter a pull request or merge request URL.".into());
            cx.notify();
            return;
        }
        let Some(thread) = self.store.thread_mut(id) else {
            return;
        };
        if thread.pull_request.as_ref().is_none_or(|pr| pr.url != url) {
            thread.pull_request = Some(PullRequest::new(url));
        }
        self.changes.pull_requests.form = None;
        self.changes.pull_requests.errors.remove(&id);
        self.save();
        self.refresh_pull_requests(Some(id), cx);
        cx.notify();
    }

    pub(super) fn pull_request_controls(&self, _: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .text_xs();
        let Some(id) = self.selected else {
            return div();
        };
        let Some(thread) = self.store.thread(id) else {
            return div();
        };
        if let Some((_, input)) = self
            .changes
            .pull_requests
            .form
            .as_ref()
            .filter(|(thread, _)| *thread == id)
        {
            let field = input.clone();
            panel = panel.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme.fill)
                            .child(field.clone()),
                    )
                    .child(
                        action_button("save-pr-link", None, "Link", Style::Primary, true, theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.link_pull_request(id, field.read(cx).text().to_owned(), cx);
                            })),
                    )
                    .child(
                        action_button("cancel-pr-link", None, "Cancel", Style::Ghost, true, theme)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.changes.pull_requests.form = None;
                                cx.notify();
                            })),
                    ),
            );
        } else {
            let pr = thread.pull_request.as_ref();
            let link = action_button(
                "link-pr",
                None,
                if pr.is_some() {
                    "Change link"
                } else {
                    "Link pull request"
                },
                Style::Ghost,
                true,
                theme,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                let input =
                    cx.new(|cx| TextInput::new("Pull request URL", window, cx).with_tab_stop());
                if let Some(pr) = this
                    .store
                    .thread(id)
                    .and_then(|thread| thread.pull_request.as_ref())
                {
                    input.update(cx, |input, cx| input.set_text(&pr.url, cx));
                }
                window.focus(&input.focus_handle(cx), cx);
                this.changes.pull_requests.form = Some((id, input));
                cx.notify();
            }));
            let mut row = div().flex().flex_wrap().items_center().gap_1();
            if let Some(pr) = pr {
                let url = pr.url.clone();
                row = row
                    .child(
                        action_button(
                            "open-pr",
                            None,
                            &format!("Open PR #{}", pr.number().unwrap_or_default()),
                            Style::Subtle,
                            true,
                            theme,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .child(
                        action_button(
                            "refresh-pr",
                            None,
                            "Refresh",
                            Style::Ghost,
                            self.changes.pull_requests.refresh.is_none(),
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.refresh_pull_requests(Some(id), cx)
                        })),
                    );
                if pr.seen.as_ref().is_none_or(|state| !state.finished()) {
                    row = row.child(
                        action_button(
                            "watch-pr",
                            None,
                            if pr.watch { "Stop watch" } else { "Watch" },
                            Style::Ghost,
                            true,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some(pr) = this
                                .store
                                .thread_mut(id)
                                .and_then(|thread| thread.pull_request.as_mut())
                            else {
                                return;
                            };
                            pr.watch = !pr.watch;
                            if pr.watch {
                                pr.seen = None;
                            }
                            let watch = pr.watch;
                            this.save();
                            if watch {
                                this.refresh_pull_requests(Some(id), cx);
                            }
                            cx.notify();
                        })),
                    );
                }
                if let Some(state) = &pr.seen {
                    panel = panel.child(div().text_color(theme.muted).child(state.summary()));
                }
            }
            panel = panel.child(row.child(link));
        }
        panel.children(
            self.changes
                .pull_requests
                .errors
                .get(&id)
                .map(|error| div().text_color(theme.danger).child(error.clone())),
        )
    }
}
