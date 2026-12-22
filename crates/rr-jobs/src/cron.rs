//! Cron expressions: `minute hour day-of-month month day-of-week`.
//!
//! Supports `*`, numbers, ranges `a-b`, steps `*/n` and `a-b/n`, lists,
//! month and weekday names, and the macros `@hourly`, `@daily`
//! (`@midnight`), `@weekly`, `@monthly`, `@yearly` (`@annually`). As in
//! Vixie cron, when both day-of-month and day-of-week are restricted, a day
//! matches if either matches. Times are evaluated in the given time zone;
//! a time that does not exist because of a DST change runs at the next
//! valid time.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    dom_any: bool,
    dow_any: bool,
    text: String,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn parse_field(f: &str, min: u32, max: u32, names: &[&str], name_base: u32) -> Result<(u64, bool), String> {
    let value = |s: &str| -> Result<u32, String> {
        if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(s)) {
            return Ok(i as u32 + name_base);
        }
        s.parse::<u32>().map_err(|_| format!("invalid value {s:?}"))
    };
    let mut bits = 0u64;
    let any = f == "*";
    for part in f.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().map_err(|_| format!("invalid step {s:?}"))?),
            None => (part, 1),
        };
        if step == 0 {
            return Err("step must not be 0".into());
        }
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let v = value(range)?;
            // `5/15` means "from 5 to the end, every 15".
            if part.contains('/') { (v, max) } else { (v, v) }
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("{part:?} is out of range {min}-{max}"));
        }
        let mut v = lo;
        while v <= hi {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, any))
}

impl Cron {
    pub fn parse(text: &str) -> Result<Self, String> {
        let t = text.trim();
        let expanded = match t {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            other => other,
        };
        let f: Vec<&str> = expanded.split_whitespace().collect();
        if f.len() != 5 {
            return Err(format!("cron expression {text:?} needs 5 fields (minute hour day month weekday)"));
        }
        let err = |what: &str, e: String| format!("cron expression {text:?}, {what}: {e}");
        let (minutes, _) = parse_field(f[0], 0, 59, &[], 0).map_err(|e| err("minute", e))?;
        let (hours, _) = parse_field(f[1], 0, 23, &[], 0).map_err(|e| err("hour", e))?;
        let (days, dom_any) = parse_field(f[2], 1, 31, &[], 0).map_err(|e| err("day of month", e))?;
        let (months, _) = parse_field(f[3], 1, 12, &MONTHS, 1).map_err(|e| err("month", e))?;
        let (mut weekdays, dow_any) = parse_field(f[4], 0, 7, &DAYS, 0).map_err(|e| err("day of week", e))?;
        if weekdays & (1 << 7) != 0 {
            weekdays |= 1; // 7 is Sunday too
        }
        Ok(Self {
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: (weekdays & 0x7f) as u8,
            dom_any,
            dow_any,
            text: t.to_string(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    fn day_matches(&self, d: Date) -> bool {
        let dom = self.days & (1 << d.day()) != 0;
        let dow = self.weekdays & (1 << d.weekday().to_sunday_zero_offset()) != 0;
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (true, false) => dow,
            (false, true) => dom,
            (false, false) => dom || dow,
        }
    }

    /// The first matching time strictly after `after`.
    pub fn next_after(&self, after: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        let start = tz.to_datetime(after);
        // Next whole minute.
        let mut t = DateTime::from_parts(start.date(), Time::new(start.hour(), start.minute(), 0, 0).ok()?)
            .checked_add(1.minute())
            .ok()?;
        let limit = t.checked_add(5.years()).ok()?;
        while t < limit {
            if self.months & (1 << t.month()) == 0 {
                let first = Date::new(t.year(), t.month(), 1).ok()?.checked_add(1.month()).ok()?;
                t = first.to_datetime(Time::midnight());
                continue;
            }
            if !self.day_matches(t.date()) {
                t = t.date().tomorrow().ok()?.to_datetime(Time::midnight());
                continue;
            }
            if self.hours & (1 << t.hour()) == 0 {
                t = DateTime::from_parts(t.date(), Time::new(t.hour(), 0, 0, 0).ok()?).checked_add(1.hour()).ok()?;
                continue;
            }
            if self.minutes & (1 << t.minute()) == 0 {
                t = t.checked_add(1.minute()).ok()?;
                continue;
            }
            let ts = tz.to_timestamp(t).ok()?;
            if ts > after {
                return Some(ts);
            }
            t = t.checked_add(1.minute()).ok()?;
        }
        None
    }
}

/// The next `count` times an expression is due in the daemon's (the
/// system's) time zone, as the scheduler computes them, before jitter.
pub fn next_runs(text: &str, count: usize) -> Result<Vec<Timestamp>, String> {
    let cron = Cron::parse(text)?;
    let tz = TimeZone::system();
    let mut out = Vec::with_capacity(count);
    let mut t = Timestamp::now();
    while out.len() < count {
        let Some(next) = cron.next_after(t, &tz) else { break };
        out.push(next);
        t = next;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn next(expr: &str, after: &str) -> String {
        Cron::parse(expr).unwrap().next_after(ts(after), &TimeZone::UTC).unwrap().to_string()
    }

    #[test]
    fn basics() {
        assert_eq!(next("*/15 * * * *", "2026-01-01T00:07:30Z"), "2026-01-01T00:15:00Z");
        assert_eq!(next("0 3 * * *", "2026-01-01T03:00:00Z"), "2026-01-02T03:00:00Z");
        assert_eq!(next("0 3 * * *", "2026-01-01T02:59:59Z"), "2026-01-01T03:00:00Z");
        assert_eq!(next("30 2 1 * *", "2026-01-15T00:00:00Z"), "2026-02-01T02:30:00Z");
        assert_eq!(next("0 0 * * sun", "2026-01-01T00:00:00Z"), "2026-01-04T00:00:00Z"); // Thursday → Sunday
        assert_eq!(next("0 0 * * 7", "2026-01-01T00:00:00Z"), "2026-01-04T00:00:00Z");
        assert_eq!(next("0 0 * * mon-fri", "2026-01-02T12:00:00Z"), "2026-01-05T00:00:00Z");
        assert_eq!(next("0 12 29 feb *", "2026-03-01T00:00:00Z"), "2028-02-29T12:00:00Z");
        assert_eq!(next("@weekly", "2026-01-01T00:00:00Z"), "2026-01-04T00:00:00Z");
        assert_eq!(next("@hourly", "2026-01-01T00:00:00Z"), "2026-01-01T01:00:00Z");
        assert_eq!(next("5/20 * * * *", "2026-01-01T00:06:00Z"), "2026-01-01T00:25:00Z");
        assert_eq!(next("0 9-17/4 * * *", "2026-01-01T10:00:00Z"), "2026-01-01T13:00:00Z");
        assert_eq!(next("0,30 * * * *", "2026-01-01T00:00:00Z"), "2026-01-01T00:30:00Z");
        // Day of month OR day of week when both are restricted.
        assert_eq!(next("0 0 13 * fri", "2026-01-01T00:00:00Z"), "2026-01-02T00:00:00Z");
        assert_eq!(next("0 0 13 * fri", "2026-01-12T00:00:00Z"), "2026-01-13T00:00:00Z");
    }

    #[test]
    fn errors() {
        for bad in ["* * * *", "60 * * * *", "* 24 * * *", "* * 0 * *", "* * * 13 *", "*/0 * * * *", "x * * * *"] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
        assert!(Cron::parse("0 0 31 2 *").unwrap().next_after(ts("2026-01-01T00:00:00Z"), &TimeZone::UTC).is_none());
    }

    #[test]
    fn dst() {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let c = Cron::parse("30 2 * * *").unwrap();
        // 2026-03-29 02:30 does not exist in Berlin: runs at 03:30 CEST (01:30 UTC).
        assert_eq!(c.next_after(ts("2026-03-28T12:00:00Z"), &tz).unwrap().to_string(), "2026-03-29T01:30:00Z");
        // 2026-10-25 02:30 exists twice; it runs once.
        let first = c.next_after(ts("2026-10-24T12:00:00Z"), &tz).unwrap();
        let second = c.next_after(first, &tz).unwrap();
        assert_eq!(second.to_string(), "2026-10-26T01:30:00Z");
    }
}
