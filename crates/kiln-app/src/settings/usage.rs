//! The Usage dialog: subscription allowances and banked resets, and token and
//! cost history read from local CLI sessions.

use super::hint;
use crate::{
    assets::{icon, Icon},
    theme::Theme,
    tooltip::tip,
    transcript,
    workspace::{agent_icon, sidebar::now, Workspace},
};
use chrono::{Local, NaiveDate, TimeZone};
use gpui::{
    div, prelude::*, px, relative, rgba, AnyElement, AnyView, App, Context, Div, ElementId,
    FontWeight, KeyDownEvent, Rgba, SharedString, Stateful, Task, Window,
};
use kiln_agent::usage_history::UsageRecord;
use kiln_core::usage::{SubscriptionUsage, UsageResets, UsageWindow};
use kiln_core::{Agent, Thread};

/// How old a report may be before opening the page reads it again.
const STALE_SECS: u64 = 60;
/// Height of the history chart's plot area.
const CHART_HEIGHT: f32 = 210.;

#[derive(Default, Clone, Copy, PartialEq)]
enum UsageTab {
    #[default]
    Limits,
    Tokens,
    Cost,
}

#[derive(Default)]
pub(crate) struct UsageState {
    /// Each provider's last report, in `Agent::USAGE` order; `None` until it first answers.
    reports: [Option<Result<SubscriptionUsage, String>>; Agent::USAGE.len()],
    /// Unix seconds when the last reading finished.
    checked_at: Option<u64>,
    reading: Vec<Task<()>>,
    pending: usize,
    reset_confirmation: Option<Option<String>>,
    reset_attempt: Option<(Option<String>, String)>,
    reset_task: Option<Task<()>>,
    reset_message: Option<String>,
    tab: UsageTab,
    /// Providers left out of the view; never all of the ones on show.
    hidden: Vec<Agent>,
    days: usize,
    /// The chart bucket under the pointer.
    hovered: Option<usize>,
    history: Option<Result<Vec<UsageRecord>, String>>,
    history_task: Option<Task<()>>,
}

impl Workspace {
    fn redeem_usage_reset(&mut self, credit: Option<String>, cx: &mut Context<Self>) {
        if self.usage.reset_task.is_some() || self.usage.pending > 0 {
            return;
        }
        let key = match &self.usage.reset_attempt {
            Some((previous, key)) if previous == &credit => key.clone(),
            _ => format!("kiln-{}-{}", std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()),
        };
        self.usage.reset_attempt = Some((credit.clone(), key.clone()));
        self.usage.reset_confirmation = None;
        self.usage.reset_message = Some("Redeeming reset…".into());
        self.usage.reset_task = Some(cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || kiln_agent::usage::redeem_codex_reset(credit.as_deref(), &key)).await;
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    this.usage.reset_attempt = None;
                }
                this.usage.reset_message = Some(result.unwrap_or_else(|error| error));
                this.usage.reset_task = None;
                this.refresh_usage(cx);
            });
        }));
        cx.notify();
    }

    /// Read every provider's usage again, unless a reading is under way.
    pub(crate) fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage.pending > 0 || self.usage.reset_task.is_some() {
            return;
        }
        self.refresh_usage_history(cx);
        self.usage.reset_confirmation = None;
        self.usage.pending = Agent::USAGE.len();
        self.usage.reading = Agent::USAGE.into_iter().enumerate().map(|(i, agent)| {
            cx.spawn(async move |this, cx| {
                let report = blocking::unblock(move || kiln_agent::usage::read(agent)).await;
                let _ = this.update(cx, |this, cx| {
                    let mut changed = false;
                    if let Some(usage) = report.as_ref().ok().filter(|usage| !usage.windows.is_empty()) {
                        let resets = usage.windows.iter().filter(|window| window.used_percent >= 100)
                            .filter_map(|window| window.resets_at).filter(|&at| at > now());
                        // Antigravity limits each model group on its own, so the first refill frees something.
                        let reset = if agent == Agent::Antigravity { resets.min() } else { resets.max() };
                        // Borrow mutably only threads that change: that copies them for the next save.
                        let stale = |thread: &Thread| thread.subscription_limits.iter().any(|limit| limit.agent == agent && limit.resets_at != reset);
                        for thread in this.store.projects.iter_mut().flat_map(|project| &mut project.threads).filter(|thread| stale(thread)) {
                            for limit in thread.subscription_limits.iter_mut().filter(|limit| limit.agent == agent) {
                                if limit.resets_at != reset {
                                    limit.resets_at = reset;
                                    changed = true;
                                }
                            }
                        }
                    }
                    if changed {
                        this.save();
                    }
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

    fn refresh_usage_history(&mut self, cx: &mut Context<Self>) {
        if self.usage.history_task.is_some() {
            return;
        }
        self.usage.history_task = Some(cx.spawn(async move |this, cx| {
            let records = blocking::unblock(kiln_agent::usage_history::read).await;
            let _ = this.update(cx, |this, cx| {
                this.usage.history = Some(records);
                this.usage.history_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn usage_modal(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let usage = &self.usage;
        let modal = self.settings_modal.as_ref().expect("usage modal");
        let (title, about) = match usage.tab {
            UsageTab::Limits => ("Limits & resets", "What each subscription has left, and when it refills"),
            UsageTab::Tokens => ("Activity", "Tokens processed by local CLI sessions on this machine"),
            UsageTab::Cost => ("Spend", "Costs exactly as the session logs report them"),
        };
        let header = div().flex().flex_shrink_0().items_center().gap_3().px_6().pt_5().pb_4()
            .child(div().flex().flex_col().gap_0p5().flex_1().min_w_0()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(hint(theme, about)))
            .when(usage.tab != UsageTab::Limits, |d| d.child(toggle_group(theme, "usage-period", usage.days.max(1),
                [(1, "24 hours"), (7, "Week"), (30, "Month"), (90, "Quarter")], cx, |u, v| u.days = v)))
            .child(icon_button("usage-close", Icon::X, theme, "Close (Esc)")
                .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))));
        let content = match usage.tab {
            UsageTab::Limits => self.usage_limits(cx),
            _ => self.usage_history(cx),
        };
        div().absolute().inset_0().flex().items_center().justify_center().p_4()
            .child(div().id("usage-backdrop").absolute().inset_0().bg(rgba(0x00000080)).occlude()
                .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))))
            .child(div().id("usage-dialog").track_focus(&modal.focus).tab_group().tab_stop(false).occlude()
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    match ev.keystroke.key.as_str() {
                        "escape" => {
                            cx.stop_propagation();
                            if !ev.is_held {
                                this.close_settings(window, cx);
                            }
                        }
                        "tab" => {
                            cx.stop_propagation();
                            if ev.keystroke.modifiers.shift { window.focus_prev(cx) } else { window.focus_next(cx) }
                        }
                        _ => {}
                    }
                }))
                .flex().w(px(1060.)).h(px(760.)).max_w(relative(1.)).max_h(relative(1.))
                .bg(theme.window).text_color(theme.text).border_1().border_color(theme.border)
                .rounded(px(14.)).shadow_lg().overflow_hidden()
                .child(self.usage_rail(cx))
                .child(div().flex().flex_col().flex_1().min_w_0()
                    .child(header)
                    .child(div().id("usage-scroll").flex_1().min_h_0().overflow_y_scroll()
                        .child(div().flex().flex_col().gap_4().px_6().pb_6().children(content)))))
    }

    /// Views, the providers they include, and when the figures were read.
    fn usage_rail(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let usage = &self.usage;
        let now = now();
        let busy = match usage.tab {
            UsageTab::Limits => usage.pending > 0 || usage.reset_task.is_some(),
            _ => usage.history_task.is_some(),
        };
        let status = match usage.tab {
            _ if busy => "Reading…".to_string(),
            UsageTab::Limits => match usage.checked_at {
                Some(at) if now.saturating_sub(at) < 60 => "Checked just now".into(),
                Some(at) => format!("Checked {} ago", transcript::duration(now.saturating_sub(at))),
                None => String::new(),
            },
            _ => "Read from this machine only".into(),
        };
        let views = [
            (UsageTab::Limits, Icon::Gauge, "Limits & resets"),
            (UsageTab::Tokens, Icon::Activity, "Activity"),
            (UsageTab::Cost, Icon::Coins, "Spend"),
        ];
        let label = |text: &'static str| div().px_2().pt_4().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted).child(text);
        div().flex().flex_col().w(px(212.)).flex_shrink_0().p_2().bg(theme.fill).border_r_1().border_color(theme.border)
            .child(div().flex().items_center().gap_2().px_2().pt_2p5().pb_1()
                .child(div().flex().items_center().justify_center().size(px(24.)).rounded(px(7.)).bg(alpha(theme.accent, 0.16))
                    .child(icon(Icon::Gauge, 14.).text_color(theme.accent)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Usage")))
            .child(label("VIEW"))
            .children(views.into_iter().map(|(tab, glyph, name)| {
                let on = usage.tab == tab;
                rail_item(("usage-view", tab as usize), theme, on)
                    .child(icon(glyph, 14.).text_color(if on { theme.accent } else { theme.muted }))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.usage.tab = tab;
                        this.usage.hovered = None;
                        cx.notify();
                    }))
            }))
            .child(label("PROVIDERS"))
            .children(self.usage_providers().into_iter().map(|agent| {
                let on = !usage.hidden.contains(&agent);
                let last = on && self.usage_providers().into_iter().filter(|a| !usage.hidden.contains(a)).count() == 1;
                rail_item(SharedString::from(format!("usage-agent-{}", agent.label())), theme, false)
                    .text_color(if on { theme.text } else { theme.muted })
                    .when(last, |d| d.tooltip(tip("At least one provider stays included", theme)))
                    .child(agent_icon(agent, 14., theme.text))
                    .child(div().flex_1().child(agent.name()))
                    .child(icon(if on { Icon::SquareCheck } else { Icon::Square }, 14.)
                        .text_color(if on { theme.accent } else { theme.muted }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(at) = this.usage.hidden.iter().position(|a| *a == agent) {
                            this.usage.hidden.remove(at);
                        } else if this.usage_providers().into_iter().any(|a| a != agent && !this.usage.hidden.contains(&a)) {
                            this.usage.hidden.push(agent);
                        }
                        this.usage.hovered = None;
                        cx.notify();
                    }))
            }))
            .child(div().flex_1())
            .child(div().flex().flex_col().gap_2().p_2()
                .child(hint(theme, status))
                .child(rail_item("usage-refresh", theme, false).border_1().border_color(theme.border).justify_center()
                    .when(busy, |d| d.opacity(0.5))
                    .child(icon(Icon::RefreshCw, 13.)).child("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| match this.usage.tab {
                        UsageTab::Limits => this.refresh_usage(cx),
                        _ => this.refresh_usage_history(cx),
                    }))))
    }

    /// The providers the current page reports on: history has no Antigravity logs.
    fn usage_providers(&self) -> Vec<Agent> {
        match self.usage.tab {
            UsageTab::Limits => Agent::USAGE.to_vec(),
            _ => Agent::HISTORY.to_vec(),
        }
    }

    fn usage_limits(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = self.theme;
        let usage = &self.usage;
        let now = now();
        let cards = Agent::USAGE.into_iter().zip(&usage.reports)
            .filter(|(agent, _)| !usage.hidden.contains(agent))
            .map(|(agent, report)| {
                let ok = report.as_ref().and_then(|r| r.as_ref().ok());
                let plan = ok.and_then(|r| r.plan.as_deref());
                let resets = ok.and_then(|r| r.resets.as_ref());
                let body = match report {
                    None => quiet(theme, Icon::RefreshCw, "Checking…".into()),
                    Some(Err(error)) => quiet(theme, Icon::TriangleAlert, error.clone()),
                    Some(Ok(report)) if report.windows.is_empty() => quiet(theme, Icon::Gauge, "No usage limits reported.".into()),
                    Some(Ok(report)) => div().flex().flex_1().items_center().px_2p5().py_2()
                        .child(div().flex().flex_1().flex_wrap().items_start().justify_around().gap_2()
                            .children(report.windows.iter().enumerate()
                                .map(|(i, window)| gauge(theme, agent, plan, resets, i, window, now)))),
                };
                let footer = match agent {
                    Agent::Claude => claude_resets(theme),
                    Agent::Codex => self.codex_resets(resets, now, cx),
                    Agent::OpenCode | Agent::Antigravity | Agent::Acp(_) => div().into_any_element(),
                };
                div().flex().flex_col().flex_1().min_w(px(360.)).max_w_full().overflow_hidden()
                    .rounded(px(12.)).border_1().border_color(theme.border).bg(theme.card)
                    .child(div().flex().items_center().gap_2().px_4().py_2p5().border_b_1().border_color(theme.border)
                        .child(agent_icon(agent, 16., theme.text))
                        .child(div().font_weight(FontWeight::MEDIUM).child(agent.name()))
                        .children(plan.map(|plan| div().px_1p5().py_0p5().rounded(px(4.)).bg(theme.selected)
                            .text_xs().text_color(theme.muted).child(capitalized(plan)))))
                    .child(body)
                    .child(footer)
            });
        vec![
            div().flex().flex_wrap().gap_4().children(cards).into_any_element(),
            div().flex().items_center().gap_1p5().px_1()
                .child(div().size(px(7.)).rounded_full().bg(theme.text))
                .child(hint(theme, "The dot on each ring marks where spending evenly would leave you. Hover a ring for details."))
                .into_any_element(),
        ]
    }

    fn codex_resets(&self, resets: Option<&UsageResets>, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let usage = &self.usage;
        let Some(resets) = resets else {
            return reset_footer(theme, "Banked resets", "Codex did not report any.".into(), None);
        };
        let busy = usage.reset_task.is_some() || usage.pending > 0;
        let choices: Vec<_> = if resets.credits.is_empty() && resets.available > 0 {
            vec![(None, "Full allowance reset".to_string(), None, None)]
        } else {
            resets.credits.iter().map(|c| (Some(c.id.clone()), c.title.clone(), c.description.clone(), c.expires_at)).collect()
        };
        let mut footer = div().flex().flex_col().border_t_1().border_color(theme.border);
        if choices.is_empty() {
            footer = footer.child(reset_footer(theme, "No banked resets", "Codex grants these occasionally; they appear here.".into(), None));
        }
        for (i, (credit, title, description, expiry)) in choices.into_iter().enumerate() {
            let expired = expiry.is_some_and(|at| at <= now);
            let confirming = usage.reset_confirmation.as_ref() == Some(&credit);
            let mut about = description.unwrap_or_else(|| "Refills every Codex allowance".into());
            if let Some(at) = expiry {
                about.push_str(&if expired { " · Expired".to_string() } else { format!(" · Expires in {}", wait_text(at - now)) });
            }
            let selected = credit.clone();
            let action = if confirming {
                div().flex().items_center().gap_1p5()
                    .child(pill_button(("cancel-reset", i), theme, false).child("Keep")
                        .on_click(cx.listener(|this, _, _, cx| { this.usage.reset_confirmation = None; cx.notify(); })))
                    .child(pill_button(("confirm-reset", i), theme, true).gap_1p5().child(icon(Icon::Zap, 12.)).child("Use now")
                        .on_click(cx.listener(move |this, _, _, cx| this.redeem_usage_reset(selected.clone(), cx))))
                    .into_any_element()
            } else if busy || expired {
                div().into_any_element()
            } else {
                pill_button(("use-reset", i), theme, false).gap_1p5().child(icon(Icon::Zap, 12.)).child("Use")
                    .on_click(cx.listener(move |this, _, _, cx| { this.usage.reset_confirmation = Some(selected.clone()); cx.notify(); }))
                    .into_any_element()
            };
            let about = if confirming { "Spends this reset now. It can't be undone.".to_string() } else { about };
            footer = footer.child(div().flex().items_center().gap_3().px_4().py_3()
                .when(confirming, |d| d.bg(alpha(theme.warn, 0.08)))
                .child(div().flex().items_center().justify_center().size(px(28.)).flex_shrink_0().rounded(px(8.)).bg(alpha(theme.accent, 0.14))
                    .child(icon(Icon::Ticket, 14.).text_color(theme.accent)))
                .child(div().flex().flex_col().gap_0p5().flex_1().min_w_0()
                    .child(div().text_sm().child(title))
                    .child(div().text_xs().text_color(if confirming { theme.warn } else { theme.muted }).child(about)))
                .child(action));
        }
        footer.children(usage.reset_message.clone().map(|m| div().px_4().pb_3().child(hint(theme, m)))).into_any_element()
    }

    fn usage_history(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = self.theme;
        let usage = &self.usage;
        let records = match &usage.history {
            Some(Ok(records)) => records,
            Some(Err(error)) => return vec![empty_state(theme, Icon::TriangleAlert, "Could not read local sessions", error.clone()).into_any_element()],
            None => return vec![empty_state(theme, Icon::RefreshCw, "Reading local sessions…", "Counting tokens from Claude Code and Codex logs on this machine.".into()).into_any_element()],
        };
        let is_cost = usage.tab == UsageTab::Cost;
        let range = Range::new(usage.days.max(1), now());
        let selected: Vec<&UsageRecord> = records.iter()
            .filter(|r| range.bucket(r.at).is_some() && !usage.hidden.contains(&r.agent)).collect();
        let value = |r: &UsageRecord| if is_cost { r.cost.unwrap_or(0.) } else { r.tokens() as f64 };
        let show = move |n: f64| if is_cost { money(n) } else { compact(n as u64) };
        let known = selected.iter().filter(|r| r.cost.is_some()).count();
        if selected.is_empty() {
            return vec![empty_state(theme, Icon::Activity, "Nothing in this period", "Choose a longer period or include another provider.".into()).into_any_element()];
        }
        if is_cost && known == 0 {
            return vec![empty_state(theme, Icon::Coins, "No reported spend",
                "The session logs on this machine carry no prices, and Kiln never estimates them. Subscription fees aren't included either.".into())
                .child(pill_button("show-tokens", theme, false).mt_3().gap_1p5().child(icon(Icon::Activity, 13.)).child("See activity")
                    .on_click(cx.listener(|this, _, _, cx| { this.usage.tab = UsageTab::Tokens; cx.notify(); })))
                .into_any_element()];
        }
        let total: f64 = selected.iter().map(|r| value(r)).sum();
        let tokens: u64 = selected.iter().map(|r| r.tokens()).sum();
        let sessions = selected.iter().map(|r| (r.agent.label(), &r.session)).collect::<std::collections::HashSet<_>>().len();

        let mut buckets = vec![[0f64; 2]; range.len];
        for r in &selected {
            if let Some(i) = range.bucket(r.at) {
                buckets[i][usize::from(r.agent == Agent::Codex)] += value(r);
            }
        }
        let (busiest, peak) = buckets.iter().enumerate().map(|(i, b)| (i, b[0] + b[1]))
            .fold((0, 0.), |best, b| if b.1 > best.1 { b } else { best });
        let active = buckets.iter().filter(|b| b[0] + b[1] > 0.).count().max(1);
        let unit = if range.hourly() { "hour" } else { "day" };
        let input: u64 = selected.iter().map(|r| r.input + r.cached + r.written).sum();
        let cached: u64 = selected.iter().map(|r| r.cached).sum();
        let tiles = [
            (Icon::Activity, if is_cost { "Reported spend" } else { "Processed tokens" }, show(total),
                if is_cost { format!("{known} of {} records priced", selected.len()) } else { format!("{sessions} sessions") }),
            (Icon::CalendarDays, if range.hourly() { "Busiest hour" } else { "Busiest day" }, range.label(busiest, false), show(peak)),
            (Icon::Clock, if range.hourly() { "Per active hour" } else { "Per active day" }, show(total / active as f64),
                format!("{active} active {unit}{}", if active == 1 { "" } else { "s" })),
            (Icon::Layers, "Served from cache", format!("{:.0}%", percent(cached as f64, input as f64)), format!("{} of input", compact(cached))),
        ];
        let tiles = div().flex().gap_3().children(tiles.into_iter().map(|(glyph, label, value, sub)| {
            div().flex().flex_col().gap_2().flex_1().min_w_0().p_4().rounded(px(12.)).border_1().border_color(theme.border).bg(theme.card)
                .child(div().flex().items_center().gap_2()
                    .child(icon(glyph, 13.).text_color(theme.muted))
                    .child(div().text_xs().text_color(theme.muted).child(label)))
                .child(div().text_size(px(22.)).line_height(px(26.)).font_weight(FontWeight::SEMIBOLD).truncate().child(value))
                .child(hint(theme, sub))
        }));

        let top = nice_top(peak);
        let hovered = usage.hovered.filter(|i| *i < range.len);
        let gap = if range.len > 45 { 1. } else if range.len > 20 { 2. } else { 5. };
        let plot = div().relative().flex_1().h(px(CHART_HEIGHT))
            .children((1..=3).map(|k| div().absolute().left_0().right_0().h(px(1.))
                .top(relative(1. - k as f32 / 3.)).bg(alpha(theme.border, 0.6))))
            .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(theme.border))
            .child(div().id("usage-columns").absolute().inset_0().flex().items_end().gap(px(gap))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| if !hovered { this.usage.hovered = None; cx.notify(); }))
                .children(buckets.iter().enumerate().map(|(i, b)| {
                    let sum = b[0] + b[1];
                    let lit = hovered.is_none_or(|h| h == i);
                    div().id(("usage-bucket", i)).flex_1().h_full().flex().flex_col().justify_end()
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                            if *on && this.usage.hovered != Some(i) {
                                this.usage.hovered = Some(i);
                                cx.notify();
                            }
                        }))
                        .child(div().flex().flex_col().justify_end().gap(px(1.)).h(relative((sum / top) as f32))
                            .when(!lit, |d| d.opacity(0.3))
                            .when(b[1] > 0., |d| d.child(div().flex_shrink_0().min_h(px(2.)).rounded(px(2.))
                                .h(relative((b[1] / sum) as f32)).bg(agent_color(theme, Agent::Codex))))
                            .when(b[0] > 0., |d| d.child(div().flex_shrink_0().min_h(px(2.)).rounded(px(2.))
                                .h(relative((b[0] / sum) as f32)).bg(agent_color(theme, Agent::Claude)))))
                })))
            .children(hovered.map(|i| {
                let b = buckets[i];
                let left = (i as f32 + 0.5) / range.len as f32;
                let rows = Agent::HISTORY.into_iter().zip(b).filter(|(a, _)| !usage.hidden.contains(a))
                    .map(|(agent, n)| div().flex().items_center().gap_2()
                        .child(div().size(px(7.)).rounded_full().bg(agent_color(theme, agent)))
                        .child(div().flex_1().text_color(theme.muted).child(agent.name()))
                        .child(div().child(show(n))));
                let card = div().absolute().top(px(4.)).w(px(190.)).p_3().flex().flex_col().gap_1p5()
                    .rounded(px(10.)).border_1().border_color(theme.border).bg(theme.card).shadow_lg().text_xs()
                    .child(div().flex().items_center().gap_1p5().font_weight(FontWeight::MEDIUM)
                        .child(icon(Icon::CalendarDays, 12.).text_color(theme.muted)).child(range.label(i, true)))
                    .children(rows)
                    .child(div().flex().justify_between().pt_1p5().border_t_1().border_color(theme.border)
                        .child(div().text_color(theme.muted).child("Total"))
                        .child(div().font_weight(FontWeight::MEDIUM).child(show(b[0] + b[1]))));
                if left > 0.55 { card.right(relative(1. - left)).mr(px(8.)) } else { card.left(relative(left)).ml(px(8.)) }
            }));
        let axis = div().relative().w(px(52.)).h(px(CHART_HEIGHT)).flex_shrink_0()
            .children((1..=3).map(|k| div().absolute().right(px(10.)).top(relative(1. - k as f32 / 3.)).mt(px(-7.))
                .text_size(px(10.)).text_color(theme.muted).child(show(top * k as f64 / 3.))));
        let legend = Agent::HISTORY.into_iter().filter(|a| !usage.hidden.contains(a)).map(|agent| {
            div().flex().items_center().gap_1p5().px_2().py_0p5().rounded(px(6.)).bg(theme.fill).text_xs()
                .child(div().size(px(7.)).rounded_full().bg(agent_color(theme, agent)))
                .child(agent.name())
        });
        let ticks = [0, range.len / 2, range.len - 1];
        let chart = div().flex().flex_col().gap_3().p_4().rounded(px(12.)).border_1().border_color(theme.border).bg(theme.card)
            .child(div().flex().items_center().gap_2()
                .child(div().flex_1().font_weight(FontWeight::MEDIUM)
                    .child(format!("{} per {unit}", if is_cost { "Spend" } else { "Tokens" })))
                .children(legend))
            .child(div().flex().child(axis).child(plot))
            .child(div().flex().justify_between().pl(px(52.)).text_size(px(10.)).text_color(theme.muted)
                .children(ticks.map(|i| div().child(range.label(i, false)))));

        vec![
            tiles.into_any_element(),
            chart.into_any_element(),
            div().flex().gap_3()
                .child(self.usage_models(&selected, is_cost))
                .child(token_mix(theme, &selected, tokens))
                .into_any_element(),
        ]
    }

    /// Models ranked by what they processed, each row filled by its share.
    fn usage_models(&self, selected: &[&UsageRecord], is_cost: bool) -> AnyElement {
        use std::collections::BTreeMap;
        let theme = self.theme;
        let mut groups: BTreeMap<(&str, &str), Group> = BTreeMap::new();
        for r in selected {
            let group = groups.entry((r.agent.label(), &r.model)).or_insert_with(|| Group { agent: r.agent, ..Default::default() });
            group.tokens += r.tokens();
            group.cost += r.cost.unwrap_or(0.);
            group.priced += usize::from(r.cost.is_some());
        }
        let measure = |g: &Group| if is_cost { g.cost } else { g.tokens as f64 };
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|a, b| measure(&b.1).total_cmp(&measure(&a.1)));
        let total: f64 = groups.iter().map(|g| measure(&g.1)).sum();
        let rows = groups.into_iter().enumerate().map(|(i, ((_, model), g))| {
            let share = percent(measure(&g), total);
            let cost = if g.priced == 0 { "no reported cost".to_string() } else { format!("{} reported", money(g.cost)) };
            div().id(("usage-model", i)).relative().flex().items_center().gap_2().h(px(34.)).px_2p5().rounded(px(7.))
                .overflow_hidden().hover(|d| d.bg(theme.hover))
                .tooltip(tip(format!("{model}\n{} · {} tokens · {cost}", g.agent.name(), compact(g.tokens)), theme))
                .child(div().absolute().top_0().bottom_0().left_0().w(relative((share / 100.) as f32))
                    .rounded(px(7.)).bg(alpha(agent_color(theme, g.agent), 0.1)))
                .child(agent_icon(g.agent, 13., theme.text))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(model.to_string()))
                .child(div().text_sm().child(if is_cost { money(g.cost) } else { compact(g.tokens) }))
                .child(div().w(px(46.)).text_right().text_xs().text_color(theme.muted).child(format!("{share:.1}%")))
        });
        div().flex().flex_col().gap_1().flex_1().min_w_0().p_3().rounded(px(12.)).border_1().border_color(theme.border).bg(theme.card)
            .child(div().flex().items_center().gap_2().px_1().pb_1()
                .child(icon(Icon::Cpu, 13.).text_color(theme.muted))
                .child(div().font_weight(FontWeight::MEDIUM).child("Models")))
            .children(rows)
            .into_any_element()
    }
}

/// One model's totals.
struct Group {
    agent: Agent,
    tokens: u64,
    cost: f64,
    /// Records that reported a cost.
    priced: usize,
}

impl Default for Group {
    fn default() -> Self {
        Self { agent: Agent::Claude, tokens: 0, cost: 0., priced: 0 }
    }
}

#[cfg(feature = "preview")]
impl Workspace {
    /// Show the Usage dialog on fixed sample data, without reading providers or logs.
    pub(crate) fn preview_usage(&mut self, tab: &str, hover: Option<usize>, confirm: bool, cx: &mut Context<Self>) -> Result<(), String> {
        use kiln_core::usage::UsageReset;
        let now = now();
        let window = |label: &str, used, minutes: u64, wait: u64| UsageWindow {
            label: label.into(), used_percent: used, resets_at: Some(now + wait), minutes: Some(minutes),
        };
        let usage = &mut self.usage;
        usage.tab = match tab {
            "limits" => UsageTab::Limits,
            "activity" => UsageTab::Tokens,
            "spend" => UsageTab::Cost,
            _ => return Err("usage tab must be limits, activity or spend".into()),
        };
        usage.days = 30;
        usage.hovered = hover;
        usage.checked_at = Some(now);
        usage.reports = [
            Some(Ok(SubscriptionUsage { plan: Some("pro".into()), resets: None,
                windows: vec![window("Session", 56, 300, 2 * 3600 + 11 * 60), window("Weekly", 27, 10_080, 4 * 86_400 + 23 * 3600)] })),
            Some(Ok(SubscriptionUsage { plan: Some("plus".into()),
                windows: vec![window("Session", 71, 300, 53 * 60), window("Weekly", 56, 10_080, 2 * 86_400 + 5 * 3600)],
                resets: Some(UsageResets { available: 1, credits: vec![UsageReset {
                    id: "sample".into(), title: "Full allowance reset".into(), description: None, expires_at: Some(now + 12 * 86_400),
                }] }) })),
            Some(Ok(SubscriptionUsage { plan: None, resets: None,
                windows: vec![window("Gemini Models · 5-hour", 100, 300, 53 * 60), window("Gemini Models · Weekly", 26, 10_080, 6 * 86_400)] })),
        ];
        usage.reset_confirmation = confirm.then_some(Some("sample".into()));
        let models = [(Agent::Claude, "claude-opus-5-5", 0.62), (Agent::Claude, "claude-sonnet-5-5", 0.12),
            (Agent::Codex, "gpt-6.1-sol", 0.18), (Agent::Codex, "gpt-6.2-sol", 0.08)];
        let mut records = Vec::new();
        for day in 0..30u64 {
            let wave = ((day as f64 * 1.3).sin().abs() + if day % 5 == 0 { 1.6 } else { 0.2 }) * if day < 6 { 2.2 } else { 1. };
            for (n, (agent, model, share)) in models.iter().enumerate() {
                let total = (wave * share * 40e6) as u64;
                records.push(UsageRecord {
                    at: now - day * 86_400, agent: *agent, session: format!("{day}-{}", n % 2), model: (*model).into(),
                    input: total / 90, cached: total * 85 / 100, written: total / 12, output: total / 70,
                    cost: (*agent == Agent::Claude).then_some(total as f64 * 2.4e-7),
                });
            }
        }
        usage.history = Some(Ok(records));
        if self.settings_modal.is_none() {
            self.settings_modal = Some(super::SettingsModal {
                focus: cx.focus_handle(), previous_focus: None, page: super::Page::Usage, worktrees: Default::default(),
            });
        }
        cx.notify();
        Ok(())
    }
}

/// The period a history chart covers: whole local days, or the past 24 hours by the hour.
#[derive(Clone, Copy)]
struct Range {
    len: usize,
    /// Unix seconds where the first bucket starts.
    since: u64,
    first_day: Option<NaiveDate>,
}

impl Range {
    fn new(days: usize, now: u64) -> Self {
        if days == 1 {
            return Self { len: 24, since: (now / 3600).saturating_sub(23) * 3600, first_day: None };
        }
        let today = Local.timestamp_opt(now as i64, 0).single().map_or_else(|| Local::now().date_naive(), |d| d.date_naive());
        let first = today - chrono::Days::new(days as u64 - 1);
        let since = first.and_hms_opt(0, 0, 0).and_then(|d| Local.from_local_datetime(&d).earliest())
            .map_or(0, |d| d.timestamp().max(0) as u64);
        Self { len: days, since, first_day: Some(first) }
    }

    fn hourly(self) -> bool {
        self.first_day.is_none()
    }

    fn bucket(self, at: u64) -> Option<usize> {
        if at < self.since {
            return None;
        }
        let i = match self.first_day {
            None => ((at - self.since) / 3600) as usize,
            Some(first) => {
                let day = Local.timestamp_opt(at as i64, 0).single()?.date_naive();
                usize::try_from((day - first).num_days()).ok()?
            }
        };
        (i < self.len).then_some(i)
    }

    fn label(self, i: usize, long: bool) -> String {
        match self.first_day {
            Some(first) => {
                let day = first + chrono::Days::new(i as u64);
                day.format(if long { "%a, %b %d" } else { "%b %d" }).to_string()
            }
            None => Local.timestamp_opt((self.since + i as u64 * 3600) as i64, 0).single()
                .map(|d| d.format(if long { "%b %d, %H:00" } else { "%H:00" }).to_string()).unwrap_or_default(),
        }
    }
}

/// How the processed tokens split between fresh input, cache and output.
fn token_mix(theme: Theme, selected: &[&UsageRecord], tokens: u64) -> AnyElement {
    let kinds = [
        ("Fresh input", selected.iter().map(|r| r.input).sum::<u64>(), 0.45),
        ("Cache read", selected.iter().map(|r| r.cached).sum(), 0.2),
        ("Cache write", selected.iter().map(|r| r.written).sum(), 0.7),
        ("Output", selected.iter().map(|r| r.output).sum(), 1.),
    ];
    div().flex().flex_col().gap_3().w(px(300.)).flex_shrink_0().p_4().rounded(px(12.)).border_1().border_color(theme.border).bg(theme.card)
        .child(div().flex().items_center().gap_2()
            .child(icon(Icon::Layers, 13.).text_color(theme.muted))
            .child(div().flex_1().font_weight(FontWeight::MEDIUM).child("Token mix"))
            .child(hint(theme, compact(tokens))))
        .child(div().flex().h(px(10.)).gap(px(2.)).rounded(px(3.)).overflow_hidden()
            .children(kinds.iter().enumerate().filter(|(_, k)| k.1 > 0).map(|(i, (label, n, shade))| {
                div().id(("usage-kind", i)).h_full().w(relative(*n as f32 / tokens.max(1) as f32)).min_w(px(3.))
                    .bg(alpha(theme.accent, *shade)).hover(|d| d.opacity(0.7))
                    .tooltip(tip(format!("{label}\n{} tokens", compact(*n)), theme))
            })))
        .children(kinds.iter().map(|(label, n, shade)| div().flex().items_center().gap_2().text_sm()
            .child(div().size(px(8.)).rounded(px(2.)).bg(alpha(theme.accent, *shade)))
            .child(div().flex_1().text_color(theme.muted).child(*label))
            .child(div().child(compact(*n)))
            .child(div().w(px(46.)).text_right().text_xs().text_color(theme.muted)
                .child(format!("{:.1}%", percent(*n as f64, tokens as f64))))))
        .into_any_element()
}

/// One allowance as a ring that empties as it is spent, with a dot where even
/// spending would be and a reset countdown below.
fn gauge(theme: Theme, agent: Agent, plan: Option<&str>, resets: Option<&UsageResets>, i: usize, window: &UsageWindow, now: u64) -> AnyElement {
    let left = window.left_percent();
    let pace = window.time_left_percent(now);
    let behind = pace.is_some_and(|pace| left + 10 < pace);
    let color = match () {
        _ if left <= 10 => theme.danger,
        _ if behind => theme.warn,
        _ => agent_color(theme, agent),
    };
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Some(plan) = plan {
        rows.push(("Plan".into(), capitalized(plan)));
    }
    rows.push(("Left".into(), format!("{left}% · {}% used", window.used_percent)));
    if let Some(at) = window.resets_at {
        rows.push(("Refills".into(), resets_text(at, now)));
    }
    if let Some(pace) = pace {
        rows.push(("Even pace".into(), format!("{pace}% left by now")));
    }
    if let Some(n) = resets.map(|r| r.available).filter(|n| *n > 0) {
        rows.push(("Banked".into(), format!("{n} reset{} would add +{}%", if n == 1 { "" } else { "s" }, window.used_percent)));
    }
    let status = match () {
        _ if left <= 10 => Some((Icon::TriangleAlert, "Almost out", theme.danger)),
        _ if behind => Some((Icon::TrendingDown, "Ahead of pace", theme.warn)),
        _ => None,
    };
    div().id(ElementId::NamedInteger(format!("gauge-{}", agent.label()).into(), i as u64))
        .flex().flex_col().items_center().gap_1().min_w(px(148.)).px_2p5().py_2().rounded(px(12.)).cursor_default()
        .hover(|d| d.bg(theme.hover))
        .tooltip(rich_tip(theme, agent, format!("{} · {}", agent.name(), window.label), rows))
        .child(div().relative().size(px(108.))
            .child(ring(left as f32 / 100., pace.map(|p| p as f32 / 100.), color, alpha(color, 0.14), theme.text, theme.card))
            .child(div().absolute().inset_0().flex().flex_col().items_center().justify_center()
                .child(div().text_size(px(24.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD)
                    .text_color(if left <= 10 { theme.danger } else { theme.text }).child(format!("{left}%")))
                .child(div().text_xs().text_color(theme.muted).child("left"))))
        .child(div().pt_1().text_sm().font_weight(FontWeight::MEDIUM).text_center().child(window.label.clone()))
        .children(window.resets_at.map(|at| div().flex().items_center().gap_1().text_xs().text_color(theme.muted)
            .child(icon(Icon::RotateCw, 11.)).child(format!("refills in {}", wait_text(at.saturating_sub(now))))))
        .children(status.map(|(glyph, text, color)| div().flex().items_center().gap_1().text_xs().text_color(color)
            .child(icon(glyph, 11.)).child(text)))
        .into_any_element()
}

/// A ring track with `filled` of a turn drawn clockwise from twelve o'clock.
fn ring(filled: f32, pace: Option<f32>, color: Rgba, track: Rgba, marker: Rgba, outline: Rgba) -> impl IntoElement {
    const WIDTH: f32 = 10.;
    gpui::canvas(|_, _, _| {}, move |bounds, _, window, _| {
        let center = bounds.center();
        let radius = bounds.size.width.min(bounds.size.height) / 2. - px(WIDTH / 2. + 4.);
        let at = |turn: f32, r: gpui::Pixels| {
            let angle = turn * std::f32::consts::TAU;
            gpui::point(center.x + r * angle.sin(), center.y - r * angle.cos())
        };
        let arc = |to: f32| {
            let mut path = gpui::PathBuilder::stroke(px(WIDTH));
            path.move_to(at(0., radius));
            for end in [to / 2., to] {
                path.arc_to(gpui::point(radius, radius), px(0.), false, true, at(end, radius));
            }
            path.build().ok()
        };
        if let Some(path) = arc(0.9999) {
            window.paint_path(path, track);
        }
        if filled > 0. {
            if let Some(path) = arc(filled.min(0.9999)) {
                window.paint_path(path, color);
            }
        }
        if let Some(pace) = pace {
            let dot = |r: f32| {
                let c = at(pace, radius);
                let mut path = gpui::PathBuilder::fill();
                path.move_to(gpui::point(c.x, c.y - px(r)));
                path.arc_to(gpui::point(px(r), px(r)), px(0.), false, true, gpui::point(c.x, c.y + px(r)));
                path.arc_to(gpui::point(px(r), px(r)), px(0.), false, true, gpui::point(c.x, c.y - px(r)));
                path.close();
                path.build().ok()
            };
            if let Some(path) = dot(6.5) {
                window.paint_path(path, outline);
            }
            if let Some(path) = dot(4.5) {
                window.paint_path(path, marker);
            }
        }
    })
    .size_full()
}

fn claude_resets(theme: Theme) -> AnyElement {
    let link = pill_button("claude-resets", theme, false).gap_1p5().child("Open")
        .child(icon(Icon::ExternalLink, 12.))
        .on_click(|_, _, cx| cx.open_url("https://claude.ai/settings/usage"));
    div().border_t_1().border_color(theme.border)
        .child(reset_footer(theme, "Banked resets", "Managed on claude.ai; Claude doesn't share them with Kiln.".into(), Some(link.into_any_element())))
        .into_any_element()
}

fn reset_footer(theme: Theme, title: &'static str, about: String, action: Option<AnyElement>) -> AnyElement {
    div().flex().items_center().gap_3().px_4().py_3()
        .child(div().flex().items_center().justify_center().size(px(28.)).flex_shrink_0().rounded(px(8.)).bg(theme.fill)
            .child(icon(Icon::Ticket, 14.).text_color(theme.muted)))
        .child(div().flex().flex_col().gap_0p5().flex_1().min_w_0()
            .child(div().text_sm().child(title)).child(hint(theme, about)))
        .children(action)
        .into_any_element()
}

fn quiet(theme: Theme, glyph: Icon, text: String) -> Div {
    div().flex().flex_1().items_center().gap_2().px_4().py_8().justify_center()
        .child(icon(glyph, 14.).text_color(theme.muted)).child(hint(theme, text))
}

fn empty_state(theme: Theme, glyph: Icon, title: &'static str, about: String) -> Div {
    div().flex().flex_col().items_center().gap_2().py_20().text_center()
        .child(div().flex().items_center().justify_center().size(px(44.)).rounded(px(12.)).bg(alpha(theme.accent, 0.14))
            .child(icon(glyph, 20.).text_color(theme.accent)))
        .child(div().mt_2().font_weight(FontWeight::MEDIUM).child(title))
        .child(div().max_w(px(380.)).child(hint(theme, about)))
}

fn rail_item(id: impl Into<ElementId>, theme: Theme, on: bool) -> Stateful<Div> {
    div().id(id).tab_index(0).flex().items_center().gap_2().h(px(32.)).px_2p5().rounded(px(7.)).text_sm()
        .cursor_pointer().border_1().border_color(gpui::transparent_black())
        .when(on, |d| d.bg(theme.selected).text_color(theme.text))
        .when(!on, |d| d.text_color(theme.muted).hover(|d| d.bg(theme.hover).text_color(theme.text)))
        .focus_visible(|d| d.border_color(theme.accent))
}

/// Connected choices; the selected one is raised.
fn toggle_group<T: Copy + PartialEq + 'static>(
    theme: Theme,
    id: &'static str,
    current: T,
    choices: impl IntoIterator<Item = (T, &'static str)>,
    cx: &mut Context<Workspace>,
    set: impl Fn(&mut UsageState, T) + Clone + 'static,
) -> Stateful<Div> {
    div().id(id).flex().flex_shrink_0().p(px(2.)).gap(px(2.)).rounded(px(8.)).border_1().border_color(theme.border)
        .children(choices.into_iter().enumerate().map(|(i, (value, name))| {
            let set = set.clone();
            let on = current == value;
            div().id(ElementId::NamedInteger(id.into(), i as u64)).tab_index(0)
                .flex().items_center().h(px(24.)).px_2p5().rounded(px(6.))
                .border_1().border_color(gpui::transparent_black())
                .text_sm().whitespace_nowrap().cursor_pointer()
                .when(on, |d| d.bg(alpha(theme.accent, 0.16)).text_color(theme.accent))
                .when(!on, |d| d.text_color(theme.muted).hover(|d| d.text_color(theme.text)))
                .focus_visible(|d| d.border_color(theme.accent))
                .child(name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(&mut this.usage, value);
                    this.usage.hovered = None;
                    cx.notify();
                }))
        }))
}

fn pill_button(id: impl Into<ElementId>, theme: Theme, primary: bool) -> Stateful<Div> {
    div().id(id).tab_index(0).flex().flex_shrink_0().items_center().h(px(28.)).px_3().rounded(px(7.)).text_sm()
        .whitespace_nowrap().cursor_pointer().border_1()
        .when(primary, |d| d.bg(theme.accent).text_color(theme.on_accent).border_color(theme.accent).hover(|d| d.opacity(0.9)))
        .when(!primary, |d| d.border_color(theme.border).hover(|d| d.bg(theme.hover)))
        .focus_visible(|d| d.border_color(theme.accent))
}

fn icon_button(id: &'static str, glyph: Icon, theme: Theme, about: &'static str) -> Stateful<Div> {
    div().id(id).tab_index(0).flex().items_center().justify_center().size(px(30.)).rounded(px(7.))
        .text_color(theme.muted).cursor_pointer().border_1().border_color(gpui::transparent_black())
        .hover(|d| d.bg(theme.hover).text_color(theme.text))
        .focus_visible(|d| d.border_color(theme.accent))
        .tooltip(tip(about, theme))
        .child(icon(glyph, 15.))
}

/// A tooltip with a provider title over labelled values.
struct RichTip {
    theme: Theme,
    agent: Agent,
    title: SharedString,
    rows: Vec<(String, String)>,
}

impl Render for RichTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div().w(px(290.)).p_3().flex().flex_col().gap_2().rounded(px(10.)).bg(theme.card)
            .border_1().border_color(theme.border).shadow_lg().text_xs().text_color(theme.text)
            .child(div().flex().items_center().gap_2().pb_2().border_b_1().border_color(theme.border)
                .child(agent_icon(self.agent, 13., theme.text))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(self.title.clone())))
            .children(self.rows.iter().map(|(label, value)| div().flex().gap_3()
                .child(div().w(px(70.)).flex_shrink_0().text_color(theme.muted).child(label.clone()))
                .child(div().child(value.clone()))))
    }
}

fn rich_tip(theme: Theme, agent: Agent, title: String, rows: Vec<(String, String)>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let title = SharedString::from(title);
    move |_, cx| cx.new(|_| RichTip { theme, agent, title: title.clone(), rows: rows.clone() }).into()
}

fn agent_color(theme: Theme, agent: Agent) -> Rgba {
    match agent {
        Agent::Claude => theme.accent,
        Agent::Codex => theme.text,
        Agent::OpenCode | Agent::Antigravity | Agent::Acp(_) => theme.muted,
    }
}

fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba { a: color.a * a, ..color }
}

fn percent(part: f64, whole: f64) -> f64 {
    if whole > 0. { part / whole * 100. } else { 0. }
}

/// A round chart ceiling split into three steps, such as 150M from a 118M peak.
fn nice_top(peak: f64) -> f64 {
    if peak <= 0. {
        return 3.;
    }
    let step = peak / 3.;
    let magnitude = 10f64.powf(step.log10().floor());
    let nice = [1., 2., 2.5, 5., 10.].into_iter().map(|m| m * magnitude).find(|m| *m >= step).unwrap_or(10. * magnitude);
    nice * 3.
}

/// A count in three significant figures: 415M, 4.97M, 877K.
fn compact(n: u64) -> String {
    let (value, unit) = match n {
        1_000_000_000.. => (n as f64 / 1e9, "B"),
        1_000_000.. => (n as f64 / 1e6, "M"),
        1000.. => (n as f64 / 1e3, "K"),
        _ => return n.to_string(),
    };
    let decimals = if value >= 100. { 0 } else if value >= 10. { 1 } else { 2 };
    format!("{value:.decimals$}{unit}")
}

/// Dollars with thousands separators: $1,089.00.
fn money(amount: f64) -> String {
    let cents = format!("{amount:.2}");
    let (whole, fraction) = cents.split_once('.').unwrap_or((&cents, "00"));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("${grouped}.{fraction}")
}

/// When an allowance refills, on the clock and in time from now.
fn resets_text(at: u64, now: u64) -> String {
    let wait = at.saturating_sub(now);
    if wait == 0 {
        return "now".into();
    }
    let clock = i64::try_from(at).ok().and_then(|at| Local.timestamp_opt(at, 0).single())
        .map(|at| transcript::clock(at, Local::now()));
    let wait = wait_text(wait);
    clock.map_or_else(|| format!("in {wait}"), |clock| format!("{clock} · in {wait}"))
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
        assert_eq!(resets_text(100, 100), "now");
    }

    #[test]
    fn figures_read_compactly() {
        assert_eq!(compact(877_000), "877K");
        assert_eq!(compact(4_970_000), "4.97M");
        assert_eq!(compact(415_000_000), "415M");
        assert_eq!(money(1089.), "$1,089.00");
        assert_eq!(money(0.15), "$0.15");
        assert_eq!(nice_top(118e6), 150e6);
        assert_eq!(nice_top(44.), 60.);
    }

    #[test]
    fn hourly_range_buckets_the_past_day() {
        let now = 1_000_000 * 3600 + 120;
        let range = Range::new(1, now);
        assert_eq!(range.bucket(now), Some(23));
        assert_eq!(range.bucket(now - 23 * 3600), Some(0));
        assert_eq!(range.bucket(now - 24 * 3600), None);
    }
}
