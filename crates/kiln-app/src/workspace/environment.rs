use super::{sidebar::ThreadLocation, window_controls, Workspace};
use gpui::{App, Context, Div, Focusable, KeyDownEvent, Window};

impl Workspace {
    pub(crate) fn active_sidebar_thread(&self, cx: &App) -> Option<ThreadLocation> {
        if self.showing_remote {
            self.remote.read(cx).selected.map(ThreadLocation::Server)
        } else {
            self.host().map(ThreadLocation::Local)
        }
    }

    pub(crate) fn open_sidebar_thread(
        &mut self,
        thread: ThreadLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        match thread {
            ThreadLocation::Local(id) => {
                self.select(Some(id), cx);
                window.focus(&self.input.focus_handle(cx), cx);
            }
            ThreadLocation::Server(id) => {
                let opened = self.remote.update(cx, |remote, cx| {
                    remote.select(id, cx);
                    remote.selected == Some(id)
                });
                if opened {
                    self.showing_remote = true;
                    window.focus(&self.focus, cx);
                    self.remote
                        .update(cx, |remote, cx| remote.focus(window, cx));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn environment_settings(&self, cx: &mut Context<Self>) -> Div {
        self.remote
            .update(cx, |remote, cx| remote.connection_settings(cx))
    }

    pub(super) fn remote_thread_view(&self, cx: &mut Context<Self>) -> Div {
        self.remote.update(cx, |remote, cx| {
            remote.thread_view(window_controls::INSET, cx)
        })
    }

    pub(super) fn on_remote_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &ev.keystroke;
        if key.key == "tab"
            && !(key.modifiers.control
                || key.modifiers.alt
                || key.modifiers.platform
                || key.modifiers.function)
        {
            if key.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
        } else if key.key == "escape" && !ev.is_held && self.menu.take().is_some() {
            cx.stop_propagation();
            cx.notify();
        }
    }
}
