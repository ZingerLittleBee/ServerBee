use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serverbee_common::protocol::{UnlockMatch, UnlockRule, UnlockStatus};

const MAX_CACHED_REGEXES: usize = 512;

fn cached_regex(pattern: &str) -> Option<Regex> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Regex>>>> = OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.get(pattern) {
        return entry.clone();
    }
    if guard.len() >= MAX_CACHED_REGEXES {
        guard.clear();
    }
    let compiled = Regex::new(pattern).ok();
    guard.insert(pattern.to_string(), compiled.clone());
    compiled
}

#[derive(Debug, Clone)]
pub struct HttpOutcome {
    pub status: u16,
    pub body: String,
    pub final_url: String,
    pub redirects: Vec<String>,
}

pub fn apply_rules(outcome: &HttpOutcome, rules: &[UnlockRule]) -> UnlockStatus {
    for rule in rules {
        if matches_rule(outcome, &rule.match_) {
            return rule.result;
        }
    }
    UnlockStatus::Failed
}

fn matches_rule(outcome: &HttpOutcome, m: &UnlockMatch) -> bool {
    match m {
        UnlockMatch::StatusEquals { code } => outcome.status == *code,
        UnlockMatch::StatusInRange { min, max } => outcome.status >= *min && outcome.status <= *max,
        UnlockMatch::BodyRegex { pattern } => cached_regex(pattern)
            .map(|re| re.is_match(&outcome.body))
            .unwrap_or(false),
        UnlockMatch::RedirectMatches { pattern } => {
            let Some(re) = cached_regex(pattern) else {
                return false;
            };
            if re.is_match(&outcome.final_url) {
                return true;
            }
            outcome.redirects.iter().any(|url| re.is_match(url))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serverbee_common::protocol::{UnlockMatch, UnlockRule, UnlockStatus};

    fn outcome(status: u16, body: &str, final_url: &str, redirects: Vec<&str>) -> HttpOutcome {
        HttpOutcome {
            status,
            body: body.to_string(),
            final_url: final_url.to_string(),
            redirects: redirects.into_iter().map(|s| s.to_string()).collect(),
        }
    }

    fn rule(match_: UnlockMatch, result: UnlockStatus) -> UnlockRule {
        UnlockRule { match_, result }
    }

    // ── StatusEquals ─────────────────────────────────────────────────────────

    // ── StatusInRange ─────────────────────────────────────────────────────────

    #[test]
    fn status_in_range_matches_boundary_min() {
        let rules = vec![rule(
            UnlockMatch::StatusInRange { min: 200, max: 299 },
            UnlockStatus::Unlocked,
        )];
        assert_eq!(
            apply_rules(&outcome(200, "", "http://x.com/", vec![]), &rules),
            UnlockStatus::Unlocked
        );
    }

    #[test]
    fn status_in_range_matches_boundary_max() {
        let rules = vec![rule(
            UnlockMatch::StatusInRange { min: 200, max: 299 },
            UnlockStatus::Unlocked,
        )];
        assert_eq!(
            apply_rules(&outcome(299, "", "http://x.com/", vec![]), &rules),
            UnlockStatus::Unlocked
        );
    }

    // ── BodyRegex ────────────────────────────────────────────────────────────

    #[test]
    fn body_regex_matches_pattern() {
        let rules = vec![rule(
            UnlockMatch::BodyRegex {
                pattern: "unavailable in your region".to_string(),
            },
            UnlockStatus::Blocked,
        )];
        assert_eq!(
            apply_rules(
                &outcome(
                    200,
                    "This content is unavailable in your region.",
                    "http://x.com/",
                    vec![]
                ),
                &rules
            ),
            UnlockStatus::Blocked
        );
    }

    #[test]
    fn body_regex_no_match() {
        let rules = vec![rule(
            UnlockMatch::BodyRegex {
                pattern: "unavailable in your region".to_string(),
            },
            UnlockStatus::Blocked,
        )];
        assert_eq!(
            apply_rules(&outcome(200, "Welcome!", "http://x.com/", vec![]), &rules),
            UnlockStatus::Failed
        );
    }

    // ── RedirectMatches ───────────────────────────────────────────────────────

    #[test]
    fn redirect_matches_intermediate_redirect() {
        let rules = vec![rule(
            UnlockMatch::RedirectMatches {
                pattern: "not-available".to_string(),
            },
            UnlockStatus::Blocked,
        )];
        assert_eq!(
            apply_rules(
                &outcome(
                    200,
                    "",
                    "https://example.com/home",
                    vec!["https://example.com/not-available"]
                ),
                &rules
            ),
            UnlockStatus::Blocked
        );
    }

    #[test]
    fn redirect_matches_no_match() {
        let rules = vec![rule(
            UnlockMatch::RedirectMatches {
                pattern: "geo-block".to_string(),
            },
            UnlockStatus::Blocked,
        )];
        assert_eq!(
            apply_rules(
                &outcome(200, "", "https://example.com/home", vec![]),
                &rules
            ),
            UnlockStatus::Failed
        );
    }

    // ── First-rule-wins + ordering ────────────────────────────────────────────

}
