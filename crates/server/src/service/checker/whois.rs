use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use reqwest::Url;
use serde_json::{Value, json};

use super::CheckResult;

/// Known WHOIS expiry date field patterns.
const EXPIRY_PATTERNS: &[&str] = &[
    "Registry Expiry Date:",
    "Registrar Registration Expiration Date:",
    "Expiration Date:",
    "Expiry Date:",
    "paid-till:",
    "Expiry date:",
    "expire:",
    "expires:",
    "Expires On:",
    "Expiration date:",
    "renewal date:",
    "free-date:",
    "Domain Expiration Date:",
];

/// Known WHOIS registrar field patterns.
const REGISTRAR_PATTERNS: &[&str] = &["Registrar:", "Sponsoring Registrar:", "registrar:"];
const UNSUPPORTED_WHOIS_TLDS: &[&str] = &["app", "dev", "page"];

/// Check WHOIS information for a domain.
///
/// Config options:
/// - `warning_days`: days before expiry to warn (default 30)
/// - `critical_days`: days before expiry to consider failure (default 7)
pub async fn check(target: &str, config: &Value) -> CheckResult {
    let start = Instant::now();

    let warning_days = config
        .get("warning_days")
        .and_then(|v| v.as_i64())
        .unwrap_or(30);
    let critical_days = config
        .get("critical_days")
        .and_then(|v| v.as_i64())
        .unwrap_or(7);
    let timeout = Duration::from_secs(
        config
            .get("timeout")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_WHOIS_TIMEOUT_SECS)
            .clamp(1, 60),
    );

    let lookup_target = match normalize_lookup_target(target) {
        Ok(target) => target,
        Err(error) => {
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some(error),
            };
        }
    };

    if let Some(error) = unsupported_tld_error(&lookup_target) {
        let latency = start.elapsed().as_secs_f64() * 1000.0;
        return CheckResult {
            success: false,
            latency: Some(latency),
            detail: Value::Null,
            error: Some(error),
        };
    }

    // Try whois-rust crate first
    let whois_text = match query_whois(&lookup_target, timeout).await {
        Ok(text) => text,
        Err(crate_err) => {
            // Fall back to system `whois` command
            match query_whois_system(&lookup_target, timeout).await {
                Ok(text) => text,
                Err(sys_err) => {
                    let latency = start.elapsed().as_secs_f64() * 1000.0;
                    return CheckResult {
                        success: false,
                        latency: Some(latency),
                        detail: Value::Null,
                        error: Some(format!(
                            "WHOIS lookup failed. Crate: {crate_err}; System: {sys_err}"
                        )),
                    };
                }
            }
        }
    };

    let latency = start.elapsed().as_secs_f64() * 1000.0;

    // Parse expiry date
    let expiry_date = parse_expiry_date(&whois_text);
    let registrar = parse_registrar(&whois_text);

    match expiry_date {
        Some(expiry) => {
            let now = Utc::now().naive_utc();
            let days_remaining = (expiry - now).num_days();
            let success = days_remaining > critical_days;

            let mut detail = json!({
                "registrar": registrar.unwrap_or_default(),
                "expiry_date": expiry.format("%Y-%m-%d").to_string(),
                "days_remaining": days_remaining,
            });

            if days_remaining <= warning_days {
                detail["warning"] = json!(format!(
                    "Domain expires in {days_remaining} days (warning threshold: {warning_days})"
                ));
            }

            let error = if !success {
                Some(format!(
                    "Domain expires in {days_remaining} days (critical threshold: {critical_days})"
                ))
            } else {
                None
            };

            CheckResult {
                success,
                latency: Some(latency),
                detail,
                error,
            }
        }
        None => CheckResult {
            success: false,
            latency: Some(latency),
            detail: json!({
                "registrar": registrar.unwrap_or_default(),
                "expiry_date": null,
                "days_remaining": null,
                "raw_excerpt": truncate_whois(&whois_text, 500),
            }),
            error: Some("Could not parse expiry date from WHOIS response".to_string()),
        },
    }
}

fn normalize_lookup_target(target: &str) -> Result<String, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("WHOIS target is empty.".to_string());
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let url = Url::parse(&candidate)
        .map_err(|_| "WHOIS target must be a domain, URL, or host:port.".to_string())?;

    let host = url
        .host_str()
        .ok_or_else(|| "WHOIS target must include a host name.".to_string())?;
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();

    if normalized.is_empty() {
        return Err("WHOIS target must include a host name.".to_string());
    }
    if normalized.starts_with('-') {
        return Err("WHOIS target host must not start with '-'.".to_string());
    }

    Ok(normalized)
}

fn unsupported_tld_error(target: &str) -> Option<String> {
    let tld = target.rsplit('.').next()?;

    if UNSUPPORTED_WHOIS_TLDS.contains(&tld) {
        return Some(format!(
            ".{tld} domains do not expose a standard WHOIS service in this monitor. Use an SSL monitor for {target} instead."
        ));
    }

    None
}

const DEFAULT_WHOIS_TIMEOUT_SECS: u64 = 15;

static WHOIS_CLIENT: OnceLock<Result<whois_rust::WhoIs, String>> = OnceLock::new();

async fn query_whois(target: &str, timeout: Duration) -> Result<String, String> {
    let target = target.to_string();
    let handle = tokio::task::spawn_blocking(move || {
        let whois = WHOIS_CLIENT
            .get_or_init(|| {
                whois_rust::WhoIs::from_string(include_str!("whois_servers.json"))
                    .map_err(|e| format!("Failed to initialize WHOIS client: {e}"))
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let mut options =
            whois_rust::WhoIsLookupOptions::from_string(&target).map_err(|e| e.to_string())?;
        options.timeout = Some(timeout);
        whois
            .lookup(options)
            .map_err(|e| format!("WHOIS lookup error: {e}"))
    });
    tokio::time::timeout(timeout, handle)
        .await
        .map_err(|_| format!("WHOIS lookup timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("Task join error: {e}"))?
}

fn build_whois_system_command(program: &str, target: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("--")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run_whois_command_with_timeout(
    program: &str,
    target: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = build_whois_system_command(program, target);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("whois command timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("Failed to execute whois command: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("whois command failed: {stderr}"));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Fallback: query using the system `whois` command.
async fn query_whois_system(target: &str, timeout: Duration) -> Result<String, String> {
    run_whois_command_with_timeout("whois", target, timeout).await
}

/// Parse an expiry date from WHOIS response text.
fn parse_expiry_date(text: &str) -> Option<NaiveDateTime> {
    for line in text.lines() {
        let trimmed = line.trim();
        for pattern in EXPIRY_PATTERNS {
            if let Some(date_str) = trimmed.strip_prefix(pattern).or_else(|| {
                // Case-insensitive match
                let lower = trimmed.to_lowercase();
                let pat_lower = pattern.to_lowercase();
                if lower.starts_with(&pat_lower) {
                    Some(&trimmed[pattern.len()..])
                } else {
                    None
                }
            }) {
                let date_str = date_str.trim();
                if let Some(dt) = parse_date_string(date_str) {
                    return Some(dt);
                }
            }
        }
    }
    None
}

/// Try multiple date formats to parse a date string.
fn parse_date_string(s: &str) -> Option<NaiveDateTime> {
    // Common WHOIS date formats
    let datetime_formats = [
        "%Y-%m-%dT%H:%M:%S%.fZ",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S %Z",
        "%Y/%m/%d %H:%M:%S",
        "%d-%b-%Y %H:%M:%S",
        "%d.%m.%Y %H:%M:%S",
    ];

    let date_formats = ["%Y-%m-%d", "%Y/%m/%d", "%d-%b-%Y", "%d.%m.%Y", "%Y.%m.%d"];

    // Strip trailing timezone info like " UTC" for more flexible parsing
    let cleaned = s.trim_end_matches(" UTC").trim_end_matches(" GMT").trim();

    // Registrar WHOIS often carries a numeric offset (e.g. MarkMonitor's
    // `2028-09-13T07:00:00+0000`); normalize those to UTC.
    let offset_formats = ["%Y-%m-%dT%H:%M:%S%z", "%Y-%m-%dT%H:%M:%S%.f%z"];
    for fmt in &offset_formats {
        if let Ok(dt) = DateTime::parse_from_str(cleaned, fmt) {
            return Some(dt.naive_utc());
        }
    }

    for fmt in &datetime_formats {
        if let Ok(dt) = NaiveDateTime::parse_from_str(cleaned, fmt) {
            return Some(dt);
        }
    }

    for fmt in &date_formats {
        if let Ok(d) = NaiveDate::parse_from_str(cleaned, fmt) {
            return d.and_hms_opt(0, 0, 0);
        }
    }

    None
}

/// Parse the registrar from WHOIS response text.
fn parse_registrar(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        for pattern in REGISTRAR_PATTERNS {
            if let Some(value) = trimmed.strip_prefix(pattern) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// Truncate WHOIS response for inclusion in error details.
fn truncate_whois(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        text.to_string()
    } else {
        let mut end = max_len;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &text[..end])
    }
}

#[cfg(test)]
mod tests {
    use chrono::Timelike;

    use super::*;

    #[test]
    fn test_parse_registrar() {
        let text = "Registrar: GoDaddy.com, LLC\nExpiry Date: 2025-01-01\n";
        let result = parse_registrar(text);
        assert_eq!(result, Some("GoDaddy.com, LLC".to_string()));
    }

    #[tokio::test]
    async fn test_check_returns_clear_error_for_unsupported_google_registry_tld() {
        let result = check("https://demo.serverbee.app/path", &json!({})).await;

        assert!(!result.success);
        assert_eq!(result.detail, Value::Null);
        assert_eq!(
            result.error,
            Some(
                ".app domains do not expose a standard WHOIS service in this monitor. Use an SSL monitor for demo.serverbee.app instead.".to_string()
            )
        );
    }

    // ---- normalize_lookup_target branch coverage ----

    // ---- unsupported_tld_error branch coverage ----

    #[test]
    fn test_unsupported_tld_error_supported() {
        // A standard TLD must not be flagged as unsupported.
        assert!(unsupported_tld_error("example.com").is_none());
    }

    #[test]
    fn test_unsupported_tld_error_unsupported_dev() {
        let err = unsupported_tld_error("demo.example.dev").unwrap();
        assert!(err.contains(".dev domains"));
        assert!(err.contains("demo.example.dev"));
    }

    #[test]
    fn test_unsupported_tld_error_unsupported_page() {
        let err = unsupported_tld_error("foo.page").unwrap();
        assert!(err.contains(".page domains"));
    }

    // ---- parse_expiry_date branch coverage ----

    // ---- parse_date_string branch coverage ----

    #[test]
    fn test_parse_date_string_datetime_with_fraction() {
        let dt = parse_date_string("2025-08-15T04:00:00.123Z").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_datetime_no_tz() {
        let dt = parse_date_string("2025-08-15T04:00:00").unwrap();
        assert_eq!(dt.time().hour(), 4);
    }

    #[test]
    fn test_parse_date_string_space_separated_datetime() {
        let dt = parse_date_string("2025-08-15 04:30:00").unwrap();
        assert_eq!(dt.time().minute(), 30);
    }

    #[test]
    fn test_parse_date_string_slash_datetime() {
        let dt = parse_date_string("2025/08/15 12:00:00").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_dmy_month_name_datetime() {
        let dt = parse_date_string("15-Aug-2025 04:00:00").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_dotted_datetime() {
        let dt = parse_date_string("15.08.2025 04:00:00").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_strips_utc_suffix() {
        // " UTC" suffix is trimmed so the date-only format applies.
        let dt = parse_date_string("2025-08-15 UTC").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_strips_gmt_suffix() {
        let dt = parse_date_string("2025-08-15 GMT").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    #[test]
    fn test_parse_date_string_dotted_ymd_date() {
        let dt = parse_date_string("2025.08.15").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
    }

    // ---- parse_registrar branch coverage ----

    #[test]
    fn test_parse_registrar_sponsoring() {
        let text = "Sponsoring Registrar: Example Registrar Inc.\n";
        assert_eq!(
            parse_registrar(text),
            Some("Example Registrar Inc.".to_string())
        );
    }

    #[test]
    fn test_parse_registrar_lowercase_pattern() {
        let text = "registrar: lower-case-registrar\n";
        assert_eq!(
            parse_registrar(text),
            Some("lower-case-registrar".to_string())
        );
    }

    // ---- truncate_whois boundary coverage ----

    // ---- check() error-path coverage (no network reached) ----

    #[tokio::test]
    async fn test_check_unsupported_tld_respects_normalization() {
        // .dev TLD is rejected after normalization, before any network call.
        let result = check("foo.bar.dev", &json!({})).await;
        assert!(!result.success);
        assert_eq!(result.detail, Value::Null);
        let err = result.error.unwrap();
        assert!(err.contains(".dev domains"));
        assert!(err.contains("foo.bar.dev"));
    }

    // ---- parse_date_string: timezone-abbreviation datetime format ----

    #[test]
    fn test_parse_date_string_datetime_with_tz_abbrev() {
        // "%Y-%m-%d %H:%M:%S %Z" format with a textual timezone token that is
        // NOT one of the stripped " UTC"/" GMT" suffixes, so the %Z format is
        // actually exercised rather than the bare datetime format.
        let dt = parse_date_string("2025-08-15 04:00:00 CET").unwrap();
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2025, 8, 15).unwrap());
        assert_eq!(dt.time().hour(), 4);
    }

    #[test]
    fn test_parse_date_string_whitespace_only_is_none() {
        // Whitespace-only input trims to empty and matches no format.
        assert!(parse_date_string("   ").is_none());
    }

    // ---- normalize_lookup_target: host present but normalizes to empty ----

    // ---- unsupported_tld_error: domain with no dot / case sensitivity ----

    #[test]
    fn test_unsupported_tld_error_no_dot_uses_whole_string() {
        // With no dot, rsplit yields the whole token as the "TLD"; "app" with
        // no leading label is still flagged as unsupported.
        let err = unsupported_tld_error("app").unwrap();
        assert!(err.contains(".app domains"));
    }

    #[test]
    fn test_unsupported_tld_error_no_dot_supported_token() {
        // A bare label that is not in the unsupported set returns None.
        assert!(unsupported_tld_error("localhost").is_none());
    }

    // ---- truncate_whois: one-over and zero-length boundaries ----

    #[test]
    fn test_truncate_whois_multibyte_utf8_boundary_does_not_panic() {
        // 499 ASCII bytes + 3-byte CJK char ("中") + trailing ASCII: byte 500
        // lands inside the multi-byte character and must back up to 499.
        let text = format!("{}中trailing", "a".repeat(499));
        let truncated = truncate_whois(&text, 500);
        assert_eq!(truncated, format!("{}...", "a".repeat(499)));

        // Repeated 3-byte characters across max_len=500 (500 % 3 == 2 -> 498 bytes).
        let cjk = "中".repeat(200);
        let truncated_cjk = truncate_whois(&cjk, 500);
        assert_eq!(truncated_cjk, format!("{}...", "中".repeat(166)));

        // 4-byte emoji when max_len is smaller than one char backs up to 0.
        assert_eq!(truncate_whois("🎉whois", 2), "...");
    }
    // ---- parse_registrar: first-match ordering and CRLF handling ----

    #[test]
    fn test_parse_registrar_first_pattern_wins() {
        // The first matching line in document order is returned even when a
        // later "Sponsoring Registrar:" line is also present.
        let text = "Registrar: First Registrar\nSponsoring Registrar: Second\n";
        assert_eq!(parse_registrar(text), Some("First Registrar".to_string()));
    }

    #[test]
    fn test_parse_registrar_crlf_value_trimmed() {
        // A CRLF line ending leaves a trailing "\r" that the inner trim() must
        // strip from the captured registrar value.
        let text = "Registrar: Trailing CR Registrar\r\n";
        assert_eq!(
            parse_registrar(text),
            Some("Trailing CR Registrar".to_string())
        );
    }

    #[test]
    fn test_parse_registrar_whitespace_only_value_skipped() {
        // A label followed only by spaces trims to empty and is skipped, so the
        // later valid line is returned instead.
        let text = "Registrar:    \nSponsoring Registrar: Backup Registrar\n";
        assert_eq!(parse_registrar(text), Some("Backup Registrar".to_string()));
    }

    #[test]
    fn test_parse_date_string_partial_date_not_accepted() {
        // A year-month-only string matches none of the full date/datetime
        // formats and returns None.
        assert!(parse_date_string("2026-08").is_none());
    }

    #[test]
    fn test_parse_date_string_strips_only_trailing_tz_suffix() {
        // " UTC"/" GMT" trimming is suffix-only; a leading "UTC" token leaves an
        // unparsable string and yields None.
        assert!(parse_date_string("UTC 2026-08-15").is_none());
    }

    // ---- unsupported_tld_error: case sensitivity of the TLD comparison ----

    #[test]
    fn test_unsupported_tld_error_uppercase_tld_not_matched() {
        // The comparison is case-sensitive against the lowercase unsupported
        // set; an uppercase ".APP" token is not flagged (normalization would
        // have lowercased it before this is called in check()).
        assert!(unsupported_tld_error("demo.example.APP").is_none());
    }

    #[test]
    fn test_unsupported_tld_error_substring_tld_not_matched() {
        // A TLD that merely contains an unsupported token (e.g. "apple") must
        // not match the exact-equality membership check.
        assert!(unsupported_tld_error("foo.apple").is_none());
    }

    // ---- RSS2-BUG-004: leading-hyphen rejection, '--' terminator, timeout ----

    #[test]
    fn test_normalize_lookup_target_rejects_leading_hyphen_hosts() {
        for bad in ["-h", "-H", "https://-h/path", "-v.example.com"] {
            let err = normalize_lookup_target(bad)
                .expect_err(&format!("leading-hyphen target {bad:?} must be rejected"));
            assert!(
                err.contains("must not start with '-'"),
                "unexpected error for {bad:?}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn test_check_rejects_leading_hyphen_target_without_network() {
        let result = check("-h", &json!({})).await;
        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("must not start with '-'")
        );
    }

    #[test]
    fn test_build_whois_system_command_includes_option_terminator() {
        let cmd = build_whois_system_command("whois", "example.com");
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["--", "example.com"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_whois_command_with_timeout_aborts_hung_process() {
        let start = Instant::now();
        let err = run_whois_command_with_timeout("sleep", "10", Duration::from_millis(100))
            .await
            .expect_err("hung subprocess must time out");
        assert!(
            err.contains("timed out"),
            "expected timeout error, got: {err}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "subprocess timeout took too long: {:?}",
            start.elapsed()
        );
    }
}
