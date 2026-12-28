import { describe, expect, it } from 'vitest'
import type { ServerMetrics } from '@/lib/server-catalog'
import type { DashboardWidget } from '@/lib/widget-types'
import { areWidgetServerDependenciesEqual } from './widget-render-dependencies'

function makeWidget(widgetType: string, config: Record<string, unknown> = {}): DashboardWidget {
  return {
    id: 'w-1',
    dashboard_id: 'dash-1',
    widget_type: widgetType,
    title: null,
    config_json: JSON.stringify(config),
    grid_x: 0,
    grid_y: 0,
    grid_w: 4,
    grid_h: 3,
    sort_order: 0,
    created_at: '2026-03-20T00:00:00Z'
  }
}

function makeServer(overrides: Partial<ServerMetrics> = {}): ServerMetrics {
  return {
    id: 's1',
    name: 'Server 1',
    online: true,
    country_code: null,
    cpu: 10,
    cpu_name: null,
    cpu_cores: null,
    disk_read_bytes_per_sec: 0,
    disk_total: 100,
    disk_used: 20,
    disk_write_bytes_per_sec: 0,
    group_id: null,
    last_active: 0,
    load1: 0,
    load5: 0,
    load15: 0,
    mem_total: 100,
    mem_used: 50,
    net_in_speed: 0,
    net_in_transfer: 0,
    net_out_speed: 0,
    net_out_transfer: 0,
    os: null,
    process_count: 0,
    region: null,
    swap_total: 0,
    swap_used: 0,
    tags: [],
    tcp_conn: 0,
    udp_conn: 0,
    uptime: 0,
    ...overrides
  }
}

describe('areWidgetServerDependenciesEqual for uptime-timeline', () => {
  it('rerenders when configured for all servers (empty server_ids) and servers hydrate or change', () => {
    const widgetWithEmptyIds = makeWidget('uptime-timeline', { server_ids: [] })
    const widgetWithOmittedIds = makeWidget('uptime-timeline', {})
    const s1 = makeServer({ id: 's1', name: 'Edge 1' })
    const s2 = makeServer({ id: 's2', name: 'Edge 2' })

    // Initial hydration from [] -> [s1] must invalidate memoization.
    expect(areWidgetServerDependenciesEqual(widgetWithEmptyIds, [], [s1])).toBe(false)
    expect(areWidgetServerDependenciesEqual(widgetWithOmittedIds, [], [s1])).toBe(false)

    // Adding a server or renaming an existing server must invalidate memoization.
    expect(areWidgetServerDependenciesEqual(widgetWithEmptyIds, [s1], [s1, s2])).toBe(false)
    expect(areWidgetServerDependenciesEqual(widgetWithEmptyIds, [s1], [{ ...s1, name: 'Edge 1 Renamed' }])).toBe(false)

    // Live-only metric changes do not affect uptime-timeline's name snapshot.
    expect(areWidgetServerDependenciesEqual(widgetWithEmptyIds, [s1], [{ ...s1, cpu: 99, mem_used: 90 }])).toBe(true)
  })

  it('tracks only configured server_ids when explicitly specified', () => {
    const widget = makeWidget('uptime-timeline', { server_ids: ['s1'] })
    const s1 = makeServer({ id: 's1', name: 'Edge 1' })
    const s2 = makeServer({ id: 's2', name: 'Edge 2' })

    expect(areWidgetServerDependenciesEqual(widget, [s1], [s1, s2])).toBe(true)
    expect(areWidgetServerDependenciesEqual(widget, [s1, s2], [s1, { ...s2, name: 'Renamed' }])).toBe(true)
    expect(areWidgetServerDependenciesEqual(widget, [s1, s2], [{ ...s1, name: 'Edge 1 Renamed' }, s2])).toBe(false)
  })
})

describe('areWidgetServerDependenciesEqual for metric-card and module', () => {
  it('scopes metric-card to its configured single server live metrics', () => {
    const widget = makeWidget('metric-card', { metric: 'cpu', server_id: 's1' })
    const s1 = makeServer({ id: 's1', cpu: 20 })
    const s2 = makeServer({ id: 's2', cpu: 30 })

    // Unrelated server live updates must not invalidate metric-card memoization.
    expect(areWidgetServerDependenciesEqual(widget, [s1, s2], [s1, { ...s2, cpu: 95, last_active: 10 }])).toBe(true)

    // Configured server live metric update must invalidate memoization.
    expect(areWidgetServerDependenciesEqual(widget, [s1, s2], [{ ...s1, cpu: 80 }, s2])).toBe(false)
  })

  it('treats module widgets as independent of WidgetRenderer server updates', () => {
    const widget = makeWidget('module', {})
    const s1 = makeServer({ id: 's1', cpu: 20 })
    const s2 = makeServer({ id: 's2', cpu: 50 })

    expect(areWidgetServerDependenciesEqual(widget, [s1], [{ ...s1, cpu: 99, last_active: 10 }])).toBe(true)
    expect(areWidgetServerDependenciesEqual(widget, [s1], [s1, s2])).toBe(true)
  })
})
