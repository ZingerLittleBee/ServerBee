import type { ComponentProps } from 'react'
import { memo, useCallback, useMemo } from 'react'
import { cn } from '@/lib/utils'
import { Area } from './area'
import { AreaChart } from './area-chart'
import { formatFiniteChartValue, sampleChartRows } from './chart-accessibility'
import { Grid } from './grid'
import { ChartTooltip } from './tooltip/chart-tooltip'
import { TooltipContent, type TooltipRow } from './tooltip/tooltip-content'
import { XAxis } from './x-axis'
import { YAxis } from './y-axis'
import type { YDomain } from './y-domain-utils'

type CurveFactory = NonNullable<ComponentProps<typeof Area>['curve']>

export interface MetricAreaSeries {
  color: string
  dataKey: string
  label: string
}

export interface MetricAreaPlotProps {
  /**
   * Tween y-domain and morph SVG paths smoothly when data updates.
   * Disable for high-frequency realtime streams so updates render in 1 frame.
   * Default: `true`.
   */
  animateDataTransitions?: boolean
  ariaLabel: string
  className: string
  /**
   * Curve for every series area. Default: Area's `curveMonotoneX`.
   * Use `curveStep` for discrete daily buckets.
   */
  curve?: CurveFactory
  data: Record<string, unknown>[]
  /** Fill opacity for series areas. Default: `0.1`. */
  fillOpacity?: number
  formatTime?: (time: string) => string
  formatTooltipLabel?: (time: string) => string
  formatValue: (value: number) => string
  formatYAxisValue?: (value: number) => string
  /** Stacking order is irrelevant — areas overlay each other. */
  series: MetricAreaSeries[]
  /** Key in data holding the x value. Default: `"timestamp"`. */
  timeKey?: string
  /** Header for the x column of the screen-reader table. */
  timeLabel: string
  yDomain?: YDomain
  yMarginLeft?: number
}

function defaultFormatTime(time: string): string {
  return new Date(time).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })
}

export const MetricAreaPlot = memo(function MetricAreaPlot({
  animateDataTransitions = true,
  ariaLabel,
  className,
  curve,
  data,
  fillOpacity = 0.1,
  formatTime = defaultFormatTime,
  formatTooltipLabel = formatTime,
  formatValue,
  formatYAxisValue,
  series,
  timeKey = 'timestamp',
  timeLabel,
  yDomain,
  yMarginLeft = 52
}: MetricAreaPlotProps) {
  const accessibleRows = useMemo(() => sampleChartRows(data), [data])
  const margin = useMemo(() => ({ left: yMarginLeft, right: 16, top: 8, bottom: 36 }), [yMarginLeft])
  const formatXAxisValue = useCallback((date: Date) => formatTime(date.toISOString()), [formatTime])
  const formatDatePillValue = useCallback((date: Date) => formatTooltipLabel(date.toISOString()), [formatTooltipLabel])
  const tooltipRows = useCallback(
    (point: Record<string, unknown>): TooltipRow[] =>
      series.map((item) => ({
        color: item.color,
        label: item.label,
        value: formatFiniteChartValue(point[item.dataKey], formatValue)
      })),
    [formatValue, series]
  )
  const renderTooltipContent = useCallback(
    ({ point }: { point: Record<string, unknown> }) => (
      <TooltipContent rows={tooltipRows(point)} title={formatTooltipLabel(String(point[timeKey]))} />
    ),
    [formatTooltipLabel, timeKey, tooltipRows]
  )

  return (
    <figure aria-label={ariaLabel} className={cn('flex min-w-0 flex-col', className)}>
      <div aria-hidden="true" className="min-h-0 w-full min-w-0 flex-1" data-testid="bklit-metric-area-chart">
        <AreaChart
          animationDuration={animateDataTransitions ? 500 : 0}
          aspectRatio=""
          className="h-full min-h-0 w-full min-w-0"
          data={data}
          margin={margin}
          xDataKey={timeKey}
          yDomain={yDomain}
          // Bklit "Updating data smoothly": keep one chart instance, tween y-domain
          // and morph series paths when range/API data changes (no revealSignature).
          yDomainTween={animateDataTransitions}
          yDomainTweenDuration={animateDataTransitions ? 400 : 0}
        >
          <Grid vertical={false} />
          <XAxis formatValue={formatXAxisValue} numTicks={5} tickMode="domain" />
          <YAxis formatValue={formatYAxisValue} />
          <ChartTooltip content={renderTooltipContent} formatDatePill={formatDatePillValue} />
          {series.map((item) => (
            <Area
              animate={animateDataTransitions}
              curve={curve}
              dataKey={item.dataKey}
              fill={item.color}
              fillOpacity={fillOpacity}
              key={item.dataKey}
              stroke={item.color}
              strokeWidth={2}
            />
          ))}
        </AreaChart>
      </div>

      {series.length > 1 && (
        <ul className="mt-1 flex flex-wrap justify-center gap-x-4 gap-y-1 text-muted-foreground text-xs">
          {series.map((item) => (
            <li className="flex items-center gap-1.5" key={item.dataKey}>
              <span aria-hidden="true" className="size-2 rounded-full" style={{ backgroundColor: item.color }} />
              <span>{item.label}</span>
            </li>
          ))}
        </ul>
      )}

      <table className="sr-only">
        <caption>{ariaLabel}</caption>
        <thead>
          <tr>
            <th scope="col">{timeLabel}</th>
            {series.map((item) => (
              <th key={item.dataKey} scope="col">
                {item.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {accessibleRows.map((point) => (
            <tr key={String(point[timeKey])}>
              <td>{formatTooltipLabel(String(point[timeKey]))}</td>
              {series.map((item) => (
                <td key={item.dataKey}>{formatFiniteChartValue(point[item.dataKey], formatValue)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </figure>
  )
})
