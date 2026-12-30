# ServerBee Environment Variables

All server and agent runtime environment variables use the `SERVERBEE_` prefix. Nested config keys use `__` (double underscore) as separator.

Example: TOML `server.listen` → env var `SERVERBEE_SERVER__LISTEN`

> **First-run admin account**: There is no admin username/password env var. On first start (when no users exist) the server auto-creates an admin account with a randomly generated password and prints it once to the server/container logs as a highlighted credentials banner — capture it from the logs. You must change this password on first login, and may optionally choose a different username at that time.

> **Maintainer Note**: When adding or modifying environment variables, update both this file and `apps/docs/content/docs/{en,zh}/configuration.mdx`.

## Developer Workflow Env Vars

These variables are for local repo tooling and development workflows. They are not Figment-backed server or agent runtime config, and changing them does not change `server.toml` or `agent.toml`.

| Environment Variable | Used By | Type | Default | Description |
|---------------------|---------|------|---------|-------------|
| `SERVERBEE_PROD_URL` | `make db-pull`, `make web-dev-prod` | string | - | Production base URL used by the database pull script and the frontend prod-proxy workflow |
| `SERVERBEE_PROD_API_KEY` | `make db-pull` | string | - | Admin-scoped API key for the production backup API. Do not reuse this for `make web-dev-prod` |
| `SERVERBEE_PROD_READONLY_API_KEY` | `make web-dev-prod` | string | - | Member-scoped API key injected by the frontend dev proxy for live production browsing |
| `ALLOW_WRITES` | `make web-dev-prod` | string | unset | Local opt-in override. Set to `1` to disable the proxy's read-method-only block. The UI banner also changes from the normal read-only warning to a stronger write-enabled warning when this is set |

`ALLOW_WRITES` is intentionally a local developer override for `make web-dev-prod`, not a runtime feature flag for the Rust server or agent.

## Server

### Quick Start

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_SERVER__LISTEN` | `server.listen` | string | `0.0.0.0:9527` | Listen address and port |

### Common

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_SERVER__DATA_DIR` | `server.data_dir` | string | `./data` | Data directory for SQLite and backups |
| `SERVERBEE_AUTH__MAX_SERVERS` | `auth.max_servers` | u32 | `0` | Maximum servers allowed via enrollment (0 = no limit). Best-effort soft cap |
| `SERVERBEE_SCHEDULER__TIMEZONE` | `scheduler.timezone` | string | `UTC` | Timezone for daily traffic aggregation, cron scheduling, and billing cycle computation (e.g. `Asia/Shanghai`) |
| `SERVERBEE_LOG__LEVEL` | `log.level` | string | `info` | Log level: `trace`, `debug`, `info`, `warn`, `error` (logs to stdout; `RUST_LOG` takes precedence) |

### Development Only

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_DEV__DEMO_DATA` | `dev.demo_data` | bool | `false` | Reset and seed the local synthetic demo dataset. Only allowed when `database.path = "dev-demo.db"`; creates `admin` / `admin123` and in-memory demo agents for local development |

### OAuth (Optional)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_OAUTH__BASE_URL` | `oauth.base_url` | string | `""` | Public base URL for constructing OAuth callback URLs (e.g. `https://monitor.example.com`) |
| `SERVERBEE_OAUTH__ALLOW_REGISTRATION` | `oauth.allow_registration` | bool | `false` | Auto-create member accounts on first OAuth login. ⚠️ Keep disabled unless access to the OAuth app itself is restricted to trusted users: members can read **all** monitoring data (security events, public IPs), so enabling this with a public provider such as GitHub or Google grants that access to every user of the provider |
| `SERVERBEE_OAUTH__GITHUB__CLIENT_ID` | `oauth.github.client_id` | string | - | GitHub OAuth App client ID |
| `SERVERBEE_OAUTH__GITHUB__CLIENT_SECRET` | `oauth.github.client_secret` | string | - | GitHub OAuth App client secret |
| `SERVERBEE_OAUTH__GOOGLE__CLIENT_ID` | `oauth.google.client_id` | string | - | Google OAuth client ID |
| `SERVERBEE_OAUTH__GOOGLE__CLIENT_SECRET` | `oauth.google.client_secret` | string | - | Google OAuth client secret |

### GeoIP (Optional)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_GEOIP__MMDB_PATH` | `geoip.mmdb_path` | string | `""` | Path to MaxMind GeoLite2-City.mmdb file. Non-empty path enables GeoIP |

### ASN (Optional)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_ASN__MMDB_PATH` | `asn.mmdb_path` | string | `""` | Path to a DB-IP Lite ASN / MaxMind GeoLite2-ASN MMDB file. Non-empty path enables traceroute ASN enrichment; otherwise admins can download DB-IP Lite ASN from Settings → Data sources |

### Resend (Email Notifications)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_RESEND__API_KEY` | `resend.api_key` | string | `""` | Resend API key (https://resend.com/api-keys). Required to use the Email notification channel. The sender address (`from`) configured on each email channel must belong to a domain verified at https://resend.com/domains. |

### Data Retention (Tuning)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_RETENTION__RECORDS_DAYS` | `retention.records_days` | u32 | `7` | Raw metric records retention in days |
| `SERVERBEE_RETENTION__RECORDS_HOURLY_DAYS` | `retention.records_hourly_days` | u32 | `90` | Hourly aggregated records retention in days |
| `SERVERBEE_RETENTION__GPU_RECORDS_DAYS` | `retention.gpu_records_days` | u32 | `7` | GPU metric records retention in days |
| `SERVERBEE_RETENTION__PING_RECORDS_DAYS` | `retention.ping_records_days` | u32 | `7` | Ping probe records retention in days |
| `SERVERBEE_RETENTION__NETWORK_PROBE_DAYS` | `retention.network_probe_days` | u32 | `7` | Raw network probe and traceroute records retention in days |
| `SERVERBEE_RETENTION__NETWORK_PROBE_HOURLY_DAYS` | `retention.network_probe_hourly_days` | u32 | `90` | Hourly network probe aggregates retention in days |
| `SERVERBEE_RETENTION__AUDIT_LOGS_DAYS` | `retention.audit_logs_days` | u32 | `180` | Audit log and agent authority event retention in days |
| `SERVERBEE_RETENTION__TRAFFIC_HOURLY_DAYS` | `retention.traffic_hourly_days` | u32 | `7` | Traffic hourly records retention in days |
| `SERVERBEE_RETENTION__TRAFFIC_DAILY_DAYS` | `retention.traffic_daily_days` | u32 | `400` | Traffic daily records retention in days |
| `SERVERBEE_RETENTION__TASK_RESULTS_DAYS` | `retention.task_results_days` | u32 | `7` | Task results and task run records retention in days |
| `SERVERBEE_RETENTION__DOCKER_EVENTS_DAYS` | `retention.docker_events_days` | u32 | `7` | Docker event records retention in days |
| `SERVERBEE_RETENTION__SERVICE_MONITOR_DAYS` | `retention.service_monitor_days` | u32 | `30` | Service monitor records retention in days |
| `SERVERBEE_RETENTION__SECURITY_EVENT_DAYS` | `retention.security_event_days` | u32 | `30` | Security event records (SSH login / brute force / port scan) retention in days |
| `SERVERBEE_RETENTION__IP_QUALITY_EVENT_DAYS` | `retention.ip_quality_event_days` | u32 | `90` | IP quality status-change event records retention in days |

### Mobile (Optional)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_PUSH_RELAY__URL` | `push_relay.url` | String | `""` | Verified Push Relay HTTPS URL; empty disables verified registration |
| `SERVERBEE_MOBILE__ACCESS_TTL` | `mobile.access_ttl` | i64 | `900` | Mobile access token lifetime in seconds (15 min) |
| `SERVERBEE_MOBILE__REFRESH_TTL` | `mobile.refresh_ttl` | i64 | `2592000` | Mobile refresh token lifetime in seconds (30 days) |

### Tailscale (Optional)

Configures the global Tailscale / self-hosted Headscale control-plane integration (`GET /api/tailscale/overview`) and optional Tailscale Serve loopback identity authentication. Runtime changes saved via **Settings → Tailscale** layer on top of these file/environment defaults.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_TAILSCALE__ENABLED` | `tailscale.enabled` | bool | `false` | Enable the Tailscale / Headscale control-plane API integration |
| `SERVERBEE_TAILSCALE__PROVIDER` | `tailscale.provider` | string | `"tailscale"` | Control-plane provider: `"tailscale"` or `"headscale"` |
| `SERVERBEE_TAILSCALE__API_BASE_URL` | `tailscale.api_base_url` | string | `"https://api.tailscale.com"` | Control-plane API base URL (set to your Headscale URL when `provider = "headscale"`; loopback and cloud metadata IPs are blocked by SSRF checks while LAN/Tailnet Headscale hosts are permitted) |
| `SERVERBEE_TAILSCALE__TAILNET` | `tailscale.tailnet` | string | `"-"` | Tailnet name for Tailscale API queries (`"-"` selects the default tailnet of `api_key`) |
| `SERVERBEE_TAILSCALE__API_KEY` | `tailscale.api_key` | string | `""` | Tailscale API access token (`tskey-api-...`) or Headscale API key. Never returned in plaintext by `GET /api/tailscale/config` |
| `SERVERBEE_TAILSCALE__AUTH_MODE` | `tailscale.auth_mode` | string | `"api_key"` | Control-plane authentication mode: `"api_key"` or `"oauth"` (OAuth Client Credentials is supported for Tailscale SaaS only) |
| `SERVERBEE_TAILSCALE__OAUTH_CLIENT_ID` | `tailscale.oauth_client_id` | string | `""` | Tailscale OAuth Client ID (recommended minimum scopes: `devices:core:read` and `auth_keys:write`) |
| `SERVERBEE_TAILSCALE__OAUTH_CLIENT_SECRET` | `tailscale.oauth_client_secret` | string | `""` | Tailscale OAuth Client Secret (write-only; never returned in plaintext by `GET /api/tailscale/config`) |
| `SERVERBEE_TAILSCALE__BARE_METAL_DEFAULT_TAGS` | `tailscale.bare_metal_default_tags` | string[] | `[]` | Default Tailscale ACL tags applied to one-time Pre-Auth Keys generated by the bare-metal 2-in-1 installer (comma-separated in env vars, e.g. `tag:serverbee-agent`) |
| `SERVERBEE_TAILSCALE__HEADSCALE_USER` | `tailscale.headscale_user` | string | `""` | Optional Headscale username or numeric user ID used when minting Pre-Auth Keys (empty auto-selects when Headscale has a single user) |
| `SERVERBEE_TAILSCALE__PREFERRED_SERVER_URL` | `tailscale.preferred_server_url` | string | `""` | Explicit Tailnet URL for this ServerBee Server (e.g. `https://serverbee.tailnet-name.ts.net`), surfaced in **Add Server** as the Tailnet URL toggle. Empty falls back to local `tailscaled` discovery when available |
| `SERVERBEE_TAILSCALE__SOCKET_PATH` | `tailscale.socket_path` | string | `""` | Custom Unix socket path for a local `tailscaled` daemon on the Server host. Empty probes standard `/var/run/tailscale/tailscaled.sock`, `/run/tailscale/tailscaled.sock`, and `/var/run/tailscaled.socket` paths |
| `SERVERBEE_TAILSCALE__AUTH_ENABLED` | `tailscale.auth_enabled` | bool | `false` | Accept `Tailscale-User-Login` injected by `tailscale serve`. Strictly rejected unless the TCP peer is loopback (`127.0.0.1` / `::1`) and no `X-Forwarded-For` / `Forwarded` headers are present |
| `SERVERBEE_TAILSCALE__AUTO_PROVISION_ROLE` | `tailscale.auto_provision_role` | string | `""` | Auto-provision role on first Tailscale Serve login: `""` (disabled) or `"member"`. Never auto-provisions `"admin"` |
| `SERVERBEE_TAILSCALE__DISCOVERY_ENABLED` | `tailscale.discovery_enabled` | bool | `true` | Enable zero-key LocalAPI peer discovery and Tailnet agent auto-knock admission |
| `SERVERBEE_TAILSCALE__KNOCK_LISTEN` | `tailscale.knock_listen` | string | `""` | Optional dedicated listener address (e.g. `0.0.0.0:9528`) for direct Tailnet agent knocks behind `tailscale serve` loopback proxying so real Tailnet peer addresses are preserved for WhoIs verification. Empty reuses `server.listen` |
| `SERVERBEE_TAILSCALE__KNOCK_TTL_SECS` | `tailscale.knock_ttl_secs` | u64 | `600` | Pending knock lifetime in seconds in the Discovery Inbox (range `60` to `3600`) |
| `SERVERBEE_TAILSCALE__KNOCK_MAX_PENDING` | `tailscale.knock_max_pending` | usize | `100` | Maximum concurrent pending knocks in the Discovery Inbox (range `1` to `500`) |
| `SERVERBEE_TAILSCALE__SSH_DEPLOY_ENABLED` | `tailscale.ssh_deploy_enabled` | bool | `false` | Strict opt-in: enable one-click remote Agent deployment over Tailscale SSH |
| `SERVERBEE_TAILSCALE__SSH_DEFAULT_USER` | `tailscale.ssh_default_user` | string | `"root"` | Default remote SSH login username for Tailscale SSH remote deployment |
| `SERVERBEE_TAILSCALE__SSH_CONNECT_TIMEOUT_SECS` | `tailscale.ssh_connect_timeout_secs` | u64 | `15` | Tailscale SSH TCP connect and handshake timeout in seconds (range `5` to `60`) |
| `SERVERBEE_TAILSCALE__SSH_DEPLOY_TIMEOUT_SECS` | `tailscale.ssh_deploy_timeout_secs` | u64 | `180` | Total timeout in seconds for a single SSH remote deployment including Check Mode wait, install, and agent online wait (range `30` to `600`) |
| `SERVERBEE_TAILSCALE__SSH_INSTALL_SCRIPT_URL` | `tailscale.ssh_install_script_url` | string | `""` | Optional custom install script URL (server-side config only, never mutable via Web API). Empty falls back to the official `deploy/install.sh` |

### Firewall (Optional)

Tier-2 guardrail for the firewall blocklist feature. CIDRs / IPs listed here are refused by `POST /api/firewall/blocks` even if a server administrator tries to insert them. Tier 1 (hard-coded protected ranges: loopback, RFC 1918, RFC 6598 / Tailscale CGNAT `100.64.0.0/10`, link-local, multicast, unspecified) is always enforced inside `service::firewall`.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_FIREWALL__ALLOW_LIST` | `firewall.allow_list` | string[] | `[]` | CIDRs / IPs the server refuses to insert into `block_list`. Tier-2 guardrail. Tier 1 (loopback + RFC 1918 + RFC 6598 / Tailscale CGNAT `100.64.0.0/10` + link-local + multicast + unspecified) is hard-coded and always applied |

### IP Quality

By default, the Server calls [ipapi.is](https://ipapi.is/developers.html) anonymously (100 requests per client IP per UTC day). ServerBee uses the minimal response's proxy, VPN, datacenter, Tor, and abuse flags and derives an IP type, but no numeric risk score. A free account/API key provides 1,000 requests/day and the full response required for the 0–100 score. On primary failure (including HTTP 429), the server falls back to [ip-api.com](https://ip-api.com), which provides geo + proxy/hosting flags but no risk score.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_IP_QUALITY__RISK_PROVIDER` | `ip_quality.risk_provider` | string | `"ipapi_is"` | Primary risk provider. One of: `none`, `ipapi_is`, `ip-api`, `vpndetection`. |
| `SERVERBEE_IP_QUALITY__RISK_PROVIDER_FALLBACK` | `ip_quality.risk_provider_fallback` | string | `"ip-api"` | Fallback provider triggered on primary failure. Set to `none` to disable. |
| `SERVERBEE_IP_QUALITY__IPAPI_IS__API_KEY` | `ip_quality.ipapi_is.api_key` | string | - | Optional. A free account key provides 1,000 requests/day and the full response required for the 0–100 score. |
| `SERVERBEE_IP_QUALITY__IPAPI_IS__ENDPOINT` | `ip_quality.ipapi_is.endpoint` | string | `""` | Override for self-hosted mirrors or testing. Empty falls back to the built-in default `https://api.ipapi.is`. |

**Migration from older versions:** Earlier releases supported four paid providers (Scamalytics, IPQualityScore, ProxyCheck, AbuseIPDB) configured via `SERVERBEE_IP_QUALITY__{SCAMALYTICS,IPQS,PROXYCHECK,ABUSEIPDB}__*`. These env vars are silently ignored. To restore equivalent functionality, fork or vendor the provider implementation from a tag prior to 2026-05-25.

### Network Probe Anomaly Thresholds

Avg-latency cutoffs used to classify network-probe records as `high_latency` / `very_high_latency` in `/api/servers/{id}/network-probes/anomalies` and `anomaly_count` on the network-probe overview.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_NETWORK_PROBE__HIGH_LATENCY_MS` | `network_probe.high_latency_ms` | f64 | `500` | Records with `avg_latency` strictly greater than this are tagged `high_latency` |
| `SERVERBEE_NETWORK_PROBE__VERY_HIGH_LATENCY_MS` | `network_probe.very_high_latency_ms` | f64 | `800` | Records with `avg_latency` strictly greater than this are tagged `very_high_latency` (overrides the high tier) |

### Internal

> The following variables have sensible defaults and rarely need modification. Only adjust when you have a specific requirement.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_SERVER__TRUSTED_PROXIES` | `server.trusted_proxies` | string[] | private/CGNAT/loopback CIDRs | CIDR list of trusted reverse proxies for X-Forwarded-For. Defaults to RFC 1918 + RFC 6598 / Tailscale CGNAT (`100.64.0.0/10`) + loopback. Set to `[]` to disable |
| `SERVERBEE_DATABASE__PATH` | `database.path` | string | `serverbee.db` | SQLite database file path (relative to `data_dir`) |
| `SERVERBEE_DATABASE__MAX_CONNECTIONS` | `database.max_connections` | u32 | `10` | Maximum database connection pool size |
| `SERVERBEE_AUTH__SESSION_TTL` | `auth.session_ttl` | i64 | `86400` | Session token TTL in seconds (default 24h) |
| `SERVERBEE_AUTH__SECURE_COOKIE` | `auth.secure_cookie` | bool | `true` | Set `Secure` flag on session cookies. Set `false` only for development without HTTPS |
| `SERVERBEE_RATE_LIMIT__LOGIN_MAX` | `rate_limit.login_max` | u32 | `5` | Maximum login attempts per IP within 15-minute window |
| `SERVERBEE_RATE_LIMIT__REGISTER_MAX` | `rate_limit.register_max` | u32 | `10` | Maximum agent registrations per IP within 15-minute window. Admins can clear active windows via Settings → Rate limits |
| `SERVERBEE_UPGRADE__RELEASE_BASE_URL` | `upgrade.release_base_url` | string | `https://github.com/ZingerLittleBee/ServerBee/releases` | Base URL for agent upgrade release assets |
| `SERVERBEE_UPGRADE__LATEST_VERSION_URL` | `upgrade.latest_version_url` | string | `""` | Optional custom URL for latest version API. If empty, uses GitHub API |
| `SERVERBEE_UPGRADE__CHANNEL` | `upgrade.channel` | string | `stable` | Release channel used by the dashboard version check: `stable` or `beta` |
| `SERVERBEE_FILE__MAX_UPLOAD_SIZE` | `file.max_upload_size` | u64 | `104857600` (100 MB) | Maximum file upload size in bytes |

## Agent

Agent top-level keys use single underscore. Nested keys use `__` (double underscore).

### Quick Start

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_SERVER_URL` | `server_url` | string | - (required) | Server HTTP base URL (e.g. `http://your-server:9527`). Agent appends API paths automatically |
| `SERVERBEE_ENROLLMENT_CODE` | `enrollment_code` | string | `""` | One-time offer shown by Add Server or an Agent Authority re-enrollment action. Single-use and short-lived (default 10 min); used only while the Agent has no persisted run token |

### Common

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_COLLECTOR__INTERVAL` | `collector.interval` | u32 | `3` | Compatibility-only field. Currently ignored by the Agent, which uses the Server's `Welcome.report_interval` fixed at 3 seconds |
| `SERVERBEE_COLLECTOR__ENABLE_GPU` | `collector.enable_gpu` | bool | `false` | Enable NVIDIA GPU monitoring (requires nvml) |
| `SERVERBEE_COLLECTOR__ENABLE_TEMPERATURE` | `collector.enable_temperature` | bool | `true` | Enable CPU temperature monitoring |
| `SERVERBEE_COLLECTOR__EXCLUDE_TAILSCALE_TRAFFIC` | `collector.exclude_tailscale_traffic` | bool | `true` | Exclude virtual `tailscale*` TUN interfaces (e.g. `tailscale0`) from aggregate host bandwidth and transfer totals so WireGuard traffic is not double-counted with physical NICs |
| `SERVERBEE_TAILSCALE__SOCKET_PATH` | `tailscale.socket_path` | string | `""` | Custom Unix socket path for querying the host `tailscaled` LocalAPI (`GET /localapi/v0/status`). Empty probes `/var/run/tailscale/tailscaled.sock`, `/run/tailscale/tailscaled.sock`, and `/var/run/tailscaled.socket`, falling back to `tailscale status --json` |
| `SERVERBEE_FILE__ENABLED` | `file.enabled` | bool | `false` | Enable the file-management subsystem (path sandbox). Also requires the `file` capability in `[capabilities]` |
| `SERVERBEE_FILE__ROOT_PATHS` | `file.root_paths` | string[] | `[]` | Allowed root paths for file browsing (Figment array syntax `["/home","/var/log"]` or comma-separated `/home,/var/log`). Empty rejects all file operations |
| `SERVERBEE_CAPABILITIES__ALLOW` | `capabilities.allow` | string[] | `[]` | Capability keys to enable on top of the default set (`CAP_DEFAULT = 3900`), e.g. `["terminal","file"]`. Capabilities are agent-owned; the server cannot change them. Valid keys: `terminal`, `exec`, `upgrade`, `ping_icmp`, `ping_tcp`, `ping_http`, `file`, `docker`, `security_events`, `firewall_block`, `ip_quality`, `tailscale` |
| `SERVERBEE_CAPABILITIES__DENY` | `capabilities.deny` | string[] | `[]` | Capability keys to strip from the default set. `deny` wins over `allow`. Unknown keys are rejected at startup |
| `SERVERBEE_CAPABILITIES__TEMPORARY_MAX_DURATION` | `capabilities.temporary_max_duration` | string | `24h` | Max duration a single temporary capability grant can last (e.g. `30m`, `2h`, `1d`). Used by the host-local `serverbee-agent grant` CLI |
| `SERVERBEE_CAPABILITIES__STATE_DIR` | `capabilities.state_dir` | string | `/var/lib/serverbee` | Directory where the agent persists `capability_grants.json` and the durable transition journal `capability_grants.events.json`. Must be writable by the agent |
| `SERVERBEE_IP_CHANGE__ENABLED` | `ip_change.enabled` | bool | `true` | Enable periodic IP change detection |
| `SERVERBEE_LOG__LEVEL` | `log.level` | string | `info` | Log level: `trace`, `debug`, `info`, `warn`, `error` (logs to stdout; `RUST_LOG` takes precedence) |

### Internal

> The following variables have sensible defaults and rarely need modification. Only adjust when you have a specific requirement.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_TOKEN` | `token` | string | `""` | Agent run token. When empty during enrollment, the Agent generates and persists one before claim; an explicit environment override is used as provided and is not written to disk |
| `SERVERBEE_FILE__MAX_FILE_SIZE` | `file.max_file_size` | u64 | `1073741824` | Maximum file size in bytes for uploads (default 1 GiB; inline reads are capped at 384 KiB and downloads are uncapped) |
| `SERVERBEE_FILE__DENY_PATTERNS` | `file.deny_patterns` | string[] | `*.key,*.pem,id_rsa*,.env*,shadow,passwd` | Glob patterns for files the agent will refuse to access (Figment array syntax `["*.key","*.pem"]` or comma-separated) |
| `SERVERBEE_IP_CHANGE__EXTERNAL_IP_URLS` | `ip_change.external_ip_urls` | string[] | `["https://api.ipify.org","https://ifconfig.me/ip","https://icanhazip.com","https://checkip.amazonaws.com"]` | Ordered list of external IP services tried at startup and on every IP-change check. First success wins. Required for agents behind NAT, in containers, or anywhere interface enumeration can't see the routable public IP. Air-gapped deployments can set this to an empty list to skip external lookups entirely |
| `SERVERBEE_IP_CHANGE__INTERVAL_SECS` | `ip_change.interval_secs` | u64 | `300` | IP check interval in seconds (default 5 minutes) |
| `SERVERBEE_SUPERVISED` | - | string | `""` | Non-empty value marks the Agent as managed by an external service supervisor (set to `1` by the systemd/OpenRC unit; `INVOCATION_ID` and `RC_SVCNAME` are also detected). Tells self-upgrade/rollback to exit so the supervisor restarts the binary instead of self-spawning |

### Upgrade (Agent)

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_UPGRADE__RELEASE_REPO_URL` | `upgrade.release_repo_url` | string | `https://github.com/ZingerLittleBee/ServerBee/releases` | Pinned release source base URL the Agent downloads upgrades from. Any HTTPS host mirroring the GitHub releases path layout `{base}/download/v{version}/{asset}` and `{base}/download/v{version}/sha256sums.txt` works. The compiled-in default can only be changed at build time via the `SERVERBEE_RELEASE_REPO` environment variable when compiling the agent (not a runtime setting). At runtime, override via this `SERVERBEE_UPGRADE__RELEASE_REPO_URL` env var, the `[upgrade] release_repo_url` config, or the `--release-repo` CLI flag |
| `SERVERBEE_UPGRADE__RELEASE_CERT_SPKI_SHA256` | `upgrade.release_cert_spki_sha256` | string | `""` | Optional TLS certificate SPKI pin for the release host. Must be 64 lowercase hex chars (SHA-256 of the leaf cert SubjectPublicKeyInfo DER). Empty = disabled. If set, the Agent additionally pins the leaf cert SPKI after standard chain validation. Invalid (non-64/non-hex) values are rejected at startup |

### Security (Agent)

Tunes the agent-side security event detectors (SSH login / brute force, port scan). Detection runs entirely on the agent; the server only stores events and evaluates alert rules. Configure per-host since traffic profiles differ.

| Environment Variable | TOML Key | Type | Default | Description |
|---------------------|----------|------|---------|-------------|
| `SERVERBEE_SECURITY__ENABLED` | `security.enabled` | bool | `true` | Master switch for all security detectors. When `false` the agent emits no `security_event` messages |
| `SERVERBEE_SECURITY__SSH__WINDOW_SECONDS` | `security.ssh.window_seconds` | u32 | `60` | Sliding window length (seconds) for SSH brute-force detection |
| `SERVERBEE_SECURITY__SSH__FAILED_THRESHOLD` | `security.ssh.failed_threshold` | u32 | `10` | Number of failed SSH attempts within the window that triggers an `ssh_brute_force` event. Queue clears after firing |
| `SERVERBEE_SECURITY__PORT_SCAN__ENABLED` | `security.port_scan.enabled` | bool | `false` | Enable port-scan detection. Requires `conntrack` CLI installed (Linux) |
| `SERVERBEE_SECURITY__PORT_SCAN__WINDOW_SECONDS` | `security.port_scan.window_seconds` | u32 | `30` | Sliding window length (seconds) for port-scan detection |
| `SERVERBEE_SECURITY__PORT_SCAN__DISTINCT_PORT_THRESHOLD` | `security.port_scan.distinct_port_threshold` | u32 | `20` | Distinct destination ports hit by a single source IP within the window that triggers a `port_scan` event |
| `SERVERBEE_SECURITY__DATA_DIR` | `security.data_dir` | string | `/var/lib/serverbee/security` | Directory for the persistent `first_seen` store used to mark `ssh_login` events as new (user, IP) combinations |

## Push Relay

The public, stateless `apps/push-relay` Cloudflare Worker holds the publisher's
APNs credentials. Server uses `SERVERBEE_PUSH_RELAY__URL` to select its final
HTTPS endpoint. The iOS app registers its token and content key only with its
authenticated HTTPS Server; it does not contact Relay or receive Apple keys.

| Worker binding | Storage | Description |
|----------------|---------|-------------|
| `APNS_TEAM_ID` | Worker variable | Publisher Apple team identifier |
| `APNS_KEY_ID` | Worker variable | Publisher APNs signing key identifier |
| `APNS_PRIVATE_KEY` | Worker secret | PKCS#8 P-256 PEM contents, never a file path or repository value |
| `APNS_TOPIC` | Worker variable | `app.serverbee`, the fixed official app bundle identifier, not `app.serverbee.notifications` |
| `APNS_ENVIRONMENTS` | Optional Worker variable | Allowed `sandbox`, `production`, or `sandbox,production`; defaults to both |

Configure these in the isolated Worker's Wrangler configuration and secrets,
never in Server TOML or the iOS app. No Relay database, App Attest roots,
version/distribution allowlist, grant service, reverse-proxy trust list or
self-managed HTTP/2 pool is required. Cloudflare owns inbound HTTPS and outbound
connections; WebCrypto signs APNs provider JWTs.

Anyone can call `POST /v1/send`. Knowing a valid device token permits junk
ciphertext or replay attempts and may trigger a generic notification. Attackers
can consume requests/quota without knowing another person's token. Encryption
protects content, not Relay admission. Bounded streaming reads, strict schemas,
fixed APNs endpoints/topic/fallback, deadlines, concurrent-request caps and
bounded per-source/per-target maps reduce resource exposure. Isolate-local
limits reset and are not a global quota or complete denial-of-service defense.

The Server retains its encrypted durable outbox, original 30-minute expiry,
recipient/session/revision checks and categorized subscriptions. APNs acceptance
is not proof of phone presentation. See [Relay setup](apps/push-relay/README.md)
and the bilingual [operations runbook](apps/docs/content/docs/en/push-relay.mdx).
Deployment, credential provisioning and signed-device acceptance remain separate
operator actions; local tests do not establish live APNs delivery.
