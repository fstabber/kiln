//! How much of each provider subscription's allowance is used, on the Settings dialog's Usage page.

use super::{hint, settings_button, settings_card};
use crate::{
    assets::{icon, Icon},
    theme::Theme,
    tooltip::tip,
    transcript,
    workspace::{agent_icon, sidebar::now, Workspace},
};
use chrono::{Local, TimeZone};
use gpui::{div, prelude::*, px, relative, Context, Div, FontWeight, Task};
use kiln_core::usage::{SubscriptionUsage, UsageWindow};
use kiln_core::Agent;

/// How old a report may be before opening the page reads it again.
const STALE_SECS: u64 = 60;

#[derive(Default)]
pub(crate) struct UsageState {
    /// Each provider's last report, in `Agent::ALL` order; `None` until it first answers.
    reports: [Option<Result<SubscriptionUsage, String>>; Agent::ALL.len()],
    /// Unix seconds when the last reading finished.
    checked_at: Option<u64>,
    reading: Vec<Task<()>>,
    pending: usize,
}

impl Workspace {
    /// Read every provider's usage again, unless a reading is under way.
    pub(crate) fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage.pending > 0 {
            return;
        }
        self.usage.pending = Agent::ALL.len();
        self.usage.reading = Agent::ALL.into_iter().enumerate().map(|(i, agent)| {
            cx.spawn(async move |this, cx| {
                let report = blocking::unblock(move || kiln_agent::usage::read(agent)).await;
                let _ = this.update(cx, |this, cx| {
                    let usage = &mut this.usage;
                    usage.reports[i] = Some(report);
                    usage.pending -= 1;
                    if usage.pending == 0 {
                        usage.checked_at = Some(now());
                    }
                    cx.notify();
                });
            })
        }).collect();
        cx.notify();
    }

    pub(crate) fn refresh_usage_if_stale(&mut self, cx: &mut Context<Self>) {
        if self.usage.checked_at.is_none_or(|at| now().saturating_sub(at) >= STALE_SECS) {
            self.refresh_usage(cx);
        }
    }

    pub(crate) fn usage_page(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = self.theme;
        let usage = &self.usage;
        let now = now();
        let checked = match usage.checked_at {
            _ if usage.pending > 0 => "Checking with Claude Code and Codex…".to_string(),
            Some(at) if now.saturating_sub(at) < 60 => "Checked just now".into(),
            Some(at) => format!("Checked {} ago", transcript::duration(now.saturating_sub(at))),
            None => String::new(),
        };
        let header = div().flex().items_center().gap_3().px_1()
            .child(div().flex_1().min_w_0().child(hint(theme, checked)))
            .child(settings_button("refresh-usage", theme, false).gap_1p5()
                .when(usage.pending > 0, |d| d.opacity(0.5).cursor_default())
                .child(icon(Icon::RefreshCw, 13.)).child("Refresh")
                .on_click(cx.listener(|this, _, _, cx| this.refresh_usage(cx))));
        let providers = Agent::ALL.into_iter().zip(&usage.reports).map(move |(agent, report)| {
            let rows: Vec<Div> = match report {
                None => vec![message_row(theme, "Checking…")],
                Some(Err(error)) => vec![message_row(theme, error.clone())],
                Some(Ok(report)) if report.windows.is_empty() => vec![message_row(theme, "No usage limits reported.")],
                Some(Ok(report)) => report.windows.iter().enumerate()
                    .map(|(i, window)| window_row(theme, (agent.label(), i), window, now)).collect(),
            };
            let plan = report.as_ref().and_then(|r| r.as_ref().ok()).and_then(|r| r.plan.as_deref());
            div().flex().flex_col().flex_shrink_0().gap_2()
                .child(div().flex().items_center().gap_2().px_1()
                    .child(agent_icon(agent, 14., theme.text))
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(agent.name()))
                    .children(plan.map(|plan| div().px_1p5().rounded(px(4.)).bg(theme.selected)
                        .text_xs().text_color(theme.muted).child(capitalized(plan)))))
                .child(settings_card(theme, rows))
        });
        std::iter::once(header).chain(providers).collect()
    }
}

fn message_row(theme: Theme, text: impl Into<gpui::SharedString>) -> Div {
    div().px_3p5().py_2p5().child(hint(theme, text))
}

/// One allowance: how much is left, a bar with a tick where even spending
/// would be, and when it refills.
fn window_row(theme: Theme, id: (&'static str, usize), window: &UsageWindow, now: u64) -> Div {
    let left = window.left_percent();
    let pace = window.time_left_percent(now);
    let color = match pace {
        _ if left <= 10 => theme.danger,
        // Spending faster than the window passes.
        Some(pace) if left + 10 < pace => theme.warn,
        _ => theme.accent,
    };
    let mut about = vec![format!("{}% used", window.used_percent)];
    if let Some(pace) = pace {
        about.push(format!("{pace}% of the window left. The line is where even spending would be."));
    }
    let bar = div().id(gpui::ElementId::NamedInteger(id.0.into(), id.1 as u64))
        .relative().h(px(6.)).rounded_full().bg(theme.border)
        .tooltip(tip(about.join("\n"), theme))
        .when(left > 0, |d| d.child(div().absolute().top_0().left_0().h_full()
            .w(relative(left as f32 / 100.)).rounded_full().bg(color)))
        .children(pace.map(|pace| div().absolute().top(px(-3.)).h(px(12.)).w(px(2.)).ml(px(-1.))
            .left(relative(pace as f32 / 100.)).rounded_full().bg(theme.text)));
    div().flex().flex_col().gap_1p5().px_3p5().py_2p5()
        .child(div().flex().items_center().justify_between().gap_3().text_sm()
            .child(div().min_w_0().truncate().child(window.label.clone()))
            .child(div().flex_shrink_0().text_color(if left <= 10 { theme.danger } else { theme.text })
                .child(format!("{left}% left"))))
        .child(bar)
        .children(window.resets_at.map(|at| hint(theme, resets(at, now))))
}

/// When an allowance refills, in time from now and on the clock.
fn resets(at: u64, now: u64) -> String {
    let wait = at.saturating_sub(now);
    if wait == 0 {
        return "Resets now".into();
    }
    let clock = i64::try_from(at).ok().and_then(|at| Local.timestamp_opt(at, 0).single())
        .map(|at| transcript::clock(at, Local::now()));
    let wait = wait_text(wait);
    clock.map_or_else(|| format!("Resets in {wait}"), |clock| format!("Resets in {wait} · {clock}"))
}

/// A wait in its two largest units, counting whole days past one.
fn wait_text(secs: u64) -> String {
    match (secs / 86_400, secs % 86_400 / 3600) {
        (0, _) => transcript::duration(secs),
        (days, 0) => format!("{days}d"),
        (days, hours) => format!("{days}d {hours}h"),
    }
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_read_in_their_largest_units() {
        assert_eq!(wait_text(45), "45s");
        assert_eq!(wait_text(2 * 3600 + 57 * 60 + 5), "2h 57m");
        assert_eq!(wait_text(86_400), "1d");
        assert_eq!(wait_text(4 * 86_400 + 23 * 3600 + 59 * 60), "4d 23h");
        assert_eq!(resets(100, 100), "Resets now");
    }
}
