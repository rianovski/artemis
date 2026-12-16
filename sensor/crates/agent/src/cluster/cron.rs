//! The next time a five-field cron schedule fires after a given moment, in
//! UTC (a CronJob without a time zone runs on the kube-controller-manager's
//! clock, UTC on every cluster here). Supports `*`, lists, ranges, steps,
//! month and weekday names and the `@hourly`-style macros.

fn names(field: usize, s: &str) -> String {
    const MONTHS: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let mut out = s.to_ascii_uppercase();
    if field == 3 {
        for (i, m) in MONTHS.iter().enumerate() {
            out = out.replace(m, &(i + 1).to_string());
        }
    }
    if field == 4 {
        for (i, d) in DAYS.iter().enumerate() {
            out = out.replace(d, &i.to_string());
        }
    }
    out
}

/// The set of allowed values of one field, as a bit mask.
fn field(spec: &str, min: u32, max: u32) -> Option<u64> {
    let mut mask = 0u64;
    for part in spec.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" || range == "?" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().ok()?, b.parse().ok()?)
        } else {
            let v: u32 = range.parse().ok()?;
            (v, if part.contains('/') { max } else { v })
        };
        if lo < min || hi > max || lo > hi {
            return None;
        }
        let mut v = lo;
        while v <= hi {
            mask |= 1 << v;
            v += step;
        }
    }
    Some(mask)
}

pub struct Schedule {
    minute: u64,
    hour: u64,
    dom: u64,
    month: u64,
    dow: u64,
    dom_star: bool,
    dow_star: bool,
}

pub fn parse(s: &str) -> Option<Schedule> {
    let s = match s.trim() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        other => other,
    };
    // A CRON_TZ= or TZ= prefix names the zone; only UTC is supported.
    let s = s
        .split_whitespace()
        .filter(|p| !p.starts_with("CRON_TZ=") && !p.starts_with("TZ="))
        .collect::<Vec<_>>();
    if s.len() != 5 {
        return None;
    }
    let f: Vec<String> = s.iter().enumerate().map(|(i, p)| names(i, p)).collect();
    let mut dow = field(&f[4].replace('7', "0"), 0, 6)?;
    if dow & 1 != 0 {
        dow |= 1 << 7;
    }
    Some(Schedule {
        minute: field(&f[0], 0, 59)?,
        hour: field(&f[1], 0, 23)?,
        dom: field(&f[2], 1, 31)?,
        month: field(&f[3], 1, 12)?,
        dow,
        dom_star: f[2] == "*" || f[2] == "?",
        dow_star: f[4] == "*" || f[4] == "?",
    })
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

impl Schedule {
    fn day_matches(&self, days: i64) -> bool {
        let (_, m, d) = civil(days);
        if self.month & (1 << m) == 0 {
            return false;
        }
        let wd = ((days % 7 + 11) % 7) as u32; // 1970-01-01 was a Thursday
        let dom = self.dom & (1 << d) != 0;
        let dow = self.dow & (1 << wd) != 0;
        // Standard cron: when both are restricted, either may match.
        match (self.dom_star, self.dow_star) {
            (true, true) => true,
            (true, false) => dow,
            (false, true) => dom,
            (false, false) => dom || dow,
        }
    }

    /// The first firing strictly after `after` (Unix seconds).
    pub fn next(&self, after: i64) -> Option<i64> {
        let mut t = (after / 60 + 1) * 60;
        let limit = t + 5 * 366 * 86400;
        while t < limit {
            let days = t.div_euclid(86400);
            if !self.day_matches(days) {
                t = (days + 1) * 86400;
                continue;
            }
            let secs = t.rem_euclid(86400);
            let (h, m) = ((secs / 3600) as u32, ((secs % 3600) / 60) as u32);
            if self.hour & (1 << h) == 0 {
                t = days * 86400 + (h as i64 + 1) * 3600;
                continue;
            }
            if self.minute & (1 << m) == 0 {
                t += 60;
                continue;
            }
            return Some(t);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_firings() {
        // 2026-10-26 04:56:00 UTC = 1792990560, a Monday.
        let now = 1_792_990_560;
        assert_eq!(parse("0 0 * * *").unwrap().next(now), Some(1_793_059_200)); // 27th 00:00
        assert_eq!(parse("*/15 * * * *").unwrap().next(now), Some(now + 4 * 60)); // 05:00
        assert_eq!(
            parse("30 5 * * MON").unwrap().next(now),
            Some(now + 34 * 60)
        ); // today 05:30
        assert_eq!(parse("@hourly").unwrap().next(now), Some(now + 4 * 60));
        assert!(parse("61 * * * *").is_none());
        assert_eq!(civil(0), (1970, 1, 1));
    }
}
