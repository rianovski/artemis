pub fn start_ticks(stat: &str) -> Result<u64, &'static str> {
    stat.rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .and_then(|value| value.parse().ok())
        .ok_or("invalid proc process start time")
}

pub fn zero_time_namespace(source: &str) -> bool {
    let mut boottime = false;
    for line in source.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 3 || !matches!(fields[0], "boottime" | "monotonic") {
            return false;
        }
        if fields[1] != "0" || fields[2] != "0" {
            return false;
        }
        boottime |= fields[0] == "boottime";
    }
    boottime
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_identity_ignores_parentheses_and_spaces_in_comm() {
        let suffix = (0..=20)
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            start_ticks(&format!("123 (a ) tricky ( name) {suffix}")),
            Ok(19)
        );
        assert!(start_ticks("123 (short) S 1").is_err());
    }

    #[test]
    fn nonzero_or_missing_boottime_offsets_fail_closed() {
        assert!(zero_time_namespace("monotonic 0 0\nboottime 0 0\n"));
        assert!(!zero_time_namespace("boottime 1 0"));
        assert!(!zero_time_namespace("boottime 0 -1"));
        assert!(!zero_time_namespace("monotonic 0 0"));
        assert!(!zero_time_namespace(""));
    }
}
