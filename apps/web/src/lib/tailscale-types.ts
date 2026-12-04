export type TailscaleConnectionMode = 'direct' | 'derp' | 'peer_relay' | 'idle'

export interface TailscaleNodeSummary {
  backend_state: string
  dns_name?: string | null
  exit_node: boolean
  exit_node_option: boolean
  hostname?: string | null
  key_expiry?: string | null
  online: boolean
  tailnet_name?: string | null
  tailscale_ips: string[]
  version?: string | null
}

export interface TailscalePeerInfo {
  active: boolean
  connection_mode: TailscaleConnectionMode | string
  cur_addr?: string | null
  dns_name?: string | null
  exit_node: boolean
  exit_node_option: boolean
  host_name: string
  id: string
  last_handshake?: string | null
  last_seen?: string | null
  online: boolean
  os?: string | null
  relay?: string | null
  rx_bytes: number
  tags: string[]
  tailscale_ips: string[]
  tx_bytes: number
}

export interface TailscaleStatusReport {
  advertised_routes: string[]
  collected_at: string
  derp_region?: string | null
  health_warnings: string[]
  peers: TailscalePeerInfo[]
  summary: TailscaleNodeSummary
  tags: string[]
}

export interface ServerTailscaleStatusResponse {
  available: boolean
  cached: boolean
  online: boolean
  status?: TailscaleStatusReport | null
  tailscale_dns_name?: string | null
  tailscale_ipv4?: string | null
  tailscale_ipv6?: string | null
  tailscale_tailnet?: string | null
}

export interface LocalTailscaleSelfNode {
  dns_name?: string | null
  hostname: string
  https_ready: boolean
  online: boolean
  stable_id?: string | null
  tags: string[]
  tailnet_name?: string | null
  tailscale_ips: string[]
}

export interface LocalTailscaleStatusResponse {
  auth_url?: string | null
  backend_state: string
  cert_domains?: string[]
  discovery_enabled: boolean
  error?: string | null
  knock_url?: string | null
  online_peer_count: number
  peer_count: number
  pending_knocks_count: number
  self_node?: LocalTailscaleSelfNode | null
  serve_can_configure?: boolean
  serve_fallback_command?: string | null
  serve_https_active?: boolean
  server_tailnet_url?: string | null
  socket_detected: boolean
  socket_path?: string | null
  socket_writable: boolean
  ssh_deploy_enabled?: boolean
}

export interface ConfigureLocalTailscaleServeRequest {
  enable: boolean
}

export interface ConfigureLocalTailscaleServeResponse {
  cert_domain?: string | null
  fallback_command: string
  message: string
  serve_https_active: boolean
  server_tailnet_url?: string | null
}

export interface TailscaleCompanionPairingResponse {
  ats_warning?: string | null
  code: string
  expires_in_secs: number
  https_ready: boolean
  qr_payload: string
  server_url: string
  tailnet_name?: string | null
}

export interface LocalTailscaleLoginRequest {
  control_url?: string
  hostname?: string
}

export interface LocalTailscaleLoginResponse {
  already_running: boolean
  auth_url?: string | null
  backend_state: string
  message?: string | null
}

export interface TailscaleDiscoveryItem {
  agent_version?: string | null
  arch?: string | null
  capabilities?: number | null
  conflict_server_id?: string | null
  conflict_server_name?: string | null
  conflict_server_online: boolean
  created_at: string
  dns_name?: string | null
  expires_at: string
  hostname: string
  knock_id: string
  os?: string | null
  remote_addr: string
  sas_code: string
  stable_id: string
  tags: string[]
  tailscale_ipv4?: string | null
  tailscale_ipv6?: string | null
  user_display_name?: string | null
  user_login?: string | null
}

export interface TailscaleDiscoveryListResponse {
  discovery_enabled: boolean
  items: TailscaleDiscoveryItem[]
}

export interface ApproveTailscaleKnockRequest {
  group_id?: string
  mode?: 'create_new' | 're_enroll'
  name?: string
  remark?: string
  tags?: string[]
  target_server_id?: string
}

export interface ApproveTailscaleKnockResponse {
  knock_id: string
  mode: string
  server_id: string
  server_name: string
}

export interface BatchApproveTailscaleKnocksRequest {
  group_id?: string
  knock_ids: string[]
  tags?: string[]
}

export interface BatchApproveFailure {
  knock_id: string
  reason: string
}

export interface BatchApproveTailscaleKnocksResponse {
  approved: ApproveTailscaleKnockResponse[]
  failed: BatchApproveFailure[]
}

export interface RejectTailscaleKnockRequest {
  reason?: string
}

export interface RejectTailscaleKnockResponse {
  knock_id: string
  rejected: boolean
}

export interface TailnetDeviceItem {
  addresses: string[]
  authorized: boolean
  client_version?: string | null
  expires?: string | null
  hostname?: string | null
  id: string
  key_expiry_disabled: boolean
  last_seen?: string | null
  matched_server_id?: string | null
  matched_server_name?: string | null
  name: string
  online?: boolean | null
  os?: string | null
  pending_knock_id?: string | null
  ssh_host_keys_count?: number
  ssh_ready?: boolean
  stable_id?: string | null
  tags: string[]
}

export interface TailnetOverviewResponse {
  configured: boolean
  devices: TailnetDeviceItem[]
  error?: string | null
  expiring_keys_count: number
  fetched_at?: string | null
  linked_servers: number
  local_backend_state?: string | null
  local_socket_detected?: boolean
  online_devices: number
  pending_knocks_count?: number
  provider: string
  server_tailnet_url?: string | null
  source?: string
  ssh_deploy_enabled?: boolean
  tailnet: string
  total_devices: number
}

export type TailscaleAuthMode = 'api_key' | 'oauth'

export interface TailscaleAdminConfigResponse {
  api_base_url: string
  auth_enabled: boolean
  auth_mode?: TailscaleAuthMode | string
  auto_provision_role: string
  bare_metal_default_tags?: string[]
  discovery_enabled?: boolean
  enabled: boolean
  has_api_key: boolean
  has_oauth_client_secret?: boolean
  headscale_user?: string
  oauth_client_id?: string
  preferred_server_url: string
  provider: string
  ssh_default_user?: string
  ssh_deploy_enabled?: boolean
  ssh_install_script_custom?: boolean
  tailnet: string
}

export interface UpdateTailscaleConfigRequest {
  api_base_url: string
  api_key?: string | null
  auth_enabled?: boolean
  auth_mode?: TailscaleAuthMode | string
  auto_provision_role?: string
  bare_metal_default_tags?: string[]
  discovery_enabled?: boolean
  enabled: boolean
  headscale_user?: string | null
  oauth_client_id?: string | null
  oauth_client_secret?: string | null
  preferred_server_url?: string | null
  provider: string
  ssh_default_user?: string
  ssh_deploy_enabled?: boolean
  tailnet: string
}

export type SshDeployStatus =
  | 'pending'
  | 'connecting'
  | 'verifying_host_key'
  | 'awaiting_check'
  | 'installing'
  | 'waiting_online'
  | 'succeeded'
  | 'failed'
  | 'cancelled'

export type SshDeployErrorCode =
  | 'ssh_deploy_disabled'
  | 'device_not_ready'
  | 'host_key_mismatch'
  | 'acl_denied'
  | 'sudo_required'
  | 'install_failed'
  | 'timeout'
  | 'cancelled'

export interface StartTailscaleSshDeployRequest {
  capabilities?: string[]
  device_id: string
  group_id?: string
  name?: string
  remark?: string
  ssh_user?: string
  tags?: string[]
}

export interface StartTailscaleSshDeployResponse {
  job_id: string
  server_id: string | null
  ssh_user: string
  status: SshDeployStatus | string
  target_hostname: string
  target_ip: string
}

export interface SshDeployLogLine {
  seq: number
  stream: 'stdout' | 'stderr' | 'system' | string
  text: string
  timestamp: string
}

export interface TailscaleSshDeployJobResponse {
  check_url: string | null
  created_at: string
  device_id: string
  error_code: SshDeployErrorCode | string | null
  error_message: string | null
  exit_code: number | null
  finished_at: string | null
  job_id: string
  logs: SshDeployLogLine[]
  server_id: string | null
  server_name: string
  ssh_user: string
  status: SshDeployStatus | string
  target_hostname: string
  target_ip: string
  updated_at: string
}

export interface CancelTailscaleSshDeployResponse {
  cancelled: boolean
  job_id: string
  status: SshDeployStatus | string
}

export interface SshDeployStatusEvent {
  check_url: string | null
  error_code: SshDeployErrorCode | string | null
  error_message: string | null
  exit_code: number | null
  seq: number
  server_id: string | null
  status: SshDeployStatus | string
  updated_at: string
}

export interface SshDeployDoneEvent {
  error_code: SshDeployErrorCode | string | null
  error_message: string | null
  exit_code: number | null
  finished_at: string
  seq: number
  server_id: string | null
  status: SshDeployStatus | string
}

export interface TestTailscaleConfigRequest {
  api_base_url?: string
  api_key?: string
  auth_mode?: TailscaleAuthMode | string
  headscale_user?: string
  oauth_client_id?: string
  oauth_client_secret?: string
  provider?: string
  tailnet?: string
}

export interface TailscaleConnectionTestResponse {
  auth_mode?: TailscaleAuthMode | string
  can_mint_auth_keys?: boolean
  device_count: number
  message: string
  resolved_headscale_user?: string | null
  success: boolean
}

export type BareMetalOnboardingMode = 'knock' | 'offer'

export type BareMetalErrorCode =
  | 'control_api_not_configured'
  | 'oauth_scope_missing'
  | 'tag_owners_required'
  | 'headscale_user_not_found'
  | 'headscale_user_ambiguous'

export interface GenerateBareMetalScriptRequest {
  capabilities?: string[]
  group_id?: string
  hostname?: string
  onboarding_mode?: BareMetalOnboardingMode
  remark?: string
  server_name?: string
  server_tags?: string[]
  tags?: string[]
}

export interface GenerateBareMetalScriptResponse {
  auth_key_id?: string | null
  command: string
  expires_at: string
  onboarding_mode: BareMetalOnboardingMode | string
  provider: string
  server_id?: string | null
  tags: string[]
  tailnet_server_url: string
}

const ZERO_TIME_PREFIX = '0001-01-01'

export function isZeroTimestamp(value?: string | null): boolean {
  if (!value) {
    return true
  }
  const trimmed = value.trim()
  if (!trimmed || trimmed.startsWith(ZERO_TIME_PREFIX)) {
    return true
  }
  const ms = Date.parse(trimmed)
  return Number.isNaN(ms) || ms <= 0
}

export interface KeyExpiryInfo {
  daysRemaining: number | null
  formattedDate: string | null
  state: 'disabled' | 'expired' | 'expiring_soon' | 'valid'
}

export function evaluateKeyExpiry(
  keyExpiry?: string | null,
  explicitlyDisabled = false,
  nowMs = Date.now()
): KeyExpiryInfo {
  if (explicitlyDisabled || isZeroTimestamp(keyExpiry)) {
    return { state: 'disabled', daysRemaining: null, formattedDate: null }
  }
  const expiryMs = Date.parse(keyExpiry as string)
  const diffMs = expiryMs - nowMs
  const formattedDate = new Date(expiryMs).toISOString().slice(0, 10)
  if (diffMs <= 0) {
    return { state: 'expired', daysRemaining: 0, formattedDate }
  }
  const daysRemaining = Math.ceil(diffMs / 86_400_000)
  if (daysRemaining <= 7) {
    return { state: 'expiring_soon', daysRemaining, formattedDate }
  }
  return { state: 'valid', daysRemaining, formattedDate }
}

export function splitTailscaleIps(ips: string[]): { ipv4: string | null; ipv6: string | null } {
  let ipv4: string | null = null
  let ipv6: string | null = null
  for (const ip of ips) {
    if (!ipv4 && ip.includes('.')) {
      ipv4 = ip
    } else if (!ipv6 && ip.includes(':')) {
      ipv6 = ip
    }
  }
  return { ipv4, ipv6 }
}

const TAILSCALE_TAG_PREFIX_RE = /^tag:/i
const SERVER_TAG_VALID_RE = /^[A-Za-z0-9_.-]+$/
const TAG_SPLIT_RE = /[\s,]+/

export function parseServerTags(raw: string, options?: { sort?: boolean }): { error: string | null; tags: string[] } {
  const parts = raw
    .split(TAG_SPLIT_RE)
    .map((item) => item.trim())
    .filter(Boolean)
  const seen = new Set<string>()
  const tags: string[] = []
  for (const tag of parts) {
    if (tag.length > 16) {
      return { tags: [], error: 'tags_validation_too_long' }
    }
    if (!SERVER_TAG_VALID_RE.test(tag)) {
      return { tags: [], error: 'tags_validation_invalid_char' }
    }
    if (seen.has(tag)) {
      continue
    }
    seen.add(tag)
    tags.push(tag)
  }
  if (tags.length > 8) {
    return { tags: [], error: 'tags_validation_too_many' }
  }
  return { tags: options?.sort ? tags.sort() : tags, error: null }
}

export function formatCountdown(
  expiresAt: string,
  nowMs: number,
  options?: { expiredText?: string; invalidText?: string }
): { expired: boolean; text: string } {
  const target = Date.parse(expiresAt)
  if (Number.isNaN(target)) {
    return { expired: false, text: options?.invalidText ?? '' }
  }
  const diffSecs = Math.floor((target - nowMs) / 1000)
  if (diffSecs <= 0) {
    return { expired: true, text: options?.expiredText ?? '00:00' }
  }
  const mins = Math.floor(diffSecs / 60)
  const secs = diffSecs % 60
  return {
    expired: false,
    text: `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`
  }
}

export function sanitizeTailscaleTags(tags: string[]): string[] {
  const seen = new Set<string>()
  const result: string[] = []
  for (const raw of tags) {
    const cleaned = raw.trim().replace(TAILSCALE_TAG_PREFIX_RE, '').slice(0, 16)
    if (!(cleaned && SERVER_TAG_VALID_RE.test(cleaned)) || seen.has(cleaned)) {
      continue
    }
    seen.add(cleaned)
    result.push(cleaned)
    if (result.length >= 8) {
      break
    }
  }
  return result
}

export const UNIVERSAL_TAILSCALE_INSTALL_CMD =
  'curl -fsSL https://raw.githubusercontent.com/ZingerLittleBee/ServerBee/main/deploy/install.sh | sudo bash -s -- agent --tailscale'

export const SSH_USERNAME_RE = /^[a-z_][a-z0-9_-]{0,31}$/

export const TAILSCALE_ACL_TAG_RE = /^tag:[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/

export const RFC1123_HOSTNAME_RE = /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/

export const TAILSCALE_TAG_OWNERS_ACL_EXAMPLE = `{
  "tagOwners": {
    "tag:serverbee-agent": ["autogroup:admin"]
  }
}`

export function parseTailscaleAclTags(raw: string): { invalid: string[]; tags: string[] } {
  const parts = raw
    .split(TAG_SPLIT_RE)
    .map((item) => item.trim())
    .filter(Boolean)
  const seen = new Set<string>()
  const tags: string[] = []
  const invalid: string[] = []
  for (const part of parts) {
    if (!TAILSCALE_ACL_TAG_RE.test(part)) {
      invalid.push(part)
      continue
    }
    if (seen.has(part)) {
      continue
    }
    seen.add(part)
    tags.push(part)
  }
  return { tags, invalid }
}

const BARE_METAL_ERROR_CODES: readonly BareMetalErrorCode[] = [
  'control_api_not_configured',
  'oauth_scope_missing',
  'tag_owners_required',
  'headscale_user_not_found',
  'headscale_user_ambiguous'
]

export function extractBareMetalErrorCode(err: unknown): BareMetalErrorCode | null {
  if (!err || typeof err !== 'object') {
    return null
  }
  const codeField = 'code' in err && typeof err.code === 'string' ? err.code : ''
  const messageField = 'message' in err && typeof err.message === 'string' ? err.message : ''
  const combined = `${codeField} ${messageField}`.toLowerCase()
  for (const candidate of BARE_METAL_ERROR_CODES) {
    if (combined.includes(candidate)) {
      return candidate
    }
  }
  return null
}

export function isTailscaleControlConfigured(config?: TailscaleAdminConfigResponse | null): boolean {
  if (!config?.enabled) {
    return false
  }
  if (!config.api_base_url?.trim()) {
    return false
  }
  if (config.provider === 'tailscale' && config.auth_mode === 'oauth') {
    return Boolean(config.oauth_client_id?.trim() && config.has_oauth_client_secret)
  }
  return Boolean(config.has_api_key)
}

export const TAILSCALE_SSH_ACL_EXAMPLE = `{
  "ssh": [
    {
      "action": "check",
      "src": ["tag:serverbee-server"],
      "dst": ["tag:serverbee-agent"],
      "users": ["root", "autogroup:nonroot"]
    }
  ]
}`

const LINUX_OS_TOKENS = [
  'linux',
  'ubuntu',
  'debian',
  'alpine',
  'centos',
  'fedora',
  'rocky',
  'alma',
  'arch',
  'nixos',
  'suse',
  'rhel'
]

export function isLinuxTailnetOs(os?: string | null): boolean {
  const lowered = (os ?? '').trim().toLowerCase()
  if (!lowered) {
    return false
  }
  if (
    lowered.includes('mac') ||
    lowered.includes('darwin') ||
    lowered.includes('win') ||
    lowered.includes('ios') ||
    lowered.includes('android')
  ) {
    return false
  }
  return LINUX_OS_TOKENS.some((token) => lowered.includes(token))
}

export function isSshDeployEligibleDevice(device: TailnetDeviceItem): boolean {
  return Boolean(
    !device.matched_server_id && device.online && device.authorized && device.ssh_ready && isLinuxTailnetOs(device.os)
  )
}

export function isSshDeployTerminalStatus(status: string): boolean {
  return status === 'succeeded' || status === 'failed' || status === 'cancelled'
}
