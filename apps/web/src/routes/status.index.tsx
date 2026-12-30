import { useQuery } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { StatusOverviewGridSkeleton, StatusOverviewListSkeleton } from '@/components/boneyard/page-skeletons'
import { LayoutToggle } from '@/components/status/layout-toggle'
import { ServerSummaryCard } from '@/components/status/server-summary-card'
import { ServerSummaryRow } from '@/components/status/server-summary-row'
import { Table, TableBody, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { usePublicStatusConfig } from '@/hooks/use-public-status'
import { useStatusLayout } from '@/hooks/use-status-layout'
import { api } from '@/lib/api-client'
import type { PublicServerSummary, PublicStatusConfig } from '@/lib/api-schema'

export const Route = createFileRoute('/status/')({
  component: PublicStatusIndex
})

const DEFAULT_THRESHOLDS: Pick<PublicStatusConfig, 'uptime_red_threshold' | 'uptime_yellow_threshold'> = {
  uptime_red_threshold: 95,
  uptime_yellow_threshold: 100
}

/** Matches ServerSummaryRow's fixed `h-[72px]` height. */
const STATUS_ROW_HEIGHT = 72
const VIRTUALIZE_ROW_THRESHOLD = 30
const ROW_OVERSCAN = 6
const DEFAULT_VIEWPORT_HEIGHT = 900
const GRID_REVEAL_STEP = 50

function computeInitialWindow(total: number): { end: number; start: number } {
  if (total <= VIRTUALIZE_ROW_THRESHOLD) {
    return { start: 0, end: total }
  }
  const viewportHeight =
    typeof window !== 'undefined' && window.innerHeight > 0 ? window.innerHeight : DEFAULT_VIEWPORT_HEIGHT
  const visibleRows = Math.ceil(viewportHeight / STATUS_ROW_HEIGHT) + ROW_OVERSCAN
  return { start: 0, end: Math.min(total, visibleRows) }
}

function findScrollAncestors(el: HTMLElement): HTMLElement[] {
  const ancestors: HTMLElement[] = []
  let node = el.parentElement
  while (node && node !== document.documentElement) {
    if (node.dataset.slot === 'scroll-area-viewport') {
      ancestors.push(node)
    } else {
      const overflowY = window.getComputedStyle(node).overflowY
      if (overflowY === 'auto' || overflowY === 'scroll' || overflowY === 'overlay') {
        ancestors.push(node)
      }
    }
    node = node.parentElement
  }
  return ancestors
}

function VirtualizedStatusTableBody({
  clickable,
  servers,
  thresholds
}: {
  clickable: boolean
  servers: PublicServerSummary[]
  thresholds: Pick<PublicStatusConfig, 'uptime_red_threshold' | 'uptime_yellow_threshold'>
}) {
  const bodyRef = useRef<HTMLTableSectionElement>(null)
  const shouldVirtualize = servers.length > VIRTUALIZE_ROW_THRESHOLD
  const [windowRange, setWindowRange] = useState(() => computeInitialWindow(servers.length))

  useEffect(() => {
    if (!shouldVirtualize) {
      setWindowRange((prev) =>
        prev.start === 0 && prev.end === servers.length ? prev : { start: 0, end: servers.length }
      )
      return
    }

    const tbody = bodyRef.current
    if (!tbody) {
      return
    }

    let rafId: number | null = null
    const updateRange = () => {
      rafId = null
      const currentBody = bodyRef.current
      if (!currentBody) {
        return
      }
      const rect = currentBody.getBoundingClientRect()
      const viewportHeight = window.innerHeight > 0 ? window.innerHeight : DEFAULT_VIEWPORT_HEIGHT
      const visibleTop = Math.max(0, -rect.top)
      const visibleBottom = Math.max(0, viewportHeight - rect.top)
      const nextStart = Math.max(0, Math.floor(visibleTop / STATUS_ROW_HEIGHT) - ROW_OVERSCAN)
      const nextEnd = Math.min(servers.length, Math.ceil(visibleBottom / STATUS_ROW_HEIGHT) + ROW_OVERSCAN)
      setWindowRange((prev) =>
        prev.start === nextStart && prev.end === nextEnd ? prev : { start: nextStart, end: nextEnd }
      )
    }

    const scheduleUpdate = () => {
      if (rafId === null) {
        rafId = requestAnimationFrame(updateRange)
      }
    }

    const scrollAncestors = findScrollAncestors(tbody)
    updateRange()
    for (const ancestor of scrollAncestors) {
      ancestor.addEventListener('scroll', scheduleUpdate, { passive: true })
    }
    window.addEventListener('scroll', scheduleUpdate, { passive: true })
    window.addEventListener('resize', scheduleUpdate, { passive: true })
    return () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId)
      }
      for (const ancestor of scrollAncestors) {
        ancestor.removeEventListener('scroll', scheduleUpdate)
      }
      window.removeEventListener('scroll', scheduleUpdate)
      window.removeEventListener('resize', scheduleUpdate)
    }
  }, [servers.length, shouldVirtualize])

  if (!shouldVirtualize) {
    return (
      <TableBody ref={bodyRef}>
        {servers.map((s) => (
          <ServerSummaryRow clickable={clickable} key={s.id} server={s} thresholds={thresholds} />
        ))}
      </TableBody>
    )
  }

  const start = Math.min(windowRange.start, servers.length)
  const end = Math.min(Math.max(windowRange.end, start), servers.length)
  const topSpacerHeight = start * STATUS_ROW_HEIGHT
  const bottomSpacerHeight = (servers.length - end) * STATUS_ROW_HEIGHT
  const visibleServers = servers.slice(start, end)

  return (
    <TableBody ref={bodyRef}>
      {topSpacerHeight > 0 && (
        <tr data-slot="status-virtual-spacer">
          <td colSpan={6} style={{ border: 0, height: topSpacerHeight, padding: 0 }} />
        </tr>
      )}
      {visibleServers.map((s) => (
        <ServerSummaryRow clickable={clickable} key={s.id} server={s} thresholds={thresholds} />
      ))}
      {bottomSpacerHeight > 0 && (
        <tr data-slot="status-virtual-spacer">
          <td colSpan={6} style={{ border: 0, height: bottomSpacerHeight, padding: 0 }} />
        </tr>
      )}
    </TableBody>
  )
}

function StatusServerGrid({ clickable, servers }: { clickable: boolean; servers: PublicServerSummary[] }) {
  const [visibleCount, setVisibleCount] = useState(GRID_REVEAL_STEP)
  const sentinelRef = useRef<HTMLDivElement>(null)
  const shouldWindow = servers.length > GRID_REVEAL_STEP
  const clampedCount = shouldWindow ? Math.min(visibleCount, servers.length) : servers.length
  const hasMore = shouldWindow && clampedCount < servers.length

  useEffect(() => {
    const el = sentinelRef.current
    if (!hasMore || el === null || clampedCount >= servers.length || typeof IntersectionObserver === 'undefined') {
      return
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisibleCount((c) => c + GRID_REVEAL_STEP)
        }
      },
      { rootMargin: '300px' }
    )
    observer.observe(el)
    return () => observer.disconnect()
  }, [clampedCount, hasMore, servers.length])

  const visibleServers = useMemo(
    () => (shouldWindow ? servers.slice(0, clampedCount) : servers),
    [clampedCount, servers, shouldWindow]
  )

  return (
    <>
      <div className="grid gap-4" style={{ gridTemplateColumns: 'repeat(auto-fill, minmax(320px, 1fr))' }}>
        {visibleServers.map((s) => (
          <div className="-m-1 p-1 [contain-intrinsic-size:auto_280px] [content-visibility:auto]" key={s.id}>
            <ServerSummaryCard clickable={clickable} server={s} />
          </div>
        ))}
      </div>
      {hasMore && <div aria-hidden="true" className="h-4" ref={sentinelRef} />}
    </>
  )
}

function PublicStatusIndex() {
  const { t } = useTranslation('status')
  const { data: config } = usePublicStatusConfig()
  const enabled = config?.enabled !== false

  const [layout, onLayoutChange] = useStatusLayout(config?.default_layout)
  const includeUptime = layout === 'list'

  const {
    data: servers,
    isLoading,
    error
  } = useQuery({
    queryKey: ['public-status', 'servers', { includeUptime }],
    queryFn: () => api.get<PublicServerSummary[]>(`/api/status?include_uptime=${includeUptime ? 'true' : 'false'}`),
    refetchInterval: 30_000,
    enabled
  })

  const thresholds = useMemo(
    () => ({
      uptime_red_threshold: config?.uptime_red_threshold ?? DEFAULT_THRESHOLDS.uptime_red_threshold,
      uptime_yellow_threshold: config?.uptime_yellow_threshold ?? DEFAULT_THRESHOLDS.uptime_yellow_threshold
    }),
    [config?.uptime_red_threshold, config?.uptime_yellow_threshold]
  )

  if (config?.enabled === false) {
    return (
      <div className="flex min-h-[300px] items-center justify-center rounded-lg border border-dashed">
        <p className="text-muted-foreground text-sm">{t('site_disabled_notice')}</p>
      </div>
    )
  }

  if (isLoading) {
    // Same effective layout the loaded page will render, so the skeleton
    // matches the incoming content instead of jumping between layouts.
    return layout === 'list' ? <StatusOverviewListSkeleton /> : <StatusOverviewGridSkeleton />
  }

  if (error || !servers) {
    return (
      <div className="flex min-h-[300px] items-center justify-center rounded-lg border border-dashed">
        <p className="text-destructive text-sm">{t('load_failed')}</p>
      </div>
    )
  }

  if (servers.length === 0) {
    return (
      <div className="flex min-h-[300px] items-center justify-center rounded-lg border border-dashed">
        <p className="text-muted-foreground text-sm">{t('no_servers')}</p>
      </div>
    )
  }

  const clickable = !!config?.show_server_detail

  return (
    <div className="space-y-6">
      <div className="flex items-center justify-end">
        <LayoutToggle onChange={onLayoutChange} value={layout} />
      </div>

      {layout === 'grid' ? (
        <StatusServerGrid clickable={clickable} servers={servers} />
      ) : (
        <div className="overflow-hidden rounded-md border">
          <Table className="min-w-[1120px]">
            <TableHeader>
              <TableRow>
                <TableHead className="min-w-[220px]">{t('nav_servers')}</TableHead>
                <TableHead className="w-[180px]">{t('cpu')}</TableHead>
                <TableHead className="w-[180px]">{t('memory')}</TableHead>
                <TableHead className="w-[184px]">{t('disk')}</TableHead>
                <TableHead className="hidden w-[184px] lg:table-cell">{t('network_in')}</TableHead>
                <TableHead className="hidden w-[220px] xl:table-cell">{t('uptime')}</TableHead>
              </TableRow>
            </TableHeader>
            <VirtualizedStatusTableBody clickable={clickable} servers={servers} thresholds={thresholds} />
          </Table>
        </div>
      )}
    </div>
  )
}
