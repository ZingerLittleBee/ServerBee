import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook } from '@testing-library/react'
import type { ReactNode } from 'react'
import { describe, expect, it } from 'vitest'
import { projectServerCatalog, type ServerMetrics } from '@/lib/server-catalog'
import { toRealtimeDataPoint, useRealtimeMetrics } from './use-realtime-metrics'

function makeMetrics(overrides: Partial<ServerMetrics> = {}): ServerMetrics {
  return {
    cpu: 50,
    cpu_name: 'Intel i7',
    country_code: 'US',
    disk_read_bytes_per_sec: 0,
    disk_total: 500_000_000_000,
    disk_used: 100_000_000_000,
    disk_write_bytes_per_sec: 0,
    group_id: 'g1',
    id: 's1',
    last_active: 1_710_500_000,
    load1: 1.5,
    load5: 1.2,
    load15: 1.0,
    mem_total: 16_000_000_000,
    mem_used: 8_000_000_000,
    name: 'Test',
    net_in_speed: 1000,
    net_in_transfer: 10_000,
    net_out_speed: 500,
    net_out_transfer: 5000,
    online: true,
    os: 'Linux',
    process_count: 200,
    region: 'US-East',
    swap_total: 4_000_000_000,
    swap_used: 0,
    tcp_conn: 100,
    udp_conn: 10,
    uptime: 3600,
    ...overrides
  }
}

function setLiveServers(queryClient: QueryClient, servers: ServerMetrics[]): void {
  projectServerCatalog(queryClient, { kind: 'ws_full_sync', servers })
}

describe('toRealtimeDataPoint', () => {
  it('converts with correct percentages', () => {
    const metrics = makeMetrics({
      cpu: 75,
      disk_total: 500_000_000_000,
      disk_used: 250_000_000_000,
      mem_total: 16_000_000_000,
      mem_used: 4_000_000_000
    })
    const point = toRealtimeDataPoint(metrics)
    expect(point.cpu).toBe(75)
    expect(point.memory_pct).toBe(25)
    expect(point.disk_pct).toBe(50)
  })

  it('handles zero mem_total without division by zero', () => {
    const metrics = makeMetrics({ mem_total: 0, mem_used: 1000 })
    const point = toRealtimeDataPoint(metrics)
    expect(point.memory_pct).toBe(0)
  })

  it('handles zero disk_total without division by zero', () => {
    const metrics = makeMetrics({ disk_total: 0, disk_used: 1000 })
    const point = toRealtimeDataPoint(metrics)
    expect(point.disk_pct).toBe(0)
  })

  it('maps all metric fields correctly', () => {
    const metrics = makeMetrics({
      last_active: 1_710_500_000,
      load1: 2.5,
      load5: 2.0,
      load15: 1.5,
      net_in_speed: 2048,
      net_in_transfer: 50_000,
      net_out_speed: 1024,
      net_out_transfer: 25_000
    })
    const point = toRealtimeDataPoint(metrics)
    expect(point.timestamp).toBe(new Date(1_710_500_000 * 1000).toISOString())
    expect(point.net_in_speed).toBe(2048)
    expect(point.net_out_speed).toBe(1024)
    expect(point.net_in_transfer).toBe(50_000)
    expect(point.net_out_transfer).toBe(25_000)
    expect(point.load1).toBe(2.5)
    expect(point.load5).toBe(2.0)
    expect(point.load15).toBe(1.5)
  })
})

describe('useRealtimeMetrics', () => {
  function createTestEnv() {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } }
    })
    function Wrapper({ children }: { children: ReactNode }) {
      return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    }
    return { queryClient, Wrapper }
  }

  it('seeds from existing cache on mount', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 42, last_active: 1000 })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })

    expect(result.current).toHaveLength(1)
    expect(result.current[0].cpu).toBe(42)
    expect(result.current[0].timestamp).toBe(new Date(1000 * 1000).toISOString())
  })

  it('returns empty array when server is not in cache', () => {
    const { Wrapper } = createTestEnv()

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })

    expect(result.current).toHaveLength(0)
  })

  it('does not seed when server is offline', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', online: false })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })

    expect(result.current).toHaveLength(0)
  })

  it('does not seed when last_active is 0', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', last_active: 0 })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })

    expect(result.current).toHaveLength(0)
  })

  it('appends data point when last_active changes', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 10, last_active: 1000 })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })
    expect(result.current).toHaveLength(1)

    act(() => {
      setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 20, last_active: 1003 })])
    })

    expect(result.current).toHaveLength(2)
    expect(result.current[1].cpu).toBe(20)
  })

  it('deduplicates when last_active stays the same', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 10, last_active: 1000 })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })
    expect(result.current).toHaveLength(1)

    // Same last_active, different cpu — should NOT append
    act(() => {
      setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 99, last_active: 1000 })])
    })

    expect(result.current).toHaveLength(1)
    expect(result.current[0].cpu).toBe(10)
  })

  it('ignores updates for a different server', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [
      makeMetrics({ id: 's1', last_active: 1000 }),
      makeMetrics({ id: 's2', last_active: 2000 })
    ])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })
    expect(result.current).toHaveLength(1)

    // Update only s2
    act(() => {
      setLiveServers(queryClient, [
        makeMetrics({ id: 's1', last_active: 1000 }),
        makeMetrics({ id: 's2', last_active: 2003 })
      ])
    })

    expect(result.current).toHaveLength(1)
  })

  it('trims buffer when exceeding threshold', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [makeMetrics({ id: 's1', last_active: 1 })])

    const { result } = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })

    // Push 260 updates (seed=1, then 259 more → 260 total, exceeds 250 threshold)
    act(() => {
      for (let i = 2; i <= 260; i++) {
        setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: i, last_active: i })])
      }
    })

    // After trim at 251 → 200, then 252-260 push 9 more → 209
    expect(result.current.length).toBe(209)
    // Oldest point should be ~52 (200 points kept from position 52-251, then 252-260 appended)
    expect(result.current[0].cpu).toBe(52)
    // The last element should have the most recent data
    expect(result.current.at(-1)?.cpu).toBe(260)
  })

  it('resets buffer when serverId changes', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [
      makeMetrics({ id: 's1', cpu: 10, last_active: 1000 }),
      makeMetrics({ id: 's2', cpu: 20, last_active: 2000 })
    ])

    const { result, rerender } = renderHook(({ id }) => useRealtimeMetrics(id), {
      initialProps: { id: 's1' },
      wrapper: Wrapper
    })
    expect(result.current).toHaveLength(1)
    expect(result.current[0].cpu).toBe(10)

    rerender({ id: 's2' })
    expect(result.current).toHaveLength(1)
    expect(result.current[0].cpu).toBe(20)
  })

  it('evicts least-recently-used servers beyond the 16-server LRU cache cap', () => {
    const { queryClient, Wrapper } = createTestEnv()
    const servers = Array.from({ length: 20 }, (_, i) =>
      makeMetrics({ id: `s-${i}`, cpu: i + 1, last_active: 1000 + i })
    )
    setLiveServers(queryClient, servers)

    // Visit s-0 and record a second point so we can detect cache retention vs fresh re-seed
    const first = renderHook(() => useRealtimeMetrics('s-0'), { wrapper: Wrapper })
    act(() => {
      servers[0] = makeMetrics({ id: 's-0', cpu: 99, last_active: 2000 })
      setLiveServers(queryClient, [...servers])
    })
    expect(first.result.current).toHaveLength(2)
    first.unmount()

    // Visit 16 other servers (s-1..s-16) to push s-0 out of the 16-entry LRU cache
    for (let i = 1; i <= 16; i += 1) {
      const h = renderHook(() => useRealtimeMetrics(`s-${i}`), { wrapper: Wrapper })
      h.unmount()
    }

    // Re-mounting s-0 should re-seed with just 1 current point (cached 2-point history evicted)
    const revisited = renderHook(() => useRealtimeMetrics('s-0'), { wrapper: Wrapper })
    expect(revisited.result.current).toHaveLength(1)
    expect(revisited.result.current[0].cpu).toBe(99)
    revisited.unmount()
  })

  it('drops cached buffers for removed servers', () => {
    const { queryClient, Wrapper } = createTestEnv()
    setLiveServers(queryClient, [
      makeMetrics({ id: 's1', cpu: 10, last_active: 1000 }),
      makeMetrics({ id: 's2', cpu: 20, last_active: 1000 })
    ])

    const h1 = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })
    act(() => {
      setLiveServers(queryClient, [
        makeMetrics({ id: 's1', cpu: 30, last_active: 1005 }),
        makeMetrics({ id: 's2', cpu: 20, last_active: 1000 })
      ])
    })
    expect(h1.result.current).toHaveLength(2)
    h1.unmount()

    // Remove s1 from the catalog, then visit s2 (which prunes removed entries)
    setLiveServers(queryClient, [makeMetrics({ id: 's2', cpu: 20, last_active: 1000 })])
    const h2 = renderHook(() => useRealtimeMetrics('s2'), { wrapper: Wrapper })
    h2.unmount()

    // Re-add s1 later — should seed fresh with 1 point instead of stale pre-removal history
    setLiveServers(queryClient, [makeMetrics({ id: 's1', cpu: 55, last_active: 2000 })])
    const h1Again = renderHook(() => useRealtimeMetrics('s1'), { wrapper: Wrapper })
    expect(h1Again.result.current).toHaveLength(1)
    expect(h1Again.result.current[0].cpu).toBe(55)
    h1Again.unmount()
  })
})
