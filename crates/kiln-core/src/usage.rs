//! How much of a provider subscription's allowance is used, as the provider reports it.

/// A subscription limit that interrupted work on this thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubscriptionLimit {
    pub agent: crate::Agent,
    pub resets_at: Option<u64>,
}

impl SubscriptionLimit {
    pub fn from_error(agent: crate::Agent, error: &str) -> Option<Self> {
        let error = error.to_ascii_lowercase();
        let limit = [
            "usage limit", "usage_limit_reached", "usage cap", "subscription limit",
            "you’ve hit your limit", "you've hit your limit", "usage has been exceeded",
            "weekly limit", "session limit reached", "5-hour limit", "five-hour limit",
            "rate_limit_error",
        ].iter().any(|phrase| error.contains(phrase));
        limit.then_some(Self { agent, resets_at: None })
    }

    /// Seconds until the limit lifts, when the provider says, as in `Resets in 4h50m37s`.
    pub fn reset_after(error: &str) -> Option<u64> {
        let after = error.to_ascii_lowercase();
        let after = after.split("resets in ").nth(1)?;
        let (mut total, mut number, mut seen) = (0u64, 0u64, false);
        for c in after.chars() {
            match c {
                '0'..='9' => number = number * 10 + u64::from(c as u8 - b'0'),
                'd' | 'h' | 'm' | 's' => {
                    total += number * match c { 'd' => 86_400, 'h' => 3_600, 'm' => 60, _ => 1 };
                    (number, seen) = (0, true);
                }
                _ => break,
            }
        }
        seen.then_some(total)
    }

    pub fn blocks(self, agent: crate::Agent, now: u64) -> bool {
        self.agent == agent && self.resets_at.is_some_and(|at| at > now)
    }

    pub fn summary(self, now: u64) -> String {
        match self.resets_at {
            Some(at) if at > now => format!("{} reached its usage limit. Resume in about {} min.", self.agent.name(), (at - now).div_ceil(60)),
            Some(_) => format!("{}’s usage window has reset. Resume to continue.", self.agent.name()),
            None => format!("{} reached a usage limit. Check Usage for reset information or select another provider.", self.agent.name()),
        }
    }
}

/// The allowance windows one subscription reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubscriptionUsage {
    /// The plan's name as the provider gives it, such as `pro`.
    pub plan: Option<String>,
    pub windows: Vec<UsageWindow>,
    /// None when the provider does not expose banked resets.
    pub resets: Option<UsageResets>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageResets {
    pub available: u64,
    pub credits: Vec<UsageReset>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageReset {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub expires_at: Option<u64>,
}

/// One allowance that refills when its window resets.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    pub label: String,
    /// Share of the allowance used, 0 to 100.
    pub used_percent: u8,
    /// Unix seconds when the allowance refills; `None` when not reported.
    pub resets_at: Option<u64>,
    /// The window's length in minutes; `None` when not reported.
    pub minutes: Option<u64>,
}

impl UsageWindow {
    pub fn left_percent(&self) -> u8 {
        100 - self.used_percent.min(100)
    }

    /// Share of the window still to run at `now`, 0 to 100. Spending evenly
    /// would leave this much of the allowance.
    pub fn time_left_percent(&self, now: u64) -> Option<u8> {
        let (resets_at, minutes) = (self.resets_at?, self.minutes.filter(|m| *m > 0)?);
        let left = resets_at.saturating_sub(now).min(minutes * 60);
        Some((left * 100 / (minutes * 60)) as u8)
    }
}

/// A window's name from its length: `5-hour`, `Weekly`.
pub fn window_label(minutes: u64) -> String {
    match minutes {
        10_080 => "Weekly".into(),
        1_440 => "Daily".into(),
        m if m % 1_440 == 0 => format!("{}-day", m / 1_440),
        m if m % 60 == 0 => format!("{}-hour", m / 60),
        m => format!("{m}-minute"),
    }
}

/// Unix seconds of an RFC 3339 time such as `2026-11-29T14:39:59.99+00:00`.
pub fn parse_timestamp(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if text.get(4..5) != Some("-") || !matches!(text.get(10..11), Some("T" | "t" | " ")) {
        return None;
    }
    let zone = text.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone {
        "Z" | "z" => 0,
        _ => {
            let sign = match zone.get(..1)? { "+" => 1, "-" => -1, _ => return None };
            let hours = zone.get(1..3)?.parse::<i64>().ok()?;
            let minutes = zone.get(4..6)?.parse::<i64>().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    // Days since 1970-01-01 in the proleptic Gregorian calendar.
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_limits_block_only_the_limited_provider_until_reset() {
        let mut limit = SubscriptionLimit::from_error(crate::Agent::Claude, "You've hit your 5-hour limit").unwrap();
        limit.resets_at = Some(42);
        assert!(limit.blocks(crate::Agent::Claude, 41));
        assert!(!limit.blocks(crate::Agent::Codex, 41));
        assert!(!limit.blocks(crate::Agent::Claude, 42));
        assert!(SubscriptionLimit::from_error(crate::Agent::Claude, "connection reset").is_none());
    }

    #[test]
    fn reads_the_time_until_a_limit_lifts() {
        let text = "5-hour third-party usage limit reached. Resets in 4h50m37s.";
        assert_eq!(SubscriptionLimit::reset_after(text), Some(4 * 3600 + 50 * 60 + 37));
        assert_eq!(SubscriptionLimit::reset_after("Resets in 12m."), Some(720));
        assert_eq!(SubscriptionLimit::reset_after("Resets soon"), None);
        assert!(SubscriptionLimit::from_error(crate::Agent::Antigravity, text).is_some());
    }

    #[test]
    fn parses_provider_timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2026-11-29T14:39:59.990584+00:00"), Some(1_795_963_199));
        assert_eq!(parse_timestamp("2026-11-29T16:39:59+02:00"), Some(1_795_963_199));
        assert_eq!(parse_timestamp("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(parse_timestamp("soon"), None);
    }

    #[test]
    fn pace_is_the_share_of_the_window_left() {
        let window = UsageWindow { label: "5-hour".into(), used_percent: 30, resets_at: Some(20_000), minutes: Some(300) };
        assert_eq!(window.left_percent(), 70);
        assert_eq!(window.time_left_percent(20_000 - 4_500), Some(25));
        assert_eq!(window.time_left_percent(0), Some(100));
        assert_eq!(window.time_left_percent(30_000), Some(0));
        assert_eq!(UsageWindow { minutes: None, ..window }.time_left_percent(0), None);
    }

    #[test]
    fn names_windows_by_length() {
        assert_eq!(window_label(300), "5-hour");
        assert_eq!(window_label(10_080), "Weekly");
        assert_eq!(window_label(43_200), "30-day");
    }
}
