use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{RenderableContent, point_to_viewport};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui::{
    App, Bounds, Context, CursorStyle, ElementInputHandler, Font, FontStyle, FontWeight,
    MouseButton, Pixels, Point, Render, Rgba, SharedString, TextAlign, TextRun, UnderlineStyle,
    Window, canvas, div, fill, font, point, prelude::*, px, rgb, size,
};

use super::{GridSize, Terminal};
use crate::theme::{MONO, Theme};

const TERMINAL_FONT: &str = if cfg!(windows) { "Consolas" } else { MONO };
const FONT_SIZE: Pixels = px(13.);
const LINE: Pixels = px(17.);
const PAD_X: Pixels = px(10.);
const PAD_Y: Pixels = px(6.);

#[derive(Clone, Copy, Default)]
pub(super) struct Geometry {
    pub bounds: Bounds<Pixels>,
    pub cell_width: Pixels,
}

impl Geometry {
    fn new(bounds: Bounds<Pixels>, width: Pixels) -> Self {
        Self {
            bounds: Bounds::new(
                bounds.origin + point(PAD_X, PAD_Y),
                size(
                    (bounds.size.width - PAD_X * 2.).max(px(0.)),
                    (bounds.size.height - PAD_Y * 2.).max(px(0.)),
                ),
            ),
            cell_width: width,
        }
    }

    fn dimensions(self) -> GridSize {
        GridSize {
            columns: ((f32::from(self.bounds.size.width) / f32::from(self.cell_width).max(1.))
                as u16)
                .max(2),
            rows: ((f32::from(self.bounds.size.height) / f32::from(LINE)) as u16).max(1),
            cell_width: f32::from(self.cell_width).round() as u16,
            cell_height: f32::from(LINE) as u16,
        }
    }

    fn cell(self, column: usize, row: usize, columns: usize) -> Bounds<Pixels> {
        Bounds::new(
            self.bounds.origin + point(self.cell_width * column as f32, LINE * row as f32),
            size(self.cell_width * columns as f32, LINE),
        )
    }

    pub fn hit(self, p: Point<Pixels>) -> (usize, usize, alacritty_terminal::index::Side) {
        use alacritty_terminal::index::Side;
        let x = f32::from(p.x - self.bounds.origin.x).max(0.) / f32::from(self.cell_width).max(1.);
        let y = f32::from(p.y - self.bounds.origin.y).max(0.) / f32::from(LINE);
        let dim = self.dimensions();
        (
            (x as usize).min(dim.columns as usize - 1),
            (y as usize).min(dim.rows as usize - 1),
            if x.fract() < 0.5 {
                Side::Left
            } else {
                Side::Right
            },
        )
    }
}

impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let layout = entity.clone();
        let focus = self.focus.clone();
        div()
            .id("shell")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(self.theme.fill)
            .track_focus(&self.focus)
            .key_context("Terminal")
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &crate::text_input::Copy, _, cx| this.copy(cx)))
            .on_action(
                cx.listener(|this, _: &crate::text_input::Paste, _, cx| this.paste_clipboard(cx)),
            )
            .on_action(
                cx.listener(|this, _: &crate::text_input::SelectAll, _, cx| this.select_all(cx)),
            )
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .capture_any_mouse_up(cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::wheel))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let font_id = window.text_system().resolve_font(&font(TERMINAL_FONT));
                        let width = window
                            .text_system()
                            .advance(font_id, FONT_SIZE, 'M')
                            .map_or(px(8.), |advance| advance.width)
                            .max(px(1.));
                        let geometry = Geometry::new(bounds, width);
                        layout.update(cx, |this, _| {
                            this.screen = geometry;
                            this.resize(geometry.dimensions());
                        });
                    },
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        entity.update(cx, |this, cx| {
                            this.paint(focus.is_focused(window), window, cx)
                        });
                    },
                )
                .size_full(),
            )
            .children(self.exit_status.as_ref().map(|status| {
                div()
                    .absolute()
                    .bottom_1()
                    .right_2()
                    .px_2()
                    .rounded_md()
                    .bg(self.theme.card)
                    .text_xs()
                    .text_color(self.theme.muted)
                    .child(status.clone())
            }))
    }
}

/// Adjacent cells with the same appearance can be shaped together. Each run
/// starts at its grid column so wide glyphs and fallback fonts cannot shift the next run.
#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Rgba,
    bg: Rgba,
    flags: Flags,
}

struct Run {
    column: usize,
    row: usize,
    columns: usize,
    text: String,
    style: Style,
    fixed_width: bool,
}

impl Terminal {
    fn paint(&self, focused: bool, window: &mut Window, cx: &mut App) {
        let screen = self.screen;
        let theme = self.theme;
        let (runs, cursor, scroll) = {
            let grid = self.grid.lock();
            let content = grid.renderable_content();
            let cursor = point_to_viewport(content.display_offset, content.cursor.point)
                .filter(|_| !self.exited && content.cursor.shape != CursorShape::Hidden)
                .map(|location| (location, content.cursor.shape));
            let runs = visible_runs(content, theme, cursor.filter(|_| focused));
            (
                runs,
                cursor,
                (
                    grid.grid().display_offset(),
                    grid.history_size(),
                    grid.screen_lines(),
                ),
            )
        };

        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: screen.bounds,
            }),
            |window| {
                let base_font = font(TERMINAL_FONT);
                for run in &runs {
                    if run.style.bg != theme.fill {
                        window.paint_quad(fill(
                            screen.cell(run.column, run.row, run.columns),
                            run.style.bg,
                        ));
                    }
                }
                for run in runs {
                    if run.text.trim().is_empty()
                        && !run
                            .style
                            .flags
                            .intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
                    {
                        continue;
                    }
                    let origin = screen.cell(run.column, run.row, run.columns).origin;
                    paint_text(
                        run.text.into(),
                        run.style,
                        base_font.clone(),
                        origin,
                        window,
                        cx,
                    );
                }
                if let Some((at, shape)) = cursor {
                    let cell = screen.cell(at.column.0, at.line, 1);
                    if !focused || shape == CursorShape::HollowBlock {
                        window.paint_quad(gpui::outline(
                            cell,
                            theme.muted,
                            gpui::BorderStyle::default(),
                        ));
                    } else if shape == CursorShape::Beam {
                        window.paint_quad(fill(
                            Bounds::new(cell.origin, size(px(1.5), LINE)),
                            theme.text,
                        ));
                    } else if shape == CursorShape::Underline {
                        window.paint_quad(fill(
                            Bounds::new(
                                cell.origin + point(px(0.), LINE - px(2.)),
                                size(screen.cell_width, px(2.)),
                            ),
                            theme.text,
                        ));
                    }
                    if focused && !self.marked.is_empty() {
                        let style = Style {
                            fg: theme.text,
                            bg: theme.card,
                            flags: Flags::UNDERLINE,
                        };
                        let width = screen.cell_width * self.marked.chars().count() as f32;
                        window.paint_quad(fill(
                            Bounds::new(cell.origin, size(width, LINE)),
                            theme.card,
                        ));
                        paint_text(
                            self.marked.clone().into(),
                            style,
                            base_font,
                            cell.origin,
                            window,
                            cx,
                        );
                    }
                }
            },
        );

        let (offset, history, lines) = scroll;
        if history > 0 {
            let height = screen.bounds.size.height;
            let thumb = (height * (lines as f32 / (history + lines) as f32))
                .max(px(14.))
                .min(height);
            let top = (height - thumb) * (1. - offset as f32 / history as f32);
            let origin = screen.bounds.top_right() + point(px(4.), top);
            window.paint_quad(fill(
                Bounds::new(origin, size(px(3.), thumb)),
                theme.muted.opacity(0.45),
            ));
        }
    }

    pub(super) fn cursor_bounds(&self) -> Bounds<Pixels> {
        let grid = self.grid.lock();
        let cursor = grid.renderable_content().cursor.point;
        self.screen
            .cell(cursor.column.0, cursor.line.0.max(0) as usize, 1)
    }
}

fn paint_text(
    text: SharedString,
    style: Style,
    mut font: Font,
    origin: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if style.flags.contains(Flags::BOLD) {
        font.weight = FontWeight::BOLD;
    }
    if style.flags.contains(Flags::ITALIC) {
        font.style = FontStyle::Italic;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: style.fg.into(),
        background_color: None,
        underline: style
            .flags
            .intersects(Flags::ALL_UNDERLINES)
            .then_some(UnderlineStyle {
                color: Some(style.fg.into()),
                thickness: px(1.),
                wavy: style.flags.contains(Flags::UNDERCURL),
            }),
        strikethrough: style
            .flags
            .contains(Flags::STRIKEOUT)
            .then_some(gpui::StrikethroughStyle {
                color: Some(style.fg.into()),
                thickness: px(1.),
            }),
    };
    let line = window
        .text_system()
        .shape_line(text, FONT_SIZE, &[run], None);
    let _ = line.paint(origin, LINE, TextAlign::Left, None, window, cx);
}

fn visible_runs(
    content: RenderableContent<'_>,
    theme: Theme,
    cursor: Option<(alacritty_terminal::index::Point<usize>, CursorShape)>,
) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for cell in content.display_iter {
        let Some(at) = point_to_viewport(content.display_offset, cell.point) else {
            continue;
        };
        let row = at.line;
        let column = at.column.0;
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let columns = if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else {
            1
        };
        let mut fg = color(cell.fg, content.colors, theme);
        let mut bg = color(cell.bg, content.colors, theme);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.intersects(Flags::DIM) {
            fg = rgb(((fg.r * 160.) as u32) << 16
                | ((fg.g * 160.) as u32) << 8
                | (fg.b * 160.) as u32);
        }
        if content.selection.is_some_and(|selection| {
            selection.contains(cell.point)
                || (columns == 2
                    && selection.contains(alacritty_terminal::index::Point::new(
                        cell.point.line,
                        cell.point.column + 1,
                    )))
        }) {
            fg = theme.text;
            bg = theme.selected;
        }
        if cursor == Some((at, CursorShape::Block)) {
            bg = theme.text;
            fg = theme.fill;
        }
        let flags =
            cell.flags & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        let style = Style { fg, bg, flags };
        let ch = if cell
            .flags
            .intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER)
            || cell.c.is_control()
        {
            ' '
        } else {
            cell.c
        };
        let fixed_width = ch.is_ascii() && cell.zerowidth().is_none();
        let last = runs.last_mut().filter(|run| {
            fixed_width
                && run.fixed_width
                && run.row == row
                && run.column + run.columns == column
                && run.style == style
        });
        let run = match last {
            Some(run) => run,
            None => {
                runs.push(Run {
                    column,
                    row,
                    columns: 0,
                    text: String::new(),
                    style,
                    fixed_width,
                });
                runs.last_mut().unwrap()
            }
        };
        run.columns += columns;
        run.text.push(ch);
        if !cell.flags.contains(Flags::HIDDEN) {
            if let Some(extra) = cell.zerowidth() {
                run.text.extend(extra);
            }
        }
    }
    runs
}

fn color(color: Color, colors: &alacritty_terminal::term::color::Colors, theme: Theme) -> Rgba {
    let rgb = match color {
        Color::Spec(spec) => spec,
        Color::Named(named) => colors[named].unwrap_or_else(|| palette(named as usize, theme)),
        Color::Indexed(index) => {
            colors[index as usize].unwrap_or_else(|| palette(index as usize, theme))
        }
    };
    gpui::rgb((u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b))
}

pub(super) fn palette(index: usize, theme: Theme) -> Rgb {
    const DARK: [u32; 16] = [
        0x262321, 0xe08277, 0x86bd8f, 0xd8b465, 0x83aee4, 0xc99cda, 0x85c6c0, 0xd9d3ca, 0x88817b,
        0xffaaa0, 0xa2d7a8, 0xf0cd88, 0xaacbfc, 0xe5b7f4, 0xaaece1, 0xf4eee5,
    ];
    const LIGHT: [u32; 16] = [
        0x35312d, 0xa3302e, 0x326b3d, 0x786117, 0x315e9d, 0x854997, 0x236b67, 0x77706a, 0x69625d,
        0xb83f3b, 0x437a4a, 0x86691c, 0x396eae, 0x985ca9, 0x2d7771, 0x4c453e,
    ];
    let from = |color: u32| Rgb {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    };
    let from_theme = |color: Rgba| Rgb {
        r: (color.r * 255.).round() as u8,
        g: (color.g * 255.).round() as u8,
        b: (color.b * 255.).round() as u8,
    };
    match index {
        0..=15 => from(if theme.dark {
            DARK[index]
        } else {
            LIGHT[index]
        }),
        16..=231 => {
            let n = index - 16;
            let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
            Rgb {
                r: level(n / 36),
                g: level(n / 6 % 6),
                b: level(n % 6),
            }
        }
        232..=255 => {
            let v = (8 + 10 * (index - 232)) as u8;
            Rgb { r: v, g: v, b: v }
        }
        i if i == NamedColor::Background as usize => from_theme(theme.fill),
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            let mut value = palette(i - NamedColor::DimBlack as usize, theme);
            value.r = (f32::from(value.r) * 0.65) as u8;
            value.g = (f32::from(value.g) * 0.65) as u8;
            value.b = (f32::from(value.b) * 0.65) as u8;
            value
        }
        _ => from_theme(theme.text),
    }
}
