import type { QueryClient } from '@tanstack/react-query'
import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'
import { type MetricChartRow, pct } from '@/lib/metric-chart-model'
import { readLiveServers, type ServerMetrics, subscribeLiveServers } from '@/lib/server-catalog'

const MAX_BUFFER_SIZE = 200
const TRIM_THRESHOLD = 250
const RENDER_THROTTLE_MS = 2000
const EMPTY_BUFFER: RealtimeDataPoint[] = []

// Persist buffers across unmounts so route switches don't lose data
const bufferCache = new WeakMap<QueryClient, Map<string, { buffer: RealtimeDataPoint[]; lastActive: number }>>()

interface RealtimeBufferState {
  buffer: RealtimeDataPoint[]
  lastActive: number
  pendingRender: boolean
  queryClient: QueryClient
  serverId: string
  throttleTimer: ReturnType<typeof setTimeout> | null
}

function getQueryClientBufferCache(
  queryClient: QueryClient
): Map<string, { buffer: RealtimeDataPoint[]; lastActive: number }> {
  let cache = bufferCache.get(queryClient)
  if (!cache) {
    cache = new Map()
    bufferCache.set(queryClient, cache)
  }
  return cache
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
      if (!server?.online) {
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
      if (state.buffer.length > 0) {
        cache.set(serverId, {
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
