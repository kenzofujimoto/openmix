//! Epoch-seconds <-> ISO-8601 UTC without pulling in chrono.
//! Uses Howard Hinnant's civil_from_days algorithm (public domain).

/// 1970-01-01T00:00:00Z based seconds -> "2026-05-29T12:26:40Z".
pub fn epoch_to_rfc3339(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let secs_of_day = (seconds % 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_instants() {
        assert_eq!(epoch_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(epoch_to_rfc3339(1_780_000_000), "2026-05-28T20:26:40Z");
        assert_eq!(epoch_to_rfc3339(951_782_400), "2000-02-29T00:00:00Z"); // leap day
        assert_eq!(epoch_to_rfc3339(4_102_444_800), "2100-01-01T00:00:00Z");
    }
}
