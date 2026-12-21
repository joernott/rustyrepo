//! Time helpers. Timestamps are stored as Unix seconds.

use jiff::Timestamp;

pub fn now() -> i64 {
    Timestamp::now().as_second()
}

/// `2026-12-20T13:04:00Z`
pub fn to_rfc3339(ts: i64) -> String {
    Timestamp::from_second(ts).map(|t| t.to_string()).unwrap_or_else(|_| ts.to_string())
}

/// Current time with millisecond precision, for log lines.
pub fn now_millis_string() -> String {
    format!("{:.3}", Timestamp::now())
}

/// Parses durations like `90s`, `15m`, `12h`, `7d`, `2w`.
pub fn parse_duration(s: &str) -> Option<std::time::Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = num.parse().ok()?;
    let secs = match unit {
        "s" => n,
        "m" | "min" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        "w" => n * 604_800,
        _ => return None,
    };
    Some(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats() {
        assert_eq!(super::to_rfc3339(1_767_225_600), "2026-01-01T00:00:00Z");
        assert!(super::now_millis_string().ends_with('Z'));
    }

    #[test]
    fn durations() {
        assert_eq!(super::parse_duration("7d").unwrap().as_secs(), 604_800);
        assert_eq!(super::parse_duration("15m").unwrap().as_secs(), 900);
        assert!(super::parse_duration("7").is_none());
        assert!(super::parse_duration("d").is_none());
    }
}
