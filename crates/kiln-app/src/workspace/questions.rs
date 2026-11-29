//! Questions an agent asks during a turn, answered one at a time by picking
//! options or typing an answer of one's own.

use super::{centered, RunningTurn, Workspace};
use crate::assets::{self, Icon};
use crate::theme::Theme;
use gpui::{div, prelude::*, px, Context, FontWeight, IntoElement, SharedString};
use kiln_agent::{ApprovalId, ApprovalRequest, Question};
use kiln_core::Message;

/// The user's answers so far to the oldest questions a turn waits on.
pub(super) struct Answers {
    id: ApprovalId,
    /// The question shown.
    step: usize,
    /// Indexes of the picked options, per question.
    picked: Vec<Vec<usize>>,
    /// What the user typed, per question.
    typed: Vec<String>,
}

impl Answers {
    fn new(request: &ApprovalRequest) -> Self {
        let count = request.questions.len();
        Self { id: request.id.clone(), step: 0, picked: vec![Vec::new(); count], typed: vec![String::new(); count] }
    }

    /// The answer to question `at`: the picked labels, then what was typed.
    fn answer(&self, question: &Question, at: usize) -> Vec<String> {
        let mut answer: Vec<String> = self.picked[at].iter()
            .filter_map(|&choice| question.options.get(choice))
            .map(|choice| choice.label.clone())
            .collect();
        let typed = self.typed[at].trim();
        if question.custom && !typed.is_empty() {
            answer.push(typed.to_owned());
        }
        answer
    }
}

/// Keep `turn.answers` on the oldest questions the turn waits on.
pub(super) fn sync(turn: &mut RunningTurn) {
    let Some(request) = turn.approvals.iter().find(|request| !request.questions.is_empty()) else {
        turn.answers = None;
        return;
    };
    if turn.answers.as_ref().is_none_or(|answers| answers.id != request.id) {
        turn.answers = Some(Answers::new(request));
    }
}

/// What the transcript keeps of the answers. Secrets stay out of it.
fn note(request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> String {
    let Some(answers) = answers else {
        return format!("✗ Dismissed the questions\n{}", request.summary);
    };
    let lines = request.questions.iter().zip(answers).map(|(question, answer)| {
        let label = if question.header.is_empty() { &question.text } else { &question.header };
        let answer = if question.secret { "(hidden)".to_owned() } else { answer.join(", ") };
        format!("{label}: {answer}")
    });
    std::iter::once("✓ Answered".to_owned()).chain(lines).collect::<Vec<_>>().join("\n")
}

impl Workspace {
    /// The questions thread `id` waits on, and the answers so far.
    fn questions(&self, id: u64) -> Option<(&ApprovalRequest, &Answers)> {
        let turn = self.turns.get(&id).filter(|turn| !turn.process.stop_requested())?;
        let answers = turn.answers.as_ref()?;
        Some((turn.approvals.iter().find(|request| request.id == answers.id)?, answers))
    }

    pub(crate) fn has_live_question(&self, id: u64) -> bool {
        self.questions(id).is_some()
    }

    /// Change the answers of thread `id`, if they are still to `request`.
    fn edit_answers(&mut self, id: u64, request: &ApprovalId, edit: impl FnOnce(&mut Answers, &[Question]), cx: &mut Context<Self>) {
        let Some(turn) = self.turns.get_mut(&id) else { return };
        let Some(answers) = turn.answers.as_mut().filter(|answers| &answers.id == request) else { return };
        let Some(asked) = turn.approvals.iter().find(|asked| &asked.id == request) else { return };
        edit(answers, &asked.questions);
        // Show the typed answer of whatever question is now in front.
        self.answer_shown = None;
        cx.notify();
    }

    pub(super) fn pick_answer(&mut self, id: u64, request: &ApprovalId, choice: usize, cx: &mut Context<Self>) {
        self.edit_answers(id, request, |answers, questions| {
            let at = answers.step;
            let picked = &mut answers.picked[at];
            if questions[at].multiple {
                match picked.iter().position(|&p| p == choice) {
                    Some(index) => { picked.remove(index); }
                    None => picked.push(choice),
                }
                picked.sort_unstable();
            } else {
                // One choice replaces any other answer and moves on.
                *picked = vec![choice];
                answers.typed[at].clear();
                answers.step = (at + 1).min(questions.len() - 1);
            }
        }, cx);
    }

    fn go_to(&mut self, id: u64, request: &ApprovalId, step: usize, cx: &mut Context<Self>) {
        self.edit_answers(id, request, |answers, questions| answers.step = step.min(questions.len() - 1), cx);
    }

    /// Keep what is typed with the question in front.
    pub(super) fn keep_typed_answer(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let text = self.answer_input.read(cx).text().to_owned();
        let Some(turn) = self.turns.get_mut(&id) else { return };
        let Some(answers) = turn.answers.as_mut() else { return };
        let Some(asked) = turn.approvals.iter().find(|asked| asked.id == answers.id) else { return };
        let at = answers.step;
        // A typed answer to a single choice question takes the place of a pick.
        if !text.trim().is_empty() && !asked.questions[at].multiple {
            answers.picked[at].clear();
        }
        answers.typed[at] = text;
        cx.notify();
    }

    /// Move to the next question, or send the answers after the last.
    pub(super) fn advance_questions(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let Some((request, answers)) = self.questions(id) else { return };
        let at = answers.step;
        if answers.answer(&request.questions[at], at).is_empty() {
            return;
        }
        let all: Vec<_> = request.questions.iter().enumerate()
            .map(|(at, question)| answers.answer(question, at))
            .collect();
        let next = if at + 1 < all.len() { Some(at + 1) } else { all.iter().position(Vec::is_empty) };
        let request = request.id.clone();
        match next {
            Some(step) => self.go_to(id, &request, step, cx),
            None => self.finish_questions(id, Some(all), cx),
        }
    }

    /// Send the answers, or `None` to dismiss the questions.
    fn finish_questions(&mut self, id: u64, answers: Option<Vec<Vec<String>>>, cx: &mut Context<Self>) {
        let Some(turn) = self.turns.get_mut(&id).filter(|turn| !turn.process.stop_requested()) else { return };
        let Some(draft) = turn.answers.take() else { return };
        let Some(index) = turn.approvals.iter().position(|request| request.id == draft.id) else { return };
        let request = turn.approvals.remove(index);
        sync(turn);
        let note = match turn.client.answer(&request, answers.as_deref()) {
            Ok(()) => note(&request, answers.as_deref()),
            Err(error) => format!("Could not answer the questions: {error}"),
        };
        if let Some(thread) = self.store.thread_mut(id) {
            thread.touch(super::sidebar::now());
            thread.messages.push(Message::notice(note));
        }
        self.answer_shown = None;
        self.save();
        cx.notify();
    }

    /// Show the typed answer of the question in front, when that question changes.
    pub(super) fn sync_answer_input(&mut self, cx: &mut Context<Self>) {
        let shown = self.selected.and_then(|id| {
            let (_, answers) = self.questions(id)?;
            Some((id, answers.id.clone(), answers.step, answers.typed[answers.step].clone()))
        });
        let key = shown.as_ref().map(|(id, request, step, _)| (*id, request.clone(), *step));
        if self.answer_shown == key {
            return;
        }
        self.answer_shown = key;
        let text = shown.map(|(.., typed)| typed).unwrap_or_default();
        self.answer_input.update(cx, |input, cx| input.set_text(&text, cx));
    }

    pub(super) fn question_card(&self, id: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mut col = div().id("questions").flex().flex_col().flex_shrink_0().px_6().max_h(px(420.)).overflow_y_scroll();
        let Some((request, answers)) = self.questions(id) else { return col };
        let at = answers.step;
        let question = &request.questions[at];
        let count = request.questions.len();
        let answered = !answers.answer(question, at).is_empty();
        let last = at + 1 == count;
        let request_id = request.id.clone();

        let mut heading = div().flex().items_center().gap_2().text_xs()
            .child(assets::icon(Icon::MessageCircleQuestionMark, 13.).text_color(theme.accent))
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.accent)
                .child(if question.header.is_empty() { "Question".into() } else { question.header.clone() }));
        if count > 1 {
            heading = heading.child(div().text_color(theme.muted).child(format!("{} of {count}", at + 1)));
        }
        if question.multiple {
            heading = heading.child(div().text_color(theme.muted).child("Pick any"));
        }
        let dismiss = request_id.clone();
        heading = heading.child(div().flex_1()).child(
            text_button("dismiss-questions", "Dismiss", theme)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.questions(id).is_some_and(|(request, _)| request.id == dismiss) {
                        this.finish_questions(id, None, cx);
                    }
                })),
        );

        let mut options = div().flex().flex_col().gap_1();
        for (choice, option) in question.options.iter().enumerate() {
            let picked = answers.picked[at].contains(&choice);
            let mark = match (question.multiple, picked) {
                (true, true) => Icon::SquareCheck,
                (true, false) => Icon::Square,
                (false, true) => Icon::CircleDot,
                (false, false) => Icon::Circle,
            };
            let request = request_id.clone();
            options = options.child(
                div().id(SharedString::from(format!("question-option-{choice}")))
                    .flex().items_start().gap_2().px_3().py_2().rounded_md().cursor_pointer()
                    .border_1().border_color(if picked { theme.accent } else { theme.border })
                    .when(picked, |d| d.bg(theme.selected))
                    .hover(|h| h.bg(theme.hover))
                    .child(assets::icon(mark, 14.).mt(px(2.)).text_color(if picked { theme.accent } else { theme.muted }))
                    .child(div().flex().flex_col().flex_1().min_w_0()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme.text).child(option.label.clone()))
                        .when(!option.description.is_empty(), |d| {
                            d.child(div().text_xs().text_color(theme.muted).child(option.description.clone()))
                        }))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_answer(id, &request, choice, cx))),
            );
        }
        if question.custom {
            let typed = !answers.typed[at].trim().is_empty();
            options = options.child(
                div().flex().items_center().gap_2().px_3().py_2().rounded_md().text_sm()
                    .border_1().border_color(if typed { theme.accent } else { theme.border })
                    .child(assets::icon(Icon::Pencil, 14.).text_color(if typed { theme.accent } else { theme.muted }))
                    .child(div().flex_1().min_w_0().child(self.answer_input.clone())),
            );
        }

        let back = request_id.clone();
        let footer = div().flex().items_center().gap_2()
            .when(at > 0, |d| d.child(text_button("question-back", "Back", theme)
                .on_click(cx.listener(move |this, _, _, cx| this.go_to(id, &back, at - 1, cx)))))
            .child(div().flex_1())
            .child(
                div().id("question-next").px_3().py_1().rounded_md().text_xs().font_weight(FontWeight::MEDIUM)
                    .when(answered, |d| d.cursor_pointer().bg(theme.accent).text_color(theme.on_accent).hover(|h| h.opacity(0.85)))
                    .when(!answered, |d| d.bg(theme.selected).text_color(theme.muted))
                    .child(if last { "Send answers" } else { "Next" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.selected == Some(id) {
                            this.advance_questions(cx);
                        }
                    })),
            );

        col = col.child(centered(
            div().flex().flex_col().gap_2().w_full().p_3().mb_2().rounded(px(12.)).bg(theme.card)
                .border_1().border_color(theme.accent).shadow_sm()
                .child(heading)
                .child(div().text_sm().text_color(theme.text).child(question.text.clone()))
                .child(options)
                .child(footer),
        ).flex_shrink_0());
        col
    }
}

fn text_button(id: &'static str, label: &'static str, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div().id(id).px_2().py_1().rounded_md().text_xs().text_color(theme.muted).cursor_pointer()
        .hover(|h| h.bg(theme.hover).text_color(theme.text))
        .child(label)
}
