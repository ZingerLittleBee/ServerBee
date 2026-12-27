// @vitest-environment node
import { describe, expect, it } from 'vitest'
import type { TrafficOverviewItem } from '@/hooks/use-traffic-overview'
import { computeTrafficQuota } from './traffic'

const GB = 1024 ** 3
const TB = 1024 ** 4

function entry(overrides: Partial<TrafficOverviewItem>): TrafficOverviewItem {
  return {
    billing_cycle: null,
    cycle_in: 0,
    cycle_out: 0,
    days_remaining: null,
    name: 'srv',
    percent_used: null,
    server_id: 'srv-1',
    traffic_limit: null,
    ...overrides
  }
}

describe('computeTrafficQuota', () => {
  it('uses cycle_in + cycle_out when entry present', () => {
    const result = computeTrafficQuota({
      entry: entry({ cycle_in: 50 * GB, cycle_out: 43.2 * GB, traffic_limit: 1 * TB }),
      netInTransfer: 999,
      netOutTransfer: 999
    })
    expect(result.used).toBe(50 * GB + 43.2 * GB)
    expect(result.limit).toBe(1 * TB)
    expect(result.pct).toBeCloseTo(((50 + 43.2) / 1024) * 100, 1)
  })

  it('clamps pct to 100 when used exceeds limit', () => {
    const result = computeTrafficQuota({
      entry: entry({ cycle_in: 2 * TB, cycle_out: 0, traffic_limit: 1 * TB }),
      netInTransfer: 0,
      netOutTransfer: 0
    })
    expect(result.pct).toBe(100)
  })

  it('returns 0 pct when limit resolves to the default and used is 0', () => {
    const result = computeTrafficQuota({
      entry: undefined,
      netInTransfer: 0,
      netOutTransfer: 0
    })
    expect(result.pct).toBe(0)
  })
})
