import type { QueryClient } from '@tanstack/react-query'
import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'
import { type MetricChartRow, pct } from '@/lib/metric-chart-model'
import { readLiveServers, type ServerMetrics, subscribeLiveServers } from '@/lib/server-catalog'

const MAX_BUFFER_SIZE = 200
const TRIM_THRESHOLD = 250
const RENDER_THROTTLE_MS = 2000
const MAX_CACHED_SERVERS = 16
const EMPTY_BUFFER: RealtimeDataPoint[] = []

interface CachedBufferEntry {
  buffer: RealtimeDataPoint[]
  lastActive: number
}

// Persist buffers across unmounts so route switches don't lose data,
// bounded as an LRU cache per QueryClient so visiting large fleets cannot leak.
const bufferCache = new WeakMap<QueryClient, Map<string, CachedBufferEntry>>()

interface RealtimeBufferState {
  buffer: RealtimeDataPoint[]
  lastActive: number
  pendingRender: boolean
  queryClient: QueryClient
  serverId: string
  throttleTimer: ReturnType<typeof setTimeout> | null
}

function getQueryClientBufferCache(queryClient: QueryClient): Map<string, CachedBufferEntry> {
  let cache = bufferCache.get(queryClient)
  if (!cache) {
    cache = new Map()
    bufferCache.set(queryClient, cache)
  }
  return cache
}

function touchCachedBuffer(cache: Map<string, CachedBufferEntry>, serverId: string, entry: CachedBufferEntry): void {
  cache.delete(serverId)
  cache.set(serverId, entry)
  while (cache.size > MAX_CACHED_SERVERS) {
    const oldestKey = cache.keys().next().value
    if (oldestKey === undefined) {
      break
    }
    cache.delete(oldestKey)
  }
}

function pruneRemovedServersFromCache(
  cache: Map<string, CachedBufferEntry>,
  liveServers: ServerMetrics[] | undefined
): void {
  if (!liveServers || cache.size === 0) {
    return
  }
  const liveIds = new Set<string>()
  for (const s of liveServers) {
    liveIds.add(s.id)
  }
  for (const cachedId of cache.keys()) {
    if (!liveIds.has(cachedId)) {
      cache.delete(cachedId)
    }
  }
}

/** Realtime points are ordinary chart rows: the WS feed and the records API
 * converge on one row shape so every chart reads the same keys. */
export type RealtimeDataPoint = MetricChartRow

export function toRealtimeDataPoint(metrics: ServerMetrics): RealtimeDataPoint {
  return {
    cpu: metrics.cpu,
    disk_pct: pct(metrics.disk_used, metrics.disk_total),
    load1: metrics.load1,
    load5: metrics.load5,
    load15: metrics.load15,
    memory_pct: pct(metrics.mem_used, metrics.mem_total),
    net_in_speed: metrics.net_in_speed,
    net_in_transfer: metrics.net_in_transfer,
    net_out_speed: metrics.net_out_speed,
    net_out_transfer: metrics.net_out_transfer,
    timestamp: new Date(metrics.last_active * 1000).toISOString()
  }
}

function createRealtimeBufferState(queryClient: QueryClient, serverId: string): RealtimeBufferState {
  const cache = getQueryClientBufferCache(queryClient)
  const servers = readLiveServers(queryClient)
  const server = servers?.find((s) => s.id === serverId)
  const cached = cache.get(serverId)

  if (!server?.online || server.last_active <= 0) {
    return {
      buffer: [],
      lastActive: 0,
      pendingRender: false,
      queryClient,
      serverId,
      throttleTimer: null
    }
  }

  if (cached && cached.buffer.length > 0) {
    touchCachedBuffer(cache, serverId, cached)
    return {
      buffer: cached.buffer,
      lastActive: cached.lastActive,
      pendingRender: false,
      queryClient,
      serverId,
      throttleTimer: null
    }
  }

  return {
    buffer: [toRealtimeDataPoint(server)],
    lastActive: server.last_active,
    pendingRender: false,
    queryClient,
    serverId,
    throttleTimer: null
  }
}

export function useRealtimeMetrics(serverId: string, enabled = true): RealtimeDataPoint[] {
  const queryClient = useQueryClient()
  const stateRef = useRef<RealtimeBufferState | null>(null)
  const [, setTick] = useState(0)

  if (!enabled) {
    stateRef.current = null
  } else if (
    !stateRef.current ||
    stateRef.current.serverId !== serverId ||
    stateRef.current.queryClient !== queryClient
  ) {
    stateRef.current = createRealtimeBufferState(queryClient, serverId)
  }

  useEffect(() => {
    if (!enabled) {
      return
    }
    const state = stateRef.current
    if (!state) {
      return
    }
    const cache = getQueryClientBufferCache(queryClient)
    const servers = readLiveServers(queryClient)
    pruneRemovedServersFromCache(cache, servers)
    const server = servers?.find((s) => s.id === serverId)
    if (!server?.online || server.last_active <= 0) {
      cache.delete(serverId)
    }

    const scheduleRender = () => {
      if (state.throttleTimer) {
        state.pendingRender = true
        return
      }
      setTick((t) => t + 1)
      state.throttleTimer = setTimeout(() => {
        state.throttleTimer = null
        if (state.pendingRender) {
          state.pendingRender = false
          setTick((t) => t + 1)
        }
      }, RENDER_THROTTLE_MS)
    }

    const unsubscribe = subscribeLiveServers(queryClient, () => {
      const data = readLiveServers(queryClient)
      if (!data) {
        return
      }

      const server = data.find((s) => s.id === serverId)
      if (!server) {
        cache.delete(serverId)
        if (state.buffer.length > 0) {
          state.buffer = []
          state.lastActive = 0
          scheduleRender()
        }
        return
      }
      if (!server.online) {
        return
      }

      if (server.last_active === state.lastActive) {
        return
      }

      state.lastActive = server.last_active
      const point = toRealtimeDataPoint(server)
      state.buffer = [...state.buffer, point]

      if (state.buffer.length > TRIM_THRESHOLD) {
        state.buffer = state.buffer.slice(-MAX_BUFFER_SIZE)
      }

      scheduleRender()
    })

    return () => {
      unsubscribe()
      if (state.throttleTimer) {
        clearTimeout(state.throttleTimer)
        state.throttleTimer = null
      }
      const latestServers = readLiveServers(queryClient)
      pruneRemovedServersFromCache(cache, latestServers)
      const stillPresent = !latestServers || latestServers.some((s) => s.id === serverId)
      if (stillPresent && state.buffer.length > 0) {
        touchCachedBuffer(cache, serverId, {
          buffer: state.buffer,
          lastActive: state.lastActive
        })
      } else {
        cache.delete(serverId)
      }
    }
  }, [enabled, queryClient, serverId])

  return enabled ? (stateRef.current?.buffer ?? EMPTY_BUFFER) : EMPTY_BUFFER
}
