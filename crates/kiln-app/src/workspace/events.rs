use kiln_agent::AgentEvent;

/// Merge only adjacent deltas. A control or terminal event always retains its
/// position, and each batch is bounded even when the producer stays busy.
pub(super) struct Events {
    receiver: async_channel::Receiver<AgentEvent>,
    pending: Option<AgentEvent>,
}

impl Events {
    pub fn new(receiver: async_channel::Receiver<AgentEvent>) -> Self {
        Self { receiver, pending: None }
    }

    pub async fn next(&mut self) -> Option<AgentEvent> {
        let event = match self.pending.take() {
            Some(event) => event,
            None => self.receiver.recv().await.ok()?,
        };
        let AgentEvent::TextDelta(mut text) = event else { return Some(event) };
        for _ in 0..64 {
            if text.len() >= 64 * 1024 { break; }
            match self.receiver.try_recv() {
                Ok(AgentEvent::TextDelta(next)) => text.push_str(&next),
                Ok(event) => { self.pending = Some(event); break; }
                Err(_) => break,
            }
        }
        Some(AgentEvent::TextDelta(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batching_preserves_control_events_and_the_final_delta() {
        use std::{future::Future, task::{Context, Poll, Waker}};
        let mut test = Box::pin(async {
            let (sender, receiver) = async_channel::unbounded();
            for event in [
                AgentEvent::TextDelta("a".into()), AgentEvent::TextDelta("b".into()),
                AgentEvent::Notice("approval".into()), AgentEvent::TextDelta("c".into()),
                AgentEvent::Done { error: None },
            ] { sender.send_blocking(event).unwrap(); }
            drop(sender);
            let mut events = Events::new(receiver);
            assert_eq!(events.next().await, Some(AgentEvent::TextDelta("ab".into())));
            assert_eq!(events.next().await, Some(AgentEvent::Notice("approval".into())));
            assert_eq!(events.next().await, Some(AgentEvent::TextDelta("c".into())));
            assert_eq!(events.next().await, Some(AgentEvent::Done { error: None }));
            assert_eq!(events.next().await, None);
        });
        assert!(matches!(test.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(())));
    }
}
