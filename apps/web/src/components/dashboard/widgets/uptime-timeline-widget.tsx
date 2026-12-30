import { useQuery } from '@tanstack/react-query'
import { memo, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { DashboardCard } from '@/components/dashboard/dashboard-card'
import { WidgetHeader, WidgetMessage } from '@/components/dashboard/widget-chrome'
import { ScrollArea } from '@/components/ui/scroll-area'
import { UptimeTimeline } from '@/components/uptime/uptime-timeline'
import { api } from '@/lib/api-client'
import type { UptimeDailyEntry } from '@/lib/api-schema'
import type { ServerMetrics } from '@/lib/server-catalog'
import { cn } from '@/lib/utils'
import { computeAggregateUptime } from '@/lib/widget-helpers'
import type { UptimeTimelineConfig } from '@/lib/widget-types'

/** Matches the timeline's red threshold so the percentage and the cells agree. */
const DOWN_THRESHOLD = 95
const EMPTY_UPTIME_DAYS: UptimeDailyEntry[] = []
const VIRTUALIZE_THRESHOLD = 30
const ESTIMATED_ROW_HEIGHT = 58
const ROW_OVERSCAN = 6
const DEFAULT_SCROLL_VIEWPORT_HEIGHT = 400

function formatPct(pct: number | null, digits: number): string {
  return pct === null ? '\u2014' : `${pct.toFixed(digits)}%`
}

function pctClassName(pct: number | null): string {
  return pct !== null && pct < DOWN_THRESHOLD ? 'text-status-danger-text' : 'text-foreground'
}

const UptimeTimelineRow = memo(function UptimeTimelineRow({
  days,
  name,
  uptimeData
}: {
  days: number
  name: string
  uptimeData: UptimeDailyEntry[]
}) {
  const pct = useMemo(() => computeAggregateUptime(uptimeData), [uptimeData])
  return (
    <div className="pb-3.5 last:pb-0">
      <div className="mb-1.5 flex items-baseline justify-between gap-3">
        <span className="truncate font-medium text-sm">{name}</span>
        <span className={cn('shrink-0 font-semibold text-sm tabular-nums', pctClassName(pct))}>
          {formatPct(pct, 2)}
        </span>
      </div>
      <UptimeTimeline days={uptimeData} height={18} rangeDays={days} rounded />
    </div>
  )
})

function computeInitialRange(total: number): { end: number; start: number } {
  if (total <= VIRTUALIZE_THRESHOLD) {
    return { start: 0, end: total }
  }
  return {
    start: 0,
    end: Math.min(total, Math.ceil(DEFAULT_SCROLL_VIEWPORT_HEIGHT / ESTIMATED_ROW_HEIGHT) + ROW_OVERSCAN)
  }
}

interface UptimeTimelineWidgetProps {
  config: UptimeTimelineConfig
  servers: ServerMetrics[]
}

export function UptimeTimelineWidget({ config, servers }: UptimeTimelineWidgetProps) {
  const { t } = useTranslation('dashboard')
  const scrollContainerRef = useRef<HTMLDivElement>(null)
  // Empty selection means "all servers", matching the filterByIds semantics
  // used by the other server_ids widgets (server-cards, server-map, alert-list).
  const serverIds = useMemo(
    () => (config.server_ids?.length ? config.server_ids : servers.map((s) => s.id)),
    [config.server_ids, servers]
  )
  const days = config.days ?? 90
  const singleServerId = serverIds.length === 1 ? serverIds[0] : ''
  const batchIdsParam = useMemo(() => [...new Set(serverIds)].sort().join(','), [serverIds])

  const singleQuery = useQuery({
    queryKey: ['servers', singleServerId, 'uptime-daily', days],
    queryFn: () => api.get<UptimeDailyEntry[]>(`/api/servers/${singleServerId}/uptime-daily?days=${days}`),
    enabled: serverIds.length === 1,
    staleTime: 300_000
  })

  const batchQuery = useQuery({
    queryKey: ['uptime-daily', 'batch', days, batchIdsParam],
    queryFn: () => {
      const params = new URLSearchParams({ days: String(days), server_ids: batchIdsParam })
      return api.get<Record<string, UptimeDailyEntry[]>>(`/api/uptime-daily?${params.toString()}`)
    },
    enabled: serverIds.length > 1,
    staleTime: 300_000
  })

  const serverNameMap = useMemo(() => {
    const map = new Map<string, string>()
    for (const s of servers) {
      map.set(s.id, s.name)
    }
    return map
  }, [servers])

  let isLoading = false
  if (serverIds.length === 1) {
    isLoading = singleQuery.isLoading
  } else if (serverIds.length > 1) {
    isLoading = batchQuery.isLoading
  }

  const shouldVirtualize = serverIds.length > VIRTUALIZE_THRESHOLD
  const [windowRange, setWindowRange] = useState(() => computeInitialRange(serverIds.length))

  useEffect(() => {
    if (!shouldVirtualize) {
      setWindowRange((prev) =>
        prev.start === 0 && prev.end === serverIds.length ? prev : { start: 0, end: serverIds.length }
      )
      return
    }
    if (isLoading) {
      return
    }

    const container = scrollContainerRef.current
    const viewport = container?.querySelector<HTMLElement>('[data-slot="scroll-area-viewport"]')
    if (!viewport) {
      return
    }

    let rafId: number | null = null
    const updateRange = () => {
      rafId = null
      const height = viewport.clientHeight > 0 ? viewport.clientHeight : DEFAULT_SCROLL_VIEWPORT_HEIGHT
      const scrollTop = Math.max(0, viewport.scrollTop)
      const nextStart = Math.max(0, Math.floor(scrollTop / ESTIMATED_ROW_HEIGHT) - ROW_OVERSCAN)
      const nextEnd = Math.min(serverIds.length, Math.ceil((scrollTop + height) / ESTIMATED_ROW_HEIGHT) + ROW_OVERSCAN)
      setWindowRange((prev) =>
        prev.start === nextStart && prev.end === nextEnd ? prev : { start: nextStart, end: nextEnd }
      )
    }

    const scheduleUpdate = () => {
      if (rafId === null) {
        rafId = requestAnimationFrame(updateRange)
      }
    }

    updateRange()
    viewport.addEventListener('scroll', scheduleUpdate, { passive: true })
    const resizeObserver = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(scheduleUpdate) : null
    resizeObserver?.observe(viewport)
    return () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId)
      }
      viewport.removeEventListener('scroll', scheduleUpdate)
      resizeObserver?.disconnect()
    }
  }, [isLoading, serverIds.length, shouldVirtualize])

  const title = t('widgets.uptimeTimeline.title')
  const rangeLabel = t('widgets.common.range.days', { count: days })

  if (serverIds.length === 0) {
    return (
      <DashboardCard className="flex h-full bg-card">
        <WidgetMessage title={t('widgets.common.empty.noServers')} />
      </DashboardCard>
    )
  }

  if (serverIds.length === 1) {
    const uptimeData = singleQuery.data ?? EMPTY_UPTIME_DAYS
    const pct = computeAggregateUptime(uptimeData)
    const name = serverNameMap.get(serverIds[0]) ?? serverIds[0]
    return (
      <DashboardCard className="h-full bg-card">
        <div className="flex flex-col gap-3 p-5" data-measure>
          <WidgetHeader
            aside={
              <span className={cn('font-semibold text-sm tabular-nums', pctClassName(pct))}>{formatPct(pct, 2)}</span>
            }
            context={rangeLabel}
            title={name}
          />
          {isLoading ? (
            <WidgetMessage className="h-[72px]" title={t('states.loading')} />
          ) : (
            <UptimeTimeline days={uptimeData} rangeDays={days} rounded showLabels />
          )}
        </div>
      </DashboardCard>
    )
  }

  if (isLoading) {
    return (
      <DashboardCard className="flex h-full flex-col bg-card p-5">
        <WidgetHeader context={rangeLabel} title={title} />
        <WidgetMessage title={t('states.loading')} />
      </DashboardCard>
    )
  }

  const start = shouldVirtualize ? Math.min(windowRange.start, serverIds.length) : 0
  const end = shouldVirtualize ? Math.min(Math.max(windowRange.end, start), serverIds.length) : serverIds.length
  const visibleIds = shouldVirtualize ? serverIds.slice(start, end) : serverIds
  const topSpacerHeight = start * ESTIMATED_ROW_HEIGHT
  const bottomSpacerHeight = (serverIds.length - end) * ESTIMATED_ROW_HEIGHT

  return (
    <DashboardCard className="flex h-full flex-col bg-card p-5">
      <WidgetHeader context={rangeLabel} title={title} />
      <div className="mt-3 flex min-h-0 flex-1 flex-col" ref={scrollContainerRef}>
        <ScrollArea className="min-h-0 flex-1">
          {topSpacerHeight > 0 && <div aria-hidden="true" style={{ height: topSpacerHeight }} />}
          {visibleIds.map((id) => (
            <UptimeTimelineRow
              days={days}
              key={id}
              name={serverNameMap.get(id) ?? id}
              uptimeData={batchQuery.data?.[id] ?? EMPTY_UPTIME_DAYS}
            />
          ))}
          {bottomSpacerHeight > 0 && <div aria-hidden="true" style={{ height: bottomSpacerHeight }} />}
        </ScrollArea>
      </div>
    </DashboardCard>
  )
}
