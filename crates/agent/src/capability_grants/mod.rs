pub mod authority;
pub mod cli;
mod journal;
pub mod store;

pub use authority::CapabilityAuthority;

/// Parse a human duration (`90s`, `30m`, `2h`, `1d`) into seconds. Must be a
/// positive integer followed by a single unit char. Footgun-guard only.
pub fn parse_duration_secs(input: &str) -> anyhow::Result<i64> {
    let trimmed = input.trim();
    if trimmed.len() < 2 {
        anyhow::bail!("invalid duration '{input}': expected <number><s|m|h|d>, e.g. 30m");
    }
    let (num, unit) = trimmed.split_at(trimmed.len() - 1);
    let value: i64 = num
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid duration '{input}': '{num}' is not an integer"))?;
    if value <= 0 {
        anyhow::bail!("invalid duration '{input}': must be positive");
    }
    let secs = match unit {
        "s" => Some(value),
        "m" => value.checked_mul(60),
        "h" => value.checked_mul(3600),
        "d" => value.checked_mul(86_400),
        other => anyhow::bail!("invalid duration unit '{other}': expected s, m, h, or d"),
    }
    .ok_or_else(|| anyhow::anyhow!("duration '{input}' overflows"))?;
    Ok(secs)
}

#[cfg(test)]
mod duration_tests {
    

}
