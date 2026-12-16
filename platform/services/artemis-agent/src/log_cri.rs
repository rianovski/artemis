use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
enum Fragment {
    #[default]
    Empty,
    Partial(u64, String),
    Oversize,
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cri {
    stdout: Fragment,
    stderr: Fragment,
}

pub(crate) struct Record {
    pub timestamp: u64,
    pub stream: &'static str,
    pub text: String,
}

#[derive(Debug)]
pub(crate) enum Invalid {
    Header,
    Size,
}

impl Cri {
    pub fn within_limit(&self, limit: usize) -> bool {
        [&self.stdout, &self.stderr]
            .into_iter()
            .all(|part| match part {
                Fragment::Partial(timestamp, text) => *timestamp > 0 && text.len() <= limit,
                _ => true,
            })
    }

    pub fn clear(&mut self) -> u64 {
        u64::from(matches!(
            std::mem::take(&mut self.stdout),
            Fragment::Partial(..)
        )) + u64::from(matches!(
            std::mem::take(&mut self.stderr),
            Fragment::Partial(..)
        ))
    }

    pub fn read(&mut self, line: &str, limit: usize) -> Result<Option<Record>, Invalid> {
        let mut fields = line.splitn(4, ' ');
        let time = fields.next().ok_or(Invalid::Header)?;
        let (stream, state) = match fields.next() {
            Some("stdout") => ("stdout", &mut self.stdout),
            Some("stderr") => ("stderr", &mut self.stderr),
            _ => return Err(Invalid::Header),
        };
        let partial = match fields.next() {
            Some("P") => true,
            Some("F") => false,
            _ => return Err(Invalid::Header),
        };
        let text = fields.next().ok_or(Invalid::Header)?;
        let timestamp = artemis_protocol::timestamp::rfc3339_nanos(time)
            .and_then(|time| i64::try_from(time).ok())
            .and_then(|time| u64::try_from(time).ok())
            .filter(|time| *time != 0)
            .ok_or(Invalid::Header)?;
        let (timestamp, mut joined) = match std::mem::take(state) {
            Fragment::Partial(timestamp, text) => (timestamp, text),
            Fragment::Oversize => {
                if partial {
                    *state = Fragment::Oversize;
                }
                return Ok(None);
            }
            Fragment::Empty => (timestamp, String::new()),
        };
        if joined.len() + text.len() > limit {
            if partial {
                *state = Fragment::Oversize;
            }
            return Err(Invalid::Size);
        }
        joined.push_str(text);
        if partial {
            *state = Fragment::Partial(timestamp, joined);
            return Ok(None);
        }
        Ok(Some(Record {
            timestamp,
            stream,
            text: joined,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: &str = "2026-11-10T03:18:01.017421762Z";

    #[test]
    fn streams_reassemble_independently_and_bound_partial_records() {
        let mut cri = Cri::default();
        assert!(
            cri.read(&format!("{TIME} stdout P first "), 12)
                .unwrap()
                .is_none()
        );
        let stderr = cri
            .read(&format!("{TIME} stderr F error"), 12)
            .unwrap()
            .unwrap();
        assert_eq!((stderr.stream, stderr.text.as_str()), ("stderr", "error"));
        let stdout = cri
            .read(&format!("{TIME} stdout F second"), 12)
            .unwrap()
            .unwrap();
        assert_eq!(
            (stdout.stream, stdout.text.as_str()),
            ("stdout", "first second")
        );
        assert_eq!(stdout.timestamp, 1_794_280_681_017_421_762);
        assert!(
            cri.read(&format!("{TIME} stdout P 123456"), 8)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            cri.read(&format!("{TIME} stdout P 789"), 8),
            Err(Invalid::Size)
        ));
        assert!(
            cri.read(&format!("{TIME} stdout F tail"), 8)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            cri.read(&format!("{TIME} stdout F next"), 8)
                .unwrap()
                .unwrap()
                .text,
            "next"
        );
    }
    #[test]
    fn rfc3339_offset_leap_and_signed_nanosecond_boundaries() {
        for (source, expected) in [
            ("1970-01-01T07:00:00.000000001+07:00", 1),
            ("2016-12-31T23:59:60.123Z", 1_483_228_800_123_000_000),
            ("2262-04-11T23:47:16.854775807Z", i64::MAX as u64),
        ] {
            let record = Cri::default()
                .read(&format!("{source} stdout F line"), 128)
                .unwrap()
                .unwrap();
            assert_eq!(record.timestamp, expected, "{source}");
        }
        for source in [
            "1969-12-31T23:59:59.999999999Z",
            "1970-01-01T00:00:00Z",
            "2262-04-11T23:47:16.854775808Z",
            "2025-02-29T00:00:00Z",
        ] {
            assert!(
                matches!(
                    Cri::default().read(&format!("{source} stdout F line"), 128),
                    Err(Invalid::Header)
                ),
                "{source}"
            );
        }
    }
}
