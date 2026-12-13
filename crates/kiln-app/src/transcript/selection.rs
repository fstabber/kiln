//! Mouse selection over the styled text fragments of one transcript message.

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, App, Bounds, ClipboardItem, CursorStyle,
    DispatchPhase, Div, FocusHandle, Hitbox, HitboxBehavior, Hsla, KeyBinding, LineLayout,
    MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollHandle, SharedString,
    StyledText, TextLayout, Window,
};
use super::find::Highlight;
use crate::{assets, theme::Theme};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

gpui::actions!(transcript, [FocusCite]);

pub fn bind_keys(cx: &mut App) {
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    cx.bind_keys([
        KeyBinding::new(shortcut, crate::text_input::Copy, Some("Transcript")),
        KeyBinding::new("tab", FocusCite, Some("Transcript")),
    ]);
}

pub struct Selection {
    pub focus: FocusHandle,
    active: RefCell<Option<Drag>>,
    copied: RefCell<Option<(SharedString, Instant)>>,
    /// Where the selected message last painted, for placing the cite toolbar.
    bounds: Cell<Bounds<Pixels>>,
    /// Top and bottom of the selected rows, and the message's left edge, as last painted.
    extent: Cell<Option<(Pixels, Pixels, Pixels)>>,
    /// The cite toolbar's button, so Tab can reach it.
    pub cite_focus: FocusHandle,
}

/// Selected text of a message, with the text around it.
pub struct Selected {
    pub message: usize,
    pub text: String,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    fragment: usize,
    byte: usize,
}

struct Drag {
    message: usize,
    anchor: Position,
    head: Position,
    pressed: bool,
    moved: bool,
    fragments: Rc<Vec<Fragment>>,
}

impl Drag {
    fn range(&self, i: usize, text: &str) -> Range<usize> {
        let start = self.anchor.min(self.head);
        let end = self.anchor.max(self.head);
        if i < start.fragment || i > end.fragment || start == end {
            return 0..0;
        }
        let from = if i == start.fragment { start.byte } else { 0 };
        let to = if i == end.fragment {
            end.byte
        } else {
            text.len()
        };
        text.floor_char_boundary(from.min(text.len()))..text.floor_char_boundary(to.min(text.len()))
    }
}

impl Selection {
    pub fn new(cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle(),
            active: RefCell::new(None),
            copied: RefCell::new(None),
            bounds: Cell::new(Bounds::default()),
            extent: Cell::new(None),
            cite_focus: cx.focus_handle(),
        }
    }

    fn clear(&self) {
        self.active.borrow_mut().take();
    }

    /// Drop the selection, as when its text has been cited.
    pub fn dismiss(&self) {
        self.clear();
    }

    /// Some text is selected.
    pub fn has_selection(&self) -> bool {
        self.active.borrow().as_ref().is_some_and(|drag| drag.anchor != drag.head)
    }

    /// The selection is finished, so the toolbar is showing.
    pub fn toolbar_shown(&self) -> bool {
        self.active.borrow().as_ref()
            .is_some_and(|drag| drag.anchor != drag.head && drag.moved && !drag.pressed)
    }

    pub fn copy(&self, cx: &mut App) {
        if let Some(selected) = self.selected() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.text));
        }
    }

    /// The selected text, the index of the message it is in, and the text around it.
    pub fn selected(&self) -> Option<Selected> {
        let active = self.active.borrow();
        let drag = active.as_ref().filter(|drag| drag.anchor != drag.head)?;
        let mut copied = String::new();
        for (i, fragment) in drag.fragments.iter().enumerate() {
            let range = drag.range(i, &fragment.text);
            if range.is_empty() {
                continue;
            }
            if !copied.is_empty() {
                copied.push('\n');
            }
            let mut start = range.start;
            for (chip, path) in &fragment.chips {
                if chip.start < range.end && chip.end > start {
                    copied.push_str(&fragment.text[start..start.max(chip.start)]);
                    copied.push_str(path);
                    start = chip.end.min(range.end);
                }
            }
            copied.push_str(&fragment.text[start..range.end]);
        }
        if copied.is_empty() {
            return None;
        }
        // Context comes from the message's text as laid out, one line per fragment.
        let (start, end) = (drag.anchor.min(drag.head), drag.anchor.max(drag.head));
        let (mut flat, mut from, mut to) = (String::new(), 0, 0);
        for (i, fragment) in drag.fragments.iter().enumerate() {
            if i == start.fragment {
                from = flat.len() + fragment.text.floor_char_boundary(start.byte);
            }
            if i == end.fragment {
                to = flat.len() + fragment.text.floor_char_boundary(end.byte);
            }
            flat.push_str(&fragment.text);
            flat.push('\n');
        }
        let prefix: Vec<char> = flat[..from].chars().rev().take(kiln_core::QUOTE_CONTEXT).collect();
        Some(Selected {
            message: drag.message,
            text: copied,
            prefix: prefix.into_iter().rev().collect(),
            suffix: flat[to.max(from)..].chars().take(kiln_core::QUOTE_CONTEXT).collect(),
        })
    }

    pub fn dragged(&self, message: usize) -> bool {
        self.active
            .borrow()
            .as_ref()
            .is_some_and(|drag| drag.message == message && drag.moved)
    }

    pub fn copied(&self, id: &SharedString) -> bool {
        self.copied
            .borrow()
            .as_ref()
            .is_some_and(|(copied, until)| copied == id && Instant::now() < *until)
    }

    pub fn copy_text(&self, id: SharedString, text: &str, window: &mut Window, cx: &mut App) {
        const FEEDBACK: Duration = Duration::from_millis(1500);
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        *self.copied.borrow_mut() = Some((id, Instant::now() + FEEDBACK));
        window.refresh();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(FEEDBACK).await;
                let _ = cx.update(|window, _| window.refresh());
            })
            .detach();
    }
}

pub struct Document {
    selection: Rc<Selection>,
    message: usize,
    fragments: Vec<Fragment>,
    highlights: Vec<Highlight>,
    cite: Option<Toolbar>,
}

type CiteHandler = Rc<dyn Fn(&Selected, &mut Window, &mut App)>;

/// Offers the selected text of a message to the composer.
struct Toolbar {
    on_cite: CiteHandler,
    theme: Theme,
}

struct Fragment {
    text: SharedString,
    layout: TextLayout,
    chips: Vec<(Range<usize>, String)>,
    scroll: Option<ScrollHandle>,
}

impl Document {
    pub fn new(selection: Rc<Selection>, message: usize) -> Self {
        Self {
            selection,
            message,
            fragments: Vec::new(),
            highlights: Vec::new(),
            cite: None,
        }
    }

    /// Show a Cite button by a finished selection in this message.
    pub fn citable(&mut self, theme: Theme, on_cite: impl Fn(&Selected, &mut Window, &mut App) + 'static) {
        self.cite = Some(Toolbar { on_cite: Rc::new(on_cite), theme });
    }

    /// Mark the occurrences of an open search in this message's text.
    pub fn highlight(&mut self, highlight: Option<Highlight>) {
        self.highlights.extend(highlight);
    }

    /// Mark more text, such as a passage cited from this message.
    pub fn mark(&mut self, highlights: impl IntoIterator<Item = Highlight>) {
        self.highlights.extend(highlights);
    }

    pub fn code_copied(&self, id: &SharedString) -> bool {
        self.selection.copied(id)
    }

    pub fn copy_code(
        &self,
        id: SharedString,
        code: SharedString,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + use<> {
        let selection = self.selection.clone();
        move |_, window, cx| selection.copy_text(id.clone(), &code, window, cx)
    }

    pub fn message_index(&self) -> usize {
        self.message
    }

    pub fn drag_guard(&self) -> impl Fn() -> bool + use<> {
        let selection = self.selection.clone();
        let message = self.message;
        move || selection.dragged(message)
    }

    pub fn plain(&mut self, text: impl Into<SharedString>) -> StyledText {
        let text = text.into();
        let styled = StyledText::new(text.clone());
        self.track(text, &styled, Vec::new());
        styled
    }

    pub fn track(
        &mut self,
        text: SharedString,
        styled: &StyledText,
        chips: Vec<(Range<usize>, String)>,
    ) {
        self.push_fragment(text, styled, chips, None);
    }

    pub fn track_code(&mut self, text: SharedString, styled: &StyledText, scroll: ScrollHandle) {
        self.push_fragment(text, styled, Vec::new(), Some(scroll));
    }

    fn push_fragment(
        &mut self,
        text: SharedString,
        styled: &StyledText,
        chips: Vec<(Range<usize>, String)>,
        scroll: Option<ScrollHandle>,
    ) {
        if !text.is_empty() {
            self.fragments.push(Fragment {
                text,
                layout: styled.layout().clone(),
                chips,
                scroll,
            });
        }
    }

    pub fn render(self, content: Div, color: Hsla) -> Div {
        let Self {
            selection,
            message,
            fragments,
            highlights,
            cite,
        } = self;
        if fragments.is_empty() {
            return content;
        }
        let ready = selection.toolbar_shown()
            && selection.active.borrow().as_ref().is_some_and(|drag| drag.message == message);
        let found: Vec<_> = highlights.into_iter().map(|highlight| found(&fragments, highlight)).collect();
        let fragments = Rc::new(fragments);
        // Text bounds are known only once the content has prepainted, so the
        // trailing canvas inserts one hitbox per text row. A canvas painted
        // before the content requests the I-beam over them, which lets links,
        // file chips and buttons inside the message keep their own cursors.
        let text_rows: Rc<RefCell<Vec<Hitbox>>> = Rc::default();
        let cite = cite.filter(|_| ready).map(|cite| cite_toolbar(&selection, cite));
        let content = content
            .relative()
            .on_mouse_down(MouseButton::Left, {
                let fragments = fragments.clone();
                let selection = selection.clone();
                move |event, window, cx| {
                    let hit = fragments
                        .iter()
                        .position(|f| f.visible_bounds().contains(&event.position));
                    if let Some(fragment) = hit {
                        let hit = &fragments[fragment];
                        let at = locate_in(fragment, hit, event.position);
                        let multi_click = event.click_count > 1 && hit.scroll.is_some();
                        let (anchor, head) = if multi_click {
                            let range = code_selection(&hit.text, at.byte, event.click_count);
                            (Position { byte: range.start, ..at }, Position { byte: range.end, ..at })
                        } else {
                            (at, at)
                        };
                        *selection.active.borrow_mut() = Some(Drag {
                            message,
                            anchor,
                            head,
                            pressed: !multi_click,
                            moved: multi_click,
                            fragments: fragments.clone(),
                        });
                        selection.focus.focus(window, cx);
                    } else {
                        selection.clear();
                    }
                    window.refresh();
                }
            })
            .on_mouse_down_out({
                let selection = selection.clone();
                move |event, window, _| {
                    let owns_selection = selection
                        .active
                        .borrow()
                        .as_ref()
                        .is_some_and(|drag| drag.message == message);
                    if event.button == MouseButton::Left && owns_selection {
                        selection.clear();
                        window.refresh();
                    }
                }
            })
            .child(
                canvas(
                    {
                        let fragments = fragments.clone();
                        let text_rows = text_rows.clone();
                        move |_, window, _| {
                            let mut rows = text_rows.borrow_mut();
                            rows.clear();
                            for fragment in fragments.iter() {
                                fragment.rows(|_, _, _, bounds| {
                                    let bounds = fragment.clip(bounds);
                                    if !bounds.is_empty() {
                                        rows.push(window.insert_hitbox(bounds, HitboxBehavior::Normal));
                                    }
                                });
                            }
                        }
                    },
                    move |bounds, (), window, _| {
                        for (highlight, found) in &found {
                            for (i, range, current) in found {
                                let color = if *current { highlight.current_color } else { highlight.color };
                                let bounds = fragments[*i].paint(range.clone(), color, window).map(|(first, _)| first);
                                if let (true, Some(reveal), Some(bounds)) = (*current, &highlight.reveal, bounds) {
                                    reveal(bounds, window);
                                }
                            }
                        }
                        let active = selection.active.borrow();
                        let Some(drag) = active.as_ref().filter(|drag| {
                            drag.message == message
                                && (selection.focus.is_focused(window)
                                    || selection.cite_focus.is_focused(window))
                        }) else {
                            return;
                        };
                        selection.bounds.set(bounds);
                        let mut extent: Option<(Pixels, Pixels)> = None;
                        for (i, fragment) in fragments.iter().enumerate() {
                            let range = drag.range(i, &fragment.text);
                            if !range.is_empty() {
                                if let Some((first, bottom)) = fragment.paint(range, color, window) {
                                    let top = first.top();
                                    extent = Some(extent.map_or((top, bottom), |(t, b)| (t.min(top), b.max(bottom))));
                                }
                            }
                        }
                        let left = fragments.iter().map(|f| f.visible_bounds().left()).min().unwrap_or(bounds.left());
                        selection.extent.set(extent.map(|(top, bottom)| (top, bottom, left)));
                        if !drag.pressed {
                            return;
                        }
                        window.set_window_cursor_style(CursorStyle::IBeam);
                        window.on_mouse_event({
                            let fragments = fragments.clone();
                            let selection = selection.clone();
                            move |event: &MouseMoveEvent, phase, window, _| {
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let mut active = selection.active.borrow_mut();
                                let Some(drag) = active
                                    .as_mut()
                                    .filter(|drag| drag.message == message && drag.pressed)
                                else {
                                    return;
                                };
                                if event.pressed_button != Some(MouseButton::Left) {
                                    drag.pressed = false;
                                    return;
                                }
                                let head = locate(&fragments, event.position);
                                if drag.head != head {
                                    drag.head = head;
                                    drag.moved = true;
                                    drag.fragments = fragments.clone();
                                    window.refresh();
                                }
                            }
                        });
                        let selection = selection.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                if let Some(drag) = selection.active.borrow_mut().as_mut() {
                                    drag.pressed = false;
                                    // Shows the cite toolbar.
                                    window.refresh();
                                }
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(cite);
        div()
            .relative()
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, _| {
                        for row in text_rows.borrow().iter() {
                            window.set_cursor_style(CursorStyle::IBeam, row);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(content)
    }
}

/// Actions for the selected text, in a small popover above the selection (below it
/// when there is no room) at the message's left edge. It stops the press so the
/// selection survives until the click.
fn cite_toolbar(selection: &Rc<Selection>, toolbar: Toolbar) -> impl IntoElement {
    const GAP: f32 = 6.;
    const HEIGHT: f32 = 34.;
    // Below the title bar and the transcript's top edge, there is room above.
    const TOP_EDGE: f32 = 56.;
    let Toolbar { on_cite, theme } = toolbar;
    let bounds = selection.bounds.get();
    let (top, bottom, left) = selection.extent.get().unwrap_or((bounds.top(), bounds.top(), bounds.left()));
    let too_long = selection.selected()
        .is_some_and(|selected| selected.text.chars().count() > kiln_core::QUOTE_TEXT_LIMIT);
    let above = top - px(GAP + HEIGHT);
    let y = if above >= px(TOP_EDGE) { above } else { bottom + px(GAP) };
    let x = (left - bounds.left()).min(bounds.size.width - px(96.)).max(px(0.));
    let selection = selection.clone();
    div().absolute().left(x).top(y - bounds.top())
        .flex().flex_wrap().gap_0p5().p_1().rounded_lg().border_1().border_color(theme.border)
        .bg(theme.card).text_color(theme.text).shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div().id("cite-selection").track_focus(&selection.cite_focus)
                .role(gpui::Role::Button)
                .aria_label(if too_long { "Selection is too long to cite" } else { "Cite selection in composer" })
                .flex().items_center().gap_1p5().px_2().h(px(26.)).rounded_md().text_sm()
                .focus_visible(|s| s.bg(theme.hover))
                .when(too_long, |d| d.opacity(0.5).cursor_default())
                .when(!too_long, |d| d.cursor_pointer().hover(|h| h.bg(theme.hover)))
                .child(assets::icon(assets::Icon::Quote, 14.))
                .child(if too_long { "Shorten selection" } else { "Cite" })
                .on_click(move |_, window, cx| {
                    if too_long {
                        return;
                    }
                    if let Some(selected) = selection.selected() {
                        on_cite(&selected, window, cx);
                    }
                }),
        )
}

/// Each occurrence of the highlighted query: its fragment, its range there,
/// and whether it is the current one. When the rendered text has fewer
/// occurrences than the source, the last one stands in for the current.
fn found(fragments: &[Fragment], highlight: Highlight) -> (Highlight, Vec<(usize, Range<usize>, bool)>) {
    let mut found = Vec::new();
    for (i, fragment) in fragments.iter().enumerate() {
        let folded = super::find::fold(&fragment.text);
        found.extend(super::find::ranges(&folded, &highlight.query).map(|range| (i, range, false)));
    }
    if let Some(current) = highlight.current {
        if let Some(last) = found.len().checked_sub(1) {
            found[current.min(last)].2 = true;
        }
    }
    (highlight, found)
}

// When the pointer is in a gap, use the closest text fragment. This also
// handles a drag past either end of the message and side-by-side table cells.
fn locate(fragments: &[Fragment], at: Point<Pixels>) -> Position {
    let (fragment, hit) = fragments
        .iter()
        .enumerate()
        .min_by_key(|(_, f)| {
            let bounds = f.visible_bounds();
            let dy = (bounds.top() - at.y)
                .max(at.y - bounds.bottom())
                .max(px(0.));
            let dx = (bounds.left() - at.x)
                .max(at.x - bounds.right())
                .max(px(0.));
            (dy, dx)
        })
        .expect("a selectable message has text");
    locate_in(fragment, hit, at)
}

fn locate_in(fragment: usize, hit: &Fragment, at: Point<Pixels>) -> Position {
    let origin = hit.layout.bounds().origin;
    let height = hit.layout.line_height();
    let mut top = origin.y;
    let mut offset = 0;
    if at.y >= top {
        for line in hit.layout.line_layouts() {
            let line_height = height * (line.wrap_boundaries.len() + 1) as f32;
            if at.y < top + line_height {
                let local = point(at.x - origin.x, at.y - top);
                let byte = line
                    .closest_index_for_position(local, height)
                    .unwrap_or_else(|i| i);
                return Position {
                    fragment,
                    byte: offset + byte,
                };
            }
            top += line_height;
            offset += line.len() + 1;
        }
        offset = hit.text.len();
    }
    Position {
        fragment,
        byte: offset,
    }
}

fn code_selection(text: &str, byte: usize, clicks: usize) -> Range<usize> {
    let byte = text.floor_char_boundary(byte.min(text.len()));
    let start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
    let end = text[byte..].find('\n').map_or(text.len(), |i| byte + i);
    if clicks == 2 && start < end {
        let at = (byte - start).min(end - start - 1);
        if let Some((offset, word)) = text[start..end].split_word_bound_indices()
            .find(|&(offset, word)| at < offset + word.len())
        {
            return start + offset..start + offset + word.len();
        }
    }
    start..end
}

impl Fragment {
    fn visible_bounds(&self) -> Bounds<Pixels> {
        self.clip(self.layout.bounds())
    }

    fn clip(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        self.scroll.as_ref().map_or(bounds, |scroll| bounds.intersect(&scroll.bounds()))
    }

    /// Visits each visual row of the text with its line's layout, the line's
    /// byte offset in the fragment, the row's byte range within the line, and
    /// the bounds of the row's glyphs.
    fn rows(&self, mut visit: impl FnMut(&LineLayout, usize, Range<usize>, Bounds<Pixels>)) {
        let origin = self.layout.bounds().origin;
        let height = self.layout.line_height();
        let mut y = origin.y;
        let mut offset = 0;
        for line in self.layout.line_layouts() {
            let layout = &line.unwrapped_layout;
            let ends = line
                .wrap_boundaries
                .iter()
                .map(|boundary| layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index)
                .chain(std::iter::once(line.len()));
            let mut row_start = 0;
            for row_end in ends {
                let width = layout.x_for_index(row_end) - layout.x_for_index(row_start);
                let bounds = Bounds::new(point(origin.x, y), size(width, height));
                visit(layout, offset, row_start..row_end, bounds);
                row_start = row_end;
                y += height;
            }
            offset += line.len() + 1;
        }
    }

    /// Fill `range` and return the bounds of its first row and the bottom of its last.
    fn paint(&self, range: Range<usize>, color: Hsla, window: &mut Window) -> Option<(Bounds<Pixels>, Pixels)> {
        let mut first = None;
        let mut bottom = px(0.);
        self.rows(|layout, offset, row, bounds| {
            let start = row.start.max(range.start.saturating_sub(offset));
            let end = row.end.min(range.end.saturating_sub(offset));
            if start < end {
                let left = layout.x_for_index(start) - layout.x_for_index(row.start);
                let right = layout.x_for_index(end) - layout.x_for_index(row.start);
                let bounds = self.clip(Bounds::new(
                    point(bounds.left() + left, bounds.top()),
                    size(right - left, bounds.size.height),
                ));
                if !bounds.is_empty() {
                    window.paint_quad(fill(bounds, color));
                }
                first.get_or_insert(bounds);
                bottom = bounds.bottom();
            }
        });
        first.map(|first| (first, bottom))
    }
}
