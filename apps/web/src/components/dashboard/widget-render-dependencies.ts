import type { AgentAuthorityStateSummary, OutstandingEnrollmentSummary } from '@/lib/api-schema'
import type { ServerMetrics } from '@/lib/server-catalog'
import { parseConfig } from '@/lib/widget-helpers'
import type { DashboardWidget } from '@/lib/widget-types'

type ServerSnapshotKind = 'historical-chart' | 'live' | 'map' | 'name'

type ServerScope =
  | { mode: 'none' }
  | {
      ids: string[] | null
      metric?: string
      mode: 'servers'
      snapshot: ServerSnapshotKind
    }

const MAX_CONFIG_CACHE_SIZE = 200
const parsedConfigCache = new Map<string, Record<string, unknown>>()
const widgetScopeCache = new Map<string, ServerScope>()

function setBoundedCacheEntry<T>(cache: Map<string, T>, key: string, value: T): void {
  if (cache.size >= MAX_CONFIG_CACHE_SIZE) {
    const oldestKey = cache.keys().next().value
    if (oldestKey !== undefined) {
      cache.delete(oldestKey)
    }
  }
  cache.set(key, value)
}

export function parseCachedWidgetConfig(configJson: string): Record<string, unknown> {
  const cached = parsedConfigCache.get(configJson)
  if (cached !== undefined) {
    return cached
  }
  const parsed = parseConfig<Record<string, unknown>>(configJson)
  setBoundedCacheEntry(parsedConfigCache, configJson, parsed)
  return parsed
}

function readStringArray(value: unknown): string[] {
  if (!Array.isArray(value)) {
    return []
  }
  return value.filter((item): item is string => typeof item === 'string' && item.length > 0)
}

function readString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function singleServerScope(serverId: unknown, snapshot: ServerSnapshotKind, metric?: string): ServerScope {
  const id = readString(serverId)
  return id.length > 0 ? { mode: 'servers', ids: [id], snapshot, metric } : { mode: 'none' }
}

function selectedServerScope(serverIds: unknown, snapshot: ServerSnapshotKind, metric?: string): ServerScope {
  const ids = readStringArray(serverIds)
  return { mode: 'servers', ids: ids.length > 0 ? ids : null, snapshot, metric }
}

function configuredServerScope(serverIds: unknown, snapshot: ServerSnapshotKind, metric?: string): ServerScope {
  return { mode: 'servers', ids: readStringArray(serverIds), snapshot, metric }
}

function computeWidgetServerScope(widgetType: string, configJson: string): ServerScope {
  const config = parseCachedWidgetConfig(configJson)

  switch (widgetType) {
    case 'stat-number':
    case 'top-n':
      return { mode: 'servers', ids: null, snapshot: 'live' }
    case 'server-cards':
      return selectedServerScope(config.server_ids, 'live')
    case 'gauge':
    case 'metric-card':
      return singleServerScope(config.server_id, 'live')
    case 'line-chart':
      return singleServerScope(config.server_id, 'historical-chart', readString(config.metric))
    case 'multi-line':
      return configuredServerScope(config.server_ids, 'historical-chart', readString(config.metric))
    case 'alert-list':
      return selectedServerScope(config.server_ids, 'name')
    case 'traffic-bar':
    case 'disk-io':
      return singleServerScope(config.server_id, 'name')
    case 'server-map':
      return selectedServerScope(config.server_ids, 'map')
    case 'uptime-timeline':
      return selectedServerScope(config.server_ids, 'name')
    case 'network-latency':
    case 'network-quality':
      return singleServerScope(config.server_id, 'name')
    case 'network-overview':
      return selectedServerScope(config.server_ids, 'name')
    case 'markdown':
    case 'module':
    case 'service-status':
      return { mode: 'none' }
    default:
      return { mode: 'servers', ids: null, snapshot: 'live' }
  }
}

function getWidgetServerScope(widget: DashboardWidget): ServerScope {
  const key = `${widget.widget_type}\u001f${widget.config_json}`
  const cached = widgetScopeCache.get(key)
  if (cached !== undefined) {
    return cached
  }
  const scope = computeWidgetServerScope(widget.widget_type, widget.config_json)
  setBoundedCacheEntry(widgetScopeCache, key, scope)
  return scope
}

function areOptionalStringArraysEqual(a: string[] | undefined, b: string[] | undefined): boolean {
  if (a === b) {
    return true
  }
  if (!(a && b) || a.length !== b.length) {
    return false
  }
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) {
      return false
    }
  }
  return true
}

function areEnrollmentSummariesEqual(
  a: OutstandingEnrollmentSummary | null | undefined,
  b: OutstandingEnrollmentSummary | null | undefined
): boolean {
  if (a === b) {
    return true
  }
  if (!(a && b)) {
    return false
  }
  if (a.id !== b.id || a.code_prefix !== b.code_prefix) {
    return false
  }
  return a.created_at === b.created_at && a.expires_at === b.expires_at
}

function areAgentAuthoritiesEqual(
  a: AgentAuthorityStateSummary | undefined,
  b: AgentAuthorityStateSummary | undefined
): boolean {
  if (a === b) {
    return true
  }
  if (!(a && b)) {
    return false
  }
  return a.status === b.status && areEnrollmentSummariesEqual(a.outstanding_offer, b.outstanding_offer)
}

function areTemporaryGrantsEqual(a: ServerMetrics['temporary'], b: ServerMetrics['temporary']): boolean {
  if (a === b) {
    return true
  }
  if (!(a && b) || a.length !== b.length) {
    return false
  }
  for (let i = 0; i < a.length; i += 1) {
    const prev = a[i]
    const next = b[i]
    if (prev.cap !== next.cap || prev.granted_at !== next.granted_at || prev.expires_at !== next.expires_at) {
      return false
    }
  }
  return true
}

function areLiveServersEqual(prev: ServerMetrics, next: ServerMetrics): boolean {
  return (
    prev.id === next.id &&
    prev.name === next.name &&
    prev.online === next.online &&
    prev.cpu === next.cpu &&
    prev.last_active === next.last_active &&
    prev.uptime === next.uptime &&
    prev.load1 === next.load1 &&
    prev.load5 === next.load5 &&
    prev.load15 === next.load15 &&
    prev.mem_used === next.mem_used &&
    prev.mem_total === next.mem_total &&
    prev.swap_used === next.swap_used &&
    prev.swap_total === next.swap_total &&
    prev.disk_used === next.disk_used &&
    prev.disk_total === next.disk_total &&
    prev.disk_read_bytes_per_sec === next.disk_read_bytes_per_sec &&
    prev.disk_write_bytes_per_sec === next.disk_write_bytes_per_sec &&
    prev.net_in_speed === next.net_in_speed &&
    prev.net_in_transfer === next.net_in_transfer &&
    prev.net_out_speed === next.net_out_speed &&
    prev.net_out_transfer === next.net_out_transfer &&
    prev.process_count === next.process_count &&
    prev.tcp_conn === next.tcp_conn &&
    prev.udp_conn === next.udp_conn &&
    prev.country_code === next.country_code &&
    prev.region === next.region &&
    prev.group_id === next.group_id &&
    prev.os === next.os &&
    prev.cpu_name === next.cpu_name &&
    prev.cpu_cores === next.cpu_cores &&
    prev.agent_version === next.agent_version &&
    prev.capabilities === next.capabilities &&
    prev.agent_local_capabilities === next.agent_local_capabilities &&
    prev.effective_capabilities === next.effective_capabilities &&
    prev.has_token === next.has_token &&
    prev.protocol_version === next.protocol_version &&
    prev.tailscale_dns_name === next.tailscale_dns_name &&
    prev.tailscale_ipv4 === next.tailscale_ipv4 &&
    prev.tailscale_ipv6 === next.tailscale_ipv6 &&
    prev.tailscale_tailnet === next.tailscale_tailnet &&
    areOptionalStringArraysEqual(prev.tags, next.tags) &&
    areOptionalStringArraysEqual(prev.features, next.features) &&
    areAgentAuthoritiesEqual(prev.agent_authority, next.agent_authority) &&
    areEnrollmentSummariesEqual(prev.outstanding_enrollment, next.outstanding_enrollment) &&
    areTemporaryGrantsEqual(prev.temporary, next.temporary)
  )
}

function areServerSnapshotsEqual(
  prev: ServerMetrics | undefined,
  next: ServerMetrics | undefined,
  kind: ServerSnapshotKind,
  metric?: string
): boolean {
  if (prev === next) {
    return true
  }
  if (!(prev && next)) {
    return false
  }
  switch (kind) {
    case 'historical-chart':
      if (prev.id !== next.id || prev.name !== next.name) {
        return false
      }
      if (metric === 'memory') {
        return prev.mem_total === next.mem_total
      }
      if (metric === 'disk') {
        return prev.disk_total === next.disk_total
      }
      return true
    case 'map':
      return prev.id === next.id && prev.name === next.name && (prev.country_code ?? '') === (next.country_code ?? '')
    case 'name':
      return prev.id === next.id && prev.name === next.name
    default:
      return areLiveServersEqual(prev, next)
  }
}

function findServer(servers: ServerMetrics[], id: string): ServerMetrics | undefined {
  for (const server of servers) {
    if (server.id === id) {
      return server
    }
  }
  return undefined
}

function indexServersById(servers: ServerMetrics[]): Map<string, ServerMetrics> {
  const map = new Map<string, ServerMetrics>()
  for (const server of servers) {
    if (!map.has(server.id)) {
      map.set(server.id, server)
    }
  }
  return map
}

function areAllServersEqual(
  prevServers: ServerMetrics[],
  nextServers: ServerMetrics[],
  snapshot: ServerSnapshotKind,
  metric?: string
): boolean {
  if (prevServers.length !== nextServers.length) {
    return false
  }
  for (let i = 0; i < prevServers.length; i += 1) {
    const prev = prevServers[i]
    const next = nextServers[i]
    if (prev === next) {
      continue
    }
    if (prev.id !== next.id || !areServerSnapshotsEqual(prev, next, snapshot, metric)) {
      return false
    }
  }
  return true
}

function areScopedServersEqual(
  prevServers: ServerMetrics[],
  nextServers: ServerMetrics[],
  scope: ServerScope
): boolean {
  if (scope.mode === 'none' || prevServers === nextServers) {
    return true
  }

  if (scope.ids === null) {
    return areAllServersEqual(prevServers, nextServers, scope.snapshot, scope.metric)
  }

  if (scope.ids.length === 0) {
    return true
  }

  if (scope.ids.length === 1) {
    const targetId = scope.ids[0]
    return areServerSnapshotsEqual(
      findServer(prevServers, targetId),
      findServer(nextServers, targetId),
      scope.snapshot,
      scope.metric
    )
  }

  const prevById = indexServersById(prevServers)
  const nextById = indexServersById(nextServers)
  for (const id of scope.ids) {
    if (!areServerSnapshotsEqual(prevById.get(id), nextById.get(id), scope.snapshot, scope.metric)) {
      return false
    }
  }
  return true
}

export function areWidgetServerDependenciesEqual(
  widget: DashboardWidget,
  prevServers: ServerMetrics[],
  nextServers: ServerMetrics[]
): boolean {
  return areScopedServersEqual(prevServers, nextServers, getWidgetServerScope(widget))
}
