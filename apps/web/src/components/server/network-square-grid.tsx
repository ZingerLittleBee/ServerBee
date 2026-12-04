import { Tooltip as TooltipPrimitive } from '@base-ui/react/tooltip'
import { type CSSProperties, memo, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  type CombinedSeverity,
  getLatencyStatus,
  getLossSeverity,
  getSeverityMarkerColor,
  isLatencyFailure
} from '@/lib/network-latency-constants'
import { NetworkTargetBreakdown } from './network-target-breakdown'
import type { ServerCardMetricPoint } from './server-card-network-data'

const MARKER_WIDTH = 5
const MARKER_HEIGHT = 18
const MARKER_GAP = 3

const MARKER_STYLES: Record<CombinedSeverity, CSSProperties> = {
  failed: {
    backgroundColor: getSeverityMarkerColor('failed'),
    height: `${MARKER_HEIGHT}px`,
    width: `${MARKER_WIDTH}px`
  },
  healthy: {
    backgroundColor: getSeverityMarkerColor('healthy'),
    height: `${MARKER_HEIGHT}px`,
    width: `${MARKER_WIDTH}px`
  },
  severe: {
    backgroundColor: getSeverityMarkerColor('severe'),
    height: `${MARKER_HEIGHT}px`,
    width: `${MARKER_WIDTH}px`
  },
  unknown: {
    backgroundColor: getSeverityMarkerColor('unknown'),
    height: `${MARKER_HEIGHT}px`,
    width: `${MARKER_WIDTH}px`
  },
  warning: {
    backgroundColor: getSeverityMarkerColor('warning'),
    height: `${MARKER_HEIGHT}px`,
    width: `${MARKER_WIDTH}px`
  }
}

const GRID_STYLE: CSSProperties = { gap: `${MARKER_GAP}px` }

const TOOLTIP_POPUP_CLASS =
  'data-[side=bottom]:slide-in-from-top-2 data-[side=inline-end]:slide-in-from-left-2 data-[side=inline-start]:slide-in-from-right-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=delayed-open]:fade-in-0 data-[state=delayed-open]:zoom-in-95 data-open:fade-in-0 data-open:zoom-in-95 data-closed:fade-out-0 data-closed:zoom-out-95 z-50 grid w-fit min-w-48 max-w-xs origin-(--transform-origin) items-center gap-1.5 rounded-md border bg-popover px-3 py-1.5 text-popover-foreground text-xs shadow-md has-data-[slot=kbd]:pr-1.5 data-[state=delayed-open]:animate-in data-closed:animate-out data-open:animate-in **:data-[slot=kbd]:relative **:data-[slot=kbd]:isolate **:data-[slot=kbd]:z-50 **:data-[slot=kbd]:rounded-sm'

const TOOLTIP_ARROW_CLASS =
  'z-50 size-2.5 translate-y-[calc(-50%-2px)] rotate-45 rounded-[2px] border-r border-b bg-popover fill-popover data-[side=bottom]:top-1 data-[side=inline-end]:top-1/2! data-[side=inline-start]:top-1/2! data-[side=left]:top-1/2! data-[side=right]:top-1/2! data-[side=inline-start]:-right-1 data-[side=left]:-right-1 data-[side=top]:-bottom-2.5 data-[side=inline-end]:-left-1 data-[side=right]:-left-1 data-[side=inline-end]:-translate-y-1/2 data-[side=inline-start]:-translate-y-1/2 data-[side=left]:-translate-y-1/2 data-[side=right]:-translate-y-1/2'

interface NetworkSquareGridProps {
  kind: 'latency' | 'loss'
  points: readonly ServerCardMetricPoint[]
  tooltips?: boolean
}

interface ActiveMarker {
  anchor: HTMLDivElement
  index: number
}

function averageLossRatio(point: ServerCardMetricPoint): number | null {
  if (point.targets.length === 0) {
    return null
  }
  return point.targets.reduce((sum, target) => sum + target.lossRatio, 0) / point.targets.length
}

function getPointSeverity(point: ServerCardMetricPoint, kind: 'latency' | 'loss'): CombinedSeverity {
  if (kind === 'latency') {
    return getLatencyStatus({ latencyMs: point.value, failed: isLatencyFailure(averageLossRatio(point)) })
  }
  return getLossSeverity(point.value)
}

function formatSummaryValue(point: ServerCardMetricPoint | undefined, kind: 'latency' | 'loss'): string {
  if (point?.value == null) {
    return '-'
  }
  return kind === 'latency' ? `${point.value.toFixed(0)}ms` : `${(point.value * 100).toFixed(1)}%`
}

function formatTooltipLabel(point: ServerCardMetricPoint, t: (key: string) => string): string {
  const parsed = Date.parse(point.timestamp)
  if (Number.isNaN(parsed)) {
    return t('current_targets')
  }
  return new Date(parsed).toLocaleTimeString([], {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false
  })
}

function PointTooltip({ point, t }: { point: ServerCardMetricPoint; t: (key: string) => string }) {
  if (point.targets.length === 0) {
    return null
  }
  return (
    <>
      <div className="font-medium">{formatTooltipLabel(point, t)}</div>
      <NetworkTargetBreakdown targets={point.targets} />
    </>
  )
}

function findMarkerAnchor(target: EventTarget | null): ActiveMarker | null {
  if (!(target instanceof HTMLElement)) {
    return null
  }
  const el = target.closest<HTMLDivElement>('[data-marker-index]')
  if (!el) {
    return null
  }
  const index = Number(el.dataset.markerIndex)
  if (Number.isNaN(index)) {
    return null
  }
  return { anchor: el, index }
}

function resolveNextActiveMarker(prev: ActiveMarker | null, target: EventTarget | null): ActiveMarker | null {
  const next = findMarkerAnchor(target)
  if (next === null) {
    return null
  }
  if (prev?.index === next.index && prev.anchor === next.anchor) {
    return prev
  }
  return next
}

export const NetworkSquareGrid = memo(function NetworkSquareGrid({
  points,
  kind,
  tooltips = true
}: NetworkSquareGridProps) {
  const { t } = useTranslation(['servers'])
  const gridRef = useRef<HTMLDivElement>(null)
  const [active, setActive] = useState<ActiveMarker | null>(null)

  const { summary, visible } = useMemo(() => {
    const reversed = points.toReversed()
    const severityCounts: Record<Exclude<CombinedSeverity, 'healthy'>, number> = {
      warning: 0,
      severe: 0,
      failed: 0,
      unknown: 0
    }
    const items = reversed.map((point) => {
      const severity = getPointSeverity(point, kind)
      if (severity !== 'healthy') {
        severityCounts[severity] += 1
      }
      return { point, severity }
    })
    const text = t(kind === 'latency' ? 'card_latency_history_summary' : 'card_loss_history_summary', {
      abnormal: severityCounts.warning + severityCounts.severe + severityCounts.failed,
      failed: severityCounts.failed,
      latest: formatSummaryValue(points.at(-1), kind),
      samples: points.length,
      severe: severityCounts.severe,
      unknown: severityCounts.unknown,
      warning: severityCounts.warning
    })
    return { summary: text, visible: items }
  }, [points, kind, t])

  useEffect(() => {
    if (!tooltips) {
      setActive(null)
      return
    }
    const node = gridRef.current
    if (!node) {
      return
    }
    const handleActivate = (event: Event) => {
      setActive((prev) => resolveNextActiveMarker(prev, event.target))
    }
    const handleLeave = () => {
      setActive(null)
    }
    node.addEventListener('pointermove', handleActivate)
    node.addEventListener('pointerleave', handleLeave)
    node.addEventListener('focusin', handleActivate)
    node.addEventListener('focusout', handleLeave)
    return () => {
      node.removeEventListener('pointermove', handleActivate)
      node.removeEventListener('pointerleave', handleLeave)
      node.removeEventListener('focusin', handleActivate)
      node.removeEventListener('focusout', handleLeave)
    }
  }, [tooltips])

  const activePoint = tooltips && active !== null ? visible[active.index]?.point : undefined
  const showTooltip = Boolean(active && activePoint && activePoint.targets.length > 0)

  return (
    <>
      <div
        aria-label={summary}
        className="flex h-[18px] w-full flex-row-reverse overflow-hidden"
        ref={gridRef}
        role="img"
        style={GRID_STYLE}
      >
        {visible.map(({ point, severity }, index) => {
          const hasTooltip = tooltips && point.targets.length > 0
          return (
            <div
              className="flex-none rounded-[1px]"
              data-marker-index={hasTooltip ? index : undefined}
              data-severity={severity}
              data-slot={hasTooltip ? 'tooltip-trigger' : undefined}
              data-testid="square"
              key={point.timestamp}
              style={MARKER_STYLES[severity]}
            />
          )
        })}
      </div>
      {showTooltip && active && activePoint && (
        <TooltipPrimitive.Root data-slot="tooltip" open>
          <TooltipPrimitive.Portal>
            <TooltipPrimitive.Positioner
              align="center"
              alignOffset={0}
              anchor={active.anchor}
              className="isolate z-50"
              side="top"
              sideOffset={4}
            >
              <TooltipPrimitive.Popup className={TOOLTIP_POPUP_CLASS} data-slot="tooltip-content">
                <PointTooltip point={activePoint} t={t} />
                <TooltipPrimitive.Arrow className={TOOLTIP_ARROW_CLASS} />
              </TooltipPrimitive.Popup>
            </TooltipPrimitive.Positioner>
          </TooltipPrimitive.Portal>
        </TooltipPrimitive.Root>
      )}
    </>
  )
})
