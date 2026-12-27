use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{UpgradeChannel, UpgradeConfig};

const SUCCESS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const FAILURE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LatestAgentVersionResponse {
    pub version: Option<String>,
    pub released_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CachedLatestVersion {
    response: LatestAgentVersionResponse,
    expires_at: Instant,
}

impl CachedLatestVersion {
    pub fn success(response: LatestAgentVersionResponse) -> Self {
        Self::new(response, SUCCESS_CACHE_TTL)
    }

    pub fn failure(response: LatestAgentVersionResponse) -> Self {
        Self::new(response, FAILURE_CACHE_TTL)
    }

    fn new(response: LatestAgentVersionResponse, ttl: Duration) -> Self {
        Self {
            response,
            expires_at: Instant::now() + ttl,
        }
    }

    pub fn ttl_remaining(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now())
    }

    fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }

    fn response(&self) -> LatestAgentVersionResponse {
        self.response.clone()
    }
}

pub struct UpgradeReleaseService {
    client: reqwest::Client,
    release_base_url: String,
    latest_version_url: String,
    channel: UpgradeChannel,
    cache: RwLock<Option<CachedLatestVersion>>,
}

impl UpgradeReleaseService {
    pub fn new(config: &UpgradeConfig) -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(concat!(
                    env!("CARGO_PKG_NAME"),
                    "/",
                    env!("CARGO_PKG_VERSION")
                ))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            release_base_url: config.release_base_url.clone(),
            latest_version_url: config.latest_version_url.clone(),
            channel: config.channel,
            cache: RwLock::new(None),
        }
    }

    pub async fn latest(&self) -> LatestAgentVersionResponse {
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.as_ref()
                && !cached.is_expired()
            {
                return cached.response();
            }
        }

        let response = self.fetch_latest().await;
        let cached = if response.error.is_none() {
            CachedLatestVersion::success(response.clone())
        } else {
            CachedLatestVersion::failure(response.clone())
        };

        *self.cache.write().await = Some(cached);
        response
    }

    async fn fetch_latest(&self) -> LatestAgentVersionResponse {
        let custom_latest_url = !self.latest_version_url.trim().is_empty();
        let latest_version_url = if custom_latest_url {
            self.latest_version_url.clone()
        } else {
            let derived = match self.channel {
                UpgradeChannel::Stable => github_latest_release_api(&self.release_base_url),
                UpgradeChannel::Beta => github_prerelease_api(&self.release_base_url),
            };
            match derived {
                Some(url) => url,
                None => {
                    return LatestAgentVersionResponse {
                        version: None,
                        released_at: None,
                        error: Some(
                            "Unable to derive latest-version URL from release_base_url".into(),
                        ),
                    };
                }
            }
        };

        let response = match self.client.get(&latest_version_url).send().await {
            Ok(response) => response,
            Err(error) => {
                return LatestAgentVersionResponse {
                    version: None,
                    released_at: None,
                    error: Some(format!("Failed to fetch latest version: {error}")),
                };
            }
        };

        if !response.status().is_success() {
            return LatestAgentVersionResponse {
                version: None,
                released_at: None,
                error: Some(format!(
                    "Latest version lookup failed with HTTP {}",
                    response.status()
                )),
            };
        }

        let body = match response.text().await {
            Ok(body) => body,
            Err(error) => {
                return LatestAgentVersionResponse {
                    version: None,
                    released_at: None,
                    error: Some(format!("Failed to read latest version response: {error}")),
                };
            }
        };

        if !custom_latest_url && self.channel == UpgradeChannel::Beta {
            let releases = match serde_json::from_str::<Vec<GitHubLatestRelease>>(&body) {
                Ok(releases) => releases,
                Err(error) => {
                    return LatestAgentVersionResponse {
                        version: None,
                        released_at: None,
                        error: Some(format!("Failed to parse prerelease response: {error}")),
                    };
                }
            };
            let Some(release) = releases
                .into_iter()
                .find(|release| release.prerelease && !release.draft)
            else {
                return LatestAgentVersionResponse {
                    version: None,
                    released_at: None,
                    error: Some("No beta release is available".into()),
                };
            };
            return LatestAgentVersionResponse {
                version: Some(normalize_release_tag(&release.tag_name).to_string()),
                released_at: release.published_at,
                error: None,
            };
        }

        if let Ok(github_release) = serde_json::from_str::<GitHubLatestRelease>(&body) {
            return LatestAgentVersionResponse {
                version: Some(normalize_release_tag(&github_release.tag_name).to_string()),
                released_at: github_release.published_at,
                error: None,
            };
        }

        match serde_json::from_str::<LatestAgentVersionResponse>(&body) {
            Ok(mut response) => {
                if let Some(version) = response.version.take() {
                    response.version = Some(normalize_release_tag(&version).to_string());
                }
                response
            }
            Err(error) => LatestAgentVersionResponse {
                version: None,
                released_at: None,
                error: Some(format!("Failed to parse latest version response: {error}")),
            },
        }
    }
}

pub fn normalize_release_tag(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

pub fn github_latest_release_api(release_base_url: &str) -> Option<String> {
    github_release_api(release_base_url, true)
}

pub fn github_prerelease_api(release_base_url: &str) -> Option<String> {
    github_release_api(release_base_url, false)
}

fn github_release_api(release_base_url: &str, latest: bool) -> Option<String> {
    let url = reqwest::Url::parse(release_base_url).ok()?;
    if url.host_str()? != "github.com" {
        return None;
    }

    let segments: Vec<_> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();

    if segments.len() < 3 || segments[2] != "releases" {
        return None;
    }

    let suffix = if latest {
        "releases/latest"
    } else {
        "releases?per_page=100"
    };
    Some(format!(
        "https://api.github.com/repos/{}/{}/{}",
        segments[0], segments[1], suffix
    ))
}

#[derive(Debug, serde::Deserialize)]
struct GitHubLatestRelease {
    tag_name: String,
    #[serde(default)]
    published_at: Option<DateTime<Utc>>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_release_api_url_is_derived_from_release_base_url() {
        assert_eq!(
            github_latest_release_api("https://github.com/ZingerLittleBee/ServerBee/releases"),
            Some(
                "https://api.github.com/repos/ZingerLittleBee/ServerBee/releases/latest"
                    .to_string()
            )
        );
    }

    #[test]
    fn github_prerelease_api_url_is_derived_from_release_base_url() {
        assert_eq!(
            github_prerelease_api("https://github.com/ZingerLittleBee/ServerBee/releases"),
            Some(
                "https://api.github.com/repos/ZingerLittleBee/ServerBee/releases?per_page=100"
                    .to_string()
            )
        );
    }

    #[tokio::test]
    async fn latest_returns_cached_value_without_network_when_fresh() {
        // Seed a fresh cache entry so latest() short-circuits before any HTTP call.
        let config = UpgradeConfig::default();
        let service = UpgradeReleaseService::new(&config);
        let seeded = LatestAgentVersionResponse {
            version: Some("7.7.7".into()),
            released_at: Some(
                DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            ),
            error: None,
        };
        *service.cache.write().await = Some(CachedLatestVersion::success(seeded.clone()));

        let result = service.latest().await;
        assert_eq!(result.version, seeded.version);
        assert_eq!(result.released_at, seeded.released_at);
        assert_eq!(result.error, None);
    }

    #[tokio::test]
    async fn latest_ignores_expired_cache_entry() {
        // An expired cache entry must NOT be served; instead fetch_latest runs.
        // We force a deterministic, network-free fetch failure by pointing the
        // derived URL logic at a non-github base_url with an empty override,
        // which returns the "Unable to derive latest-version URL" error.
        let config = UpgradeConfig {
            release_base_url: "https://gitlab.com/owner/repo/releases".into(),
            latest_version_url: String::new(),
            ..UpgradeConfig::default()
        };
        let service = UpgradeReleaseService::new(&config);

        // Pre-seed an already-expired entry.
        *service.cache.write().await = Some(CachedLatestVersion {
            response: LatestAgentVersionResponse {
                version: Some("0.0.1".into()),
                released_at: None,
                error: None,
            },
            expires_at: Instant::now() - Duration::from_secs(1),
        });

        let result = service.latest().await;
        // The expired entry's version must not leak through.
        assert_eq!(result.version, None);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Unable to derive latest-version URL"),
            "expected derive-url error, got {:?}",
            result.error
        );

        // The failure should now be cached.
        let cache = service.cache.read().await;
        assert!(cache.as_ref().is_some_and(|c| c.response().error.is_some()));
    }

    #[tokio::test]
    async fn fetch_latest_errors_when_url_cannot_be_derived() {
        // No explicit latest_version_url and a base_url that is not a valid
        // github releases URL -> derive returns None -> structured error.
        let config = UpgradeConfig {
            release_base_url: "https://example.com/not/a/release".into(),
            latest_version_url: String::new(),
            ..UpgradeConfig::default()
        };
        let service = UpgradeReleaseService::new(&config);

        let result = service.fetch_latest().await;
        assert_eq!(result.version, None);
        assert_eq!(result.released_at, None);
        assert_eq!(
            result.error.as_deref(),
            Some("Unable to derive latest-version URL from release_base_url")
        );
    }

    #[tokio::test]
    async fn fetch_latest_treats_whitespace_only_override_as_empty() {
        // A whitespace-only latest_version_url is trimmed to empty and falls
        // back to deriving from release_base_url (which here is invalid).
        let config = UpgradeConfig {
            release_base_url: "https://example.com/x".into(),
            latest_version_url: "   ".into(),
            ..UpgradeConfig::default()
        };
        let service = UpgradeReleaseService::new(&config);

        let result = service.fetch_latest().await;
        assert_eq!(
            result.error.as_deref(),
            Some("Unable to derive latest-version URL from release_base_url")
        );
    }

    // ---- default UpgradeConfig integrates with URL derivation ----

    #[test]
    fn default_config_base_url_derives_valid_github_api_url() {
        // The shipped default release_base_url must map to a usable GitHub API URL,
        // since an empty latest_version_url relies on this derivation at runtime.
        let config = UpgradeConfig::default();
        assert!(config.latest_version_url.is_empty());
        let derived = github_latest_release_api(&config.release_base_url);
        assert_eq!(
            derived,
            Some(
                "https://api.github.com/repos/ZingerLittleBee/ServerBee/releases/latest"
                    .to_string()
            )
        );
    }

    #[tokio::test]
    async fn latest_caches_derive_failure_with_failure_ttl() {
        // A derive failure is an error response, so latest() must store it with
        // the short failure TTL (<= FAILURE window), not the long success TTL.
        let config = UpgradeConfig {
            release_base_url: "https://example.com/no/releases".into(),
            latest_version_url: String::new(),
            ..UpgradeConfig::default()
        };
        let service = UpgradeReleaseService::new(&config);

        let result = service.latest().await;
        assert!(result.error.is_some());

        let cache = service.cache.read().await;
        let ttl = cache.as_ref().expect("cache populated").ttl_remaining();
        // Failure entries never exceed the failure window.
        assert!(ttl <= FAILURE_CACHE_TTL);
        assert!(ttl <= SUCCESS_CACHE_TTL);
    }

    #[tokio::test]
    async fn latest_replaces_expired_failure_with_fresh_failure_entry() {
        // An expired failure must trigger a re-fetch (here a deterministic derive
        // failure), and the resulting fresh failure entry must again be cached with
        // a positive, failure-bounded TTL rather than leaving the stale zero-TTL one.
        let config = UpgradeConfig {
            release_base_url: "https://example.com/no/releases".into(),
            latest_version_url: String::new(),
            ..UpgradeConfig::default()
        };
        let service = UpgradeReleaseService::new(&config);
        *service.cache.write().await = Some(CachedLatestVersion {
            response: LatestAgentVersionResponse {
                version: None,
                released_at: None,
                error: Some("old failure".into()),
            },
            expires_at: Instant::now() - Duration::from_secs(5),
        });

        let result = service.latest().await;
        assert!(result.error.is_some());

        let cache = service.cache.read().await;
        let ttl = cache.as_ref().expect("cache repopulated").ttl_remaining();
        // The refreshed failure entry is no longer expired.
        assert!(ttl > Duration::ZERO);
        assert!(ttl <= FAILURE_CACHE_TTL);
    }
}
