use super::*;
use gpui::{AnyElement, Div, ElementId, Hsla};
use kiln_agent::changes::FileChange;

pub(super) struct Changes {
    pub root: Option<PathBuf>,
    files: Vec<FileChange>,
    selected: usize,
    tabs: Vec<String>,
    overview: bool,
    rows: Vec<Vec<DiffLine>>,
    counts: Vec<(usize, usize)>,
    error: Option<String>,
    loading: bool,
    load: Task<()>,
    lines: ListState,
}

impl Changes {
    pub fn new() -> Self {
        Self {
            root: None,
            files: vec![],
            selected: 0,
            tabs: vec![],
            overview: true,
            rows: vec![],
            counts: vec![],
            error: None,
            loading: false,
            load: Task::ready(()),
            lines: ListState::new(0, ListAlignment::Top, px(100.)),
        }
    }
}

impl Workspace {
    pub(super) fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        let root = self.selected.and_then(|id| self.checkout_dir(id));
        if self.changes.root != root {
            self.changes.files.clear();
            self.changes.rows.clear();
            self.changes.counts.clear();
            self.changes.tabs.clear();
            self.changes.overview = true;
            self.changes.selected = 0;
            self.changes.lines.reset(0);
        }
        self.changes.root = root.clone();
        self.changes.error = None;
        let Some(root) = root else { return };
        self.changes.loading = true;
        let read = cx
            .background_executor()
            .spawn(async move { kiln_agent::changes::read(&root) });
        self.changes.load = cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.changes;
                let selected = state.files.get(state.selected).map(|f| f.path.clone());
                match result {
                    Ok(files) => {
                        state.selected = selected
                            .as_ref()
                            .and_then(|p| files.iter().position(|f| &f.path == p))
                            .unwrap_or(0);
                        state.rows = files.iter().map(diff_lines).collect();
                        state.counts = state
                            .rows
                            .iter()
                            .map(|rows| {
                                rows.iter().fold((0, 0), |(a, r), l| {
                                    (
                                        a + usize::from(l.kind == '+'),
                                        r + usize::from(l.kind == '-'),
                                    )
                                })
                            })
                            .collect();
                        state
                            .tabs
                            .retain(|path| files.iter().any(|f| &f.path == path));
                        if selected.as_ref().is_some_and(|p| !state.tabs.contains(p)) {
                            state.overview = true;
                        }
                        state.files = files;
                    }
                    Err(error) => {
                        state.files.clear();
                        state.rows.clear();
                        state.counts.clear();
                        state.tabs.clear();
                        state.overview = true;
                        state.error = Some(error.to_string());
                    }
                }
                state.loading = false;
                state
                    .lines
                    .reset(state.rows.get(state.selected).map_or(0, Vec::len));
                cx.notify();
            });
        });
    }

    fn open_diff(&mut self, index: usize, cx: &mut Context<Self>) {
        let state = &mut self.changes;
        let path = state.files[index].path.clone();
        if !state.tabs.contains(&path) {
            state.tabs.push(path);
        }
        state.selected = index;
        state.overview = false;
        state.lines.reset(state.rows[index].len());
        cx.notify();
    }

    pub(super) fn changes_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use assets::Icon;
        let theme = self.theme;
        let state = &self.changes;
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
                let row = div()
                    .flex()
                    .w_full()
                    .overflow_hidden()
                    .font_family(MONO)
                    .text_size(px(11.))
                    .line_height(px(20.));
                if line.kind == '@' {
                    return row
                        .mt_1()
                        .bg(theme.fill)
                        .text_color(theme.muted)
                        .child(div().w(px(44.)).flex_shrink_0())
                        .child(div().px_2().whitespace_nowrap().child(line.text.clone()))
                        .into_any_element();
                }
                let tint = match line.kind {
                    '+' => Some(theme.ok),
                    '-' => Some(theme.danger),
                    _ => None,
                };
                row.when_some(tint, |d, c| d.bg(c.opacity(0.1)))
                    .child(
                        div()
                            .w(px(44.))
                            .flex_shrink_0()
                            .pr_2()
                            .text_right()
                            .border_l_2()
                            .border_color(tint.map_or(gpui::transparent_black(), Hsla::from))
                            .text_color(tint.unwrap_or(theme.muted).opacity(0.7))
                            .child(
                                line.new
                                    .or(line.old)
                                    .map_or(String::new(), |n| n.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .px_2()
                            .whitespace_nowrap()
                            .text_color(theme.text)
                            .child(line.text.clone()),
                    )
                    .into_any_element()
            })
        })
        .flex_1()
        .min_h_0();
        let counts = |(added, removed): (usize, usize), size: f32| {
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
        };
        let tab = |id: ElementId, active: bool| {
            div()
                .id(id)
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .h(px(26.))
                .px_2()
                .rounded_md()
                .text_xs()
                .cursor_pointer()
                .text_color(if active { theme.text } else { theme.muted })
                .when(active, |d| d.bg(theme.selected))
                .when(!active, |d| d.hover(|d| d.bg(theme.hover)))
        };
        let total = state
            .counts
            .iter()
            .fold((0, 0), |(a, r), (fa, fr)| (a + fa, r + fr));
        let tabs = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(TOOLBAR))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .child(
                tab("changes-tab".into(), state.overview)
                    .child(assets::icon(Icon::GitCompareArrows, 13.))
                    .child("Changes")
                    .when(!state.files.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(theme.muted)
                                .child(state.files.len().to_string()),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.changes.overview = true;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("open-diff-tabs")
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(state.tabs.iter().enumerate().map(|(tab_index, path)| {
                        let index = state
                            .files
                            .iter()
                            .position(|f| &f.path == path)
                            .unwrap_or(0);
                        let active = !state.overview && index == state.selected;
                        let path = std::path::Path::new(path);
                        let name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        tab(("diff-tab", tab_index).into(), active)
                            .pr_1()
                            .child(assets::icon(file_reference::file_icon(path).0, 13.))
                            .child(name)
                            .child(
                                div()
                                    .id(("close-diff-tab", tab_index))
                                    .rounded_sm()
                                    .p(px(2.))
                                    .text_color(theme.muted)
                                    .hover(|d| d.bg(theme.hover).text_color(theme.text))
                                    .child(assets::icon(Icon::X, 11.))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.changes.tabs.remove(tab_index);
                                        if active {
                                            this.changes.overview = true;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.open_diff(index, cx)))
                    })),
            )
            .child(
                div()
                    .id("refresh-changes")
                    .flex_shrink_0()
                    .p_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(theme.muted)
                    .hover(|d| d.bg(theme.hover).text_color(theme.text))
                    .child(assets::icon(Icon::RefreshCw, 13.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_changes(cx);
                        cx.notify();
                    })),
            );
        let header = |left: AnyElement, right: Div| {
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
        div()
            .flex()
            .flex_col()
            .w(px(480.))
            .flex_shrink_0()
            .h_full()
            .bg(theme.window)
            .border_l_1()
            .border_color(theme.border)
            .child(tabs)
            .when(state.overview && !state.files.is_empty(), |d| {
                d.child(header(
                    div()
                        .child(if state.loading {
                            "Refreshing…"
                        } else {
                            "Working tree"
                        })
                        .into_any_element(),
                    counts(total, 11.),
                ))
                .child(
                    div()
                        .id("changed-files")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_1p5()
                        .children(state.files.iter().enumerate().map(|(index, file)| {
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
                            div()
                                .id(("changed-file", index))
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .h(px(28.))
                                .rounded_md()
                                .cursor_pointer()
                                .text_xs()
                                .hover(|d| d.bg(theme.hover))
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
                                                .flex_shrink_0()
                                                .text_color(theme.text)
                                                .child(name),
                                        )
                                        .child(
                                            div().truncate().text_color(theme.muted).child(folder),
                                        ),
                                )
                                .child(counts(state.counts[index], 10.))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.open_diff(index, cx)),
                                )
                        })),
                )
            })
            .when(!state.overview, |d| {
                let path = state
                    .files
                    .get(state.selected)
                    .map_or("", |f| f.path.as_str());
                d.child(header(
                    div().truncate().child(path.to_owned()).into_any_element(),
                    counts(
                        state
                            .counts
                            .get(state.selected)
                            .copied()
                            .unwrap_or_default(),
                        11.,
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .py_1()
                        .child(diff),
                )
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
                            } else {
                                "No changes"
                            }
                            .to_owned()
                        })),
                )
            })
    }
}

struct DiffLine {
    old: Option<usize>,
    new: Option<usize>,
    kind: char,
    text: SharedString,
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
                    old: None,
                    new: None,
                    kind: '@',
                    text: line.clone().into(),
                });
            }
            if !in_hunk {
                return line.starts_with("Binary files").then(|| DiffLine {
                    old: None,
                    new: None,
                    kind: ' ',
                    text: "Binary file changed".into(),
                });
            }
            let kind = line.chars().next().unwrap_or(' ');
            let row = DiffLine {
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

#[cfg(test)]
mod tests {
    use super::*;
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
