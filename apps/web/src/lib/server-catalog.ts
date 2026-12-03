import { type QueryClient, useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback } from 'react'
import { api } from '@/lib/api-client'
import type { AgentAuthorityStateSummary, OutstandingEnrollmentSummary, ServerResponse } from '@/lib/api-schema'
import { invalidateServerCosts } from '@/lib/server-cost-cache'

const LIVE_SERVERS_KEY = ['server-catalog', 'live'] as const
const SERVER_LIST_KEY = ['server-catalog', 'list'] as const
const SERVER_DETAIL_PREFIX = ['server-catalog', 'detail'] as const
const listRequestGenerations = new WeakMap<QueryClient, number>()
const catalogRefreshGenerations = new WeakMap<QueryClient, number>()

type TemporaryGrant = NonNullable<ServerResponse['temporary']>[number]

interface CatalogQueryOptions {
  enabled?: boolean
}

export interface LiveServersQueryOptions<TData = ServerMetrics[]> extends CatalogQueryOptions {
  select?: (servers: ServerMetrics[]) => TData
}

/**
 * Partial projection carried by WS `update` frames. Mirrors the Rust
 * `LiveMetrics` wire type: only fields an agent report can populate. Static
 * facts (`mem_total`, `os`, `tags`, ...) never appear here — they arrive via
 * `full_sync`/REST and the cached values must survive an update merge.
 */
export interface LiveMetrics {
  cpu: number
  disk_read_bytes_per_sec: number
  disk_used: number
  disk_write_bytes_per_sec: number
  id: string
  last_active: number
  load1: number
  load5: number
  load15: number
  mem_used: number
  /** Decoder-compat field for shipped iOS builds; never merged (REST owns the name). */
  name: string
  net_in_speed: number
  net_in_transfer: number
  net_out_speed: number
  net_out_transfer: number
  online: boolean
  process_count: number
  swap_used: number
  tcp_conn: number
  udp_conn: number
  uptime: number
}

export interface ServerMetrics extends LiveMetrics {
  agent_authority?: AgentAuthorityStateSummary
  agent_local_capabilities?: number | null
  agent_version?: string | null
  capabilities?: number
  country_code: string | null
  cpu_cores?: number | null
  cpu_name: string | null
  disk_total: number
  effective_capabilities?: number | null
  features?: string[]
  group_id: string | null
  has_token?: boolean
  mem_total: number
  os: string | null
  outstanding_enrollment?: OutstandingEnrollmentSummary | null
  protocol_version?: number
  region: string | null
  swap_total: number
  tags?: string[]
  tailscale_dns_name?: string | null
  tailscale_ipv4?: string | null
  tailscale_ipv6?: string | null
  tailscale_tailnet?: string | null
  temporary?: TemporaryGrant[]
}

export type ServerCatalogEvent =
  | { kind: 'rest_snapshot'; servers: ServerResponse[] }
  | { kind: 'servers_removed'; serverIds: readonly string[] }
  | { kind: 'server_saved'; server: ServerResponse }
  | { kind: 'catalog_changed'; serverIds: readonly string[] }
  | { authority: AgentAuthorityStateSummary; kind: 'agent_authority_changed'; serverId: string }
  | { kind: 'tags_changed'; serverId: string; tags: string[] }
  | { kind: 'ws_full_sync'; servers: ServerMetrics[] }
  | { kind: 'ws_update'; servers: LiveMetrics[] }
  | { kind: 'online_changed'; online: boolean; serverId: string }
  | {
      agentLocalCapabilities: number | null | undefined
      capabilities: number
      effectiveCapabilities: number | null | undefined
      kind: 'capabilities_changed'
      serverId: string
      temporary: TemporaryGrant[] | undefined
    }
  | {
      agentVersion: string | null | undefined
      kind: 'agent_info_changed'
      protocolVersion: number
      serverId: string
    }
  | { available: boolean; kind: 'docker_availability_changed'; serverId: string }

function serverDetailKey(serverId: string): readonly ['server-catalog', 'detail', string] {
  return [...SERVER_DETAIL_PREFIX, serverId]
}

function blankServerMetrics(id: string): ServerMetrics {
  return {
    agent_authority: { outstanding_offer: null, status: 'unclaimed' },
    agent_local_capabilities: null,
    agent_version: null,
    country_code: null,
    cpu: 0,
    cpu_cores: null,
    cpu_name: null,
    disk_read_bytes_per_sec: 0,
    disk_total: 0,
    disk_used: 0,
    disk_write_bytes_per_sec: 0,
    effective_capabilities: null,
    features: [],
    group_id: null,
    has_token: false,
    id,
    last_active: 0,
    load1: 0,
    load5: 0,
    load15: 0,
    mem_total: 0,
    mem_used: 0,
    name: '',
    net_in_speed: 0,
    net_in_transfer: 0,
    net_out_speed: 0,
    net_out_transfer: 0,
    online: false,
    os: null,
    outstanding_enrollment: null,
    process_count: 0,
    region: null,
    swap_total: 0,
    swap_used: 0,
    tags: [],
    tailscale_dns_name: null,
    tailscale_ipv4: null,
    tailscale_ipv6: null,
    tailscale_tailnet: null,
    tcp_conn: 0,
    temporary: [],
    udp_conn: 0,
    uptime: 0
  }
}

interface TailscaleCatalogFields {
  tailscale_dns_name?: string | null
  tailscale_ipv4?: string | null
  tailscale_ipv6?: string | null
  tailscale_tailnet?: string | null
}

function pickDefined<T>(incoming: T | undefined, fallback: T): T {
  return incoming === undefined ? fallback : incoming
}

function mergeTailscaleFields(
  current: TailscaleCatalogFields,
  incoming: TailscaleCatalogFields
): TailscaleCatalogFields {
  return {
    tailscale_dns_name: pickDefined(incoming.tailscale_dns_name, current.tailscale_dns_name),
    tailscale_ipv4: pickDefined(incoming.tailscale_ipv4, current.tailscale_ipv4),
    tailscale_ipv6: pickDefined(incoming.tailscale_ipv6, current.tailscale_ipv6),
    tailscale_tailnet: pickDefined(incoming.tailscale_tailnet, current.tailscale_tailnet)
  }
}

function projectRestServer(current: ServerMetrics, server: ServerResponse): ServerMetrics {
  return {
    ...current,
    agent_authority: server.agent_authority,
    agent_local_capabilities: pickDefined(server.agent_local_capabilities, current.agent_local_capabilities),
    agent_version: pickDefined(server.agent_version, current.agent_version),
    capabilities: server.capabilities,
    country_code: pickDefined(server.country_code, current.country_code),
    cpu_cores: pickDefined(server.cpu_cores, current.cpu_cores),
    cpu_name: pickDefined(server.cpu_name, current.cpu_name),
    disk_total: server.disk_total === undefined ? current.disk_total : (server.disk_total ?? 0),
    effective_capabilities: pickDefined(server.effective_capabilities, current.effective_capabilities),
    features: [...server.features],
    group_id: pickDefined(server.group_id, current.group_id),
    has_token: server.has_token,
    mem_total: server.mem_total === undefined ? current.mem_total : (server.mem_total ?? 0),
    name: server.name,
    os: pickDefined(server.os, current.os),
    outstanding_enrollment: pickDefined(server.outstanding_enrollment, current.outstanding_enrollment),
    protocol_version: server.protocol_version,
    region: pickDefined(server.region, current.region),
    swap_total: server.swap_total === undefined ? current.swap_total : (server.swap_total ?? 0),
    ...mergeTailscaleFields(current, server),
    temporary: server.temporary === undefined ? current.temporary : [...server.temporary]
  }
}

function projectRestSnapshot(current: ServerMetrics[] | undefined, servers: ServerResponse[]): ServerMetrics[] {
  const currentById = new Map((current ?? []).map((server) => [server.id, server]))
  return servers.map((server) => projectRestServer(currentById.get(server.id) ?? blankServerMetrics(server.id), server))
}

function projectFullSyncServerToRest(current: ServerResponse, server: ServerMetrics): ServerResponse {
  return {
    ...current,
    agent_authority: server.agent_authority ?? current.agent_authority,
    country_code: server.country_code,
    cpu_cores: server.cpu_cores,
    cpu_name: server.cpu_name,
    features: server.features === undefined ? current.features : [...server.features],
    group_id: server.group_id,
    has_token: pickDefined(server.has_token, current.has_token),
    name: server.name,
    os: server.os,
    outstanding_enrollment: pickDefined(server.outstanding_enrollment, current.outstanding_enrollment),
    region: server.region,
    ...mergeTailscaleFields(current, server)
  }
}

function mergeWsServerUpdate(current: ServerMetrics, incoming: LiveMetrics): ServerMetrics {
  // The wire `name` exists only so old iOS decoders accept the frame; it is
  // the agent connection name and must not stomp the REST-managed one.
  // Static `tailscale_*` fields arrive via `full_sync`/REST and must never be
  // wiped by partial `LiveMetrics` `update` frames.
  return {
    ...current,
    ...incoming,
    name: current.name,
    tailscale_dns_name: current.tailscale_dns_name,
    tailscale_ipv4: current.tailscale_ipv4,
    tailscale_ipv6: current.tailscale_ipv6,
    tailscale_tailnet: current.tailscale_tailnet
  }
}

function hasLiveMetricsChanged(current: ServerMetrics, incoming: LiveMetrics): boolean {
  return (
    current.cpu !== incoming.cpu ||
    current.disk_read_bytes_per_sec !== incoming.disk_read_bytes_per_sec ||
    current.disk_used !== incoming.disk_used ||
    current.disk_write_bytes_per_sec !== incoming.disk_write_bytes_per_sec ||
    current.last_active !== incoming.last_active ||
    current.load1 !== incoming.load1 ||
    current.load5 !== incoming.load5 ||
    current.load15 !== incoming.load15 ||
    current.mem_used !== incoming.mem_used ||
    current.net_in_speed !== incoming.net_in_speed ||
    current.net_in_transfer !== incoming.net_in_transfer ||
    current.net_out_speed !== incoming.net_out_speed ||
    current.net_out_transfer !== incoming.net_out_transfer ||
    current.online !== incoming.online ||
    current.process_count !== incoming.process_count ||
    current.swap_used !== incoming.swap_used ||
    current.tcp_conn !== incoming.tcp_conn ||
    current.udp_conn !== incoming.udp_conn ||
    current.uptime !== incoming.uptime
  )
}

function mergeWsUpdate(current: ServerMetrics[], incoming: LiveMetrics[]): ServerMetrics[] {
  if (incoming.length === 0 || current.length === 0) {
    return current
  }
  const incomingById = new Map(incoming.map((server) => [server.id, server]))
  let next: ServerMetrics[] | null = null
  for (let i = 0; i < current.length; i += 1) {
    const server = current[i]
    const update = incomingById.get(server.id)
    if (!update || !hasLiveMetricsChanged(server, update)) {
      continue
    }
    if (!next) {
      next = current.slice()
    }
    next[i] = mergeWsServerUpdate(server, update)
  }
  return next ?? current
}

function mergeWsFullSync(current: ServerMetrics[] | undefined, incoming: ServerMetrics[]): ServerMetrics[] {
  const currentById = new Map((current ?? []).map((server) => [server.id, server]))
  return incoming.map((server) => {
    const existing = currentById.get(server.id)
    if (!existing) {
      return server
    }
    return {
      ...server,
      agent_local_capabilities: pickDefined(server.agent_local_capabilities, existing.agent_local_capabilities),
      agent_version: pickDefined(server.agent_version, existing.agent_version),
      agent_authority: pickDefined(server.agent_authority, existing.agent_authority),
      capabilities: pickDefined(server.capabilities, existing.capabilities),
      effective_capabilities: pickDefined(server.effective_capabilities, existing.effective_capabilities),
      protocol_version: pickDefined(server.protocol_version, existing.protocol_version),
      ...mergeTailscaleFields(existing, server),
      temporary: pickDefined(server.temporary, existing.temporary)
    }
  })
}

function updateById<T extends { id: string }>(
  rows: T[] | undefined,
  serverId: string,
  update: (row: T) => T
): T[] | undefined {
  if (!rows) {
    return rows
  }
  const index = rows.findIndex((row) => row.id === serverId)
  if (index < 0) {
    return rows
  }
  const updated = update(rows[index])
  if (updated === rows[index]) {
    return rows
  }
  const next = [...rows]
  next[index] = updated
  return next
}

function upsertRestServerInLive(
  rows: ServerMetrics[] | undefined,
  server: ServerResponse
): ServerMetrics[] | undefined {
  if (!rows) {
    return rows
  }
  const index = rows.findIndex((row) => row.id === server.id)
  if (index < 0) {
    return [...rows, projectRestServer(blankServerMetrics(server.id), server)]
  }
  const next = [...rows]
  next[index] = projectRestServer(rows[index], server)
  return next
}

function upsertRestServerInList(
  rows: ServerResponse[] | undefined,
  server: ServerResponse
): ServerResponse[] | undefined {
  if (!rows) {
    return rows
  }
  const index = rows.findIndex((row) => row.id === server.id)
  if (index < 0) {
    return [...rows, server]
  }
  const next = [...rows]
  next[index] = server
  return next
}

function updateExistingDetail(
  queryClient: QueryClient,
  serverId: string,
  update: (server: ServerResponse) => ServerResponse
): void {
  const key = serverDetailKey(serverId)
  const current = queryClient.getQueryData<ServerResponse>(key)
  if (current !== undefined) {
    queryClient.setQueryData(key, update(current))
  }
}

function removeMissingDetails(queryClient: QueryClient, serverIds: ReadonlySet<string>): void {
  const detailQueries = queryClient.getQueryCache().findAll({ queryKey: SERVER_DETAIL_PREFIX })
  for (const query of detailQueries) {
    const serverId = query.queryKey[2]
    if (typeof serverId === 'string' && !serverIds.has(serverId)) {
      queryClient.removeQueries({ exact: true, queryKey: serverDetailKey(serverId) })
    }
  }
}

function setDockerAvailability(features: string[], available: boolean): string[] {
  const hasDocker = features.includes('docker')
  if (available === hasDocker) {
    return features
  }
  return available ? [...features, 'docker'] : features.filter((feature) => feature !== 'docker')
}

function assertNever(value: never): never {
  throw new Error(`Unhandled server catalog event: ${JSON.stringify(value)}`)
}

function ensureLiveProjectionLifetime(queryClient: QueryClient): void {
  queryClient.setQueryDefaults(LIVE_SERVERS_KEY, {
    gcTime: Number.POSITIVE_INFINITY,
    staleTime: Number.POSITIVE_INFINITY
  })
}

function invalidateAlertOccurrences(queryClient: QueryClient): void {
  queryClient.invalidateQueries({ queryKey: ['alert-events'] }).catch(() => undefined)
  queryClient.invalidateQueries({ queryKey: ['alert-rule-states'] }).catch(() => undefined)
}

export function projectServerCatalog(queryClient: QueryClient, event: ServerCatalogEvent): void {
  ensureLiveProjectionLifetime(queryClient)
  switch (event.kind) {
    case 'catalog_changed': {
      // Billing metadata is REST-owned. Fetch even when only the live dashboard
      // is mounted, so static catalog data does not depend on an active list query.
      refreshServerCatalog(queryClient).catch(() => undefined)
      invalidateServerCosts(queryClient, event.serverIds)
      invalidateAlertOccurrences(queryClient)
      return
    }
    case 'rest_snapshot': {
      const serverIds = new Set(event.servers.map((server) => server.id))
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        projectRestSnapshot(current, event.servers)
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, [...event.servers])
      removeMissingDetails(queryClient, serverIds)
      for (const server of event.servers) {
        updateExistingDetail(queryClient, server.id, () => server)
      }
      return
    }
    case 'server_saved': {
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        upsertRestServerInLive(current, event.server)
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        upsertRestServerInList(current, event.server)
      )
      queryClient.setQueryData<ServerResponse>(serverDetailKey(event.server.id), event.server)
      return
    }
    case 'servers_removed': {
      const removed = new Set(event.serverIds)
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        current?.filter((server) => !removed.has(server.id))
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        current?.filter((server) => !removed.has(server.id))
      )
      for (const serverId of event.serverIds) {
        queryClient.removeQueries({ exact: true, queryKey: serverDetailKey(serverId) })
      }
      return
    }
    case 'agent_authority_changed': {
      const hasToken = event.authority.status === 'claimed'
      const outstandingEnrollment = event.authority.outstanding_offer
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_authority: event.authority,
          has_token: hasToken,
          online: hasToken ? server.online : false,
          outstanding_enrollment: outstandingEnrollment
        }))
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_authority: event.authority,
          has_token: hasToken,
          outstanding_enrollment: outstandingEnrollment
        }))
      )
      updateExistingDetail(queryClient, event.serverId, (server) => ({
        ...server,
        agent_authority: event.authority,
        has_token: hasToken,
        outstanding_enrollment: outstandingEnrollment
      }))
      return
    }
    case 'tags_changed': {
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({ ...server, tags: [...event.tags] }))
      )
      return
    }
    case 'ws_full_sync': {
      const serverIds = new Set(event.servers.map((server) => server.id))
      const fullSyncById = new Map(event.servers.map((server) => [server.id, server]))
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) => mergeWsFullSync(current, event.servers))
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        current
          ?.filter((server) => serverIds.has(server.id))
          .map((server) => {
            const fullSync = fullSyncById.get(server.id)
            return fullSync ? projectFullSyncServerToRest(server, fullSync) : server
          })
      )
      removeMissingDetails(queryClient, serverIds)
      for (const server of event.servers) {
        updateExistingDetail(queryClient, server.id, (current) => projectFullSyncServerToRest(current, server))
      }
      // Full sync omits private billing fields. Recover catalog changes missed
      // while disconnected and the separately cached cost expiry advisories.
      refreshServerCatalog(queryClient).catch(() => undefined)
      invalidateServerCosts(queryClient)
      invalidateAlertOccurrences(queryClient)
      return
    }
    case 'ws_update': {
      // An update is a partial projection and can never seed the catalog:
      // until full_sync/REST provides the static fields, drop it.
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        current ? mergeWsUpdate(current, event.servers) : current
      )
      return
    }
    case 'online_changed': {
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({ ...server, online: event.online }))
      )
      return
    }
    case 'capabilities_changed': {
      const agentLocalCapabilities = event.agentLocalCapabilities ?? null
      const effectiveCapabilities = event.effectiveCapabilities ?? null
      const temporary = event.temporary ? [...event.temporary] : []
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_local_capabilities: agentLocalCapabilities,
          capabilities: event.capabilities,
          effective_capabilities: effectiveCapabilities,
          temporary
        }))
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_local_capabilities: agentLocalCapabilities,
          capabilities: event.capabilities,
          effective_capabilities: effectiveCapabilities,
          temporary
        }))
      )
      updateExistingDetail(queryClient, event.serverId, (server) => ({
        ...server,
        agent_local_capabilities: agentLocalCapabilities,
        capabilities: event.capabilities,
        effective_capabilities: effectiveCapabilities,
        temporary
      }))
      return
    }
    case 'agent_info_changed': {
      const agentVersion = event.agentVersion ?? null
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_version: agentVersion,
          protocol_version: event.protocolVersion
        }))
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          agent_version: agentVersion,
          protocol_version: event.protocolVersion
        }))
      )
      updateExistingDetail(queryClient, event.serverId, (server) => ({
        ...server,
        agent_version: agentVersion,
        protocol_version: event.protocolVersion
      }))
      return
    }
    case 'docker_availability_changed': {
      queryClient.setQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          features: setDockerAvailability(server.features ?? [], event.available)
        }))
      )
      queryClient.setQueryData<ServerResponse[]>(SERVER_LIST_KEY, (current) =>
        updateById(current, event.serverId, (server) => ({
          ...server,
          features: setDockerAvailability(server.features, event.available)
        }))
      )
      updateExistingDetail(queryClient, event.serverId, (server) => ({
        ...server,
        features: setDockerAvailability(server.features, event.available)
      }))
      return
    }
    default:
      assertNever(event)
  }
}

export function useLiveServers<TData = ServerMetrics[]>(options: LiveServersQueryOptions<TData> = {}) {
  return useQuery<ServerMetrics[], Error, TData>({
    enabled: options.enabled ?? true,
    gcTime: Number.POSITIVE_INFINITY,
    queryFn: () => [],
    queryKey: LIVE_SERVERS_KEY,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    select: options.select,
    staleTime: Number.POSITIVE_INFINITY
  })
}

export function useLiveServer(serverId: string, options: CatalogQueryOptions = {}) {
  const select = useCallback(
    (servers: ServerMetrics[]) => servers.find((server) => server.id === serverId),
    [serverId]
  )
  return useLiveServers({
    enabled: (options.enabled ?? true) && serverId.length > 0,
    select
  })
}

export function useServerList(options: CatalogQueryOptions = {}) {
  const queryClient = useQueryClient()
  return useQuery<ServerResponse[]>({
    enabled: options.enabled ?? true,
    queryFn: () => fetchAndProjectRestSnapshot(queryClient),
    queryKey: SERVER_LIST_KEY
  })
}

export function useServerDetail(serverId: string, options: CatalogQueryOptions = {}) {
  const queryClient = useQueryClient()
  return useQuery<ServerResponse>({
    enabled: (options.enabled ?? true) && serverId.length > 0,
    queryFn: () => fetchAndProjectServerDetail(queryClient, serverId),
    queryKey: serverDetailKey(serverId)
  })
}

export async function refreshServerCatalog(queryClient: QueryClient): Promise<void> {
  const generation = nextListRequestGeneration(queryClient)
  catalogRefreshGenerations.set(queryClient, (catalogRefreshGenerations.get(queryClient) ?? 0) + 1)
  await Promise.all([
    queryClient.cancelQueries({ exact: true, queryKey: SERVER_LIST_KEY }),
    queryClient.cancelQueries({ queryKey: SERVER_DETAIL_PREFIX })
  ])
  if (!isCurrentListRequest(queryClient, generation)) {
    return
  }
  try {
    await Promise.all([
      queryClient.fetchQuery({
        queryFn: () => fetchAndProjectRestSnapshot(queryClient, generation),
        queryKey: SERVER_LIST_KEY,
        staleTime: 0
      }),
      queryClient.invalidateQueries({ queryKey: SERVER_DETAIL_PREFIX })
    ])
  } catch (error) {
    if (isCurrentListRequest(queryClient, generation)) {
      throw error
    }
  }
}

function nextListRequestGeneration(queryClient: QueryClient): number {
  const generation = (listRequestGenerations.get(queryClient) ?? 0) + 1
  listRequestGenerations.set(queryClient, generation)
  return generation
}

function isCurrentListRequest(queryClient: QueryClient, generation: number): boolean {
  return listRequestGenerations.get(queryClient) === generation
}

async function fetchAndProjectRestSnapshot(
  queryClient: QueryClient,
  generation = nextListRequestGeneration(queryClient)
): Promise<ServerResponse[]> {
  const servers = await api.get<ServerResponse[]>('/api/servers')
  if (isCurrentListRequest(queryClient, generation)) {
    projectServerCatalog(queryClient, { kind: 'rest_snapshot', servers })
  }
  return servers
}

async function fetchAndProjectServerDetail(queryClient: QueryClient, serverId: string): Promise<ServerResponse> {
  const generation = catalogRefreshGenerations.get(queryClient)
  const server = await api.get<ServerResponse>(`/api/servers/${serverId}`)
  // Cancellation stops React Query from accepting an obsolete request, but the
  // HTTP boundary may still finish. Its catalog projection must also be fenced.
  if (catalogRefreshGenerations.get(queryClient) === generation) {
    projectServerCatalog(queryClient, { kind: 'server_saved', server })
  }
  return server
}

export function invalidateServerDetail(queryClient: QueryClient, serverId: string): Promise<void> {
  return queryClient.invalidateQueries({ exact: true, queryKey: serverDetailKey(serverId) })
}

export function readLiveServers(queryClient: QueryClient): ServerMetrics[] | undefined {
  return queryClient.getQueryData<ServerMetrics[]>(LIVE_SERVERS_KEY)
}

export function subscribeLiveServers(
  queryClient: QueryClient,
  listener: (servers: ServerMetrics[] | undefined) => void
): () => void {
  return queryClient.getQueryCache().subscribe((event) => {
    if (event.type !== 'added' && event.type !== 'removed' && event.type !== 'updated') {
      return
    }
    const queryKey = event.query.queryKey
    if (
      queryKey.length === LIVE_SERVERS_KEY.length &&
      queryKey[0] === LIVE_SERVERS_KEY[0] &&
      queryKey[1] === LIVE_SERVERS_KEY[1]
    ) {
      listener(readLiveServers(queryClient))
    }
  })
}
