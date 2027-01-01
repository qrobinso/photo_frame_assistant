//! Five-field crontab. APScheduler numbers Monday as zero and intersects
//! both day fields. Walk UTC instants so repeated local minutes stay distinct.
use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz;

#[derive(Debug)]
pub struct Schedule([u64; 5]);
fn index(value: &str, names: &str, min: u32, max: u32) -> Option<u32> {
    let i = value.parse().ok().or_else(|| {
        names
            .split_whitespace()
            .position(|s| s.eq_ignore_ascii_case(value))
            .map(|i| i as u32 + min)
    })?;
    (min..=max).contains(&i).then_some(i)
}
impl Schedule {
    pub fn parse(s: &str) -> Option<Self> {
        let fields = s.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 5 {
            return None;
        }
        let mut masks = [0; 5];
        for (i, (min, max, names)) in [
            (0, 59, ""),
            (0, 23, ""),
            (1, 31, ""),
            (1, 12, "jan feb mar apr may jun jul aug sep oct nov dec"),
            (0, 6, "mon tue wed thu fri sat sun"),
        ]
        .iter()
        .copied()
        .enumerate()
        {
            for item in fields[i].split(',') {
                let (v, step) = if let Some((r, n)) = item.split_once('/') {
                    (r, n.parse::<u32>().ok()?)
                } else {
                    (item, 1)
                };
                let parse = |v| index(v, names, min, max);
                let (lo, hi) = if v == "*" {
                    (min, max)
                } else if let Some((a, b)) = v.split_once('-') {
                    (parse(a)?, parse(b)?)
                } else {
                    (parse(v)?, if item.contains('/') { max } else { parse(v)? })
                };
                if lo > hi || step == 0 || step > max - min + 1 {
                    return None;
                }
                for n in (lo..=hi).step_by(step as usize) {
                    masks[i] |= 1u64 << n;
                }
            }
        }
        Some(Self(masks))
    }
    pub fn matches(&self, now: DateTime<Utc>, zone: Tz) -> bool {
        let t = now.with_timezone(&zone);
        [
            t.minute(),
            t.hour(),
            t.day(),
            t.month(),
            t.weekday().num_days_from_monday(),
        ]
        .iter()
        .zip(self.0)
        .all(|(&n, m)| m & (1 << n) != 0)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weekdays_and_dst() {
        let s = Schedule::parse("30 1 1 nov sun").unwrap();
        for instant in ["2026-11-01T05:30:00Z", "2026-11-01T06:30:00Z"] {
            assert!(s.matches(instant.parse().unwrap(), chrono_tz::America::New_York));
        }
        let mon = Schedule::parse("*/10 0-2 * * 0").unwrap();
        assert!(mon.matches("2026-11-02T01:20:00Z".parse().unwrap(), chrono_tz::UTC));
        assert!(!mon.matches("2026-11-01T01:20:00Z".parse().unwrap(), chrono_tz::UTC));
        for pattern in [
            "* * * * 7",
            "1 * */0 * *",
            "0 0 * 0 *",
            "90 * * * *",
            "* * *",
        ] {
            assert!(Schedule::parse(pattern).is_none());
        }
    }
}
