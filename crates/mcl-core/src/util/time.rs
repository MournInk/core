//! Time helpers (nanosecond mtimes without `chrono`).

use std::fs::Metadata;
use std::time::{SystemTime, UNIX_EPOCH};

/// Modification time as nanoseconds since the Unix epoch, or `0` when unknown.
#[inline]
pub fn mtime_ns(meta: &Metadata) -> u128 {
    match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos(),
            Err(e) => {
                // Timestamp before the Unix epoch: only used for cache-freshness
                // comparisons, where treating it as time 0 is correct enough.
                let _ = e;
                0
            }
        },
        Err(_) => 0,
    }
}

/// Current Unix time in seconds.
#[inline]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Homemade RFC 3339-ish timestamp (`YYYY-MM-DDTHH:MM:SSZ`) for release dates.
#[inline]
pub fn rfc3339_now() -> String {
    let secs = unix_now() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since epoch -> civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
    }
}
