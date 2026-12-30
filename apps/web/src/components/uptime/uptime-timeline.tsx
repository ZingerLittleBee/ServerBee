import { Tooltip as TooltipPrimitive } from '@base-ui/react/tooltip'
import {
  type CSSProperties,
  type KeyboardEvent,
  memo,
  type PointerEvent,
  useCallback,
  useMemo,
  useRef,
  useState
} from 'react'
import { useTranslation } from 'react-i18next'
import { TooltipContent } from '@/components/charts/tooltip/tooltip-content'
import type { UptimeDailyEntry } from '@/lib/api-schema'
import { cn } from '@/lib/utils'
import { computeUptimeColor, formatUptimeTooltip, type UptimeColor } from '@/lib/widget-helpers'
import { SEGMENT_COLOR_VALUE_MAP, STATUS_HISTORY_COLOR_VALUE_MAP } from './uptime-timeline-colors'

export type UptimeTimelineAppearance = 'default' | 'status-history'

export interface UptimeTimelineProps {
  appearance?: UptimeTimelineAppearance
  days: UptimeDailyEntry[]
  height?: number
  rangeDays: number
  redThreshold?: number
  /** Rounded, more widely spaced day cells (dashboard widget style). Default: false */
  rounded?: boolean
  showLabels?: boolean
  showLegend?: boolean
  yellowThreshold?: number
}

const STATUS_ORDER: UptimeColor[] = ['green', 'yellow', 'red', 'gray']

const LEGEND_LABEL_KEYS: Record<UptimeColor, string> = {
  green: 'uptime_operational',
  yellow: 'uptime_degraded',
  red: 'uptime_down',
  gray: 'uptime_no_data'
}

const SEGMENT_BAR_STYLES: Record<UptimeColor, CSSProperties> = {
  green: { backgroundColor: SEGMENT_COLOR_VALUE_MAP.green },
  yellow: { backgroundColor: SEGMENT_COLOR_VALUE_MAP.yellow },
  red: { backgroundColor: SEGMENT_COLOR_VALUE_MAP.red },
  gray: { backgroundColor: SEGMENT_COLOR_VALUE_MAP.gray }
}

const STATUS_HISTORY_BAR_STYLES: Record<UptimeColor, CSSProperties> = {
  green: { backgroundColor: STATUS_HISTORY_COLOR_VALUE_MAP.green },
  yellow: { backgroundColor: STATUS_HISTORY_COLOR_VALUE_MAP.yellow },
  red: { backgroundColor: STATUS_HISTORY_COLOR_VALUE_MAP.red },
  gray: { backgroundColor: STATUS_HISTORY_COLOR_VALUE_MAP.gray }
}

const TOOLTIP_POPUP_CLASS =
  'pointer-events-none min-w-[140px] overflow-hidden rounded-lg bg-chart-tooltip-background text-chart-tooltip-foreground shadow-lg backdrop-blur-md'

interface TimelineRow {
  entry: UptimeDailyEntry
  label: string
  status: UptimeColor
}

interface ActiveDay {
  anchor: HTMLElement
  index: number
}

function buildRows(
  days: UptimeDailyEntry[],
  rangeDays: number,
  yellowThreshold: number,
  redThreshold: number
): TimelineRow[] {
  const slice = days.slice(-rangeDays)
  const padCount = Math.max(0, rangeDays - slice.length)
  const rows: TimelineRow[] = new Array(padCount + slice.length)

  for (let i = 0; i < padCount; i += 1) {
    rows[i] = {
      entry: {
        date: '',
        online_minutes: 0,
        total_minutes: 0,
        downtime_incidents: 0
      },
      label: `pad-${i.toString()}`,
      status: 'gray'
    }
  }

  for (let i = 0; i < slice.length; i += 1) {
    const entry = slice[i]
    const index = padCount + i
    const status = computeUptimeColor(entry.online_minutes, entry.total_minutes, yellowThreshold, redThreshold)
    rows[index] = {
      entry,
      label: entry.date || `pad-${index.toString()}`,
      status
    }
  }

  return rows
}

function resolveDayIndexFromPointer(
  target: EventTarget | null,
  strip: HTMLDivElement | null,
  clientX: number,
  count: number
): number | null {
  if (count <= 0) {
    return null
  }
  if (target instanceof HTMLElement) {
    const cell = target.closest<HTMLElement>('[data-day-index]')
    if (cell && (!strip || strip.contains(cell))) {
      const idx = Number(cell.dataset.dayIndex)
      if (!Number.isNaN(idx) && idx >= 0 && idx < count) {
        return idx
      }
    }
  }
  if (!strip) {
    return null
  }
  const rect = strip.getBoundingClientRect()
  if (rect.width <= 0) {
    return null
  }
  const ratio = (clientX - rect.left) / rect.width
  const clamped = Math.min(count - 1, Math.max(0, Math.floor(ratio * count)))
  return clamped
}

export const UptimeTimeline = memo(function UptimeTimeline({
  appearance = 'default',
  days,
  rangeDays,
  yellowThreshold = 100,
  redThreshold = 95,
  rounded = false,
  showLabels = false,
  showLegend = false,
  height = 28
}: UptimeTimelineProps) {
  const { t } = useTranslation('status')
  const stripRef = useRef<HTMLDivElement>(null)
  const [active, setActive] = useState<ActiveDay | null>(null)

  const rows = useMemo(
    () => buildRows(days, rangeDays, yellowThreshold, redThreshold),
    [days, rangeDays, yellowThreshold, redThreshold]
  )

  const statusCounts = useMemo(() => {
    const counts: Record<UptimeColor, number> = { green: 0, yellow: 0, red: 0, gray: 0 }
    for (const row of rows) {
      counts[row.status] += 1
    }
    return counts
  }, [rows])

  const timelineTitle = `${t('uptime_days_ago', { count: rangeDays })} - ${t('uptime_today')}`
  const summaryDescription = `${timelineTitle}: ${t('uptime_operational')} ${statusCounts.green}, ${t('uptime_degraded')} ${statusCounts.yellow}, ${t('uptime_down')} ${statusCounts.red}, ${t('uptime_no_data')} ${statusCounts.gray}`

  const colorValueMap = appearance === 'status-history' ? STATUS_HISTORY_COLOR_VALUE_MAP : SEGMENT_COLOR_VALUE_MAP
  const barStyles = appearance === 'status-history' ? STATUS_HISTORY_BAR_STYLES : SEGMENT_BAR_STYLES
  const gapPx = rounded || appearance === 'status-history' ? 2 : 1
  const barClassName = cn('h-full min-w-px flex-1', rounded && 'rounded-[2px]')

  const activateIndex = useCallback((index: number | null) => {
    if (index === null) {
      setActive(null)
      return
    }
    const strip = stripRef.current
    const anchor = (strip?.children[index] as HTMLElement | undefined) ?? strip
    if (!anchor) {
      return
    }
    setActive((prev) => (prev?.index === index && prev.anchor === anchor ? prev : { anchor, index }))
  }, [])

  const handlePointerMove = useCallback(
    (event: PointerEvent<HTMLDivElement>) => {
      const nextIndex = resolveDayIndexFromPointer(event.target, stripRef.current, event.clientX, rows.length)
      activateIndex(nextIndex)
    },
    [activateIndex, rows.length]
  )

  const handlePointerLeave = useCallback(() => {
    setActive(null)
  }, [])

  const handleFocus = useCallback(() => {
    if (rows.length > 0 && active === null) {
      activateIndex(rows.length - 1)
    }
  }, [activateIndex, active, rows.length])

  const handleBlur = useCallback(() => {
    setActive(null)
  }, [])

  const handleKeyDown = useCallback(
    (event: KeyboardEvent<HTMLDivElement>) => {
      if (rows.length === 0) {
        return
      }
      const current = active?.index ?? rows.length - 1
      switch (event.key) {
        case 'ArrowLeft':
          event.preventDefault()
          activateIndex(Math.max(0, current - 1))
          break
        case 'ArrowRight':
          event.preventDefault()
          activateIndex(Math.min(rows.length - 1, current + 1))
          break
        case 'Home':
          event.preventDefault()
          activateIndex(0)
          break
        case 'End':
          event.preventDefault()
          activateIndex(rows.length - 1)
          break
        case 'Escape':
          setActive(null)
          break
        default:
          break
      }
    },
    [activateIndex, active?.index, rows.length]
  )

  const activeRow = active !== null ? rows[active.index] : undefined

  return (
    <div className="w-full">
      {showLabels && (
        <div className="mb-1 flex justify-between text-muted-foreground text-xs">
          <span>{t('uptime_days_ago', { count: rangeDays })}</span>
          <span>{t('uptime_today')}</span>
        </div>
      )}

      <figure aria-label={timelineTitle} className="w-full" data-uptime-timeline="" style={{ margin: 0 }}>
        <figcaption className="sr-only">{summaryDescription}</figcaption>
        <div
          aria-label={summaryDescription}
          aria-valuemax={rows.length}
          aria-valuemin={1}
          aria-valuenow={(active?.index ?? Math.max(0, rows.length - 1)) + 1}
          aria-valuetext={
            activeRow?.entry.date ? `${activeRow.entry.date}: ${t(LEGEND_LABEL_KEYS[activeRow.status])}` : timelineTitle
          }
          className="flex w-full items-stretch focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
          data-appearance={appearance}
          data-count={rows.length}
          data-rounded={rounded ? 'true' : 'false'}
          data-testid="bklit-uptime-timeline"
          onBlur={handleBlur}
          onFocus={handleFocus}
          onKeyDown={handleKeyDown}
          onPointerLeave={handlePointerLeave}
          onPointerMove={handlePointerMove}
          ref={stripRef}
          role="slider"
          style={{ gap: gapPx, height }}
          tabIndex={0}
        >
          {rows.map((row, index) => (
            <div
              className={barClassName}
              data-day-index={index}
              data-status={row.status}
              key={row.label}
              style={barStyles[row.status]}
            />
          ))}
        </div>

        {active && activeRow && (
          <TooltipPrimitive.Root data-slot="tooltip" open>
            <TooltipPrimitive.Portal>
              <TooltipPrimitive.Positioner
                align="center"
                alignOffset={0}
                anchor={active.anchor}
                className="pointer-events-none isolate z-50"
                side="top"
                sideOffset={6}
              >
                <TooltipPrimitive.Popup className={TOOLTIP_POPUP_CLASS} data-slot="uptime-timeline-tooltip">
                  {activeRow.entry.date ? (
                    (() => {
                      const tooltip = formatUptimeTooltip(activeRow.entry)
                      return (
                        <TooltipContent
                          rows={[
                            {
                              color: colorValueMap[activeRow.status],
                              label: t(LEGEND_LABEL_KEYS[activeRow.status]),
                              value: tooltip.percentage
                            }
                          ]}
                          title={tooltip.date}
                        >
                          <p className="text-chart-tooltip-muted text-xs">
                            {tooltip.duration} &middot; {tooltip.incidents}
                          </p>
                        </TooltipContent>
                      )
                    })()
                  ) : (
                    <TooltipContent rows={[]} title={t('uptime_no_data')} />
                  )}
                </TooltipPrimitive.Popup>
              </TooltipPrimitive.Positioner>
            </TooltipPrimitive.Portal>
          </TooltipPrimitive.Root>
        )}
      </figure>

      {showLegend && (
        <div className="mt-2 flex gap-4 text-muted-foreground text-xs">
          {STATUS_ORDER.map((status) => (
            <span className="flex items-center gap-1" key={status}>
              <span
                className="inline-block size-2.5 rounded-[2px]"
                style={{ backgroundColor: colorValueMap[status] }}
              />
              {t(LEGEND_LABEL_KEYS[status])}
            </span>
          ))}
        </div>
      )}
    </div>
  )
})
