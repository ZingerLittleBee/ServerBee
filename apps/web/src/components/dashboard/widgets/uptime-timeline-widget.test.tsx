import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { UptimeDailyEntry } from '@/lib/api-schema'
import type { ServerMetrics } from '@/lib/server-catalog'

const apiGetMock = vi.fn()

vi.mock('@/lib/api-client', () => ({
  api: {
    get: (...args: unknown[]) => apiGetMock(...args)
  }
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

const { UptimeTimelineWidget } = await import('./uptime-timeline-widget')

function makeServers(count: number): ServerMetrics[] {
  return Array.from({ length: count }, (_, i) => ({
    cpu: 10,
    cpu_name: 'EPYC',
    country_code: 'US',
    disk_read_bytes_per_sec: 0,
    disk_total: 100,
    disk_used: 10,
    disk_write_bytes_per_sec: 0,
    group_id: null,
    id: `srv-${i}`,
    last_active: 1_700_000_000,
    load1: 0.5,
    load5: 0.4,
    load15: 0.3,
    mem_total: 100,
    mem_used: 20,
    name: `server-${String(i).padStart(3, '0')}`,
    net_in_speed: 0,
    net_in_transfer: 0,
    net_out_speed: 0,
    net_out_transfer: 0,
    online: true,
    os: 'Linux',
    process_count: 50,
    region: 'us-east',
    swap_total: 0,
    swap_used: 0,
    tcp_conn: 10,
    udp_conn: 2,
    uptime: 3600
  }))
}

function makeBatchData(count: number): Record<string, UptimeDailyEntry[]> {
  const days: UptimeDailyEntry[] = [
    { date: '2026-03-20', downtime_incidents: 0, online_minutes: 1440, total_minutes: 1440 }
  ]
  const map: Record<string, UptimeDailyEntry[]> = {}
  for (let i = 0; i < count; i += 1) {
    map[`srv-${i}`] = days
  }
  return map
}

describe('UptimeTimelineWidget virtualization', () => {
  afterEach(() => {
    cleanup()
    apiGetMock.mockReset()
  })

  it('attaches scroll listener after loading completes and reveals scrolled rows for >30 servers', async () => {
    let resolveBatch!: (value: Record<string, UptimeDailyEntry[]>) => void
    apiGetMock.mockReturnValue(
      new Promise<Record<string, UptimeDailyEntry[]>>((resolve) => {
        resolveBatch = resolve
      })
    )

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } }
    })
    const servers = makeServers(80)

    const { container } = render(
      <QueryClientProvider client={queryClient}>
        <UptimeTimelineWidget config={{ days: 30, server_ids: [] }} servers={servers} />
      </QueryClientProvider>
    )

    // Initially loading: ScrollArea is not mounted yet
    expect(screen.getByText('states.loading')).toBeInTheDocument()
    expect(container.querySelector('[data-slot="scroll-area-viewport"]')).toBeNull()

    // Resolve batch query -> transitions isLoading: true -> false
    act(() => {
      resolveBatch(makeBatchData(80))
    })

    // Initial virtualized window renders early rows and omits far-down rows
    expect(await screen.findByText('server-000')).toBeInTheDocument()
    expect(screen.queryByText('server-050')).toBeNull()

    const viewport = container.querySelector<HTMLElement>('[data-slot="scroll-area-viewport"]')
    expect(viewport).not.toBeNull()
    if (!viewport) {
      return
    }

    // Scroll down to row ~50 (50 * 58px = 2900px) and flush rAF
    Object.defineProperty(viewport, 'clientHeight', { configurable: true, value: 400 })
    Object.defineProperty(viewport, 'scrollTop', { configurable: true, value: 2900, writable: true })

    await act(async () => {
      fireEvent.scroll(viewport)
      await new Promise((r) => requestAnimationFrame(() => r(undefined)))
    })

    expect(screen.getByText('server-050')).toBeInTheDocument()
    expect(screen.queryByText('server-000')).toBeNull()
  })
})
