import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Download } from 'lucide-react'
import { memo, useCallback, useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { ChartStatFlow } from '@/components/charts/chart-stat-flow'
import { ChoroplethChart } from '@/components/charts/choropleth/choropleth-chart'
import {
  type ChoroplethFeature,
  ChoroplethInteractionShell,
  useChoroplethInteraction
} from '@/components/charts/choropleth/choropleth-context'
import { ChoroplethFeature as ChoroplethFeatureComponent } from '@/components/charts/choropleth/choropleth-feature'
import { ChoroplethTooltip } from '@/components/charts/choropleth/choropleth-tooltip'
import { DashboardCard } from '@/components/dashboard/dashboard-card'
import { WIDGET_PADDING_CLASS_NAME, WidgetHeader } from '@/components/dashboard/widget-chrome'
import { Button } from '@/components/ui/button'
import { useAuth } from '@/hooks/use-auth'
import { api } from '@/lib/api-client'
import type { ServerMetrics } from '@/lib/server-catalog'
import { alpha3ToAlpha2, buildCountryServerGroups, type CountryServerGroup, countryServerFill } from '@/lib/server-geo'
import { useWorldDataStandalone } from '@/lib/use-world-data'
import { cn, countryCodeToName } from '@/lib/utils'
import { filterByIds } from '@/lib/widget-helpers'
import type { ServerMapConfig } from '@/lib/widget-types'

interface ServerMapWidgetProps {
  config: ServerMapConfig
  servers: ServerMetrics[]
}

const ServerMapHeaderStat = memo(function ServerMapHeaderStat({
  countryGroups,
  language,
  totalLabel,
  totalLocated
}: {
  countryGroups: Map<string, CountryServerGroup>
  language: string
  totalLabel: string
  totalLocated: number
}) {
  const { tooltipData } = useChoroplethInteraction()
  const feature = tooltipData?.feature

  let displayValue = totalLocated
  let displayLabel = totalLabel
  if (feature) {
    const alpha3 = feature.id == null ? '' : String(feature.id)
    const fallback = (feature.properties?.name as string | undefined) ?? alpha3
    const alpha2 = alpha3ToAlpha2(alpha3)
    const localized = alpha2 ? countryCodeToName(alpha2, language) : ''
    displayValue = countryGroups.get(alpha3)?.count ?? 0
    displayLabel = localized || fallback
  }

  return (
    <div className="flex shrink-0 flex-col items-end text-right">
      <ChartStatFlow
        label={displayLabel}
        labelClassName="max-w-36 truncate text-muted-foreground text-xs"
        value={displayValue}
        valueClassName="font-semibold text-2xl leading-none tracking-[-0.04em]"
      />
    </div>
  )
})

export function ServerMapWidget({ config, servers }: ServerMapWidgetProps) {
  const { t, i18n } = useTranslation('dashboard')
  const { user } = useAuth()
  const isAdmin = user?.role === 'admin'
  const queryClient = useQueryClient()

  const { worldData, isLoading } = useWorldDataStandalone()

  const { data: geoStatus } = useQuery<{ installed: boolean; source?: string }>({
    queryKey: ['geoip-status'],
    queryFn: () => api.get('/api/geoip/status')
  })

  const downloadMutation = useMutation({
    mutationFn: () => api.post<{ success: boolean; message: string }>('/api/geoip/download'),
    onSuccess: (data) => {
      if (data.success) {
        toast.success(data.message)
        queryClient.invalidateQueries({ queryKey: ['geoip-status'] })
      } else {
        toast.error(data.message)
      }
    },
    onError: (err) => {
      toast.error(err instanceof Error ? err.message : t('states.download_failed'))
    }
  })

  const filteredServers = useMemo(
    () => filterByIds(servers, config.server_ids, (s) => s.id),
    [servers, config.server_ids]
  )

  const countryGroups = useMemo(() => buildCountryServerGroups(filteredServers), [filteredServers])

  const maxCount = useMemo(() => {
    return Math.max(1, ...Array.from(countryGroups.values()).map((g) => g.count))
  }, [countryGroups])

  const totalLocated = useMemo(() => {
    let total = 0
    for (const group of countryGroups.values()) {
      total += group.count
    }
    return total
  }, [countryGroups])

  const getFeatureColor = useCallback(
    (feature: ChoroplethFeature) => {
      const alpha3 = feature.id == null ? '' : String(feature.id)
      return countryServerFill(countryGroups.get(alpha3)?.count, maxCount)
    },
    [countryGroups, maxCount]
  )

  const renderTooltipContent = useCallback(
    ({ feature }: { feature: ChoroplethFeature }) => {
      const alpha3 = feature.id == null ? '' : String(feature.id)
      const group = countryGroups.get(alpha3)
      const alpha2 = alpha3ToAlpha2(alpha3)
      const localized = alpha2 ? countryCodeToName(alpha2, i18n.language) : ''
      const name = localized || ((feature.properties?.name as string | undefined) ?? alpha3)
      const markerColor = countryServerFill(group?.count, maxCount)
      return (
        <div className={cn('max-w-64 px-3 py-2.5', group && 'min-w-48')}>
          <div className="flex items-start justify-between gap-4">
            <div className="min-w-0 font-medium text-chart-tooltip-foreground text-sm leading-5">{name}</div>
            {group && (
              <div className="shrink-0 whitespace-nowrap text-chart-tooltip-muted text-xs tabular-nums leading-5">
                {t('widgets.serverMap.serverCount', { count: group.count })}
              </div>
            )}
          </div>
          {group && (
            <ul className="mt-2 grid gap-1">
              {group.serverNames.map((serverName, index) => (
                <li className="flex min-w-0 items-start gap-2" key={`${index.toString()}-${serverName}`}>
                  <span
                    aria-hidden="true"
                    className="mt-[5px] size-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: markerColor }}
                  />
                  <span className="min-w-0 break-words text-chart-tooltip-muted text-xs leading-4">{serverName}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )
    },
    [countryGroups, i18n.language, maxCount, t]
  )

  return (
    <DashboardCard className={cn('flex h-full flex-col gap-2 bg-card', WIDGET_PADDING_CLASS_NAME)}>
      <ChoroplethInteractionShell>
        <div className="flex items-start justify-between gap-3">
          <WidgetHeader title={t('widgets.serverMap.title')} />
          <ServerMapHeaderStat
            countryGroups={countryGroups}
            language={i18n.language}
            totalLabel={t('widgets.serverMap.total')}
            totalLocated={totalLocated}
          />
        </div>

        <div className="flex min-h-0 flex-1 items-center overflow-hidden">
          {isLoading || !worldData ? (
            <div className="flex h-full w-full items-center justify-center text-muted-foreground text-xs">
              {isLoading ? t('states.loading') : t('widgets.serverMap.empty.mapUnavailable')}
            </div>
          ) : (
            <ChoroplethChart aspectRatio="2 / 1" className="max-h-full w-full" data={worldData}>
              <ChoroplethFeatureComponent getFeatureColor={getFeatureColor} />
              <ChoroplethTooltip content={renderTooltipContent} />
            </ChoroplethChart>
          )}
        </div>
      </ChoroplethInteractionShell>

      {countryGroups.size === 0 &&
        (geoStatus?.installed === false ? (
          <div className="space-y-2 py-2 text-center">
            <p className="text-muted-foreground text-xs">{t('widgets.serverMap.empty.noGeoIP')}</p>
            {isAdmin && (
              <Button
                disabled={downloadMutation.isPending}
                onClick={() => downloadMutation.mutate()}
                size="sm"
                variant="outline"
              >
                <Download className="mr-1 size-3.5" />
                {downloadMutation.isPending ? t('states.downloading') : t('widgets.serverMap.actions.downloadGeoIP')}
              </Button>
            )}
          </div>
        ) : (
          <p className="py-2 text-center text-muted-foreground text-xs">
            {t('widgets.serverMap.empty.noLocationData')}
          </p>
        ))}
    </DashboardCard>
  )
}
