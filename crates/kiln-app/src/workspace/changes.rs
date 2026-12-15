use super::*;
use gpui::{AnyElement, App};
use crate::tooltip::tip;
use assets::Icon;
use gpui::Anchor;
use kiln_agent::changes::{self as git, BranchStatus, CheckoutStatus, Comparison, FileChange};

mod handoff;
mod pull_request;
use handoff::Handoff;

pub(super) struct Changes {
    pub root: Option<PathBuf>,
    repository: Option<bool>,
    initializing: bool,
    init_task: Task<()>,
    comparison: Comparison,
    pub status: BranchStatus,
    checkout: Option<CheckoutStatus>,
    handoff: Handoff,
    pull_requests: pull_request::Watch,
    fetching: bool,
    fetched: Option<std::time::Instant>,
    fetch_task: Task<()>,
    files: Vec<FileChange>,
    review_files: Vec<FileChange>,
    viewed: HashMap<String, u64>,
    find_open: bool,
    matches: Vec<(usize, usize)>,
    current_match: Option<usize>,
    /// The file whose diff `lines` shows.
    selected: usize,
    rows: Vec<Vec<DiffLine>>,
    counts: Vec<(usize, usize)>,
    error: Option<String>,
    loading: bool,
    load: Task<()>,
    lines: ListState,
    file_list: ListState,
}

impl Changes {
    pub fn new() -> Self {
        Self {
            root: None,
            repository: None,
            initializing: false,
            init_task: Task::ready(()),
            comparison: Comparison::WorkingTree,
            status: BranchStatus::default(),
            checkout: None,
            handoff: Handoff::default(),
            pull_requests: pull_request::Watch::default(),
            fetching: false,
            fetched: None,
            fetch_task: Task::ready(()),
            files: vec![],
            review_files: vec![],
            viewed: HashMap::new(),
            find_open: false,
            matches: Vec::new(),
            current_match: None,
            selected: 0,
            rows: vec![],
            counts: vec![],
            error: None,
            loading: false,
            load: Task::ready(()),
            lines: ListState::new(0, ListAlignment::Top, px(100.)),
            file_list: ListState::new(0, ListAlignment::Top, px(100.)),
        }
    }
}

impl Changes {
    fn set_root(&mut self, root: Option<PathBuf>) {
        if self.root != root {
            self.init_task = Task::ready(());
            self.initializing = false;
            self.load = Task::ready(());
            self.fetch_task = Task::ready(());
            self.fetching = false;
            self.loading = false;
            self.repository = None;
            self.comparison = Comparison::WorkingTree;
            self.status = BranchStatus::default();
            self.checkout = None;
            self.handoff.clear();
            self.fetched = None;
            self.files.clear();
            self.review_files.clear();
            self.viewed.clear();
            self.find_open = false;
            self.matches.clear();
            self.current_match = None;
            self.file_list.reset(0);
            self.rows.clear();
            self.counts.clear();
            self.selected = 0;
            self.lines.reset(0);
        }
        self.root = root;
        self.error = None;
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Lines added and removed across the working tree.
    pub fn totals(&self) -> (usize, usize) {
        self.counts.iter().fold((0, 0), |(a, r), (fa, fr)| (a + fa, r + fr))
    }
}

impl Workspace {
    #[cfg(feature = "preview")]
    pub(super) fn preview_changes(&mut self, split: bool, wide: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let id = self.selected.ok_or("changes needs a conversation scene")?;
        self.store.settings.diff.split = split;
        self.panel_width = if wide { 630. } else { 350. };
        let state = &mut self.changes;
        state.repository = Some(true);
        state.checkout = Some(CheckoutStatus {
            branch: Some("review/keyboard-shortcuts".into()),
            head: None,
            dirty: true,
            busy: false,
        });
        state.files = vec![
            FileChange {
                path: "src/shortcuts.rs".into(),
                lines: "@@ -18,4 +18,6 @@ pub fn shortcuts() {
     let mut shortcuts = Vec::new();
-    shortcuts.push(Key::Escape);
+    shortcuts.push(Key::Enter);
+    shortcuts.push(Key::ArrowDown);
+    shortcuts.push(Key::ArrowUp);
     shortcuts
 }"
                    .lines().map(str::to_owned).collect(),
            },
            FileChange {
                path: "docs/keyboard.md".into(),
                lines: "new file mode 100644
@@ -0,0 +1,2 @@
+# Keyboard shortcuts
+Use the arrow keys to navigate."
                    .lines().map(str::to_owned).collect(),
            },
        ];
        state.review_files.clone_from(&state.files);
        state.rows = state.files.iter().map(diff_lines)
            .map(|lines| if split { split_rows(lines) } else { lines }).collect();
        state.counts = vec![(3, 1), (2, 0)];
        state.lines.reset(state.rows[0].len());
        state.file_list.reset(state.files.len());
        self.open_tab(id, Tab::Diff("src/shortcuts.rs".into()), cx);
        self.changes.loading = false;
        Ok(())
    }

    pub(super) fn reset_changes_selection(&mut self) {
        self.changes.handoff.clear();
        self.changes.find_open = false;
        self.changes.matches.clear();
        self.changes.current_match = None;
        self.changes.viewed.clear();
        if matches!(self.changes.comparison, Comparison::Turn(_)) {
            self.changes.comparison = Comparison::WorkingTree;
        }
    }

    pub(super) fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        let root = self.selected.and_then(|id| self.checkout_dir(id));
        self.changes.set_root(root.clone());
        if let Comparison::Turn(turn_id) = self.changes.comparison {
            if !self.selected.and_then(|id| self.store.thread(id))
                .is_some_and(|thread| thread.turn_changes.iter().any(|turn| turn.id == turn_id)) {
                self.changes.comparison = Comparison::WorkingTree;
            }
        }
        let Some(root) = root else { return };
        if self.changes.initializing { return; }
        self.changes.loading = true;
        let comparison = self.changes.comparison.clone();
        let diff_settings = self.store.settings.diff.clone();
        let selected_thread = self.selected;
        let turn = match comparison {
            Comparison::Turn(index) => self.selected.and_then(|id| self.store.thread(id))
                .and_then(|thread| thread.turn_changes.iter().find(|turn| turn.id == index)).cloned(),
            _ => None,
        };
        let read = cx
            .background_executor()
            .spawn(async move {
                let repository = kiln_agent::changes::is_work_tree(&root);
                let result = match &repository {
                    Ok(true) if matches!(comparison, Comparison::Turn(_)) => Ok(turn.as_ref().map_or_else(Vec::new, |turn| turn.files.clone())),
                    Ok(true) => kiln_agent::changes::compare(&root, &comparison),
                    Ok(false) => Ok(vec![]),
                    Err(error) => Err(std::io::Error::other(error.to_string())),
                }.and_then(|review_files| {
                    let filtered = diff_settings.hide_whitespace && matches!(repository, Ok(true)) && turn.is_none()
                        && !matches!(comparison, Comparison::Turn(_));
                    let files = if filtered {
                        git::compare_with_whitespace(&root, &comparison, true)?
                            .into_iter().filter(|file| !file.lines.is_empty()).collect()
                    } else {
                        review_files.clone()
                    };
                    let (files, rows): (Vec<_>, Vec<_>) = files.into_iter().filter_map(|file| {
                        let mut rows = diff_lines(&file);
                        if diff_settings.hide_whitespace && turn.is_some() {
                            rows = hide_turn_whitespace(rows);
                            if rows.is_empty() {
                                return None;
                            }
                        }
                        if diff_settings.split {
                            rows = split_rows(rows);
                        }
                        Some((file, rows))
                    }).unzip();
                    let counts: Vec<_> = rows.iter().map(|rows| {
                        rows.iter().fold((0, 0), |(a, r), l| {
                            (a + usize::from(l.kind == '+' || l.pair.is_some()), r + usize::from(l.kind == '-'))
                        })
                    }).collect();
                    Ok((files, review_files, rows, counts))
                });
                let status = if matches!(repository, Ok(true)) {
                    kiln_agent::changes::branch_status(&root).unwrap_or_default()
                } else {
                    BranchStatus::default()
                };
                let checkout = if matches!(repository, Ok(true)) {
                    git::checkout_status(&root).ok()
                } else {
                    None
                };
                (repository.ok(), result, status, checkout, root, comparison, diff_settings, turn.is_some_and(|turn| turn.truncated))
            });
        self.changes.load = cx.spawn(async move |this, cx| {
            let (repository, result, status, checkout, root, comparison, diff_settings, truncated) = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected != selected_thread { return; }
                let state = &mut this.changes;
                if state.root.as_ref() != Some(&root) || state.comparison != comparison
                    || this.store.settings.diff != diff_settings { return; }
                state.repository = repository;
                state.status = status;
                state.checkout = checkout;
                let selected = state.files.get(state.selected).map(|f| f.path.clone());
                match result {
                    Ok((files, review_files, rows, counts)) => {
                        state.selected = selected
                            .as_ref()
                            .and_then(|p| files.iter().position(|f| &f.path == p))
                            .unwrap_or(0);
                        state.rows = rows;
                        state.counts = counts;
                        state.files = files;
                        state.review_files = review_files;
                        state.error = truncated.then(|| "Turn changes reached the preview size limit.".into());
                    }
                    Err(error) => {
                        state.files.clear();
                        state.review_files.clear();
                        state.rows.clear();
                        state.counts.clear();
                        state.error = Some(error.to_string());
                    }
                }
                state.file_list.reset(state.files.len());
                state.loading = false;
                let lines = state.rows.get(state.selected).map_or(0, Vec::len);
                if state.lines.item_count() != lines {
                    state.lines.reset(lines);
                } else {
                    state.lines.remeasure_items(0..lines);
                }
                // Diffs of files that are no longer changed close.
                if let (Some(id), true) = (this.selected, this.changes.error.is_none()) {
                    let files = &this.changes.files;
                    if let Some(panel) = this.panels.get_mut(&id) {
                        panel.retain(|tab| match tab {
                            Tab::Diff(path) => files.iter().any(|f| &f.path == path),
                            _ => true,
                        });
                    }
                }
                this.sync_diff();
                this.update_diff_matches(cx);
                cx.notify();
            });
        });
    }

    fn initialize_git(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.changes;
        if state.repository != Some(false) || state.initializing || state.loading { return; }
        let Some(root) = state.root.clone() else { return; };
        state.initializing = true;
        state.error = None;
        let init_root = root.clone();
        let task = cx.background_executor().spawn(async move {
            kiln_agent::changes::initialize(&init_root).map(|()| project::branch(&init_root))
        });
        state.init_task = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.changes.root.as_ref() != Some(&root) { return; }
                this.changes.initializing = false;
                match result {
                    Ok(branch) => {
                        if let Some(branch) = branch { this.branches.insert(root, branch); }
                        this.refresh_changes(cx);
                    }
                    Err(error) => this.changes.error = Some(format!("Could not initialize Git: {error}")),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// The source of the shown changes, as the picker and thread details name it.
    pub(super) fn comparison_label(&self) -> &'static str {
        source_label(&self.changes.comparison)
    }

    /// The ref the shown changes are measured against, as the route shows it.
    fn base_name(&self) -> String {
        let status = &self.changes.status;
        let upstream = || status.upstream.clone().unwrap_or_else(|| "upstream".into());
        match &self.changes.comparison {
            Comparison::WorkingTree => "HEAD".into(),
            Comparison::Branch(Some(r)) | Comparison::Incoming(Some(r)) | Comparison::Outgoing(Some(r)) => short_ref(r).to_owned(),
            Comparison::Branch(None) => status.default_base.as_deref().map_or_else(|| "default branch".into(), |r| short_ref(r).to_owned()),
            Comparison::Incoming(None) | Comparison::Outgoing(None) => upstream(),
            Comparison::Turn(index) => self.selected.and_then(|id| self.store.thread(id))
                .and_then(|thread| thread.turn_changes.iter().find(|turn| turn.id == *index))
                .map_or_else(|| "Choose a turn".into(), |turn| turn.prompt.clone()),
            Comparison::Commit(hash) => {
                let subject = status.commits.iter().find(|(h, _)| h == hash).map_or("", |(_, s)| s.as_str());
                format!("{} {subject}", &hash[..7.min(hash.len())])
            }
        }
    }

    fn menu_row(&self, id: SharedString, icon: Icon, label: AnyElement, hint: Option<String>, active: bool) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        div().id(id).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().flex_shrink_0()
            .text_sm().text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
            .child(assets::icon(icon, 14.).text_color(theme.muted))
            .child(div().flex().flex_1().min_w_0().child(label))
            .when_some(hint, |d, hint| d.child(div().flex_shrink_0().text_xs().text_color(theme.muted).child(hint)))
            .child(div().w(px(14.)).flex_shrink_0().text_color(theme.muted).when(active, |d| d.child(assets::icon(Icon::Check, 13.))))
    }

    /// What to show: uncommitted, branch, incoming, outgoing or commit changes.
    fn source_menu(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let state = &self.changes;
        let status = &state.status;
        let current = std::mem::discriminant(&state.comparison);
        let mut sources = vec![(Comparison::WorkingTree, None)];
        if let Some(index) = self.selected.and_then(|id| self.store.thread(id))
            .and_then(|thread| thread.turn_changes.last().map(|turn| turn.id)) {
            sources.push((Comparison::Turn(index), None));
        }
        if status.default_base.is_some() {
            sources.push((Comparison::Branch(None), None));
        }
        if status.upstream.is_some() {
            sources.push((Comparison::Incoming(None), Some(format!("{} behind", status.behind))));
            sources.push((Comparison::Outgoing(None), Some(format!("{} ahead", status.ahead))));
        }
        if let Some((hash, _)) = status.commits.first() {
            sources.push((Comparison::Commit(hash.clone()), None));
        }
        let mut menu = self.menu_surface("comparison-menu").w(px(240.));
        for (i, (comparison, hint)) in sources.into_iter().enumerate() {
            let active = std::mem::discriminant(&comparison) == current;
            let label = div().child(source_label(&comparison)).into_any_element();
            menu = menu.child(self.menu_row(format!("compare-source-{i}").into(), comparison_icon(&comparison), label, hint, active)
                .on_click(cx.listener(move |this, _, _, cx| {
                    // Keep the chosen branch or commit when the kind does not change.
                    if std::mem::discriminant(&this.changes.comparison) == std::mem::discriminant(&comparison) {
                        this.menu = None;
                        cx.notify();
                    } else {
                        this.select_comparison(comparison.clone(), cx);
                    }
                })));
        }
        menu
    }

    /// Branches to compare against, or recent commits, filtered by the search field.
    fn base_menu(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let state = &self.changes;
        let query = self.comparison_input.read(cx).text().to_lowercase();
        let matches = |label: &str| query.is_empty() || label.to_lowercase().contains(&query);
        let mut rows = vec![];
        if let Comparison::Turn(selected) = &state.comparison {
            if let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) {
                for turn in thread.turn_changes.iter().rev().filter(|turn| matches(&turn.prompt)) {
                    let index = turn.id;
                    rows.push(self.menu_row(format!("compare-turn-{index}").into(), Icon::FileDiff,
                        div().truncate().child(turn.prompt.clone()).into_any_element(), None, index == *selected)
                        .on_click(cx.listener(move |this, _, _, cx| this.select_comparison(Comparison::Turn(index), cx))));
                }
            }
        } else if let Comparison::Commit(selected) = &state.comparison {
            for (i, (hash, subject)) in state.status.commits.iter().enumerate().filter(|(_, (h, s))| h.starts_with(&query) || matches(s)) {
                let label = div().flex().gap_2().min_w_0()
                    .child(div().flex_shrink_0().font_family(MONO).text_xs().text_color(theme.muted).child(hash[..7.min(hash.len())].to_owned()))
                    .child(div().truncate().child(subject.clone()))
                    .into_any_element();
                let comparison = Comparison::Commit(hash.clone());
                rows.push(self.menu_row(format!("compare-commit-{i}").into(), Icon::GitCommitHorizontal, label, None, hash == selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.select_comparison(comparison.clone(), cx))));
            }
        } else {
            let selected = match &state.comparison {
                Comparison::Branch(r) | Comparison::Incoming(r) | Comparison::Outgoing(r) => r.as_deref(),
                _ => None,
            };
            let automatic = match &state.comparison {
                Comparison::WorkingTree => "HEAD".to_owned(),
                Comparison::Branch(_) => state.status.default_base.as_deref().map_or("", short_ref).to_owned(),
                _ => state.status.upstream.clone().unwrap_or_default(),
            };
            let row = |id: SharedString, icon: Icon, label: AnyElement, active: bool| {
                div().id(id).flex().items_center().gap_2().h(px(30.)).px_2().rounded_md().flex_shrink_0()
                    .text_sm().text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
                    .when(active, |d| d.bg(theme.selected))
                    .child(assets::icon(icon, 14.).text_color(theme.muted))
                    .child(div().flex().flex_1().min_w_0().child(label))
            };
            if matches("automatic") {
                let label = div().flex().items_baseline().gap_2().min_w_0().child("Automatic")
                    .child(div().truncate().text_xs().text_color(theme.muted).child(automatic))
                    .into_any_element();
                rows.push(row("compare-ref-auto".into(), Icon::Sparkles, label, selected.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let comparison = with_ref(&this.changes.comparison, None);
                        this.select_comparison(comparison, cx);
                    })));
            }
            // One row per branch, most recent first; a chip picks its local or remote copy.
            let current = state.root.as_ref().and_then(|root| self.branches.get(root));
            for (i, branch) in pair_refs(&state.status.refs).into_iter().enumerate() {
                if current == Some(&branch.name) && branch.remote.is_none() || !matches(&branch.name) {
                    continue;
                }
                let active = selected.is_some_and(|s| Some(s) == branch.local.as_deref() || Some(s) == branch.remote.as_deref());
                let chip = |key: &'static str, label: String, reference: String| {
                    let chosen = selected == Some(reference.as_str());
                    div().id(SharedString::from(format!("compare-ref-{i}-{key}"))).px_1p5().rounded_sm().text_xs()
                        .text_color(if chosen { theme.text } else { theme.muted })
                        .when(chosen, |d| d.bg(theme.fill))
                        .hover(|d| d.text_color(theme.text))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let comparison = with_ref(&this.changes.comparison, Some(reference.clone()));
                            this.select_comparison(comparison, cx);
                        }))
                };
                let mut chips = div().flex().flex_shrink_0().items_center().gap_0p5();
                // The current branch compares only with its remote copy.
                if let Some(local) = branch.local.clone().filter(|_| current != Some(&branch.name)) {
                    chips = chips.child(chip("local", "local".into(), local));
                }
                if let Some(remote) = branch.remote.clone() {
                    let name = remote.trim_start_matches("refs/remotes/").split('/').next().unwrap_or("remote").to_owned();
                    chips = chips.child(chip("remote", name, remote));
                }
                let preferred = branch.remote.clone().or(branch.local.clone()).unwrap_or_default();
                let label = div().truncate().child(branch.name.clone()).into_any_element();
                rows.push(row(format!("compare-ref-{i}").into(), Icon::GitBranch, label, active).child(chips)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let comparison = with_ref(&this.changes.comparison, Some(preferred.clone()));
                        this.select_comparison(comparison, cx);
                    })));
            }
        }
        let empty = rows.is_empty();
        self.menu_surface("comparison-base-menu").w(px(320.))
            .child(div().flex().items_center().gap_2().px_2().h(px(34.)).mb_1().border_b_1().border_color(theme.border)
                .child(assets::icon(Icon::Search, 14.).text_color(theme.muted))
                .child(div().flex_1().child(self.comparison_input.clone())))
            .child(div().id("comparison-options").flex().flex_col().max_h(px(360.)).overflow_y_scroll()
                .children(rows)
                .when(empty, |d| d.child(div().px_2().py_3().text_xs().text_color(theme.muted).child("No matches"))))
    }

    pub(super) fn select_comparison(&mut self, comparison: Comparison, cx: &mut Context<Self>) {
        self.changes.handoff.clear();
        self.changes.files.clear();
        self.changes.rows.clear();
        self.changes.counts.clear();
        self.changes.selected = 0;
        self.changes.lines.reset(0);
        self.changes.comparison = comparison;
        self.menu = None;
        self.refresh_changes(cx);
        cx.notify();
    }

    fn fetch_changes(&mut self, cx: &mut Context<Self>) {
        if self.changes.fetching { return; }
        let Some(root) = self.changes.root.clone() else { return; };
        self.changes.fetching = true;
        let fetch_root = root.clone();
        let read = cx.background_executor().spawn(async move { kiln_agent::changes::fetch(&fetch_root) });
        self.changes.fetch_task = cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.changes.fetching = false;
                if this.changes.root.as_ref() != Some(&root) { return; }
                match result {
                    Ok(()) => { this.changes.fetched = Some(std::time::Instant::now()); this.refresh_changes(cx); }
                    Err(error) => this.changes.error = Some(error.to_string()),
                }
                cx.notify();
            });
        });
    }

    pub(crate) fn diff_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.diff_find_focus.contains_focused(window, cx)
            || self.diff_find_input.focus_handle(cx).contains_focused(window, cx)
    }

    pub(super) fn open_diff_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.changes.find_open = true;
        let input = self.diff_find_input.clone();
        input.update(cx, |input, cx| input.select_everything(cx));
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn close_diff_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.changes.find_open || !self.diff_has_focus(window, cx) { return false; }
        self.changes.find_open = false;
        window.focus(&self.diff_find_focus, cx);
        cx.notify();
        true
    }

    fn update_diff_matches(&mut self, cx: &App) {
        let changes = &mut self.changes;
        let query = self.diff_find_input.read(cx).text().trim().to_lowercase();
        let previous = changes.current_match.and_then(|index| changes.matches.get(index)).copied();
        changes.matches.clear();
        if !query.is_empty() {
            for (file, lines) in changes.rows.iter().enumerate() {
                for (line, row) in lines.iter().enumerate() {
                    if row.text.to_lowercase().contains(&query)
                        || row.pair.as_ref().is_some_and(|pair| pair.text.to_lowercase().contains(&query)) {
                        changes.matches.push((file, line));
                    }
                }
            }
        }
        changes.current_match = previous.and_then(|previous| changes.matches.iter().position(|&pair| pair == previous));
    }

    pub(crate) fn search_diff(&mut self, step: i32, cx: &mut Context<Self>) {
        if step == 0 {
            self.changes.current_match = None;
            self.update_diff_matches(cx);
        }
        let count = self.changes.matches.len();
        if count > 0 {
            let index = match self.changes.current_match {
                Some(index) if step > 0 => (index + 1) % count,
                Some(index) if step < 0 => (index + count - 1) % count,
                _ if step < 0 => count - 1,
                _ => 0,
            };
            self.changes.current_match = Some(index);
            let (file, line) = self.changes.matches[index];
            if let Some(file) = self.changes.files.get(file) {
                self.changes.viewed.remove(&file.path);
            }
            self.open_diff(file, cx);
            self.changes.lines.scroll_to(gpui::ListOffset { item_ix: line, offset_in_item: px(0.) });
        }
        cx.notify();
    }

    fn open_diff(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(id), Some(file)) = (self.selected, self.changes.files.get(index)) else { return };
        let path = file.path.clone();
        self.changes.selected = index;
        self.changes.lines.reset(self.changes.rows[index].len());
        self.open_tab(id, Tab::Diff(path), cx);
    }

    /// Point the diff list at the active diff tab's file.
    pub(super) fn sync_diff(&mut self) {
        let Some(Tab::Diff(path)) = self.host().and_then(|id| self.panels.get(&id)).and_then(Panel::active_tab) else {
            return;
        };
        let state = &mut self.changes;
        if let Some(index) = state.files.iter().position(|f| &f.path == path) {
            let len = state.rows[index].len();
            if index != state.selected || state.lines.item_count() != len {
                state.selected = index;
                state.lines.reset(len);
            }
        }
    }

    fn changed_file_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.changes;
        let theme = self.theme;
        let Some(file) = state.files.get(index) else { return div().into_any_element() };
        let path = std::path::Path::new(&file.path);
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let folder = path
            .parent()
            .unwrap_or(std::path::Path::new(""))
            .to_string_lossy()
            .into_owned();
        let viewed = state.viewed.get(&file.path) == Some(&git::review_fingerprint(std::slice::from_ref(file)));
        let status = if viewed {
            ("✓", theme.muted)
        } else if file.lines.iter().any(|line| line.starts_with("new file mode ")) {
            ("A", theme.ok)
        } else if file.lines.iter().any(|line| line.starts_with("deleted file mode ")) {
            ("D", theme.danger)
        } else {
            ("M", theme.muted)
        };
        div()
            .id(("changed-file", index))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(28.))
            .rounded_md()
            .when(index == state.selected, |row| row.bg(theme.selected))
            .cursor_pointer()
            .text_xs()
            .hover(|d| d.bg(theme.hover))
            .child(div().w(px(14.)).flex_shrink_0().text_center().font_family(MONO)
                .text_color(status.1).child(status.0))
            .child(
                assets::icon(file_reference::file_icon(path).0, 13.)
                    .text_color(theme.muted),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text)
                            .child(name),
                    )
                    .child(
                        div().truncate().text_color(theme.muted).child(folder),
                    ),
            )
            .child(diff_counts(state.counts[index], 10., theme))
            .on_click(
                cx.listener(move |this, _, _, cx| this.open_diff(index, cx)),
            )
            .into_any_element()
    }

    /// The changes overview, or with `diff` the diff of that file.
    pub(super) fn changes_panel(&self, diff_path: Option<&str>, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let state = &self.changes;
        if state.repository != Some(true) {
            let no_git = state.repository == Some(false);
            let busy = state.initializing || state.loading;
            let (title, description) = if state.root.is_none() {
                ("No project selected", "Choose a project to see its changes.")
            } else if state.initializing {
                ("Initializing Git…", "Setting up version control in this folder.")
            } else if state.loading {
                ("Checking for Git…", "Looking for a repository in this folder.")
            } else if no_git {
                ("This folder isn’t a Git repository", "Initialize Git to start tracking changes.")
            } else {
                ("Changes unavailable", "The folder’s Git status could not be read. Try refreshing.")
            };
            return div().flex().flex_col().w_full().flex_1().min_h_0().bg(theme.window)
                .child(div().flex().flex_col().flex_1().items_center().justify_center().px_6().py_8()
                    .child(div().flex().flex_col().items_center().w_full().max_w(px(320.)).text_center()
                        .child(assets::icon(if busy { Icon::LoaderCircle } else { Icon::GitCompareArrows }, 24.).text_color(theme.muted).mb_3())
                        .child(div().text_size(px(13.)).line_height(px(20.)).font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text).child(title))
                        .child(div().mt_1().text_size(px(12.)).line_height(px(18.)).text_color(theme.muted).child(description))
                        .when_some(state.error.clone(), |d, error| d.child(
                            div().mt_4().p_3().rounded_md().bg(theme.danger.opacity(0.07))
                                .border_1().border_color(theme.danger.opacity(0.2))
                                .text_size(px(12.)).line_height(px(18.)).text_color(theme.danger).child(error)))
                        .when(state.root.is_some(), |d| d.child(
                            div().flex().flex_wrap().items_center().justify_center().gap_2().mt_4().text_size(px(12.))
                                .when(no_git, |d| d.child(
                                    div().id("initialize-git").flex().items_center().justify_center().gap_2().h(px(30.)).px_3().rounded_md()
                                        .font_weight(FontWeight::MEDIUM).bg(theme.accent).text_color(theme.on_accent)
                                        .when(busy, |d| d.opacity(0.55))
                                        .child(assets::icon(if state.initializing { Icon::LoaderCircle } else { Icon::GitBranch }, 14.))
                                        .child(if state.initializing { "Initializing…" } else { "Initialize Git" })
                                        .when(!busy, |d| d.cursor_pointer().hover(|d| d.opacity(0.88))
                                            .on_click(cx.listener(|this, _, _, cx| this.initialize_git(cx))))))
                                .child(div().id("recheck-git").flex().items_center().justify_center().gap_2().h(px(30.)).px_3().rounded_md()
                                    .border_1().border_color(theme.border).bg(theme.fill).text_color(theme.text)
                                    .when(busy, |d| d.opacity(0.55))
                                    .child(assets::icon(Icon::RefreshCw, 14.)).child("Refresh")
                                    .when(!busy, |d| d.cursor_pointer().hover(|d| d.bg(theme.hover))
                                        .on_click(cx.listener(|this, _, _, cx| { this.refresh_changes(cx); cx.notify(); }))))))))
                .into_any_element();
        }
        let entity = cx.entity();
        let diff = list(state.lines.clone(), move |index, _, cx| {
            entity.update(cx, |this, _| {
                let Some(line) = this
                    .changes
                    .rows
                    .get(this.changes.selected)
                    .and_then(|rows| rows.get(index))
                else {
                    return div().into_any_element();
                };
                let prefs = &this.store.settings.diff;
                let active = this.changes.find_open
                    && this.changes.current_match.and_then(|i| this.changes.matches.get(i))
                        == Some(&(this.changes.selected, index));
                let row = div().flex().w_full().overflow_hidden().font_family(MONO)
                    .text_size(px(11.)).line_height(px(20.))
                    .when(active, |row| row.bg(theme.accent.opacity(0.24)));
                if line.kind == '@' {
                    return row.mt_1().bg(theme.fill).text_color(theme.muted)
                        .child(div().px_3().whitespace_nowrap().child(line.text.clone()))
                        .into_any_element();
                }
                let add = if prefs.colorblind { gpui::rgb(0x4888da) } else { theme.ok };
                let remove = if prefs.colorblind { gpui::rgb(0xcf8b2a) } else { theme.danger };
                let cell = |text, number: Option<usize>, tint: Option<gpui::Rgba>| {
                    div().flex().flex_1().min_w_0().overflow_hidden()
                        .when_some(tint, |cell, tint| cell.bg(tint.opacity(0.12)))
                        .child(div().w(px(37.)).flex_shrink_0().pr_2().text_right()
                            .text_color(tint.unwrap_or(theme.muted))
                            .child(number.map_or(String::new(), |n| n.to_string())))
                        .child(div().flex_1().min_w_0().px_1().whitespace_normal().text_color(theme.text).child(text))
                };
                if prefs.split {
                    let left = (line.kind != '+').then(|| (line.text.clone(), line.old));
                    let right = line.pair.as_ref().map(|pair| (pair.text.clone(), pair.new))
                        .or_else(|| (line.kind != '-').then(|| (line.text.clone(), line.new)));
                    let ((left, old), (right, new)) = (left.unwrap_or_default(), right.unwrap_or_default());
                    row.child(cell(left, old, (line.kind == '-').then_some(remove)))
                        .child(div().w(px(1.)).bg(theme.border))
                        .child(cell(right, new, (line.kind == '+' || line.pair.is_some()).then_some(add)))
                        .into_any_element()
                } else {
                    let tint = match line.kind { '+' => Some(add), '-' => Some(remove), _ => None };
                    row.child(cell(line.text.clone(), line.new.or(line.old), tint)).into_any_element()
                }
            })
        })
        .flex_1()
        .min_h_0();
        let counts = |count, size| diff_counts(count, size, theme);
        let total = state
            .counts
            .iter()
            .fold((0, 0), |(a, r), (fa, fr)| (a + fa, r + fr));
        let header = |left: AnyElement, right: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .h(px(36.))
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted)
                .child(left)
                .child(right)
        };
        let icon_button = |key: &'static str, icon: Icon, hint: String| {
            div().id(key).flex_shrink_0().p_1p5().rounded_md().cursor_pointer().text_color(theme.muted)
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                .tooltip(tip(hint, theme))
                .child(assets::icon(icon, 14.))
        };
        let freshness = state.fetched.map_or("Showing local refs".to_owned(), |at| match at.elapsed().as_secs() / 60 {
            0 => "Fetched just now".to_owned(),
            minutes => format!("Fetched {minutes}m ago"),
        });
        // A floating menu under its button; the backdrop closes it.
        let dropdown = |anchor: gpui::Stateful<gpui::Div>, menu: Option<gpui::Stateful<gpui::Div>>, cx: &mut Context<Self>| {
            div().relative().min_w_0().child(anchor).when_some(menu, |d, menu| {
                d.child(self.backdrop(window, cx)).child(div().absolute().bottom_0().left_0().child(
                    deferred(anchored().anchor(Anchor::TopLeft).snap_to_window().child(menu.mt_1())).with_priority(2),
                ))
            })
        };
        let source_open = self.menu == Some(Menu::Comparison);
        let source = div().id("comparison-picker").flex().items_center().gap_1p5().h(px(28.)).px_2p5().rounded_lg()
            .cursor_pointer().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme.text)
            .bg(if source_open { theme.selected } else { theme.fill })
            .hover(|d| d.bg(theme.hover))
            .child(self.comparison_label())
            .child(assets::icon(Icon::ChevronDown, 13.).text_color(theme.muted))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_menu(Menu::Comparison, cx)));
        let source = dropdown(source, source_open.then(|| self.source_menu(cx)), cx).flex_shrink_0();

        // Where the changes go from and to, in grey: `feature → origin/main`.
        let status = &state.status;
        let branch = state.checkout.as_ref().and_then(|status| status.branch.clone()).unwrap_or_else(|| "HEAD".into());
        let base_open = self.menu == Some(Menu::ComparisonBase);
        let base_button = |label: String, cx: &mut Context<Self>| {
            let button = div().id("comparison-base").flex().items_center().gap_1().min_w_0().h(px(28.)).px_1p5().rounded_md()
                .cursor_pointer().when(base_open, |d| d.bg(theme.selected).text_color(theme.text))
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                .child(div().truncate().child(label))
                .child(assets::icon(Icon::ChevronDown, 13.))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_menu(Menu::ComparisonBase, cx);
                    if this.menu.is_some() {
                        window.focus(&this.comparison_input.focus_handle(cx), cx);
                    }
                }));
            dropdown(button, base_open.then(|| self.base_menu(cx)), cx).into_any_element()
        };
        let plain = |label: String| div().min_w_0().px_1p5().max_w(px(220.)).truncate().child(label).into_any_element();
        let base = base_button(self.base_name(), cx);
        let (from, arrow) = match &state.comparison {
            Comparison::WorkingTree => (plain("working tree".into()), Icon::ArrowRight),
            Comparison::Incoming(_) => (plain(branch), Icon::ArrowLeft),
            Comparison::Turn(_) => (plain("Turn".into()), Icon::ArrowRight),
            Comparison::Commit(hash) => (plain(format!("{}^", &hash[..7.min(hash.len())])), Icon::ArrowRight),
            _ => (plain(branch), Icon::ArrowRight),
        };
        let route = div().flex().items_center().gap_0p5().min_w_0().text_sm().text_color(theme.muted)
            .when(self.panel_width >= 440., |route| route.child(from)
                .child(assets::icon(arrow, 13.).flex_shrink_0()))
            .child(base);

        // Commits to push and to pull, in grey; a click shows them.
        let sync = status.upstream.as_ref().map(|upstream| {
            let target = if status.behind > 0 || status.ahead == 0 { Comparison::Incoming(None) } else { Comparison::Outgoing(None) };
            div().id("upstream-status").flex().flex_shrink_0().items_center().gap_2().h(px(28.)).px_1p5()
                .rounded_md().cursor_pointer().text_xs().text_color(theme.muted)
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                .tooltip(tip(format!("{} outgoing · {} incoming\nTracking {upstream}\n{freshness}", status.ahead, status.behind), theme))
                .child(div().flex().items_center().gap_0p5().child(assets::icon(Icon::ArrowUp, 11.)).child(status.ahead.to_string()))
                .child(div().flex().items_center().gap_0p5().child(assets::icon(Icon::ArrowDown, 11.)).child(status.behind.to_string()))
                .on_click(cx.listener(move |this, _, _, cx| this.select_comparison(target.clone(), cx)))
        });

        let controls = div().flex().flex_col().flex_shrink_0()
            .child(div().flex().items_center().gap_2().pl_3().pr_2().h(px(44.))
                .child(source)
                .child(route)
                .child(div().flex_1())
                .children(sync)
                .child(icon_button("refresh-comparison", Icon::RefreshCw, "Refresh".into())
                    .on_click(cx.listener(|this, _, _, cx| { this.refresh_changes(cx); cx.notify(); })))
                .child(icon_button("fetch-comparison", if state.fetching { Icon::LoaderCircle } else { Icon::CloudDownload },
                        format!("Fetch from remotes\n{freshness}"))
                    .when(state.fetching, |d| d.text_color(theme.text))
                    .on_click(cx.listener(|this, _, _, cx| this.fetch_changes(cx)))))
            .when_some(state.error.clone().filter(|_| !state.files.is_empty()), |d, error| d.child(
                div().flex().items_center().gap_2().px_4().py_1p5().text_xs().text_color(theme.danger)
                    .child(assets::icon(Icon::CircleAlert, 12.)).child(div().truncate().child(error))));
        let prefs = &self.store.settings.diff;
        let toggle = |id, label: &'static str, description: &'static str, active, update: fn(&mut kiln_core::settings::DiffSettings)| {
            div().id(id).px_2().py_1().rounded_md().cursor_pointer()
                .text_color(if active { theme.text } else { theme.muted })
                .when(active, |button| button.bg(theme.selected))
                .hover(|button| button.bg(theme.hover))
                .tooltip(tip(description, theme))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    update(&mut this.store.settings.diff);
                    this.save();
                    this.refresh_changes(cx);
                }))
        };
        let tools = div().flex().flex_wrap().items_center().gap_1().px_3().py_1()
            .border_b_1().border_color(theme.border).text_xs()
            .child(toggle("split-diff", "Split", "Use a side-by-side diff", prefs.split, |prefs| prefs.split = !prefs.split))
            .child(toggle("diff-space", "Ignore space", "Hide whitespace-only changes", prefs.hide_whitespace, |prefs| prefs.hide_whitespace = !prefs.hide_whitespace))
            .child(toggle("diff-colors", "Colors", "Use colorblind-friendly diff colors", prefs.colorblind, |prefs| prefs.colorblind = !prefs.colorblind))
            .child(toggle("diff-collapsed", "Collapse", "Collapse file previews by default", prefs.collapsed, |prefs| prefs.collapsed = !prefs.collapsed))
            .child(icon_button("find-diff", Icon::Search, "Find in changes".into())
                .on_click(cx.listener(|this, _, window, cx| this.open_diff_find(window, cx))));
        let search = state.find_open.then(|| {
            div().key_context("DiffReview").flex().items_center().gap_2().px_3().py_1().border_b_1().border_color(theme.border).text_xs()
                .child(div().flex_1().min_w_0().px_2().py_1().rounded_md().bg(theme.fill).child(self.diff_find_input.clone()))
                .child(div().text_color(theme.muted).child(state.current_match.map_or_else(
                    || format!("{} matches", state.matches.len()),
                    |index| format!("{} of {}", index + 1, state.matches.len()),
                )))
                .child(icon_button("diff-prev", Icon::ArrowUp, "Previous match".into()).on_click(cx.listener(|this, _, _, cx| this.search_diff(-1, cx))))
                .child(icon_button("diff-next", Icon::ArrowDown, "Next match".into()).on_click(cx.listener(|this, _, _, cx| this.search_diff(1, cx))))
                .child(icon_button("close-diff-find", Icon::X, "Close find".into()).on_click(cx.listener(|this, _, window, cx| {
                    this.close_diff_find(window, cx);
                })))
        });
        div()
            .flex()
            .flex_col()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex_shrink_0()
            .bg(theme.window)
            .child(self.changes_handoff(window, cx))
            .child(self.pull_request_controls(window, cx))
            .child(controls)
            .child(tools)
            .children(search)
            .when(!state.files.is_empty(), |d| {
                let current = state.files.get(state.selected);
                let wide = self.panel_width >= 590. && window.viewport_size().width > px(1100.);
                let show_files = diff_path.is_none() || wide;
                let show_patch = diff_path.is_some() || !prefs.collapsed;
                let mut review = div().key_context("DiffReview").flex().flex_1().min_h_0()
                    .when(!wide, |review| review.flex_col())
                    .track_focus(&self.diff_find_focus)
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, window, cx| {
                        window.focus(&this.diff_find_focus, cx);
                    }));
                if show_files {
                    let entity = cx.entity();
                    let files = list(state.file_list.clone(), move |index, _, cx| {
                        entity.update(cx, |this, cx| this.changed_file_row(index, cx))
                    }).size_full();
                    let title = if state.loading { "Refreshing…".to_owned() } else { format!("{} changed", state.files.len()) };
                    review = review.child(div().flex().flex_col().min_h_0().bg(theme.sidebar)
                        .when(wide, |d| d.w(px(185.)).flex_shrink_0().border_r_1().border_color(theme.border))
                        .when(!wide, |d| d.flex_1().when(show_patch, |d| d.max_h(px(150.))))
                        .child(header(div().child(title).into_any_element(), counts(total, 11.).into_any_element()))
                        .child(div().id("changed-files").flex_1().min_h_0().p_1p5().child(files)));
                }
                if let Some(file) = current.filter(|_| show_patch) {
                    let viewed = state.viewed.get(&file.path) == Some(&git::review_fingerprint(std::slice::from_ref(file)));
                    let label = if viewed { "Show diff" } else { "Mark as viewed" };
                    let viewed_button = icon_button("mark-diff-viewed", Icon::Check, label.into())
                        .when(viewed, |button| button.bg(theme.selected))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let changes = &mut this.changes;
                            if let Some(file) = changes.files.get(changes.selected) {
                                if viewed {
                                    changes.viewed.remove(&file.path);
                                } else {
                                    changes.viewed.insert(file.path.clone(), git::review_fingerprint(std::slice::from_ref(file)));
                                }
                            }
                            cx.notify();
                        }));
                    review = review.child(div().flex().flex_col().flex_1().min_w_0().min_h_0()
                        .child(header(div().min_w_0().truncate().child(file.path.clone()).into_any_element(), viewed_button.into_any_element()))
                        .when(viewed, |d| d.child(div().px_4().py_2().text_xs().text_color(theme.muted).child("Reviewed")))
                        .when(!viewed, |d| d.child(div().flex().flex_col().flex_1().min_h_0().py_1().child(diff))));
                }
                d.child(review)
            })
            .when(state.files.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted)
                        .child(assets::icon(Icon::GitCompareArrows, 20.))
                        .child(state.error.clone().unwrap_or_else(|| {
                            if state.root.is_none() {
                                "No project checkout"
                            } else if state.loading {
                                "Reading changes…"
                            } else if matches!(state.comparison, Comparison::Incoming(_)) {
                                "Up to date with upstream"
                            } else if state.comparison == Comparison::WorkingTree {
                                "Working tree is clean"
                            } else {
                                "No differences"
                            }
                            .to_owned()
                        })),
                )
            })
            .into_any_element()
    }
}

fn source_label(comparison: &Comparison) -> &'static str {
    match comparison {
        Comparison::WorkingTree => "Uncommitted",
        Comparison::Branch(_) => "Branch",
        Comparison::Incoming(_) => "Incoming",
        Comparison::Outgoing(_) => "Outgoing",
        Comparison::Commit(_) => "Commits",
        Comparison::Turn(_) => "Turn changes",
    }
}

fn comparison_icon(comparison: &Comparison) -> Icon {
    match comparison {
        Comparison::WorkingTree => Icon::FileDiff,
        Comparison::Branch(_) => Icon::GitCompareArrows,
        Comparison::Incoming(_) => Icon::ArrowDownToLine,
        Comparison::Outgoing(_) => Icon::ArrowUpFromLine,
        Comparison::Commit(_) => Icon::GitCommitHorizontal,
        Comparison::Turn(_) => Icon::FileDiff,
    }
}

/// The same kind of comparison against another ref; picking a ref while
/// viewing uncommitted changes compares the branch with it.
fn with_ref(comparison: &Comparison, reference: Option<String>) -> Comparison {
    match comparison {
        Comparison::WorkingTree if reference.is_none() => Comparison::WorkingTree,
        Comparison::WorkingTree | Comparison::Branch(_) => Comparison::Branch(reference),
        Comparison::Incoming(_) => Comparison::Incoming(reference),
        Comparison::Outgoing(_) => Comparison::Outgoing(reference),
        Comparison::Commit(_) | Comparison::Turn(_) => comparison.clone(),
    }
}

struct BranchRefs {
    name: String,
    local: Option<String>,
    remote: Option<String>,
}

/// Local branches paired with their `origin` copies, in the order given.
/// Branches of other remotes keep their own rows.
fn pair_refs(refs: &[String]) -> Vec<BranchRefs> {
    let mut branches: Vec<BranchRefs> = vec![];
    for reference in refs {
        let (name, remote) = match reference.strip_prefix("refs/remotes/origin/") {
            Some(name) => (name, true),
            None => match reference.strip_prefix("refs/heads/") {
                Some(name) => (name, false),
                None => (short_ref(reference), true),
            },
        };
        let index = branches.iter().position(|b| b.name == name).unwrap_or_else(|| {
            branches.push(BranchRefs { name: name.to_owned(), local: None, remote: None });
            branches.len() - 1
        });
        let slot = if remote { &mut branches[index].remote } else { &mut branches[index].local };
        slot.get_or_insert_with(|| reference.clone());
    }
    branches
}

/// `refs/heads/main` as `main`, `refs/remotes/origin/main` as `origin/main`.
fn short_ref(reference: &str) -> &str {
    reference.strip_prefix("refs/heads/").or_else(|| reference.strip_prefix("refs/remotes/")).unwrap_or(reference)
}

#[derive(Clone)]
struct DiffLine {
    pair: Option<Box<DiffLine>>,
    old: Option<usize>,
    new: Option<usize>,
    kind: char,
    text: SharedString,
}

/// Align consecutive removed and added lines in each hunk.
fn split_rows(rows: Vec<DiffLine>) -> Vec<DiffLine> {
    let mut split = Vec::with_capacity(rows.len());
    let mut rows = rows.into_iter().peekable();
    while let Some(row) = rows.next() {
        if row.kind != '-' {
            split.push(row);
            continue;
        }
        let start = split.len();
        split.push(row);
        while rows.peek().is_some_and(|row| row.kind == '-') {
            split.extend(rows.next());
        }
        for left in &mut split[start..] {
            if rows.peek().is_some_and(|row| row.kind == '+') {
                left.pair = rows.next().map(Box::new);
            }
        }
    }
    split
}

fn hide_turn_whitespace(rows: Vec<DiffLine>) -> Vec<DiffLine> {
    let normalized = |text: &str| text.chars().filter(|ch| !ch.is_whitespace()).collect::<String>();
    let mut visible = Vec::new();
    let mut hunk = Vec::new();
    let mut changed = false;
    for mut line in split_rows(rows) {
        if line.kind == '@' {
            if changed { visible.append(&mut hunk); }
            hunk.clear();
            changed = false;
        }
        let pair = line.pair.take();
        match pair {
            Some(right) if normalized(&line.text) == normalized(&right.text) => {
                line.kind = ' ';
                line.new = right.new;
                hunk.push(line);
            }
            Some(right) => {
                changed = true;
                hunk.push(line);
                hunk.push(*right);
            }
            None => {
                changed |= matches!(line.kind, '-' | '+')
                    || (line.kind == ' ' && line.old.is_none() && line.new.is_none());
                hunk.push(line);
            }
        }
    }
    if changed { visible.extend(hunk); }
    visible
}

fn diff_lines(file: &FileChange) -> Vec<DiffLine> {
    let (mut old, mut new) = (0, 0);
    let mut in_hunk = false;
    file.lines
        .iter()
        .filter_map(|line| {
            if line.starts_with("@@") {
                let mut parts = line.split_whitespace();
                parts.next();
                old = parts
                    .next()?
                    .trim_start_matches('-')
                    .split(',')
                    .next()?
                    .parse()
                    .ok()?;
                new = parts
                    .next()?
                    .trim_start_matches('+')
                    .split(',')
                    .next()?
                    .parse()
                    .ok()?;
                in_hunk = true;
                return Some(DiffLine {
                    pair: None,
                    old: None,
                    new: None,
                    kind: '@',
                    text: line.clone().into(),
                });
            }
            if !in_hunk {
                return line.starts_with("Binary files").then(|| DiffLine {
                    pair: None,
                    old: None,
                    new: None,
                    kind: ' ',
                    text: "Binary file changed".into(),
                });
            }
            let kind = line.chars().next().unwrap_or(' ');
            let row = DiffLine {
                pair: None,
                old: (kind == '-' || kind == ' ').then_some(old),
                new: (kind == '+' || kind == ' ').then_some(new),
                kind,
                text: line.get(1..).unwrap_or_default().to_owned().into(),
            };
            if row.old.is_some() {
                old += 1;
            }
            if row.new.is_some() {
                new += 1;
            }
            Some(row)
        })
        .collect()
}

fn diff_counts((added, removed): (usize, usize), size: f32, theme: Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_shrink_0()
        .gap_1p5()
        .font_family(MONO)
        .text_size(px(size))
        .when(added > 0, |d| {
            d.child(div().text_color(theme.ok).child(format!("+{added}")))
        })
        .when(removed > 0, |d| {
            d.child(div().text_color(theme.danger).child(format!("−{removed}")))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_checkouts_clears_previous_git_state() {
        let mut state = Changes::new();
        state.set_root(Some(PathBuf::from("repo")));
        state.repository = Some(true);
        state.comparison = Comparison::Branch(Some("main".into()));
        state.files.push(FileChange { path: "old.rs".into(), lines: vec![] });
        state.rows.push(vec![]);
        state.counts.push((3, 1));
        state.file_list.reset(1);
        state.status.upstream = Some("origin/main".into());
        state.fetching = true;
        state.initializing = true;
        state.loading = true;
        state.error = Some("previous failure".into());

        state.set_root(Some(PathBuf::from("plain-folder")));
        assert_eq!(state.repository, None);
        assert_eq!(state.comparison, Comparison::WorkingTree);
        assert_eq!(state.file_count(), 0);
        assert_eq!(state.file_list.item_count(), 0);
        assert_eq!(state.totals(), (0, 0));
        assert!(state.rows.is_empty());
        assert!(state.status.upstream.is_none());
        assert!(!state.fetching);
        assert!(!state.initializing);
        assert!(!state.loading);
        assert!(state.error.is_none());

        state.repository = Some(false);
        state.set_root(Some(PathBuf::from("plain-folder")));
        assert_eq!(state.repository, Some(false));
        state.set_root(None);
        assert!(state.root.is_none());
        assert_eq!(state.repository, None);
    }

    #[test]
    fn branches_pair_with_their_origin_copies_in_order() {
        let refs = ["refs/remotes/origin/feature", "refs/heads/main", "refs/remotes/upstream/main", "refs/remotes/origin/main", "refs/heads/feature"]
            .map(str::to_owned);
        let rows: Vec<_> = pair_refs(&refs).into_iter().map(|b| (b.name, b.local.is_some(), b.remote.is_some())).collect();
        assert_eq!(rows, [
            ("feature".to_owned(), true, true),
            ("main".to_owned(), true, true),
            ("upstream/main".to_owned(), false, true),
        ]);
    }

    #[test]
    fn unified_rows_keep_both_line_numbers_across_hunks() {
        let file = FileChange {
            path: "a.rs".into(),
            lines: [
                "diff --git a/a.rs b/a.rs",
                "--- a/a.rs",
                "+++ b/a.rs",
                "@@ -2,2 +2,3 @@",
                " context",
                "-before",
                "+after",
                "+extra",
                "@@ -20 +21 @@",
                "-old",
                "+new",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        };
        let rows = diff_lines(&file);
        assert_eq!(rows.len(), 8);
        assert_eq!((rows[1].old, rows[1].new), (Some(2), Some(2)));
        assert_eq!((rows[2].old, rows[2].new), (Some(3), None));
        assert_eq!((rows[4].old, rows[4].new), (None, Some(4)));
        assert_eq!((rows[6].old, rows[7].new), (Some(20), Some(21)));
    }
}
