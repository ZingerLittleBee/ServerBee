import { useQuery } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { PageBody } from '@/components/layout/page-body'
import { AddServerDialog, type AddServerPrefill } from '@/components/server/add-server-dialog'
import { TailscaleSshDeployDialog } from '@/components/server/tailscale-ssh-deploy-dialog'
import { Button } from '@/components/ui/button'
import { useAuth } from '@/hooks/use-auth'
import { api } from '@/lib/api-client'
import type {
  LocalTailscaleStatusResponse,
  TailnetDeviceItem,
  TailnetOverviewResponse,
  TailscaleAdminConfigResponse
} from '@/lib/api-schema'
import { sanitizeTailscaleTags } from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'
import { TailscaleConfigSection } from './tailscale-config-section'
import { TailscaleDevicesSection } from './tailscale-devices-section'
import {
  TailscaleHttpsCompanionCard,
  TailscaleLocalSection,
  TailscaleSshDeploySettingsCard
} from './tailscale-local-section'

export const Route = createFileRoute('/_authed/settings/tailscale')({
  component: TailscaleSettingsPage
})

export function TailscaleSettingsPage() {
  const { t } = useTranslation('tailscale')
  const { user } = useAuth()
  const isAdmin = user?.role === 'admin'
  const [loginPolling, setLoginPolling] = useState(false)
  const [dialogOpen, setDialogOpen] = useState(false)
  const [dialogTab, setDialogTab] = useState<'baremetal' | 'manual' | 'tailscale' | undefined>(undefined)
  const [dialogPrefill, setDialogPrefill] = useState<AddServerPrefill | null>(null)
  const [sshDeployDevice, setSshDeployDevice] = useState<TailnetDeviceItem | null>(null)

  const { data: config, isLoading: configLoading } = useQuery<TailscaleAdminConfigResponse>({
    queryKey: ['tailscale', 'config'],
    queryFn: () => api.get<TailscaleAdminConfigResponse>('/api/tailscale/config'),
    enabled: isAdmin,
    staleTime: 30_000
  })

  const {
    data: localStatus,
    isLoading: localStatusLoading,
    isFetching: localStatusFetching,
    refetch: refetchLocalStatus
  } = useQuery<LocalTailscaleStatusResponse>({
    queryKey: ['tailscale', 'local-status'],
    queryFn: () => api.get<LocalTailscaleStatusResponse>('/api/tailscale/local/status'),
    staleTime: 15_000,
    refetchInterval: loginPolling ? 2000 : false
  })

  const {
    data: overview,
    isLoading: overviewLoading,
    isFetching: overviewFetching,
    refetch: refetchOverview
  } = useQuery<TailnetOverviewResponse>({
    queryKey: ['tailscale', 'overview'],
    queryFn: () => api.get<TailnetOverviewResponse>('/api/tailscale/overview'),
    staleTime: 30_000
  })

  const handleRefreshAll = () => {
    refetchLocalStatus().catch(() => undefined)
    refetchOverview().catch(() => undefined)
  }

  const handleOpenDiscovery = () => {
    setDialogPrefill(null)
    setDialogTab('tailscale')
    setDialogOpen(true)
  }

  const handleAddDevice = (device: TailnetDeviceItem) => {
    const tailnetUrl = overview?.server_tailnet_url || localStatus?.server_tailnet_url || ''
    setDialogPrefill({
      name: device.hostname || device.name,
      tags: sanitizeTailscaleTags(device.tags),
      useTailnetUrl: Boolean(tailnetUrl)
    })
    setDialogTab('manual')
    setDialogOpen(true)
  }

  const handleCloseDialog = () => {
    setDialogOpen(false)
    setDialogPrefill(null)
    setDialogTab(undefined)
  }

  const isRefreshing = overviewFetching || localStatusFetching
  const localConnected = Boolean(localStatus?.socket_detected && localStatus.backend_state === 'Running')
  const collapseControlPlane = localConnected && !config?.enabled
  const sshDeployEnabled = Boolean(
    config?.ssh_deploy_enabled ?? localStatus?.ssh_deploy_enabled ?? overview?.ssh_deploy_enabled
  )
  const sshDefaultUser = config?.ssh_default_user || 'root'

  return (
    <PageBody>
      <div className="w-full min-w-0 max-w-[calc(100vw-1.5rem)] space-y-6 sm:max-w-full">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <p className="min-w-0 text-muted-foreground text-sm">{t('settings.subtitle')}</p>
          <Button
            disabled={isRefreshing}
            onClick={handleRefreshAll}
            size="sm"
            type="button"
            variant="outline"
          >
            <RefreshCw aria-hidden="true" className={cn('mr-1.5 size-4', isRefreshing && 'animate-spin')} />
            {t('refresh')}
          </Button>
        </div>

        <TailscaleLocalSection
          config={config}
          isAdmin={isAdmin}
          isConfigLoading={configLoading}
          isLoading={localStatusLoading}
          localStatus={localStatus}
          onLoginPollingChange={setLoginPolling}
          onOpenDiscovery={handleOpenDiscovery}
          overview={overview}
        />

        <TailscaleHttpsCompanionCard
          isAdmin={isAdmin}
          isLoading={localStatusLoading}
          localStatus={localStatus}
          overview={overview}
        />

        {isAdmin && (
          <TailscaleSshDeploySettingsCard
            config={config}
            isLoading={configLoading}
            localConnected={localConnected}
          />
        )}

        {isAdmin && (
          <TailscaleConfigSection
            config={config}
            defaultCollapsed={collapseControlPlane}
            isLoading={configLoading}
          />
        )}

        <TailscaleDevicesSection
          isAdmin={isAdmin}
          isLoading={overviewLoading}
          onAddDevice={handleAddDevice}
          onReviewKnock={handleOpenDiscovery}
          onSshDeploy={(device) => setSshDeployDevice(device)}
          overview={overview}
          sshDeployEnabled={sshDeployEnabled}
        />

        {isAdmin && (
          <AddServerDialog
            initialPrefill={dialogPrefill}
            initialTab={dialogTab}
            onClose={handleCloseDialog}
            open={dialogOpen}
          />
        )}

        {isAdmin && (
          <TailscaleSshDeployDialog
            defaultSshUser={sshDefaultUser}
            device={sshDeployDevice}
            onClose={() => setSshDeployDevice(null)}
            open={Boolean(sshDeployDevice)}
          />
        )}
      </div>
    </PageBody>
  )
}
