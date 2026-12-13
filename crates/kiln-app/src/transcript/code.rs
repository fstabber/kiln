//! Bounded syntax coloring for fenced code, cached independently of frame rendering.
use crate::theme::{Theme, MONO};
use gpui::{
    canvas, fill, font, point, prelude::*, px, rgb, size, Bounds, CursorStyle, DispatchPhase,
    HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle,
    SharedString, StyledText, TextRun, Window,
};
use std::{cell::{Cell, RefCell}, collections::VecDeque, rc::Rc, sync::OnceLock};
use syntect::{
    easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet, util::LinesWithEndings,
};

const MAX_BYTES: usize = 32 * 1024;
const CACHE_SIZE: usize = 16;
struct Cached {
    language: String,
    text: SharedString,
    dark: bool,
    runs: Vec<TextRun>,
}
thread_local! {
    static CACHE: RefCell<VecDeque<Cached>> = const { RefCell::new(VecDeque::new()) };
}

#[derive(Clone, Default)]
pub(super) struct Scroll {
    pub handle: ScrollHandle,
    grab: Rc<Cell<Option<Pixels>>>,
}

impl Scroll {
    pub(super) fn bar(self, theme: Theme) -> impl IntoElement {
        let Self { handle, grab } = self;
        canvas(
            {
                let handle = handle.clone();
                move |bounds, window, _| {
                    (handle.max_offset().x > px(0.) && bounds.size.width > px(16.))
                        .then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal))
                }
            },
            move |bounds, hitbox, window, _| {
                let Some(hitbox) = hitbox else { return };
                let overflow = handle.max_offset().x;
                let viewport = handle.bounds().size.width;
                let width = bounds.size.width;
                let thumb_width = (width * (viewport / (viewport + overflow))).max(px(16.));
                let travel = width - thumb_width;
                let left = bounds.left();
                let thumb_left = left + travel * (-handle.offset().x / overflow);
                let mut thumb = fill(
                    Bounds::new(point(thumb_left, bounds.bottom() - px(7.)), size(thumb_width, px(3.))),
                    theme.muted.alpha(if grab.get().is_some() || hitbox.is_hovered(window) { 0.85 } else { 0.56 }),
                );
                thumb.corner_radii = px(1.5).into();
                window.paint_quad(thumb);
                window.set_cursor_style(CursorStyle::Arrow, &hitbox);

                let scroll_to = move |x: Pixels, anchor: Pixels, window: &mut Window| {
                    let progress = ((x - left - anchor) / travel).clamp(0., 1.);
                    handle.set_offset(point(-overflow * progress, px(0.)));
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
                    let within_thumb = event.position.x - thumb_left;
                    let anchor = if (px(0.)..=thumb_width).contains(&within_thumb) {
                        within_thumb
                    } else {
                        thumb_width / 2.
                    };
                    start_grab.set(Some(anchor));
                    scroll_to(event.position.x, anchor, window);
                    cx.stop_propagation();
                });
                let moving_grab = grab.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                        if let Some(anchor) = moving_grab.get() {
                            drag_scroll(event.position.x, anchor, window);
                            cx.stop_propagation();
                        }
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                        && grab.take().is_some()
                    {
                        window.refresh();
                    }
                });
            },
        )
        .absolute().left_4().right_4().bottom_0().h(px(12.))
    }
}

pub fn render(language: &str, text: SharedString, theme: Theme) -> StyledText {
    let runs = CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(at) = cache.iter().position(|item| {
            item.language == language && item.text == text && item.dark == theme.dark
        }) {
            let item = cache.remove(at).unwrap();
            let runs = item.runs.clone();
            cache.push_back(item);
            return Some(runs);
        }
        let runs = highlights(language, &text, theme.dark)?;
        if cache.len() == CACHE_SIZE {
            cache.pop_front();
        }
        cache.push_back(Cached {
            language: language.to_owned(),
            text: text.clone(),
            dark: theme.dark,
            runs: runs.clone(),
        });
        Some(runs)
    });
    let styled = StyledText::new(text);
    match runs {
        Some(runs) => styled.with_runs(runs),
        None => styled,
    }
}

fn highlights(language: &str, text: &str, dark: bool) -> Option<Vec<TextRun>> {
    if language.is_empty() || text.len() > MAX_BYTES || text.lines().any(|line| line.len() > 4096) {
        return None;
    }
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let syntaxes = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let token = match language.split_whitespace().next()? {
        "shell" | "console" | "bash" | "zsh" => "sh",
        "rust" => "rs",
        "python" => "py",
        "javascript" => "js",
        "typescript" => "ts",
        "yml" => "yaml",
        other => other,
    };
    let syntax = syntaxes.find_syntax_by_token(token)?;
    let themes = THEMES.get_or_init(ThemeSet::load_defaults);
    let palette = themes.themes.get(if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    })?;
    let mut highlighter = HighlightLines::new(syntax, palette);
    let face = font(MONO);
    let mut runs: Vec<TextRun> = Vec::new();
    for line in LinesWithEndings::from(text) {
        for (style, source) in highlighter.highlight_line(line, syntaxes).ok()? {
            let c = style.foreground;
            let color = rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into();
            if let Some(last) = runs.last_mut().filter(|last| last.color == color) {
                last.len += source.len();
            } else {
                runs.push(TextRun {
                    len: source.len(),
                    font: face.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
        }
    }
    Some(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coloring_preserves_unicode_and_multiline_source() {
        let text = "fn main() {\n    println!(\"héllo 🦀\"); // comment\n}\n";
        for dark in [false, true] {
            let runs = highlights("rust", text, dark).unwrap();
            let mut offset = 0;
            for run in &runs {
                offset += run.len;
                assert!(text.is_char_boundary(offset));
            }
            assert_eq!(offset, text.len());
            assert!(runs.windows(2).any(|pair| pair[0].color != pair[1].color));
        }
    }
    #[test]
    fn unsupported_and_large_blocks_fall_back_to_plain_text() {
        assert!(highlights("unknown-language", "text", false).is_none());
        assert!(highlights("rs", &"x".repeat(MAX_BYTES + 1), true).is_none());
        assert!(highlights("rs", &"x".repeat(4097), true).is_none());
    }
}
