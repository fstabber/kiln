//! A pull request (or merge request) linked to a thread, and what changed in it.
//!
//! Kiln reads pull requests with the user's own `gh` or `glab`; this module
//! only models them and decides what is worth telling the thread.

use serde::{Deserialize, Serialize};

/// A pull request linked to a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    /// The pull request's web address.
    pub url: String,
    /// The thread hears about changes while this is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub watch: bool,
    /// What Kiln last read, so a change is reported once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<PullState>,
}

impl PullRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            watch: false,
            seen: None,
        }
    }

    /// The pull request's number from its address, such as 12 in `…/pull/12`
    /// or `…/merge_requests/12`.
    pub fn number(&self) -> Option<u64> {
        let url = self.url.split(['?', '#']).next()?.trim_end_matches('/');
        let (path, number) = url.rsplit_once('/')?;
        (path.ends_with("/pull") || path.ends_with("/pulls") || path.ends_with("/merge_requests"))
            .then(|| number.parse().ok())
            .flatten()
    }
}

/// Whether `text` looks like a pull or merge request address Kiln can read.
pub fn is_pull_request_url(text: &str) -> bool {
    let text = text.trim();
    let Some((host, path)) = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .and_then(|url| url.split_once('/'))
    else {
        return false;
    };
    !host.is_empty()
        && !host.contains('@')
        && path.split('/').count() >= 4
        && !text.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        && PullRequest::new(text).number().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Review {
    /// No review is required, or none was asked for.
    None,
    Required,
    Approved,
    ChangesRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Merge {
    Clean,
    Conflicts,
    /// The host has not worked it out yet.
    Unknown,
}

/// The checks on the pull request's latest commit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
}

impl Checks {
    pub fn total(&self) -> u32 {
        self.passed + self.failed + self.pending
    }
}

/// A pull request as its host last reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullState {
    pub number: u64,
    pub title: String,
    pub state: State,
    pub review: Review,
    pub merge: Merge,
    pub checks: Checks,
}

impl PullState {
    pub fn summary(&self) -> String {
        let state = match self.state {
            State::Open => "Open",
            State::Draft => "Draft",
            State::Merged => "Merged",
            State::Closed => "Closed",
        };
        let review = match self.review {
            Review::None => "No review requested",
            Review::Required => "Review required",
            Review::Approved => "Approved",
            Review::ChangesRequested => "Changes requested",
        };
        let merge = match self.merge {
            Merge::Clean => "No conflicts",
            Merge::Conflicts => "Merge conflicts",
            Merge::Unknown => "Merge status unknown",
        };
        let checks = self.checks;
        format!(
            "{state} · {review} · {merge} · {} passed, {} failed, {} pending",
            checks.passed, checks.failed, checks.pending
        )
    }

    /// The watch ends once the pull request is merged or closed.
    pub fn finished(&self) -> bool {
        matches!(self.state, State::Merged | State::Closed)
    }

    /// One line for each change since `before` that the thread should hear
    /// about. Checks are reported when they settle, not while they run.
    pub fn changes_since(&self, before: Option<&PullState>) -> Vec<String> {
        let Some(before) = before else {
            return Vec::new();
        };
        let mut changes = Vec::new();
        if self.state != before.state {
            changes.push(match self.state {
                State::Merged => "was merged".to_owned(),
                State::Closed => "was closed without merging".to_owned(),
                State::Open if before.state == State::Draft => "is ready for review".to_owned(),
                State::Open => "was reopened".to_owned(),
                State::Draft => "became a draft".to_owned(),
            });
        }
        if self.review != before.review {
            match self.review {
                Review::Approved => changes.push("was approved".to_owned()),
                Review::ChangesRequested => changes.push("has changes requested".to_owned()),
                Review::Required if before.review != Review::None => {
                    changes.push("needs a new review".to_owned())
                }
                _ => {}
            }
        }
        if self.merge != before.merge && self.merge == Merge::Conflicts {
            changes.push("has merge conflicts".to_owned());
        } else if before.merge == Merge::Conflicts && self.merge == Merge::Clean {
            changes.push("no longer has merge conflicts".to_owned());
        }
        let settled = self.checks.pending == 0 && self.checks.total() > 0;
        let was_settled = before.checks.pending == 0 && before.checks.total() > 0;
        if settled && (!was_settled || self.checks != before.checks) {
            changes.push(if self.checks.failed > 0 {
                format!(
                    "checks failed ({} of {})",
                    self.checks.failed,
                    self.checks.total()
                )
            } else {
                format!("checks passed ({})", self.checks.total())
            });
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> PullState {
        PullState {
            number: 7,
            title: "Add a thing".into(),
            state: State::Open,
            review: Review::Required,
            merge: Merge::Clean,
            checks: Checks {
                passed: 1,
                failed: 0,
                pending: 2,
            },
        }
    }

    #[test]
    fn reads_numbers_from_github_and_gitlab_addresses() {
        assert_eq!(
            PullRequest::new("https://github.com/a/b/pull/12").number(),
            Some(12)
        );
        assert_eq!(
            PullRequest::new("https://github.com/a/b/pull/12/files#x").number(),
            None
        );
        assert_eq!(
            PullRequest::new("https://gitlab.com/a/b/-/merge_requests/5/").number(),
            Some(5)
        );
        assert!(is_pull_request_url(" https://github.com/a/b/pull/3 "));
        assert!(!is_pull_request_url("https://github.com/a/b/issues/3"));
        assert!(!is_pull_request_url("github.com/a/b/pull/3"));
    }

    #[test]
    fn first_read_and_running_checks_say_nothing() {
        let state = open();
        assert!(state.changes_since(None).is_empty());
        let mut running = state.clone();
        running.checks = Checks {
            passed: 2,
            failed: 0,
            pending: 1,
        };
        assert!(running.changes_since(Some(&state)).is_empty());
    }

    #[test]
    fn reports_settled_checks_reviews_conflicts_and_merges_once() {
        let before = open();
        let mut after = before.clone();
        after.checks = Checks {
            passed: 2,
            failed: 1,
            pending: 0,
        };
        after.review = Review::Approved;
        after.merge = Merge::Conflicts;
        assert_eq!(
            after.changes_since(Some(&before)),
            [
                "was approved",
                "has merge conflicts",
                "checks failed (1 of 3)"
            ]
        );
        assert!(after.changes_since(Some(&after)).is_empty());
        let mut merged = after.clone();
        merged.state = State::Merged;
        assert_eq!(merged.changes_since(Some(&after)), ["was merged"]);
        assert!(merged.finished());
    }
}
