//! Parser for sshd auth lines emitted via journalctl or `/var/log/auth.log`.
//!
//! Recognises three line shapes that drive brute-force detection and the
//! ssh_login event:
//! * `Accepted <method> for <user> from <ip> port <port> ssh2: ...`
//! * `Failed <method> for [invalid user ]<user> from <ip> port <port> ssh2`
//! * `Invalid user <user> from <ip> port <port>`

use once_cell::sync::Lazy;
use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Success { auth_method: AuthMethodHint },
    Failure { invalid_user: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethodHint {
    Publickey,
    Password,
    KeyboardInteractive,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthAttempt {
    pub outcome: AuthOutcome,
    pub username: String,
    pub source_ip: String,
    pub source_port: Option<u16>,
}

static RE_ACCEPTED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^Accepted (publickey|password|keyboard-interactive|\S+) for (\S+) from (\S+) port (\d+)",
    )
    .expect("RE_ACCEPTED")
});
static RE_FAILED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^Failed \S+ for (invalid user )?(\S+) from (\S+) port (\d+)").expect("RE_FAILED")
});
static RE_INVALID_USER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^Invalid user (\S+) from (\S+) port (\d+)").expect("RE_INVALID_USER")
});

pub fn parse_sshd_line(line: &str) -> Option<AuthAttempt> {
    if let Some(c) = RE_ACCEPTED.captures(line) {
        let method = match &c[1] {
            "publickey" => AuthMethodHint::Publickey,
            "password" => AuthMethodHint::Password,
            "keyboard-interactive" => AuthMethodHint::KeyboardInteractive,
            _ => AuthMethodHint::Other,
        };
        return Some(AuthAttempt {
            outcome: AuthOutcome::Success {
                auth_method: method,
            },
            username: c[2].to_string(),
            source_ip: c[3].to_string(),
            source_port: c[4].parse().ok(),
        });
    }
    if let Some(c) = RE_FAILED.captures(line) {
        let invalid_user = c.get(1).is_some();
        return Some(AuthAttempt {
            outcome: AuthOutcome::Failure { invalid_user },
            username: c[2].to_string(),
            source_ip: c[3].to_string(),
            source_port: c[4].parse().ok(),
        });
    }
    if let Some(c) = RE_INVALID_USER.captures(line) {
        return Some(AuthAttempt {
            outcome: AuthOutcome::Failure { invalid_user: true },
            username: c[1].to_string(),
            source_ip: c[2].to_string(),
            source_port: c[3].parse().ok(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_accepted_password_method() {
        let line = "Accepted password for alice from 10.0.0.9 port 5555 ssh2";
        let a = parse_sshd_line(line).unwrap();
        assert_eq!(a.username, "alice");
        assert_eq!(a.source_port, Some(5555));
        assert!(matches!(
            a.outcome,
            AuthOutcome::Success {
                auth_method: AuthMethodHint::Password
            }
        ));
    }

    #[test]
    fn parses_accepted_other_method() {
        // A method that is not one of the three named hints maps to `Other`.
        let line = "Accepted gssapi-with-mic for carol from 10.0.0.11 port 7777 ssh2";
        let a = parse_sshd_line(line).unwrap();
        assert_eq!(a.username, "carol");
        assert!(matches!(
            a.outcome,
            AuthOutcome::Success {
                auth_method: AuthMethodHint::Other
            }
        ));
    }

    #[test]
    fn empty_line_returns_none() {
        assert!(parse_sshd_line("").is_none());
    }

}
