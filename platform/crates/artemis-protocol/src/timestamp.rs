use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Parse the RFC3339 input accepted by the telemetry APIs into POSIX nanoseconds.
/// Leap seconds retain the previous parser's normalization to the following second,
/// including the fractional part; they are not clamped to the preceding nanosecond.
pub fn rfc3339_nanos(source: &str) -> Option<i128> {
    let bytes = source.as_bytes();
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    if bytes.get(17..19) == Some(b"60") {
        let mut ordinary = bytes.to_vec();
        ordinary[17..19].copy_from_slice(b"59");
        let ordinary = std::str::from_utf8(&ordinary).ok()?;
        OffsetDateTime::parse(ordinary, &Rfc3339)
            .ok()?
            .unix_timestamp_nanos()
            .checked_add(1_000_000_000)
    } else {
        OffsetDateTime::parse(source, &Rfc3339)
            .ok()
            .map(OffsetDateTime::unix_timestamp_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::rfc3339_nanos;

    #[test]
    fn offsets_fractional_precision_and_pre_epoch_are_exact() {
        for (source, expected) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-01-01T07:00:00+07:00", 0),
            ("1969-12-31T16:00:00-08:00", 0),
            ("1969-12-31T23:59:59.999999999Z", -1),
            ("1970-01-01T00:00:00.000000123Z", 123),
            ("1970-01-01T00:00:00.1234567899Z", 123_456_789),
            ("1970-01-01t00:00:00.123z", 123_000_000),
            ("1970-01-01 00:00:00Z", 0),
            ("2262-04-11T23:47:16.854775807Z", i64::MAX as i128),
            ("2262-04-11T23:47:16.854775808Z", i64::MAX as i128 + 1),
            ("1677-09-21T00:12:43.145224192Z", i64::MIN as i128),
            (
                "9999-12-31T23:59:59.999999999Z",
                253_402_300_799_999_999_999,
            ),
        ] {
            assert_eq!(rfc3339_nanos(source), Some(expected), "{source}");
        }
    }

    #[test]
    fn leap_seconds_keep_posix_normalization_and_fraction() {
        for (leap, next) in [
            ("2016-12-31T23:59:60Z", "2017-01-01T00:00:00Z"),
            (
                "2017-01-01T06:59:60.123456789+07:00",
                "2017-01-01T00:00:00.123456789Z",
            ),
            ("1969-12-31T23:59:60Z", "1970-01-01T00:00:00Z"),
        ] {
            assert_eq!(rfc3339_nanos(leap), rfc3339_nanos(next));
            assert!(rfc3339_nanos(leap).is_some());
        }
    }

    #[test]
    fn malformed_and_non_rfc3339_dates_are_rejected() {
        for source in [
            "",
            "not-a-date",
            "2025-02-29T00:00:00Z",
            "1970-01-01X00:00:00Z",
            "1970-01-01T24:00:00Z",
            "1970-01-01T00:00:61Z",
            "1970-01-01T00:00:00+24:00",
            "1970-01-01T00:00:00Z trailing",
            "1970-01-01T00:00:00",
        ] {
            assert_eq!(rfc3339_nanos(source), None, "{source}");
        }
    }
}
