//! The composer's model picker: Kiln's providers on the left, the chosen
//! provider's models on the right. OpenCode can offer thousands of models, so
//! the list is prepared once per model set and only visible rows are drawn.
use super::{agent_icon, Menu, Workspace, MENU_ROW_HEIGHT};
use crate::assets;
use crate::commands::{PaletteDown, PaletteUp};
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, svg, uniform_list, AnyElement, Bounds,
    Context, DispatchPhase, Focusable, FontWeight, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollStrategy, SharedString, Window,
};
use kiln_core::settings::AgentModel;
use kiln_core::{Agent, ModelChoice, Status, Thread};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

const PICKER_WIDTH: f32 = 560.;
const RAIL_WIDTH: f32 = 172.;
const SCROLLBAR_GUTTER: f32 = 10.;
/// The highlight follows the first match until the user moves it.
pub(super) const FIRST_MATCH: usize = usize::MAX;

/// One model, prepared once so filtering and drawing do not allocate.
struct Entry {
    id: String,
    name: SharedString,
    maker: Option<usize>,
    /// The service that serves it when that is not its maker, like OpenRouter.
    route: Option<SharedString>,
    haystack: String,
}

struct Maker {
    key: String,
    name: SharedString,
}

pub(super) struct Catalog {
    key: u64,
    models: Vec<Entry>,
    makers: Vec<Maker>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Header(usize),
    Model(usize),
}

impl Catalog {
    fn build(key: u64, agent: Agent, source: &[(String, String)]) -> Self {
        let mut makers: Vec<Maker> = Vec::new();
        let mut models = Vec::with_capacity(source.len());
        // Providers list their models in the order they recommend them.
        for (id, name) in source {
            let (route_name, rest) = match name.split_once(" / ") {
                Some((route, rest)) => (Some(route), rest),
                None => (None, name.as_str()),
            };
            let maker_key = (agent == Agent::OpenCode).then(|| maker_of(id)).flatten();
            let maker = maker_key.map(|key| {
                makers.iter().position(|maker| maker.key == key).unwrap_or_else(|| {
                    makers.push(Maker { name: maker_name(&key).into(), key });
                    makers.len() - 1
                })
            });
            let maker_name = maker.map(|index| makers[index].name.to_string());
            // OpenRouter names its models "Anthropic: Claude …"; the section says that already.
            let short = match (&maker_name, rest.split_once(": ")) {
                (Some(maker), Some((prefix, short))) if prefix.eq_ignore_ascii_case(maker) => short,
                _ => rest,
            };
            let route = route_name
                .filter(|route| maker_name.as_deref().is_none_or(|maker| !route.eq_ignore_ascii_case(maker)))
                .map(|route| SharedString::from(route.to_owned()));
            let haystack = format!(
                "{id} {short} {} {}",
                maker_name.as_deref().unwrap_or_default(),
                route.as_deref().unwrap_or_default()
            )
            .to_lowercase();
            models.push(Entry { id: id.clone(), name: short.to_owned().into(), maker, route, haystack });
        }
        Self { key, models, makers }
    }

    /// The rows to show: sections by maker while browsing, a flat list of
    /// matches while searching, so a match is never folded away.
    fn rows(&self, query: &str) -> Vec<Row> {
        let query = query.to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();
        if !terms.is_empty() {
            return (0..self.models.len())
                .filter(|&index| terms.iter().all(|term| self.models[index].haystack.contains(term)))
                .map(Row::Model)
                .collect();
        }
        let mut rows: Vec<Row> = (0..self.models.len())
            .filter(|&index| self.models[index].maker.is_none())
            .map(Row::Model)
            .collect();
        if self.makers.len() < 2 {
            rows.extend((0..self.models.len()).filter(|&index| self.models[index].maker.is_some()).map(Row::Model));
            return rows;
        }
        // Sections follow the catalog, so the provider's first pick leads.
        for maker in 0..self.makers.len() {
            rows.push(Row::Header(maker));
            rows.extend((0..self.models.len()).filter(|&index| self.models[index].maker == Some(maker)).map(Row::Model));
        }
        rows
    }
}

/// Who made a model, from its OpenCode id: `openrouter/anthropic/claude-…`
/// names the maker second; `anthropic/claude-…` first, unless the first part
/// is a service reselling other makers' models.
fn maker_of(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split('/').collect();
    match parts.as_slice() {
        [_, maker, _, ..] => Some(maker.to_lowercase()),
        [service, model] => {
            let service = service.to_lowercase();
            if KNOWN_MAKERS.contains(&service.as_str()) {
                Some(service)
            } else {
                Some(maker_from_model(model).map_or(service, str::to_owned))
            }
        }
        _ => None,
    }
}

const KNOWN_MAKERS: &[&str] = &[
    "anthropic", "openai", "google", "xai", "x-ai", "deepseek", "mistral", "mistralai", "meta",
    "meta-llama", "qwen", "moonshotai", "z-ai", "zai", "zhipuai", "cohere", "amazon", "microsoft",
    "nvidia", "minimax", "perplexity",
];

fn maker_from_model(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| model.starts_with(prefix));
    Some(if starts(&["claude"]) {
        "anthropic"
    } else if starts(&["gpt", "o1", "o3", "o4", "codex"]) {
        "openai"
    } else if starts(&["gemini", "gemma"]) {
        "google"
    } else if starts(&["grok"]) {
        "xai"
    } else if starts(&["deepseek"]) {
        "deepseek"
    } else if starts(&["qwen"]) {
        "qwen"
    } else if starts(&["kimi"]) {
        "moonshotai"
    } else if starts(&["glm"]) {
        "z-ai"
    } else if starts(&["llama"]) {
        "meta"
    } else if starts(&["mistral", "codestral", "devstral", "magistral"]) {
        "mistral"
    } else if starts(&["minimax"]) {
        "minimax"
    } else if starts(&["nemotron"]) {
        "nvidia"
    } else if starts(&["command"]) {
        "cohere"
    } else if starts(&["sonar"]) {
        "perplexity"
    } else if starts(&["phi-"]) {
        "microsoft"
    } else if starts(&["nova-"]) {
        "amazon"
    } else {
        return None;
    })
}

fn maker_name(key: &str) -> String {
    match key {
        "anthropic" => "Anthropic".into(),
        "openai" => "OpenAI".into(),
        "google" => "Google".into(),
        "xai" | "x-ai" => "xAI".into(),
        "deepseek" => "DeepSeek".into(),
        "mistral" | "mistralai" => "Mistral".into(),
        "meta" | "meta-llama" => "Meta".into(),
        "qwen" => "Qwen".into(),
        "moonshotai" => "Moonshot AI".into(),
        "z-ai" | "zai" | "zhipuai" => "Z.ai".into(),
        "minimax" => "MiniMax".into(),
        "nvidia" => "NVIDIA".into(),
        "opencode" => "OpenCode".into(),
        "openrouter" => "OpenRouter".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
        }
    }
}

/// Why a provider cannot be picked.
fn missing_label(agent: Agent) -> &'static str {
    match agent {
        Agent::Acp(id) if kiln_core::acp::get(id).is_none() => "Removed",
        Agent::Acp(_) => "Turned off",
        _ => "Not installed",
    }
}

fn discovers_models(agent: Agent) -> bool {
    matches!(agent, Agent::OpenCode | Agent::Antigravity)
}

impl Workspace {
    /// Models discovered out-of-band for a provider whose catalog is not hardcoded.
    pub(crate) fn discovered_models(&self, agent: Agent) -> Option<&Result<Vec<ModelChoice>, String>> {
        match agent {
            Agent::OpenCode => self.opencode_models.as_ref(),
            Agent::Antigravity => self.antigravity_models.as_ref(),
            Agent::Claude => self.claude_models.as_ref(),
            Agent::Codex => self.codex_models.as_ref(),
            // An ACP agent lists its models in a session; see `model_source`.
            Agent::Acp(_) => None,
        }
    }

    /// The models an ACP agent listed in its most recent thread, so the picker
    /// offers them before this thread's first turn. Kiln does not start a
    /// session only to ask.
    fn acp_models(&self, agent: Agent) -> Option<&Vec<ModelChoice>> {
        self.store.threads()
            .filter(|thread| thread.agent == agent && !thread.choices.is_empty())
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| &thread.choices)
    }

    /// Read a dynamic provider's models for the picker, once.
    pub(crate) fn load_provider_models(&mut self, agent: Agent, cx: &mut Context<Self>) {
        if cfg!(feature = "preview") || self.provider_missing(agent) {
            return;
        }
        match agent {
            Agent::OpenCode => {
                if self.opencode_models_load.is_some() || matches!(self.opencode_models, Some(Ok(_))) {
                    return;
                }
                self.opencode_models_load = Some(cx.spawn(async move |this, cx| {
                    let models = blocking::unblock(kiln_agent::opencode::models).await;
                    let _ = this.update(cx, |this, cx| {
                        this.opencode_models = Some(models);
                        this.opencode_models_load = None;
                        this.model_reveal.set(true);
                        cx.notify();
                    });
                }));
            }
            Agent::Antigravity => {
                if self.antigravity_models_load.is_some() || matches!(self.antigravity_models, Some(Ok(_))) {
                    return;
                }
                self.antigravity_models_load = Some(cx.spawn(async move |this, cx| {
                    let models = blocking::unblock(kiln_agent::antigravity::models).await;
                    let _ = this.update(cx, |this, cx| {
                        this.antigravity_models = Some(models);
                        this.antigravity_models_load = None;
                        this.model_reveal.set(true);
                        cx.notify();
                    });
                }));
            }
            Agent::Claude => {
                if self.claude_models_load.is_some() || matches!(self.claude_models, Some(Ok(_))) {
                    return;
                }
                self.claude_models_load = Some(cx.spawn(async move |this, cx| {
                    let models = blocking::unblock(kiln_agent::models::claude).await;
                    let _ = this.update(cx, |this, cx| {
                        this.claude_models = Some(models);
                        this.claude_models_load = None;
                        cx.notify();
                    });
                }));
            }
            Agent::Acp(_) => {}
            Agent::Codex => {
                if self.codex_models_load.is_some() || matches!(self.codex_models, Some(Ok(_))) {
                    return;
                }
                self.codex_models_load = Some(cx.spawn(async move |this, cx| {
                    let models = blocking::unblock(kiln_agent::models::codex).await;
                    let _ = this.update(cx, |this, cx| {
                        this.codex_models = Some(models);
                        this.codex_models_load = None;
                        cx.notify();
                    });
                }));
            }
        }
    }

    /// The model menu just opened: start a fresh search on the chosen model.
    pub(super) fn model_menu_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_column = None;
        self.option_menu = None;
        self.model_search.update(cx, |input, cx| input.clear(cx));
        self.model_highlight.set(FIRST_MATCH);
        self.model_reveal.set(true);
        window.focus(&self.model_search.focus_handle(cx), cx);
    }

    fn set_model(&mut self, id: u64, agent: Agent, model: &str, cx: &mut Context<Self>) {
        if self.provider_missing(agent) {
            return;
        }
        let choices = match self.discovered_models(agent) {
            Some(Ok(choices)) => choices.clone(),
            _ => Vec::new(),
        };
        if let Some(target) = self.store.choose_model_from(id, agent, model, &choices, now()) {
            self.select(Some(target), cx);
        }
        cx.notify();
    }

    fn picker_agent(&self, thread: &Thread) -> Agent {
        match self.menu {
            Some(Menu::Model { agent }) => agent,
            _ => thread.agent,
        }
    }

    /// The commit message model the Settings picker shows as chosen for `agent`.
    fn commit_model_selected(&self, agent: Agent) -> Option<String> {
        self.store.settings.commit_model.as_ref()
            .filter(|chosen| chosen.agent == agent)
            .map(|chosen| chosen.model.clone())
    }

    /// The agent's models as (id, name), preferring what it advertised at runtime.
    fn model_source(&self, thread: Option<&Thread>, agent: Agent) -> Option<Vec<(String, String)>> {
        let advertised = if let Some(thread) = thread.filter(|thread| agent == thread.agent && !thread.choices.is_empty()) {
            Some(&thread.choices)
        } else if discovers_models(agent) {
            match self.discovered_models(agent) {
                Some(Ok(models)) => Some(models),
                _ => return None,
            }
        } else if let Some(Ok(models)) = self.discovered_models(agent) {
            // Claude Code and Codex list their own models; the built-in list is the fallback.
            Some(models)
        } else if let Agent::Acp(_) = agent {
            self.acp_models(agent)
        } else {
            None
        };
        Some(match advertised {
            Some(choices) => choices.iter().map(|choice| (choice.id.clone(), choice.name.clone())).collect(),
            None => agent.models().iter().map(|model| (model.id.to_owned(), model.name.to_owned())).collect(),
        })
    }

    fn model_catalog(&self, thread: Option<&Thread>, agent: Agent) -> Option<Rc<Catalog>> {
        let source = self.model_source(thread, agent)?;
        let mut hasher = DefaultHasher::new();
        agent.hash(&mut hasher);
        source.hash(&mut hasher);
        let key = hasher.finish();
        let mut cache = self.model_catalog.borrow_mut();
        if let Some(catalog) = cache.as_ref().filter(|catalog| catalog.key == key) {
            return Some(catalog.clone());
        }
        let catalog = Rc::new(Catalog::build(key, agent, &source));
        *cache = Some(catalog.clone());
        Some(catalog)
    }

    /// The highlighted row, resolved to a model row that exists.
    fn model_highlighted(&self, rows: &[Row], catalog: &Catalog, selected: Option<&str>, searching: bool) -> Option<usize> {
        let current = self.model_highlight.get();
        if current < rows.len() && matches!(rows[current], Row::Model(_)) {
            return Some(current);
        }
        let chosen = (current == FIRST_MATCH && !searching)
            .then(|| rows.iter().position(|row| matches!(row, Row::Model(index) if Some(catalog.models[*index].id.as_str()) == selected)))
            .flatten();
        chosen.or_else(|| rows.iter().position(|row| matches!(row, Row::Model(_))))
    }

    /// The open picker's rows: the thread it changes (none for the commit
    /// message model), its provider, the chosen model and the catalog.
    #[allow(clippy::type_complexity)]
    fn model_rows(&self, cx: &Context<Self>) -> Option<(Option<u64>, Agent, Option<String>, Rc<Catalog>, Vec<Row>)> {
        let thread = self.selected.and_then(|id| self.store.thread(id));
        let (target, agent, selected) = match self.menu {
            Some(Menu::CommitModel { agent }) => (None, agent, self.commit_model_selected(agent)),
            _ => {
                let thread = thread?;
                let agent = self.picker_agent(thread);
                let selected = (agent == thread.agent).then(|| thread.display_model().to_owned());
                (Some(thread.id), agent, selected)
            }
        };
        let catalog = self.model_catalog(thread, agent)?;
        let rows = catalog.rows(self.model_search.read(cx).text());
        Some((target, agent, selected, catalog, rows))
    }

    pub(super) fn move_model_highlight(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some((_, _, selected, catalog, rows)) = self.model_rows(cx) else { return };
        let searching = !self.model_search.read(cx).text().trim().is_empty();
        let Some(start) = self.model_highlighted(&rows, &catalog, selected.as_deref(), searching) else { return };
        let mut index = start as isize;
        loop {
            index += step;
            if index < 0 || index as usize >= rows.len() {
                return;
            }
            if matches!(rows[index as usize], Row::Model(_)) {
                break;
            }
        }
        self.model_highlight.set(index as usize);
        self.model_scroll.scroll_to_item(index as usize, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Choose the highlighted model, as Enter in the search field does.
    pub(super) fn choose_highlighted_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((target, agent, selected, catalog, rows)) = self.model_rows(cx) else { return };
        let Some(Row::Model(index)) = self.model_highlighted(&rows, &catalog, selected.as_deref(), !self.model_search.read(cx).text().trim().is_empty()).map(|row| rows[row]) else {
            return;
        };
        let model = catalog.models[index].id.clone();
        self.choose_model_row(target, agent, &model, window, cx);
    }

    /// Give the thread the model, or with no thread make it the commit message model.
    fn choose_model_row(&mut self, target: Option<u64>, agent: Agent, model: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match target {
            Some(thread) => {
                self.set_model(thread, agent, model, cx);
                window.focus(&self.input.focus_handle(cx), cx);
            }
            None => {
                self.store.settings.commit_model = Some(AgentModel { agent, model: model.to_owned() });
                self.save();
                self.focus_settings(window, cx);
                cx.notify();
            }
        }
    }

    /// Open the model picker that chooses the commit message model.
    pub(crate) fn open_commit_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.menu, Some(Menu::CommitModel { .. })) {
            self.menu = None;
            self.focus_settings(window, cx);
            return cx.notify();
        }
        let agent = self.store.settings.commit_model.as_ref().map(|chosen| chosen.agent)
            .or_else(|| self.selected.and_then(|id| self.store.thread(id)).map(|thread| thread.agent))
            .unwrap_or_default();
        self.toggle_menu(Menu::CommitModel { agent }, cx);
        self.model_menu_opened(window, cx);
    }

    fn switch_picker_agent(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = Some(match self.menu {
            Some(Menu::CommitModel { .. }) => Menu::CommitModel { agent },
            _ => Menu::Model { agent },
        });
        self.reset_model_scroll();
        self.model_highlight.set(FIRST_MATCH);
        self.model_reveal.set(true);
        self.load_provider_models(agent, cx);
        window.focus(&self.model_search.focus_handle(cx), cx);
        cx.notify();
    }

    fn thread_model_name(&self, thread: &Thread) -> String {
        let model = thread.display_model();
        if thread.choices.is_empty() {
            if let Some(Ok(choices)) = self.discovered_models(thread.agent) {
                if let Some(choice) = choices.iter().find(|choice| choice.id == model) {
                    return choice.name.clone();
                }
            }
        }
        thread.model_name().to_owned()
    }

    /// Compact picker in the composer footer; the choice applies from the next turn.
    pub(super) fn model_picker(&self, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let agent = self.picker_agent(thread);
        let state = Menu::Model { agent };
        let button = self.footer_button("model-picker", state, cx)
            .tooltip(crate::tooltip::tip(format!("Model · {}", crate::commands::hint("shift-m")), theme))
            .child(agent_icon(thread.agent, 13., theme.text))
            .child(div().font_weight(FontWeight::MEDIUM).child(self.thread_model_name(thread)))
            .when_some(super::model_column::reasoning_word(thread), |d, word| {
                d.child(div().max_w(px(96.)).truncate().text_color(theme.muted).child(word))
            });
        if self.menu != Some(state) {
            return self.footer_picker(button, None, window, cx);
        }
        let selected = (agent == thread.agent).then(|| thread.display_model().to_owned());
        let menu = self.model_menu(Some(thread), true, agent, selected, window, cx);
        self.footer_picker(button, Some(menu), window, cx)
    }

    /// The picker's menu: search, providers, and the chosen provider's models.
    /// For a thread it changes that thread's model; otherwise it chooses the
    /// commit message model, and `thread` only lends the models it advertised.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn model_menu(
        &self,
        thread: Option<&Thread>,
        for_thread: bool,
        agent: Agent,
        selected: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let catalog = self.model_catalog(thread, agent);
        let rows = Rc::new(catalog.as_ref().map(|catalog| catalog.rows(self.model_search.read(cx).text())).unwrap_or_default());
        let highlight = catalog.as_ref().and_then(|catalog| self.model_highlighted(&rows, catalog, selected.as_deref(), !self.model_search.read(cx).text().trim().is_empty()));
        if self.model_reveal.take() {
            if let Some(row) = highlight {
                self.model_scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        let missing = self.provider_missing(agent);
        let loading = discovers_models(agent) && catalog.is_none() && self.discovered_models(agent).is_none();
        let error = (discovers_models(agent) && catalog.is_none())
            .then(|| self.discovered_models(agent).and_then(|models| models.as_ref().err()).cloned())
            .flatten();
        let count = catalog.as_ref().map_or(0, |catalog| {
            match catalog.models.as_slice() {
                [model] if agent.follows_agent_model() && model.id == agent.default_model() => 0,
                models => models.len(),
            }
        });
        let list_height = (window.viewport_size().height - px(220.)).clamp(px(140.), px(300.));

        let search = div().flex().items_center().gap_2().h(px(40.)).px_3().flex_shrink_0()
            .border_b_1().border_color(theme.border)
            .child(assets::icon(assets::Icon::Search, 14.).text_color(theme.muted))
            .child(div().flex_1().min_w_0().text_sm().key_context("ModelPicker").child(self.model_search.clone()))
            .when(count > 0, |d| d.child(div().text_xs().text_color(theme.muted).child(format!("{count} models"))));

        let rail = div().flex().flex_col().gap_0p5().w(px(RAIL_WIDTH)).flex_shrink_0().p_1()
            .border_r_1().border_color(theme.border)
            .children(Agent::available().into_iter().chain(Some(agent).filter(|agent| matches!(agent, Agent::Acp(_)) && !Agent::available().contains(agent))).map(|provider| {
                let missing = self.provider_missing(provider);
                let unavailable = for_thread && thread.is_some_and(|thread| thread.status == Status::Running && provider != thread.agent);
                let count = if missing {
                    missing_label(provider).to_owned()
                } else if let Some(thread) = thread.filter(|thread| provider == thread.agent && !thread.choices.is_empty()) {
                    thread.choices.len().to_string()
                } else if discovers_models(provider) {
                    match self.discovered_models(provider) {
                        Some(Ok(models)) => models.len().to_string(),
                        _ => String::new(),
                    }
                } else {
                    provider.models().len().to_string()
                };
                div().id(SharedString::from(format!("model-provider-{}", provider.label())))
                    .flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().text_sm()
                    .cursor_pointer().hover(|h| h.bg(theme.hover))
                    .when(provider == agent, |d| d.bg(theme.selected).font_weight(FontWeight::MEDIUM))
                    .when(unavailable || missing, |d| d.opacity(0.45))
                    .child(agent_icon(provider, 14., theme.text))
                    .child(div().flex_1().min_w_0().truncate().child(provider.name()))
                    .child(div().text_xs().text_color(theme.muted).child(count))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if missing {
                            this.menu = None;
                            this.open_providers(window, cx);
                        } else if !unavailable && provider != agent {
                            this.switch_picker_agent(provider, window, cx);
                        }
                    }))
            }));

        let notice = |text: String, color| div().px_3().py_2().text_xs().text_color(color).child(text);
        let list: AnyElement = if missing {
            notice(format!("{} is {}, so its models can't be chosen.", agent.name(), missing_label(agent).to_lowercase()), theme.muted).into_any_element()
        } else if loading {
            notice("Loading models…".into(), theme.muted).into_any_element()
        } else if let Some(error) = error {
            notice(format!("Could not load models: {error}"), theme.warn).into_any_element()
        } else if rows.is_empty() {
            notice("No matching models".into(), theme.muted).into_any_element()
        } else {
            let catalog = catalog.clone().expect("rows come from a catalog");
            let target = thread.filter(|_| for_thread).map(|thread| thread.id);
            let row_count = rows.len();
            let list_rows = rows.clone();
            let overflows = px(MENU_ROW_HEIGHT * row_count as f32) > list_height;
            let list = uniform_list("model-list", row_count, cx.processor(move |this, range: Range<usize>, _, cx| {
                range.map(|row| this.model_list_row(&catalog, list_rows[row], row, highlight, selected.as_deref(), target, agent, cx))
                    .collect::<Vec<_>>()
            }))
            .track_scroll(&self.model_scroll)
            .size_full()
            .p_1()
            .when(overflows, |d| d.pr(px(SCROLLBAR_GUTTER)));
            div().relative().size_full().child(list)
                .when(overflows, |d| d.child(self.model_scrollbar()))
                .into_any_element()
        };

        let switching = thread.filter(|thread| for_thread && !missing && agent != thread.agent && !thread.can_change_agent());
        let hint_id = catalog.as_ref().zip(highlight).and_then(|(catalog, row)| match rows.get(row) {
            Some(Row::Model(index)) => {
                let id = &catalog.models[*index].id;
                (!agent.follows_agent_model() || id != agent.default_model()).then(|| id.clone())
            }
            _ => None,
        });
        let column = thread.filter(|thread| for_thread && thread.agent == agent).and_then(|thread| self.model_column(thread, cx));
        let footer = div().flex().items_center().gap_3().h(px(30.)).px_3().flex_shrink_0()
            .border_t_1().border_color(theme.border).text_xs().text_color(theme.muted)
            .child("↑↓ move")
            .child("Enter choose")
            .when(column.is_some(), |d| d.child(if self.model_column.is_some() { "Tab models" } else { "Tab options" }))
            .child("Esc close")
            .child(div().flex_1())
            .when_some(switching, |d, thread| d.child(div().text_color(theme.warn).child(if thread.status == Status::Running {
                "Switch providers after this turn".to_owned()
            } else {
                format!("Continues this thread in {}", agent.name())
            })))
            .when(switching.is_none(), |d| d.when_some(hint_id, |d, id| {
                d.child(div().max_w(px(260.)).truncate().font_family("monospace").child(id))
            }));

        let width = PICKER_WIDTH + if column.is_some() { super::model_column::COLUMN_WIDTH } else { 0. };
        self.menu_surface("model-menu").w(px(width)).p_0().overflow_hidden()
            .key_context("ModelPicker")
            .on_action(cx.listener(|this, _: &PaletteUp, _, cx| if !this.move_in_model_column(-1, cx) { this.move_model_highlight(-1, cx) }))
            .on_action(cx.listener(|this, _: &PaletteDown, _, cx| if !this.move_in_model_column(1, cx) { this.move_model_highlight(1, cx) }))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                let plain = ev.keystroke.modifiers == Default::default();
                match ev.keystroke.key.as_str() {
                    "tab" if plain && !ev.is_held && this.toggle_model_column(cx) => cx.stop_propagation(),
                    "escape" if !ev.is_held && this.close_option_menu(cx) => cx.stop_propagation(),
                    _ => {}
                }
            }))
            .child(search)
            .child(div().flex().h(list_height)
                .child(rail).child(div().flex_1().min_w_0().h_full().child(list))
                .children(column))
            .child(footer)
    }

    #[allow(clippy::too_many_arguments)]
    fn model_list_row(
        &self,
        catalog: &Catalog,
        row: Row,
        index: usize,
        highlight: Option<usize>,
        selected: Option<&str>,
        thread: Option<u64>,
        agent: Agent,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let base = div().id(("model-row", index)).flex().items_center().gap_2().w_full().h(px(MENU_ROW_HEIGHT)).px_2();
        let model = match row {
            Row::Header(maker) => {
                return base.pt_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted)
                    .child(catalog.makers[maker].name.to_uppercase())
                    .into_any_element();
            }
            Row::Model(model) => &catalog.models[model],
        };
        let active = Some(model.id.as_str()) == selected;
        let maker = model.maker.map(|maker| catalog.makers[maker].key.as_str());
        let id = model.id.clone();
        base.rounded_md().text_sm().cursor_pointer()
            .when(highlight == Some(index) && !active, |d| d.bg(theme.hover))
            .when(active, |d| d.bg(theme.selected).font_weight(FontWeight::MEDIUM))
            .hover(|h| h.bg(theme.hover))
            .child(maker_icon(maker, model.maker.map(|maker| &catalog.makers[maker].name), agent, theme.text))
            .child(div().flex_1().min_w_0().truncate().child(model.name.clone()))
            .when_some(model.route.clone(), |d, route| {
                d.child(div().flex_shrink_0().px_1p5().rounded_sm().bg(theme.fill).text_xs().text_color(theme.muted).child(route))
            })
            .child(div().w(px(12.)).flex_shrink_0().text_xs().text_color(theme.accent).child(if active { "✓" } else { "" }))
            .on_click(cx.listener(move |this, _, window, cx| this.choose_model_row(thread, agent, &id, window, cx)))
            .into_any_element()
    }

    pub(super) fn reset_model_scroll(&self) {
        self.model_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
        self.model_scroll_grab.set(None);
    }

    fn model_scrollbar(&self) -> impl IntoElement {
        let scroll = self.model_scroll.0.borrow().base_handle.clone();
        let grab = self.model_scroll_grab.clone();
        let theme = self.theme;
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let max_offset = scroll.max_offset().y;
                if max_offset <= px(0.) {
                    return;
                }
                let track_height = bounds.size.height - px(8.);
                let thumb_height = (track_height * (bounds.size.height / (bounds.size.height + max_offset)))
                    .clamp(px(16.), track_height);
                let travel = track_height - thumb_height;
                let track_top = bounds.top() + px(4.);
                let thumb_top = track_top + travel * (-scroll.offset().y / max_offset);
                let track_left = bounds.left() + px(4.);
                let paint_bar = |top, height, color, window: &mut Window| {
                    let mut bar = fill(Bounds::new(point(track_left, top), size(px(3.), height)), color);
                    bar.corner_radii = px(1.5).into();
                    window.paint_quad(bar);
                };
                paint_bar(thumb_top, thumb_height, theme.muted.alpha(0.56), window);

                let scroll_to = move |y: Pixels, anchor: Pixels, window: &mut Window| {
                    let progress = ((y - track_top - anchor) / travel).clamp(0., 1.);
                    scroll.set_offset(point(px(0.), -max_offset * progress));
                    window.refresh();
                };
                let drag_scroll = scroll_to.clone();
                let start_grab = grab.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let within_thumb = event.position.y - thumb_top;
                    let anchor = if (px(0.)..=thumb_height).contains(&within_thumb) {
                        within_thumb
                    } else {
                        thumb_height / 2.
                    };
                    start_grab.set(Some(anchor));
                    scroll_to(event.position.y, anchor, window);
                    cx.stop_propagation();
                });
                let moving_grab = grab.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && event.dragging() {
                        if let Some(anchor) = moving_grab.get() {
                            drag_scroll(event.position.y, anchor, window);
                            cx.stop_propagation();
                        }
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        grab.set(None);
                    }
                });
            },
        )
        .absolute().top_0().right_0().bottom_0().w(px(SCROLLBAR_GUTTER))
    }
}

/// A model's mark: its maker's logo where Kiln ships one, otherwise a lettered tile.
fn maker_icon(maker: Option<&str>, name: Option<&SharedString>, agent: Agent, foreground: gpui::Rgba) -> AnyElement {
    const SIZE: f32 = 14.;
    let logo = |path: &'static str| svg().path(path).flex_shrink_0().size(px(SIZE));
    match maker {
        None => agent_icon(agent, SIZE, foreground),
        Some("anthropic") => logo(assets::CLAUDE).text_color(rgb(0xd97757)).into_any_element(),
        Some("openai") => logo(assets::OPENAI).text_color(foreground).into_any_element(),
        Some("opencode") => logo(assets::OPENCODE).text_color(foreground).into_any_element(),
        Some("google") => assets::gemini_icon(SIZE).into_any_element(),
        Some(key) => match assets::maker_logo(key) {
            Some(path) => logo(path).text_color(foreground).into_any_element(),
            None => {
            const TILES: [u32; 8] = [0x7aa2f7, 0x9d7cd8, 0x5fb3a1, 0xe0af68, 0xf7768e, 0x73daca, 0xbb9af7, 0xc0caf5];
            let mut hasher = DefaultHasher::new();
            key.hash(&mut hasher);
            let tile = TILES[(hasher.finish() % TILES.len() as u64) as usize];
            let letter = name.and_then(|name| name.chars().next()).unwrap_or('?').to_uppercase().to_string();
            div().flex_shrink_0().size(px(SIZE)).rounded(px(4.)).bg(rgb(tile))
                .flex().items_center().justify_center()
                .text_size(px(9.)).font_weight(FontWeight::BOLD).text_color(rgb(0x1c1a18))
                .child(letter)
                .into_any_element()
            }
        },
    }
}

use super::sidebar::now;

#[cfg(test)]
mod tests {
    use super::*;

    fn source(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
    }

    #[test]
    fn makers_come_from_the_model_not_the_service() {
        assert_eq!(maker_of("openrouter/anthropic/claude-sonnet-4.5").as_deref(), Some("anthropic"));
        assert_eq!(maker_of("anthropic/claude-sonnet-4-5").as_deref(), Some("anthropic"));
        assert_eq!(maker_of("opencode/gpt-5").as_deref(), Some("openai"));
        assert_eq!(maker_of("opencode/big-pickle").as_deref(), Some("opencode"));
        assert_eq!(maker_of("default"), None);
        assert_eq!(maker_of("opencode/minimax-m2").as_deref(), Some("minimax"));
    }

    #[test]
    fn every_known_maker_has_a_mark() {
        for maker in KNOWN_MAKERS {
            assert!(matches!(*maker, "anthropic" | "openai") || assets::maker_logo(maker).is_some(), "{maker}");
        }
    }

    #[test]
    fn models_keep_the_providers_order() {
        for agent in [Agent::Claude, Agent::Codex] {
            let data: Vec<_> = agent.models().iter().map(|model| (model.id.into(), model.name.into())).collect();
            let catalog = Catalog::build(0, agent, &data);
            let ids: Vec<_> = catalog.models.iter().map(|model| model.id.as_str()).collect();
            let expected: Vec<_> = agent.models().iter().map(|model| model.id).collect();
            assert_eq!(ids, expected);
        }
        let catalog = Catalog::build(0, Agent::Antigravity, &source(&[
            ("gemini-4-neon", "Gemini 4 Neon"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
            ("gemini-4-carbon", "Gemini 4 Carbon"),
        ]));
        let ids: Vec<_> = catalog.models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["gemini-4-neon", "claude-opus-5-5", "gemini-4-carbon"]);
    }

    #[test]
    fn routed_sections_follow_the_catalog() {
        let catalog = Catalog::build(0, Agent::OpenCode, &source(&[
            ("openai/gpt-6.3-astra", "OpenAI / GPT-6.3 Astra"),
            ("anthropic/claude-opus-5-5", "Anthropic / Claude Opus 5.5"),
            ("openrouter/openai/gpt-6.2-sol", "OpenRouter / GPT-6.2 Sol"),
        ]));
        let ids: Vec<_> = catalog.models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["openai/gpt-6.3-astra", "anthropic/claude-opus-5-5", "openrouter/openai/gpt-6.2-sol"]);
        assert_eq!(catalog.rows(""), [Row::Header(0), Row::Model(0), Row::Model(2), Row::Header(1), Row::Model(1)]);
    }

    #[test]
    fn browsing_groups_by_maker_and_searching_is_flat() {
        let catalog = Catalog::build(0, Agent::OpenCode, &source(&[
            ("default", "OpenCode default"),
            ("anthropic/claude-opus-4-5", "Anthropic / Claude Opus 4.5"),
            ("openrouter/anthropic/claude-sonnet-4.5", "OpenRouter / Anthropic: Claude Sonnet 4.5"),
            ("openrouter/deepseek/deepseek-v3", "OpenRouter / DeepSeek: DeepSeek V3"),
        ]));
        let rows = catalog.rows("");
        assert_eq!(rows.len(), 6);
        assert!(matches!(rows[0], Row::Model(0)));
        assert!(matches!(rows[1], Row::Header(_)));
        let routed = &catalog.models[2];
        assert_eq!(routed.name.as_ref(), "Claude Sonnet 4.5");
        assert_eq!(routed.route.as_deref(), Some("OpenRouter"));
        assert_eq!(catalog.models[1].route, None);
        assert_eq!(catalog.rows("sonnet openrouter"), vec![Row::Model(2)]);
        assert_eq!(catalog.rows("deepseek/deepseek-v3"), vec![Row::Model(3)]);
    }
}
