import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { UptimeDailyEntry } from '@/lib/api-schema'
import { computeAggregateUptime } from '@/lib/widget-helpers'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: { count?: number }) => {
      switch (key) {
        case 'uptime_days_ago':
          return `${options?.count ?? 0} days ago`
        case 'uptime_today':
          return 'Today'
        case 'uptime_operational':
          return 'Operational'
        case 'uptime_degraded':
          return 'Degraded'
        case 'uptime_down':
          return 'Down'
        case 'uptime_no_data':
          return 'No data'
        case 'uptime_date':
          return 'Date'
        case 'uptime_status':
          return 'Status'
        default:
          return key
      }
    }
  })
}))

const { UptimeTimeline } = await import('./uptime-timeline')
const SUMMARY_90_OPERATIONAL_RE = /90 days ago - Today: Operational 90/

function makeEntry(overrides: Partial<UptimeDailyEntry> = {}): UptimeDailyEntry {
  return {
    date: '2026-03-20',
    online_minutes: 1440,
    total_minutes: 1440,
    downtime_incidents: 0,
    ...overrides
  }
}

function makeEntries(count: number, overrides: Partial<UptimeDailyEntry> = {}): UptimeDailyEntry[] {
  return Array.from({ length: count }, (_, i) =>
    makeEntry({
      date: `2026-03-${String(i + 1).padStart(2, '0')}`,
      ...overrides
    })
  )
}

function dayStatuses(): string[] {
  const strip = screen.getByTestId('bklit-uptime-timeline')
  return Array.from(strip.querySelectorAll<HTMLElement>('[data-day-index]')).map((el) => el.dataset.status ?? '')
}

describe('UptimeTimeline', () => {
  it('renders one full-height column per day with default segment colors', () => {
    render(<UptimeTimeline days={makeEntries(30)} rangeDays={30} />)

    const strip = screen.getByTestId('bklit-uptime-timeline')
    expect(strip).toHaveAttribute('data-count', '30')
    expect(strip).toHaveAttribute('data-appearance', 'default')
    expect(strip).toHaveAttribute('data-rounded', 'false')

    const bars = strip.querySelectorAll<HTMLElement>('[data-day-index]')
    expect(bars).toHaveLength(30)
    expect(bars[0].style.backgroundColor).toBe('var(--uptime-operational)')
  })

  it('uses the spaced status-history appearance when requested', () => {
    const days = [
      makeEntry({ date: '2026-03-01', online_minutes: 1440, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-02', online_minutes: 1400, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-03', online_minutes: 1000, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-04', online_minutes: 0, total_minutes: 0 })
    ]
    render(<UptimeTimeline appearance="status-history" days={days} rangeDays={4} />)

    const strip = screen.getByTestId('bklit-uptime-timeline')
    expect(strip).toHaveAttribute('data-appearance', 'status-history')
    expect(strip.style.gap).toBe('2px')

    const bars = Array.from(strip.querySelectorAll<HTMLElement>('[data-day-index]'))
    expect(bars.map((bar) => bar.style.backgroundColor)).toEqual([
      'var(--network-grid-healthy)',
      'var(--network-grid-warning)',
      'var(--network-grid-failed)',
      'var(--network-grid-unknown)'
    ])
  })

  it('classifies each day into a status', () => {
    const days = [
      makeEntry({ date: '2026-03-01', online_minutes: 1440, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-02', online_minutes: 1400, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-03', online_minutes: 1000, total_minutes: 1440 }),
      makeEntry({ date: '2026-03-04', online_minutes: 0, total_minutes: 0 })
    ]
    render(<UptimeTimeline days={days} rangeDays={4} />)

    expect(dayStatuses()).toEqual(['green', 'yellow', 'red', 'gray'])
  })

  it('respects custom thresholds', () => {
    // 98.6% uptime is operational once the yellow threshold drops to 98.
    render(
      <UptimeTimeline
        days={makeEntries(3, { online_minutes: 1420, total_minutes: 1440 })}
        rangeDays={3}
        redThreshold={90}
        yellowThreshold={98}
      />
    )

    expect(dayStatuses()).toEqual(['green', 'green', 'green'])
  })

  it('pads missing days with no-data columns', () => {
    render(<UptimeTimeline days={makeEntries(5)} rangeDays={10} />)

    expect(screen.getByTestId('bklit-uptime-timeline')).toHaveAttribute('data-count', '10')
    expect(dayStatuses().filter((status) => status === 'gray')).toHaveLength(5)
  })

  it('exposes the timeline as a labelled figure with an accessible summary', () => {
    render(<UptimeTimeline days={makeEntries(90)} rangeDays={90} />)

    expect(screen.getByRole('figure', { name: '90 days ago - Today' })).toBeInTheDocument()
    expect(screen.getByRole('slider', { name: SUMMARY_90_OPERATIONAL_RE })).toBeInTheDocument()
  })

  it('shows a delegated tooltip on pointer hover and hides on pointer leave', () => {
    const days = [makeEntry({ date: '2026-03-15', online_minutes: 1425, total_minutes: 1440, downtime_incidents: 1 })]
    render(<UptimeTimeline days={days} rangeDays={2} />)

    const strip = screen.getByTestId('bklit-uptime-timeline')
    const bars = strip.querySelectorAll<HTMLElement>('[data-day-index]')

    // No tooltip mounted while idle
    expect(document.querySelector('[data-slot="uptime-timeline-tooltip"]')).toBeNull()

    // Hover padded no-data bar
    fireEvent.pointerMove(bars[0])
    expect(document.querySelector('[data-slot="uptime-timeline-tooltip"]')).toHaveTextContent('No data')

    // Hover populated day bar
    fireEvent.pointerMove(bars[1])
    const tooltip = document.querySelector('[data-slot="uptime-timeline-tooltip"]')
    expect(tooltip).toHaveTextContent('2026-03-15')
    expect(tooltip).toHaveTextContent('Degraded')
    expect(tooltip).toHaveTextContent('98.96%')

    // Leave clears tooltip
    fireEvent.pointerLeave(strip)
    expect(document.querySelector('[data-slot="uptime-timeline-tooltip"]')).toBeNull()
  })

  it('shows labels when showLabels is true', () => {
    render(<UptimeTimeline days={makeEntries(90)} rangeDays={90} showLabels />)

    expect(screen.getByText('90 days ago')).toBeInTheDocument()
    expect(screen.getByText('Today')).toBeInTheDocument()
  })

  it('shows legend when showLegend is true', () => {
    render(<UptimeTimeline days={makeEntries(30)} rangeDays={30} showLegend />)

    const legend = screen.getByText('Down').closest('div')
    expect(legend).toHaveTextContent('Operational')
    expect(legend).toHaveTextContent('Degraded')
    expect(legend).toHaveTextContent('No data')
  })
})

describe('computeAggregateUptime', () => {
  it('returns null when all total_minutes are 0', () => {
    const days = makeEntries(3, { online_minutes: 0, total_minutes: 0 })
    expect(computeAggregateUptime(days)).toBeNull()
  })

  it('computes correct aggregate percentage', () => {
    const days = [
      makeEntry({ online_minutes: 1440, total_minutes: 1440 }),
      makeEntry({ online_minutes: 1400, total_minutes: 1440 })
    ]
    const result = computeAggregateUptime(days)
    expect(result).toBeCloseTo(98.61, 1)
  })

  it('returns 100 for full uptime', () => {
    const days = makeEntries(5)
    expect(computeAggregateUptime(days)).toBe(100)
  })
})
