use std::fs::File;
use std::io;
use std::sync::Arc;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::{Event, PollMode, Poller};

/// Keep shutdown bounded even if the shell ignores the PTY's hangup signal.
pub(super) struct OwnedPty {
    inner: Pty,
    reaped: bool,
}

impl OwnedPty {
    pub fn new(inner: Pty) -> Self {
        Self {
            inner,
            reaped: false,
        }
    }
}

impl Drop for OwnedPty {
    fn drop(&mut self) {
        if !self.reaped {
            // SAFETY: this is our child PID. Only this PTY can reap the child,
            // so the PID cannot be reused until the inner PTY is dropped.
            unsafe { libc::kill(self.inner.child().id() as libc::pid_t, libc::SIGKILL) };
        }
    }
}

impl EventedReadWrite for OwnedPty {
    type Reader = File;
    type Writer = File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        // SAFETY: the inner PTY owns the file descriptors for our entire lifetime.
        unsafe { self.inner.register(poll, interest, mode) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.inner.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.inner.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self.inner.reader()
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.inner.writer()
    }
}

impl EventedPty for OwnedPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        let event = self.inner.next_child_event();
        self.reaped |= matches!(event, Some(ChildEvent::Exited(_)));
        event
    }
}

impl OnResize for OwnedPty {
    fn on_resize(&mut self, size: WindowSize) {
        self.inner.on_resize(size);
    }
}
