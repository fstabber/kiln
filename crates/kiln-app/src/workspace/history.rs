//! The threads shown before, so going back and forward works like a browser.

/// How many threads each direction remembers.
const LIMIT: usize = 100;

#[derive(Default)]
pub(crate) struct History {
    back: Vec<u64>,
    forward: Vec<u64>,
}

impl History {
    /// Remember leaving `from` for another thread. A new path drops the way forward.
    pub fn leave(&mut self, from: u64) {
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// The thread before `current`, skipping threads `open` can no longer show.
    pub fn back(&mut self, current: Option<u64>, open: impl Fn(u64) -> bool) -> Option<u64> {
        step(&mut self.back, &mut self.forward, current, open)
    }

    /// The thread `back` left, skipping threads `open` can no longer show.
    pub fn forward(&mut self, current: Option<u64>, open: impl Fn(u64) -> bool) -> Option<u64> {
        step(&mut self.forward, &mut self.back, current, open)
    }
}

fn step(from: &mut Vec<u64>, to: &mut Vec<u64>, current: Option<u64>, open: impl Fn(u64) -> bool) -> Option<u64> {
    while let Some(id) = from.pop() {
        if Some(id) != current && open(id) {
            to.extend(current);
            return Some(id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_back_and_forward_through_visited_threads() {
        let mut history = History::default();
        history.leave(1);
        history.leave(2);
        let all = |_| true;
        assert_eq!(history.back(Some(3), all), Some(2));
        assert_eq!(history.back(Some(2), all), Some(1));
        assert_eq!(history.back(Some(1), all), None);
        assert_eq!(history.forward(Some(1), all), Some(2));
        assert_eq!(history.forward(Some(2), all), Some(3));
        assert_eq!(history.forward(Some(3), all), None);
    }

    #[test]
    fn a_new_visit_drops_the_way_forward_and_gone_threads_are_skipped() {
        let mut history = History::default();
        history.leave(1);
        history.leave(2);
        assert_eq!(history.back(Some(3), |_| true), Some(2));
        history.leave(2);
        assert_eq!(history.forward(Some(4), |_| true), None);
        assert_eq!(history.back(Some(4), |id| id != 2), Some(1));
    }
}
