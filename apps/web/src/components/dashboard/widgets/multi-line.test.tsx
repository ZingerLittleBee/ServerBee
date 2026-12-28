import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ServerMetrics } from '@/lib/server-catalog'
import { MultiLineWidget } from './multi-line'

const mockApiGet = vi.fn()

vi.mock('@/lib/api-client', () => ({
  api: {
    get: (...args: unknown[]) => mockApiGet(...args)
  }
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('@/components/charts/metric-line-plot', () => ({
  MetricLinePlot: () => <div data-testid="metric-line-plot" />
}))

const servers: ServerMetrics[] = [
  {
    country_code: 'US',
    cpu: 20,
    cpu_name: 'CPU',
    disk_read_bytes_per_sec: 0,
    disk_total: 100,
    disk_used: 10,
    disk_write_bytes_per_sec: 0,
    group_id: null,
    id: 'srv-1',
    last_active: 0,
    load1: 0,
    load5: 0,
    load15: 0,
    mem_total: 100,
    mem_used: 50,
    name: 'Server 1',
    net_in_speed: 0,
    net_in_transfer: 0,
    net_out_speed: 0,
    net_out_transfer: 0,
    online: true,
    os: 'Linux',
    process_count: 10,
    region: null,
    swap_total: 0,
    swap_used: 0,
    tcp_conn: 1,
    udp_conn: 1,
    uptime: 100
  }
]

function parseWindow(url: string): { from: string; to: string } {
  const parsed = new URL(url, 'http://localhost')
  return {
    from: parsed.searchParams.get('from') ?? '',
    to: parsed.searchParams.get('to') ?? ''
  }
}

describe('MultiLineWidget time window freshness', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-06-01T12:00:00.000Z'))
    mockApiGet.mockReset()
    mockApiGet.mockResolvedValue([])
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('computes a fresh window on each 60s refetch instead of lagging by one cycle', async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } }
    })

    render(
      <QueryClientProvider client={queryClient}>
        <MultiLineWidget config={{ hours: 24, metric: 'cpu', server_ids: ['srv-1'] }} servers={servers} />
      </QueryClientProvider>
    )

    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApiGet).toHaveBeenCalledTimes(1)
    expect(parseWindow(mockApiGet.mock.calls[0][0] as string)).toEqual({
      from: '2026-05-31T12:00:00.000Z',
      to: '2026-06-01T12:00:00.000Z'
    })

    // Advance 60 seconds for refetchInterval
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000)
    })

    expect(mockApiGet).toHaveBeenCalledTimes(2)
    expect(parseWindow(mockApiGet.mock.calls[1][0] as string)).toEqual({
      from: '2026-05-31T12:01:00.000Z',
      to: '2026-06-01T12:01:00.000Z'
    })
  })

  it('fetches the new hour range immediately when config.hours changes without remounting', async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } }
    })

    const { rerender } = render(
      <QueryClientProvider client={queryClient}>
        <MultiLineWidget config={{ hours: 24, metric: 'cpu', server_ids: ['srv-1'] }} servers={servers} />
      </QueryClientProvider>
    )

    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApiGet).toHaveBeenCalledTimes(1)
    expect(parseWindow(mockApiGet.mock.calls[0][0] as string)).toEqual({
      from: '2026-05-31T12:00:00.000Z',
      to: '2026-06-01T12:00:00.000Z'
    })

    rerender(
      <QueryClientProvider client={queryClient}>
        <MultiLineWidget config={{ hours: 6, metric: 'cpu', server_ids: ['srv-1'] }} servers={servers} />
      </QueryClientProvider>
    )

    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApiGet).toHaveBeenCalledTimes(2)
    expect(parseWindow(mockApiGet.mock.calls[1][0] as string)).toEqual({
      from: '2026-06-01T06:00:00.000Z',
      to: '2026-06-01T12:00:00.000Z'
    })
  })
})
