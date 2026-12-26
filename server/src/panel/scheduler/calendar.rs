//! Local calendar shared by preview, live timers and restart catch-up.
//! Compile each field once. Jump by civil day and then matching clock fields;
//! no per-second scans for leap days or sparse annual schedules.
use chrono::{Datelike, NaiveDate};

#[derive(Clone, Default, Debug)]
struct Field {
    values: Vec<u32>,
    count: usize,
    last: Vec<u32>,
    nth: Option<u32>,
}
const MAX_DAYS: [u32; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

fn number(s: &str, index: usize) -> Option<u32> {
    let names = match index {
        4 => "JANFEBMARAPRMAYJUNJULAUGSEPOCTNOVDEC",
        5 => "SUNMONTUEWEDTHUFRISAT",
        _ => "",
    };
    if s.len() == 3
        && !names.is_empty()
        && let Some(p) = names
            .as_bytes()
            .chunks_exact(3)
            .position(|x| x == s.as_bytes())
    {
        return Some(p as u32 + u32::from(index == 4));
    }
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

impl Field {
    fn parse(part: &str, index: usize) -> Option<Self> {
        let (lo, hi) = [(0, 59), (0, 59), (0, 23), (1, 31), (1, 12), (0, 7)][index];
        let mut f = Self::default();
        let token = part.to_ascii_uppercase();
        let body = if let Some((day, n)) = token.split_once('#') {
            if index != 5 || day.contains([',', '/', '-']) {
                return None;
            }
            f.nth = Some(number(n, 0).filter(|n| (1..=5).contains(n))?);
            day
        } else {
            &token
        };
        for term in body.split(',') {
            // JUL is a month, including at the end of a list or range.
            if matches!(index, 3 | 5)
                && let Some(base) = term.strip_suffix('L')
            {
                let n = match index {
                    3 if base.is_empty() => 0,
                    5 => number(base, index).filter(|n| *n <= 7)? % 7,
                    _ => return None,
                };
                f.last.push(n);
                continue;
            }
            let (span, step) = match term.split_once('/') {
                Some((s, n)) => (s, number(n, 0).filter(|x| *x > 0)?),
                None => (term, 1),
            };
            let (first, end) = match span {
                "*" => (lo, hi),
                "?" if matches!(index, 3 | 5) => (lo, hi),
                _ => {
                    if let Some((a, b)) = span.split_once('-') {
                        (number(a, index)?, number(b, index)?)
                    } else {
                        let start = number(span, index)?;
                        (start, if term.contains('/') { hi } else { start })
                    }
                }
            };
            if first < lo || end > hi || first > end {
                return None;
            }
            let mut range = (first..=end).step_by(step as usize).collect::<Vec<_>>();
            // Legacy ranges ending at 7 include Sunday even if the step skips it.
            if index == 5 && end == 7 && range.last() != Some(&7) {
                range.push(7)
            }
            f.values.extend(range)
        }
        f.count = f.values.len() + f.last.len();
        if index == 5 {
            for n in &mut f.values {
                *n %= 7
            }
        }
        f.values.sort_unstable();
        f.values.dedup();
        Some(f)
    }
}

#[derive(Debug)]
pub(super) struct Calendar {
    fields: [Field; 6],
}

impl Calendar {
    pub(super) fn parse(source: &str) -> Option<Self> {
        if source.len() > 4096 {
            return None;
        }
        let expr = match source.trim() {
            "@yearly" | "@annually" => "0 0 0 1 1 *",
            "@monthly" => "0 0 0 1 * *",
            "@weekly" => "0 0 0 * * 0",
            "@daily" | "@midnight" => "0 0 0 * * *",
            "@hourly" => "0 0 * * * *",
            "@minutely" => "0 * * * * *",
            s => s,
        };
        let parts: Vec<_> = expr.split_whitespace().collect();
        if parts.is_empty() || parts.len() > 6 {
            return None;
        }
        let mut full = ["0", "*", "*", "*", "*", "*"];
        full[6 - parts.len()..].copy_from_slice(&parts);
        let mut fields: [Field; 6] = Default::default();
        for (index, part) in full.iter().enumerate() {
            fields[index] = Field::parse(part, index)?;
        }
        let day = &fields[3];
        let months = &fields[4].values;
        if months.len() == 1 {
            let days = MAX_DAYS[months[0] as usize - 1];
            let matching = day.values.iter().filter(|d| **d <= days).count() + day.last.len();
            if matching == 0 {
                return None;
            }
            fields[3].count = matching;
        }
        Some(Self { fields })
    }
    fn date(&self, day: NaiveDate) -> bool {
        let [_, _, _, dom, months, dow] = &self.fields;
        let month = day.month();
        if !months.values.contains(&month) {
            return false;
        }
        let wd = day.weekday().num_days_from_sunday();
        let date = day.day();
        let by_date = dom.values.contains(&date)
            || (!dom.last.is_empty() && day.succ_opt().is_some_and(|d| d.month() != month));
        if dow.count == 8 {
            return by_date;
        }
        if dow.nth.is_some_and(|n| date.div_ceil(7) != n) {
            return false;
        }
        let last_week = day
            .checked_add_days(chrono::Days::new(7))
            .is_some_and(|d| d.month() != month);
        let weekday = dow.values.contains(&wd) || (last_week && dow.last.contains(&wd));
        weekday || (dom.count < MAX_DAYS[month as usize - 1] as usize && by_date)
    }
    // The cursor is exclusive, even when it falls between two seconds.
    pub(super) fn next(&self, after: i64) -> Option<i64> {
        let mut clock = local(after.div_euclid(1000))?;
        let mut day = NaiveDate::from_ymd_opt(
            clock.tm_year + 1900,
            clock.tm_mon as u32 + 1,
            clock.tm_mday as u32,
        )?;
        let mut start = (clock.tm_hour * 3600 + clock.tm_min * 60 + clock.tm_sec + 1) as u32;
        let [seconds, minutes, hours, ..] = &self.fields;
        for _ in 0..36600 {
            if self.date(day) {
                for &h in hours.values.iter().filter(|&&h| h >= start / 3600) {
                    for &m in minutes.values.iter().filter(|&&m| h * 60 + m >= start / 60) {
                        for &s in seconds
                            .values
                            .iter()
                            .filter(|&&s| h * 3600 + m * 60 + s >= start)
                        {
                            clock.tm_year = day.year() - 1900;
                            clock.tm_mon = day.month0() as i32;
                            clock.tm_mday = day.day() as i32;
                            clock.tm_hour = h as i32;
                            clock.tm_min = m as i32;
                            clock.tm_sec = s as i32;
                            clock.tm_isdst = -1;
                            // SAFETY: mktime receives an initialized, writable tm.
                            let time = i64::from(unsafe { libc::mktime(&mut clock) });
                            // A narrow time_t reports overflow as -1. Never wrap a
                            // future slot back to the Unix epoch.
                            if time == -1 && day.year() > 1970 {
                                return None;
                            }
                            if clock.tm_hour != h as i32
                                || clock.tm_min != m as i32
                                || clock.tm_mday != day.day() as i32
                            {
                                continue;
                            }
                            // libc can resolve a repeated civil time to either
                            // instant depending on the preceding mktime call.
                            // node-cron always uses its first occurrence.
                            let time = first_occurrence(time, &clock)?.checked_mul(1000)?;
                            if time > after {
                                return Some(time);
                            }
                        }
                    }
                }
            }
            start = 0;
            day = day.succ_opt()?;
        }
        None
    }
    pub(super) fn latest(&self, since: i64, until: i64) -> Option<i64> {
        let (mut low, mut high) = (since.div_euclid(1000), until.div_euclid(1000));
        let mut found = None;
        while low < high {
            let mid = low + (high - low) / 2;
            match self.next(mid * 1000) {
                Some(time) if time <= until => {
                    found = Some(time);
                    low = time / 1000;
                }
                _ => high = mid,
            }
        }
        found
    }
}
fn first_occurrence(seconds: i64, clock: &libc::tm) -> Option<i64> {
    let delta = local(seconds.checked_sub(86400)?)?.tm_gmtoff - clock.tm_gmtoff;
    if delta > 0 {
        let earlier = seconds.checked_sub(i64::from(delta))?;
        if local(earlier)?.tm_gmtoff == clock.tm_gmtoff + delta {
            return Some(earlier);
        }
    }
    Some(seconds)
}
fn local(seconds: i64) -> Option<libc::tm> {
    // Infer the actual libc time_t width, including 32-bit musl time64 builds.
    let seconds = seconds.try_into().ok()?;
    let mut out = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r fills this caller-owned tm before returning non-null.
    unsafe {
        if libc::localtime_r(&seconds, out.as_mut_ptr()).is_null() {
            None
        } else {
            Some(out.assume_init())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_cursor_and_catchup() {
        let c = Calendar::parse("*/5 * * * * *").unwrap();
        assert_eq!(c.next(5101), Some(10000));
        assert_eq!(c.latest(5000, 9999), None);
        assert_eq!(c.latest(5000, 15000), Some(15000));
    }
    #[test]
    fn calendar_does_not_wrap_past_signed_32_bit_seconds() {
        let c = Calendar::parse("* * * * * *").unwrap();
        let after = (i64::from(i32::MAX) + 2) * 1000;
        if !cfg!(target_pointer_width = "32") || local(after.div_euclid(1000)).is_some() {
            assert_eq!(c.next(after), Some(after + 1000));
        } else {
            assert_eq!(c.next(after), None);
        }
    }
    #[test]
    fn month_names_match_numeric_schedules() {
        let after = 1_767_225_600_000;
        let check = |name: &str, number: &str| {
            let next = |month: &str| {
                Calendar::parse(&format!("0 0 1 {month} *"))
                    .unwrap()
                    .next(after)
                    .unwrap()
            };
            assert_eq!(next(name), next(number), "{name}");
        };
        for (i, name) in "JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC"
            .split_whitespace()
            .enumerate()
        {
            check(name, &(i + 1).to_string());
            check(&name.to_ascii_lowercase(), &(i + 1).to_string());
        }
        for (name, number) in [
            ("JUN-JUL", "6-7"),
            ("JuL,AUG", "7,8"),
            ("JUL/2", "7/2"),
            ("JUL-SEP", "7-9"),
        ] {
            check(name, number);
        }
        for rule in ["0 0 L JUL *", "0 0 * jul 5L"] {
            assert!(Calendar::parse(rule).unwrap().next(after).is_some());
        }
        assert!(Calendar::parse("0 0 * 7L *").is_none());
    }

    #[test]
    fn reject_invalid_rules() {
        for r in [
            "",
            "1-0 * * * *",
            "0 0 30 2 *",
            "0 0 * * 1#6",
            "0/0 * * * * *",
            "@boot",
            "@once",
            "* * * * * * *",
            "? * * * * *",
            "0 0 * * 7Lx",
            "H * * * *",
        ] {
            assert!(Calendar::parse(r).is_none(), "{r}")
        }
    }
}
