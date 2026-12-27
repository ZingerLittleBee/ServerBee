import { render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('./bar-chart', () => ({
  BarChart: ({
    children,
    maxBarWidth,
    orientation,
    stacked,
    xDataKey
  }: {
    children: ReactNode
    maxBarWidth?: number
    orientation?: string
    stacked?: boolean
    xDataKey?: string
  }) => (
    <div
      data-max-bar-width={maxBarWidth}
      data-orientation={orientation}
      data-stacked={String(stacked)}
      data-testid="bar-chart"
      data-x-data-key={xDataKey}
    >
      {children}
    </div>
  )
}))
vi.mock('./bar', () => ({
  Bar: ({ animate, dataKey, fill }: { animate: boolean; dataKey: string; fill: string }) => (
    <div data-animate={String(animate)} data-fill={fill} data-testid={`bar-${dataKey}`} />
  )
}))
vi.mock('./grid', () => ({
  Grid: ({ horizontal, vertical }: { horizontal: boolean; vertical: boolean }) => (
    <div data-horizontal={String(horizontal)} data-testid="grid" data-vertical={String(vertical)} />
  )
}))
vi.mock('./tooltip/chart-tooltip', () => ({
  ChartTooltip: ({ datePillLabels, showDatePill }: { datePillLabels?: readonly string[]; showDatePill?: boolean }) => (
    <div
      data-date-pill-count={datePillLabels?.length ?? 0}
      data-show-date-pill={showDatePill === false ? 'false' : 'true'}
      data-testid="chart-tooltip"
    />
  )
}))
vi.mock('./tooltip/tooltip-content', () => ({ TooltipContent: () => null }))
vi.mock('./bar-x-axis', () => ({ BarXAxis: () => <div data-testid="bar-x-axis" /> }))
vi.mock('./bar-y-axis', () => ({ BarYAxis: () => <div data-testid="bar-y-axis" /> }))
vi.mock('./bar-value-axis', () => ({ BarValueAxis: () => <div data-testid="bar-value-axis" /> }))
vi.mock('./y-axis', () => ({ YAxis: () => <div data-testid="y-axis" /> }))

const { StackedBarPlot } = await import('./stacked-bar-plot')

const series = [
  { dataKey: 'bytes_in', label: 'Inbound', color: 'red' },
  { dataKey: 'bytes_out', label: 'Outbound', color: 'blue' }
]

describe('StackedBarPlot', () => {
  it('switches to the categorical y-axis and value x-axis when horizontal', () => {
    render(
      <StackedBarPlot
        ariaLabel="Cycles"
        categoryKey="period"
        categoryLabel="Billing cycle"
        className="h-[260px]"
        data={[{ period: '2026-07', bytes_in: 1, bytes_out: 2 }]}
        formatValue={(value) => `${value} B`}
        maxBarWidth={24}
        orientation="horizontal"
        series={series}
      />
    )

    expect(screen.getByTestId('bar-chart')).toHaveAttribute('data-orientation', 'horizontal')
    expect(screen.getByTestId('bar-chart')).toHaveAttribute('data-max-bar-width', '24')
    expect(screen.getByTestId('grid')).toHaveAttribute('data-vertical', 'true')
    expect(screen.getByTestId('bar-y-axis')).toBeInTheDocument()
    expect(screen.getByTestId('bar-value-axis')).toBeInTheDocument()
    expect(screen.queryByTestId('y-axis')).not.toBeInTheDocument()
  })
})
