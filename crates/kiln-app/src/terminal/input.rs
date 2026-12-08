use std::ops::Range;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollEvent,
    UTF16Selection, Window,
};

use super::Terminal;

impl Terminal {
    pub(super) fn key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let m = ev.keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        let scroll_boundary = if mac {
            m.platform && m.shift && !m.control && !m.alt
        } else {
            m.control && m.shift && !m.alt
        };
        if scroll_boundary {
            match key {
                "home" => {
                    self.scroll(Scroll::Top, cx);
                    cx.stop_propagation();
                    return;
                }
                "end" => {
                    self.scroll(Scroll::Bottom, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if m.shift && !m.alt && !m.control && !m.platform {
            match key {
                "pageup" => {
                    self.scroll(Scroll::PageUp, cx);
                    cx.stop_propagation();
                    return;
                }
                "pagedown" => {
                    self.scroll(Scroll::PageDown, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if m.platform || !self.marked.is_empty() {
            return;
        }
        let mode = *self.grid.lock().mode();
        if let Some(bytes) = key_bytes(&ev.keystroke, mode) {
            self.type_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn copy(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.grid.lock().selection_to_string() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste(&text, cx);
        }
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let bracketed = self.grid.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = if bracketed {
            // Escape and C1 CSI could terminate the paste and inject a command.
            format!(
                "\x1b[200~{}\x1b[201~",
                text.replace(['\x1b', '\u{009b}'], "")
            )
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.type_bytes(text.into_bytes(), cx);
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut term = self.grid.lock();
        let start = Point::new(Line(-(term.history_size() as i32)), Column(0));
        let end = Point::new(
            Line(term.screen_lines() as i32 - 1),
            Column(term.columns() - 1),
        );
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        term.selection = Some(selection);
        cx.notify();
    }

    fn scroll(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.grid.lock().scroll_display(scroll);
        cx.notify();
    }

    pub(super) fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 17.,
            ScrollDelta::Lines(delta) => delta.y * 3.,
        };
        self.wheel_remainder += delta;
        let lines = self.wheel_remainder as i32;
        self.wheel_remainder -= lines as f32;
        cx.stop_propagation();
        if lines == 0 {
            return;
        }
        let mode = *self.grid.lock().mode();
        let direction = lines > 0;
        if !event.modifiers.shift && mode.intersects(TermMode::MOUSE_MODE) {
            let code = if direction { 64 } else { 65 };
            self.report_mouse(
                code,
                event.position,
                event.modifiers,
                false,
                mode,
                lines.unsigned_abs(),
            );
        } else if !event.modifiers.shift
            && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        {
            let key = if direction { b'A' } else { b'B' };
            self.send([b'\x1b', b'O', key].repeat(lines.unsigned_abs().min(64) as usize));
        } else {
            self.scroll(Scroll::Delta(lines), cx);
        }
    }

    pub(super) fn mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let Some(button) = mouse_code(ev.button) else {
            return;
        };
        let mode = *self.grid.lock().mode();
        if !ev.modifiers.shift && mode.intersects(TermMode::MOUSE_MODE) {
            self.mouse_button = Some(button);
            self.report_mouse(button, ev.position, ev.modifiers, false, mode, 1);
            return;
        }
        if ev.button != MouseButton::Left {
            return;
        }
        self.selecting = true;
        let (column, row, side) = self.screen.hit(ev.position);
        let mut term = self.grid.lock();
        let point = Point::new(
            Line(row as i32 - term.grid().display_offset() as i32),
            Column(column),
        );
        let ty = match ev.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        term.selection = Some(Selection::new(ty, point, side));
        cx.notify();
    }

    pub(super) fn mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.dragging() && self.selecting {
            let (column, row, side) = self.screen.hit(ev.position);
            let mut term = self.grid.lock();
            let point = Point::new(
                Line(row as i32 - term.grid().display_offset() as i32),
                Column(column),
            );
            if let Some(selection) = &mut term.selection {
                selection.update(point, side);
                cx.notify();
            }
            return;
        }
        let mode = *self.grid.lock().mode();
        let button = ev.pressed_button.and(self.mouse_button);
        if !ev.modifiers.shift
            && (mode.contains(TermMode::MOUSE_MOTION)
                || (button.is_some() && mode.contains(TermMode::MOUSE_DRAG)))
        {
            self.report_mouse(
                32 + button.unwrap_or(3),
                ev.position,
                ev.modifiers,
                false,
                mode,
                1,
            );
        }
    }

    pub(super) fn mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if ev.button == MouseButton::Left {
            self.selecting = false;
        }
        if let Some(button) = self
            .mouse_button
            .filter(|&button| mouse_code(ev.button) == Some(button))
        {
            self.mouse_button = None;
            let mode = *self.grid.lock().mode();
            if mode.intersects(TermMode::MOUSE_MODE) {
                self.report_mouse(button, ev.position, ev.modifiers, true, mode, 1);
            }
        }
    }

    fn report_mouse(
        &self,
        code: u8,
        position: gpui::Point<Pixels>,
        modifiers: Modifiers,
        release: bool,
        mode: TermMode,
        repeat: u32,
    ) {
        let (x, y, _) = self.screen.hit(position);
        let mask = u8::from(modifiers.shift) * 4
            + u8::from(modifiers.alt) * 8
            + u8::from(modifiers.control) * 16;
        let bytes = if mode.contains(TermMode::SGR_MOUSE) {
            format!(
                "\x1b[<{};{};{}{}",
                code + mask,
                x + 1,
                y + 1,
                if release { 'm' } else { 'M' }
            )
            .into_bytes()
        } else if mode.contains(TermMode::UTF8_MOUSE) {
            format!(
                "\x1b[M{}{}{}",
                char::from((if release { 3 } else { code }) + mask + 32),
                char::from_u32((x + 33) as u32).unwrap_or(' '),
                char::from_u32((y + 33) as u32).unwrap_or(' ')
            )
            .into_bytes()
        } else if x < 223 && y < 223 {
            vec![
                b'\x1b',
                b'[',
                b'M',
                (if release { 3 } else { code }) + mask + 32,
                x as u8 + 33,
                y as u8 + 33,
            ]
        } else {
            return;
        };
        self.send(bytes.repeat(repeat.min(64) as usize));
    }
}

fn mouse_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

fn key_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = keystroke.modifiers;
    let key = keystroke.key.as_str();
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let cursor = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(cursor) = cursor {
        return Some(
            if modifier > 1 {
                format!("\x1b[1;{modifier}{cursor}")
            } else if mode.contains(TermMode::APP_CURSOR) {
                format!("\x1bO{cursor}")
            } else {
                format!("\x1b[{cursor}")
            }
            .into_bytes(),
        );
    }
    let ss3 = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(function) = ss3 {
        return Some(
            if modifier == 1 {
                format!("\x1bO{function}")
            } else {
                format!("\x1b[1;{modifier}{function}")
            }
            .into_bytes(),
        );
    }
    let code = match key {
        "insert" => 2,
        "delete" => 3,
        "pageup" => 5,
        "pagedown" => 6,
        "f5" => 15,
        "f6" => 17,
        "f7" => 18,
        "f8" => 19,
        "f9" => 20,
        "f10" => 21,
        "f11" => 23,
        "f12" => 24,
        _ => 0,
    };
    if code != 0 {
        return Some(
            if modifier == 1 {
                format!("\x1b[{code}~")
            } else {
                format!("\x1b[{code};{modifier}~")
            }
            .into_bytes(),
        );
    }
    if key == "tab" && m.shift {
        return Some(b"\x1b[Z".to_vec());
    }
    let byte = match key {
        "enter" => b'\r',
        "tab" => b'\t',
        "escape" => b'\x1b',
        "backspace" if m.control => b'\x08',
        "backspace" => b'\x7f',
        "space" | "@" | "2" if m.control => 0,
        "[" | "3" if m.control => 27,
        "\\" | "4" if m.control => 28,
        "]" | "5" if m.control => 29,
        "^" | "6" if m.control => 30,
        "_" | "-" | "7" if m.control => 31,
        "?" | "8" if m.control => 127,
        _ if m.control && !m.alt && key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() => {
            key.as_bytes()[0] & 31
        }
        _ if m.alt && !m.control && !cfg!(target_os = "macos") && key.len() == 1 => {
            return Some(
                [
                    b"\x1b".as_slice(),
                    keystroke.key_char.as_deref().unwrap_or(key).as_bytes(),
                ]
                .concat(),
            );
        }
        _ => return None,
    };
    Some(if m.alt {
        vec![b'\x1b', byte]
    } else {
        vec![byte]
    })
}

impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text: Vec<_> = self.marked.encode_utf16().collect();
        let value = String::from_utf16_lossy(text.get(range.clone())?);
        *actual = Some(range);
        Some(value)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = std::mem::take(&mut self.marked);
        self.type_bytes(text.into_bytes(), cx);
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.marked.is_empty() {
            self.marked.clear();
            cx.notify();
        }
        self.type_bytes(text.as_bytes().to_vec(), cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.to_owned();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(self.cursor_bounds())
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
