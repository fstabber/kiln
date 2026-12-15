//! Answer the exact server request the desktop is displaying.

use super::{button, card, card_title, hint, input, primary, Client, RemoteServer};
use gpui::{div, prelude::*, px, Context, Div, SharedString};
use kiln_core::remote::{
    Answer, Approval, ApprovalAnswer, Decision, Question, Scope, ThreadDetail,
};
use ureq::http::StatusCode;

#[derive(Clone, PartialEq, Eq)]
struct Request {
    epoch: String,
    thread: u64,
    id: u64,
}

impl Request {
    fn new(detail: &ThreadDetail, id: u64) -> Self {
        Self {
            epoch: detail.epoch.clone(),
            thread: detail.thread.id,
            id,
        }
    }

    fn resolve<'a>(&self, detail: &'a ThreadDetail) -> Option<&'a Approval> {
        if self.epoch != detail.epoch || self.thread != detail.thread.id {
            return None;
        }
        detail
            .approvals
            .iter()
            .find(|approval| approval.id == self.id)
    }
}

pub(super) struct QuestionDraft {
    request: Request,
    step: usize,
    selected: Vec<Vec<usize>>,
    typed: Vec<String>,
}

impl QuestionDraft {
    fn new(request: Request, count: usize) -> Self {
        Self {
            request,
            step: 0,
            selected: vec![Vec::new(); count],
            typed: vec![String::new(); count],
        }
    }

    fn answer(&self, index: usize, question: &Question) -> Vec<String> {
        let typed = self.typed[index].trim();
        self.selected[index]
            .iter()
            .filter_map(|&choice| question.options.get(choice))
            .map(|choice| choice.label.clone())
            .chain(
                (question.custom && !question.secret && !typed.is_empty())
                    .then(|| typed.to_owned()),
            )
            .collect()
    }
}

impl RemoteServer {
    pub(super) fn clear_questions(&mut self, cx: &mut Context<Self>) {
        if self.questions.take().is_some() {
            self.answer_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    pub(super) fn sync_questions(&mut self, cx: &mut Context<Self>) {
        if self.questions.as_ref().is_some_and(|draft| {
            self.live
                .as_ref()
                .and_then(|live| live.detail.as_ref())
                .and_then(|detail| draft.request.resolve(detail))
                .is_none()
        }) {
            self.clear_questions(cx);
        }
    }

    fn open_questions(&mut self, request: Request, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::ThreadsWrite) {
            return;
        }
        let Some(approval) = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| request.resolve(detail))
        else {
            return;
        };
        self.questions = Some(QuestionDraft::new(request, approval.questions.len()));
        self.answer_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn edit_questions(
        &mut self,
        edit: impl FnOnce(&mut QuestionDraft, &Question),
        cx: &mut Context<Self>,
    ) {
        if !self.connected || self.busy {
            return;
        }
        let Some(draft) = &mut self.questions else {
            return;
        };
        let Some(question) = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| draft.request.resolve(detail))
            .and_then(|request| request.questions.get(draft.step))
        else {
            return;
        };
        edit(draft, question);
        cx.notify();
    }

    pub(super) fn type_answer(&mut self, cx: &mut Context<Self>) {
        let text = self.answer_input.read(cx).text().to_owned();
        self.edit_questions(
            |draft, question| {
                if question.custom && !question.secret {
                    if !question.multiple && !text.trim().is_empty() {
                        draft.selected[draft.step].clear();
                    }
                    draft.typed[draft.step] = text;
                }
            },
            cx,
        );
    }

    fn pick_answer(&mut self, index: usize, cx: &mut Context<Self>) {
        self.edit_questions(
            |draft, question| {
                if index >= question.options.len() {
                    return;
                }
                let picked = &mut draft.selected[draft.step];
                if !question.multiple {
                    *picked = vec![index];
                    draft.typed[draft.step].clear();
                } else if let Some(position) = picked.iter().position(|&choice| choice == index) {
                    picked.remove(position);
                } else {
                    picked.push(index);
                }
            },
            cx,
        );
        if let Some(draft) = &self.questions {
            let text = &draft.typed[draft.step];
            if self.answer_input.read(cx).text() != text {
                self.answer_input
                    .update(cx, |input, cx| input.set_text(text, cx));
            }
        }
    }

    fn move_question(&mut self, step: usize, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.questions {
            if step >= draft.selected.len() {
                return;
            }
            draft.step = step;
            self.answer_input
                .update(cx, |input, cx| input.set_text(&draft.typed[step], cx));
            cx.notify();
        }
    }

    pub(super) fn advance_questions(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::ThreadsWrite) {
            return;
        }
        let Some(draft) = &self.questions else { return };
        let Some(approval) = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| draft.request.resolve(detail))
        else {
            return;
        };
        let answers: Vec<_> = approval
            .questions
            .iter()
            .enumerate()
            .map(|(index, question)| draft.answer(index, question))
            .collect();
        if answers.get(draft.step).is_none_or(Vec::is_empty) {
            return;
        }
        if draft.step + 1 < answers.len() {
            self.move_question(draft.step + 1, cx);
        } else if let Some(empty) = answers.iter().position(Vec::is_empty) {
            self.move_question(empty, cx);
        } else {
            self.answer_request(
                draft.request.clone(),
                Answer {
                    decision: None,
                    answers: Some(answers),
                },
                cx,
            );
        }
    }

    /// Answer the first request of the shown thread, as its buttons do.
    #[cfg(feature = "preview")]
    pub(super) fn answer_first(&mut self, decision: Decision, cx: &mut Context<Self>) {
        let Some(request) = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| {
                detail
                    .approvals
                    .first()
                    .map(|approval| Request::new(detail, approval.id))
            })
        else {
            return;
        };
        self.answer_request(
            request,
            Answer {
                decision: Some(decision),
                answers: None,
            },
            cx,
        );
    }

    fn answer_request(&mut self, request: Request, answer: Answer, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::ThreadsWrite) {
            return;
        }
        if self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| request.resolve(detail))
            .is_none()
        {
            return;
        }
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                let path = format!("threads/{}/approvals/{}/answer", request.thread, request.id);
                client.post::<()>(&path, &ApprovalAnswer { epoch: request.epoch, answer })
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.clear_questions(cx);
                        this.follow(cx);
                    }
                    Err(error) => {
                        this.action_notice = Some(if error.status() == Some(StatusCode::NOT_FOUND) {
                            format!("{error} Check that the server supports desktop approval answers.")
                        } else {
                            error.to_string()
                        });
                        if error.status() == Some(StatusCode::CONFLICT) {
                            this.clear_questions(cx);
                            this.follow(cx);
                        }
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn request_cards(
        &self,
        detail: &ThreadDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("server-requests")
            .flex_shrink_0()
            .max_h(px(310.))
            .overflow_y_scroll()
            .children(
                detail
                    .approvals
                    .iter()
                    .map(|approval| self.request_card(detail, approval, cx)),
            )
    }

    fn request_card(
        &self,
        detail: &ThreadDetail,
        approval: &Approval,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let request = Request::new(detail, approval.id);
        let writable = self.connected && !self.busy && self.can(Scope::ThreadsWrite);
        let asks = !approval.questions.is_empty();
        let card = card(theme, if asks { theme.border } else { theme.warn })
            .id(("server-approval", approval.id))
            .child(if asks {
                card_title(theme.accent, format!("{} asks", approval.tool))
            } else {
                card_title(theme.warn, format!("{} needs approval", approval.tool))
            })
            .when(!approval.summary.is_empty(), |card| {
                card.child(
                    div()
                        .text_xs()
                        .when(!asks, |summary| summary.font_family(crate::theme::MONO))
                        .child(approval.summary.clone()),
                )
            })
            .when(!approval.needs.is_empty(), |card| {
                card.child(hint(theme, approval.needs.join(", ")))
            });
        if !self.can(Scope::ThreadsWrite) {
            return card.child(hint(theme, "Waiting for another device to answer."));
        }
        if approval.questions.is_empty() {
            return card.child(
                div().flex().justify_end().gap_1p5().children(
                    [
                        ("deny", "Deny", Decision::Deny),
                        ("allow", "Allow once", Decision::Allow),
                        ("always", "Always allow", Decision::Always),
                    ]
                    .into_iter()
                    .filter(|(_, _, decision)| {
                        *decision != Decision::Always || approval.can_always_allow
                    })
                    .map(|(id, label, decision)| {
                        let request = request.clone();
                        let lead = decision == Decision::Allow;
                        super::action(theme, id, label, writable, lead).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.answer_request(
                                    request.clone(),
                                    Answer {
                                        decision: Some(decision),
                                        answers: None,
                                    },
                                    cx,
                                );
                            },
                        ))
                    }),
                ),
            );
        }
        let Some(draft) = self
            .questions
            .as_ref()
            .filter(|draft| draft.request == request)
        else {
            let open = request.clone();
            return card.child(
                div()
                    .flex()
                    .justify_end()
                    .gap_1p5()
                    .child(self.dismiss_button(request, writable, cx))
                    .child(
                        primary(theme, "answer", "Answer questions", writable).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.open_questions(open.clone(), cx)
                            }),
                        ),
                    ),
            );
        };
        let Some(question) = approval.questions.get(draft.step) else {
            return card;
        };
        card.child(self.question(
            question,
            approval.questions.len(),
            draft,
            writable,
            request,
            cx,
        ))
    }

    fn dismiss_button(
        &self,
        dismiss: Request,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        button(self.theme, "dismiss", "Dismiss", writable).on_click(cx.listener(
            move |this, _, _, cx| {
                this.answer_request(
                    dismiss.clone(),
                    Answer {
                        decision: None,
                        answers: None,
                    },
                    cx,
                );
            },
        ))
    }

    fn question(
        &self,
        question: &Question,
        count: usize,
        draft: &QuestionDraft,
        writable: bool,
        request: Request,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let step = draft.step;
        let answered = !draft.answer(step, question).is_empty();
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(hint(theme, format!("Question {} of {count}", step + 1)))
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(question.text.clone()),
            )
            .children(question.options.iter().enumerate().map(|(index, choice)| {
                let label = if choice.description.is_empty() {
                    choice.label.clone()
                } else {
                    format!("{} · {}", choice.label, choice.description)
                };
                let selected = draft.selected[step].contains(&index);
                div()
                    .id(("choice", index))
                    .px_3()
                    .py_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(if selected { theme.accent } else { theme.border })
                    .when(selected, |choice| choice.bg(theme.selected))
                    .text_sm()
                    .when(writable, |choice| {
                        choice.cursor_pointer().hover(|state| state.bg(theme.hover))
                    })
                    .child(SharedString::from(label))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_answer(index, cx)))
            }))
            .when(question.custom && !question.secret, |form| {
                form.child(input(theme, self.answer_input.clone()))
            })
            .when(question.custom && question.secret, |form| {
                form.child(hint(
                    theme,
                    "Private text answers are unavailable in this view.",
                ))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_1p5()
                    .child(self.dismiss_button(request, writable, cx))
                    .when(step > 0, |row| {
                        row.child(
                            button(theme, "back", "Back", writable).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.move_question(step.saturating_sub(1), cx)
                                },
                            )),
                        )
                    })
                    .child(
                        primary(
                            theme,
                            "next",
                            if step + 1 == count {
                                "Send answers"
                            } else {
                                "Next"
                            },
                            writable && answered,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.advance_questions(cx))),
                    ),
            )
    }
}
