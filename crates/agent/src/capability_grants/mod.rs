pub mod authority;
pub mod cli;
mod journal;
pub mod store;

pub use authority::CapabilityAuthority;

/// Parse a human duration (`90s`, `30m`, `2h`, `1d`) into seconds. Must be a
/// positive integer followed by a single unit char. Footgun-guard only.
pub fn parse_duration_secs(input: &str) -> anyhow::Result<i64> {
    let trimmed = input.trim();
    let Some((split_idx, unit)) = trimmed.char_indices().next_back() else {
        anyhow::bail!("invalid duration '{input}': expected <number><s|m|h|d>, e.g. 30m");
    };
    if split_idx == 0 {
        anyhow::bail!("invalid duration '{input}': expected <number><s|m|h|d>, e.g. 30m");
    }
    let num = &trimmed[..split_idx];
    let value: i64 = num
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid duration '{input}': '{num}' is not an integer"))?;
    if value <= 0 {
        anyhow::bail!("invalid duration '{input}': must be positive");
    }
    let secs = match unit {
        's' => Some(value),
        'm' => value.checked_mul(60),
        'h' => value.checked_mul(3600),
        'd' => value.checked_mul(86_400),
        other => anyhow::bail!("invalid duration unit '{other}': expected s, m, h, or d"),
    }
    .ok_or_else(|| anyhow::anyhow!("duration '{input}' overflows"))?;
    Ok(secs)
}

#[cfg(test)]
mod duration_tests {
    use super::parse_duration_secs;

    #[test]
    fn parses_valid_durations() {
        assert_eq!(parse_duration_secs("90s").unwrap(), 90);
        assert_eq!(parse_duration_secs(" 30m ").unwrap(), 1800);
        assert_eq!(parse_duration_secs("2h").unwrap(), 7200);
        assert_eq!(parse_duration_secs("1d").unwrap(), 86_400);
    }

    #[test]
    fn rejects_multibyte_utf8_without_panicking() {
        // Multi-byte unit suffix previously panicked at split_at(len - 1).
        let err = parse_duration_secs("10分").unwrap_err();
        assert!(err.to_string().contains("invalid duration unit '分'"));

        // Single multi-byte char has len() >= 2 bytes, must bail cleanly.
        let err = parse_duration_secs("分").unwrap_err();
        assert!(err.to_string().contains("expected <number><s|m|h|d>"));

        // Multi-byte prefix with valid ASCII unit must return integer parse error.
        let err = parse_duration_secs("分s").unwrap_err();
        assert!(err.to_string().contains("is not an integer"));

        // Emoji suffix (4-byte UTF-8).
        assert!(parse_duration_secs("5⏱").is_err());
    }

    #[test]
    fn rejects_empty_zero_negative_and_overflow() {
        assert!(parse_duration_secs("").is_err());
        assert!(parse_duration_secs("   ").is_err());
        assert!(parse_duration_secs("m").is_err());
        assert!(parse_duration_secs("0s").is_err());
        assert!(parse_duration_secs("-5m").is_err());
        assert!(parse_duration_secs("9223372036854775807d").is_err());
    }
}
