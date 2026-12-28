import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import {
  AlertTriangle,
  Bell,
  CheckCircle2,
  ChevronDown,
  Clock,
  Copy,
  ExternalLink,
  Globe,
  Info,
  Loader2,
  Lock,
  LogIn,
  Network,
  QrCode,
  Radio,
  RefreshCw,
  Save,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  Terminal,
  Zap
} from 'lucide-react'
import QRCode from 'qrcode'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { buttonVariants } from '@/components/ui/button-variants'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { CollapsibleContent } from '@/components/ui/collapsible-content'
import { Collapsible } from '@/components/ui/collapsible-root'
import { CollapsibleTrigger } from '@/components/ui/collapsible-trigger'
import { Input } from '@/components/ui/input'
import { ScrollArea } from '@/components/ui/scroll-area'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { api } from '@/lib/api-client'
import type {
  ConfigureLocalTailscaleServeRequest,
  ConfigureLocalTailscaleServeResponse,
  LocalTailscaleLoginRequest,
  LocalTailscaleLoginResponse,
  LocalTailscaleStatusResponse,
  TailnetOverviewResponse,
  TailscaleAdminConfigResponse,
  TailscaleCompanionPairingResponse,
  UpdateTailscaleConfigRequest
} from '@/lib/api-schema'
import { SSH_USERNAME_RE, TAILSCALE_SSH_ACL_EXAMPLE } from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'

interface TailscaleLocalSectionProps {
  config: TailscaleAdminConfigResponse | undefined
  isAdmin: boolean
  isConfigLoading?: boolean
  isLoading: boolean
  localStatus: LocalTailscaleStatusResponse | undefined
  onLoginPollingChange?: (active: boolean) => void
  onOpenDiscovery: () => void
  overview: TailnetOverviewResponse | undefined
}

const DOCKER_MOUNT_HINT = 'tailscale-sock:/var/run/tailscale'
const OPERATOR_FIX_CMD = 'sudo tailscale set --operator=$USER && sudo tailscale up'

function CopyableSnippet({ label, value, onCopy }: { label: string; onCopy: (text: string) => void; value: string }) {
  return (
    <div className="space-y-1">
      <p className="text-[11px] text-muted-foreground">{label}</p>
      <div className="flex min-w-0 items-center gap-2 rounded-md border bg-muted/40 px-2.5 py-1.5">
        <code className="min-w-0 flex-1 truncate font-mono text-xs">{value}</code>
        <Button aria-label={label} onClick={() => onCopy(value)} size="icon-xs" type="button" variant="ghost">
          <Copy className="size-3.5" />
        </Button>
      </div>
    </div>
  )
}

function getLoginButtonLabel(isPending: boolean, hasAuthUrl: boolean, t: TFunction): string {
  if (isPending) {
    return t('settings.local.loggingIn')
  }
  if (hasAuthUrl) {
    return t('settings.local.regenerateAuthUrl')
  }
  return t('settings.local.loginButton')
}

function TailscaleLocalHeaderBadges({
  isControlOnly,
  isLocalRunning,
  isNeedsLogin,
  localStatus,
  overview,
  t
}: {
  isControlOnly: boolean
  isLocalRunning: boolean
  isNeedsLogin: boolean
  localStatus: LocalTailscaleStatusResponse | undefined
  overview: TailnetOverviewResponse | undefined
  t: TFunction
}) {
  return (
    <>
      {isLocalRunning && (
        <Badge
          className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
          variant="outline"
        >
          <span aria-hidden="true" className="size-1.5 rounded-full bg-emerald-500" />
          {overview?.source === 'control_api'
            ? t('settings.local.statusConnectedBoth')
            : t('settings.local.statusConnectedLocal')}
        </Badge>
      )}
      {isLocalRunning && localStatus?.serve_https_active && (
        <Badge
          className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
          variant="outline"
        >
          <Lock aria-hidden="true" className="size-3" />
          {t('settings.httpsCompanion.serveActiveBadge')}
        </Badge>
      )}
      {isControlOnly && (
        <Badge className="border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-400" variant="outline">
          {t('settings.local.statusControlApiOnly')}
        </Badge>
      )}
      {isNeedsLogin && (
        <Badge className="border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-400" variant="outline">
          {localStatus?.socket_writable
            ? t('settings.local.statusNeedsLogin', { state: localStatus.backend_state })
            : t('settings.local.statusReadOnlySocket')}
        </Badge>
      )}
      {!(isLocalRunning || isControlOnly || isNeedsLogin) && (
        <Badge variant="secondary">{t('settings.local.statusUnavailable')}</Badge>
      )}
    </>
  )
}

function TailscaleLocalRunningContent({
  config,
  discoveryEnabled,
  discoveryPending,
  isAdmin,
  isConfigLoading,
  localStatus,
  onCopy,
  onToggleDiscovery,
  overview,
  showKnockListenHint,
  t
}: {
  config: TailscaleAdminConfigResponse | undefined
  discoveryEnabled: boolean
  discoveryPending: boolean
  isAdmin: boolean
  isConfigLoading: boolean
  localStatus: LocalTailscaleStatusResponse
  onCopy: (text: string) => void
  onToggleDiscovery: (checked: boolean) => void
  overview: TailnetOverviewResponse | undefined
  showKnockListenHint: boolean
  t: TFunction
}) {
  return (
    <div className="space-y-4">
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <div className="rounded-lg border bg-muted/30 px-3 py-2.5">
          <p className="text-[11px] text-muted-foreground">{t('overview.tailnet')}</p>
          <p className="mt-0.5 truncate font-medium text-sm">
            {localStatus.self_node?.tailnet_name || overview?.tailnet || '—'}
          </p>
        </div>
        <div className="rounded-lg border bg-muted/30 px-3 py-2.5">
          <div className="flex items-center justify-between gap-1">
            <p className="text-[11px] text-muted-foreground">{t('settings.local.selfNodeLabel')}</p>
            {localStatus.self_node?.https_ready && (
              <Badge
                className="h-4 border-emerald-500/30 bg-emerald-500/10 px-1.5 text-[10px] text-emerald-700 dark:text-emerald-400"
                variant="outline"
              >
                HTTPS
              </Badge>
            )}
          </div>
          <p className="mt-0.5 truncate font-mono text-xs">
            {localStatus.self_node?.dns_name || localStatus.self_node?.hostname || '—'}
          </p>
        </div>
        <div className="rounded-lg border bg-muted/30 px-3 py-2.5">
          <p className="text-[11px] text-muted-foreground">{t('overview.addresses')}</p>
          <p className="mt-0.5 truncate font-mono text-xs tabular-nums">
            {localStatus.self_node?.tailscale_ips?.[0] || '—'}
          </p>
        </div>
        <div className="rounded-lg border bg-muted/30 px-3 py-2.5">
          <p className="text-[11px] text-muted-foreground">{t('settings.local.onlinePeersLabel')}</p>
          <p className="mt-0.5 font-mono font-semibold text-sm tabular-nums">
            {localStatus.online_peer_count} / {localStatus.peer_count}
          </p>
        </div>
      </div>

      {(localStatus.server_tailnet_url || localStatus.knock_url) && (
        <div className="grid gap-3 sm:grid-cols-2">
          {localStatus.server_tailnet_url && (
            <CopyableSnippet
              label={t('settings.local.serverTailnetUrlLabel')}
              onCopy={onCopy}
              value={localStatus.server_tailnet_url}
            />
          )}
          {localStatus.knock_url && (
            <CopyableSnippet label={t('settings.local.knockUrlLabel')} onCopy={onCopy} value={localStatus.knock_url} />
          )}
        </div>
      )}

      {showKnockListenHint && (
        <div className="flex items-start gap-2 rounded-lg border border-blue-500/30 bg-blue-500/5 p-3 text-blue-700 text-xs dark:text-blue-300">
          <Info aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
          <span>{t('settings.local.knockListenHint')}</span>
        </div>
      )}

      {isAdmin && (
        <div className="flex items-center justify-between gap-4 rounded-lg border px-3.5 py-3">
          <div className="space-y-0.5">
            <div className="flex items-center gap-2">
              <Radio aria-hidden="true" className="size-3.5 text-emerald-600 dark:text-emerald-400" />
              <label className="font-medium text-sm" htmlFor="tailscale-local-discovery-enabled">
                {t('settings.local.discoveryToggleLabel')}
              </label>
            </div>
            <p className="text-muted-foreground text-xs">{t('settings.local.discoveryToggleHint')}</p>
          </div>
          <Switch
            aria-label={t('settings.local.discoveryToggleLabel')}
            checked={discoveryEnabled}
            disabled={!config || isConfigLoading || discoveryPending}
            id="tailscale-local-discovery-enabled"
            onCheckedChange={(checked) => {
              if (!config) {
                return
              }
              onToggleDiscovery(Boolean(checked))
            }}
          />
        </div>
      )}
    </div>
  )
}

function TailscaleLocalNeedsLoginContent({
  activeAuthUrl,
  advancedOpen,
  controlUrl,
  hostname,
  isAdmin,
  localStatus,
  loginPending,
  onAdvancedOpenChange,
  onControlUrlChange,
  onCopy,
  onHostnameChange,
  onStartLogin,
  qrDataUrl,
  t
}: {
  activeAuthUrl: string | null
  advancedOpen: boolean
  controlUrl: string
  hostname: string
  isAdmin: boolean
  localStatus: LocalTailscaleStatusResponse
  loginPending: boolean
  onAdvancedOpenChange: (open: boolean) => void
  onControlUrlChange: (value: string) => void
  onCopy: (text: string) => void
  onHostnameChange: (value: string) => void
  onStartLogin: () => void
  qrDataUrl: string | null
  t: TFunction
}) {
  if (!localStatus.socket_writable) {
    return (
      <div className="space-y-3 rounded-lg border border-amber-500/40 bg-amber-500/5 p-4">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
          <div className="flex items-start gap-2.5">
            <ShieldAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-amber-600 dark:text-amber-400" />
            <div className="space-y-1">
              <p className="font-medium text-amber-800 text-sm dark:text-amber-300">
                {t('settings.local.readOnlyTitle')}
              </p>
              <p className="text-amber-700/90 text-xs dark:text-amber-300/90">
                {isAdmin
                  ? t('settings.local.readOnlyDesc', {
                      path: localStatus.socket_path || '/var/run/tailscale/tailscaled.sock'
                    })
                  : t('settings.local.readOnlyMemberDesc')}
              </p>
            </div>
          </div>
          {isAdmin && (
            <Button disabled size="sm" type="button" variant="outline">
              <LogIn aria-hidden="true" className="size-3.5" />
              {t('settings.local.loginButton')}
            </Button>
          )}
        </div>

        {isAdmin && (
          <div className="grid gap-3 sm:grid-cols-2">
            <CopyableSnippet label={t('settings.local.readOnlyHostFix')} onCopy={onCopy} value={OPERATOR_FIX_CMD} />
            <CopyableSnippet label={t('settings.local.readOnlyDockerFix')} onCopy={onCopy} value={DOCKER_MOUNT_HINT} />
          </div>
        )}
      </div>
    )
  }

  return (
    <div className="space-y-4 rounded-lg border bg-muted/20 p-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="space-y-1">
          <p className="font-medium text-sm">{t('settings.local.needsLoginTitle')}</p>
          <p className="text-muted-foreground text-xs">{t('settings.local.needsLoginDesc')}</p>
        </div>
        {isAdmin && (
          <Button className="shrink-0" disabled={loginPending} onClick={onStartLogin} size="sm" type="button">
            {loginPending ? (
              <Loader2 aria-hidden="true" className="size-4 animate-spin" />
            ) : (
              <LogIn aria-hidden="true" className="size-4" />
            )}
            {getLoginButtonLabel(loginPending, Boolean(activeAuthUrl), t)}
          </Button>
        )}
      </div>

      {isAdmin && (
        <Collapsible onOpenChange={onAdvancedOpenChange} open={advancedOpen}>
          <CollapsibleTrigger
            render={
              <button
                className="inline-flex items-center gap-1.5 text-muted-foreground text-xs transition-colors hover:text-foreground"
                type="button"
              />
            }
          >
            <ChevronDown
              aria-hidden="true"
              className={cn('size-3.5 transition-transform', advancedOpen && 'rotate-180')}
            />
            {t('settings.local.headscaleOptionsToggle')}
          </CollapsibleTrigger>
          <CollapsibleContent className="mt-3 grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <label className="font-medium text-xs" htmlFor="tailscale-local-control-url">
                {t('settings.local.controlUrlLabel')}
              </label>
              <Input
                autoComplete="off"
                id="tailscale-local-control-url"
                onChange={(e) => onControlUrlChange(e.target.value)}
                placeholder="https://headscale.example.com"
                value={controlUrl}
              />
              <p className="text-[11px] text-muted-foreground">{t('settings.local.controlUrlHint')}</p>
            </div>
            <div className="space-y-1">
              <label className="font-medium text-xs" htmlFor="tailscale-local-hostname">
                {t('settings.local.hostnameLabel')}
              </label>
              <Input
                autoComplete="off"
                id="tailscale-local-hostname"
                onChange={(e) => onHostnameChange(e.target.value)}
                placeholder="serverbee"
                value={hostname}
              />
              <p className="text-[11px] text-muted-foreground">{t('settings.local.hostnameHint')}</p>
            </div>
          </CollapsibleContent>
        </Collapsible>
      )}

      {isAdmin && activeAuthUrl && (
        <div className="flex flex-col gap-4 rounded-lg border bg-background p-4 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0 flex-1 space-y-3">
            <div className="space-y-1">
              <p className="font-medium text-sm">{t('settings.local.authReadyTitle')}</p>
              <p className="text-muted-foreground text-xs">{t('settings.local.authReadyDesc')}</p>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <a
                className={buttonVariants({ size: 'sm' })}
                href={activeAuthUrl}
                rel="noopener noreferrer"
                target="_blank"
              >
                <ExternalLink aria-hidden="true" className="size-3.5" />
                {t('settings.local.openAuthLink')}
              </a>
              <Button onClick={() => onCopy(activeAuthUrl)} size="sm" type="button" variant="outline">
                <Copy aria-hidden="true" className="size-3.5" />
                {t('copy')}
              </Button>
            </div>
            <p className="truncate font-mono text-[11px] text-muted-foreground">{activeAuthUrl}</p>
            <div className="flex items-center gap-2 text-muted-foreground text-xs">
              <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
              <span>{t('settings.local.waitingAuth')}</span>
            </div>
          </div>

          {qrDataUrl && (
            <div className="shrink-0 self-center rounded-lg border bg-white p-2">
              <img alt={t('settings.local.authQrAlt')} className="size-36" height={144} src={qrDataUrl} width={144} />
            </div>
          )}
        </div>
      )}
    </div>
  )
}

function TailscaleLocalUnavailableContent({ onCopy, t }: { onCopy: (text: string) => void; t: TFunction }) {
  return (
    <div className="space-y-3 rounded-lg border border-dashed p-4">
      <div className="flex items-start gap-2.5">
        <Terminal aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        <div className="space-y-1">
          <p className="font-medium text-sm">{t('settings.local.unavailableTitle')}</p>
          <p className="text-muted-foreground text-xs">{t('settings.local.unavailableDesc')}</p>
        </div>
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <CopyableSnippet label={t('settings.local.unavailableHostHint')} onCopy={onCopy} value="sudo tailscale up" />
        <CopyableSnippet label={t('settings.local.unavailableDockerHint')} onCopy={onCopy} value={DOCKER_MOUNT_HINT} />
      </div>
      <div className="flex items-center gap-1.5 text-muted-foreground text-xs">
        <CheckCircle2 aria-hidden="true" className="size-3.5 shrink-0" />
        <span>{t('settings.local.unavailableFallbackHint')}</span>
      </div>
    </div>
  )
}

export function TailscaleLocalSection({
  config,
  isAdmin,
  isConfigLoading = false,
  isLoading,
  localStatus,
  onLoginPollingChange,
  onOpenDiscovery,
  overview
}: TailscaleLocalSectionProps) {
  const { t } = useTranslation('tailscale')
  const queryClient = useQueryClient()

  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [controlUrl, setControlUrl] = useState('')
  const [hostname, setHostname] = useState('')
  const [loginAuthUrl, setLoginAuthUrl] = useState<string | null>(null)
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null)
  const [wasAwaitingLogin, setWasAwaitingLogin] = useState(false)

  const isLocalRunning = Boolean(localStatus?.socket_detected && localStatus.backend_state === 'Running')
  const isControlOnly = !localStatus?.socket_detected && overview?.source === 'control_api'
  const isNeedsLogin = Boolean(localStatus?.socket_detected && localStatus.backend_state !== 'Running')
  const activeAuthUrl = isAdmin && !isLocalRunning ? loginAuthUrl || localStatus?.auth_url || null : null

  useEffect(() => {
    onLoginPollingChange?.(Boolean(activeAuthUrl) && !isLocalRunning)
  }, [activeAuthUrl, isLocalRunning, onLoginPollingChange])

  useEffect(() => {
    if (isLocalRunning && wasAwaitingLogin) {
      setWasAwaitingLogin(false)
      setLoginAuthUrl(null)
      setQrDataUrl(null)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }).catch(() => undefined)
      toast.success(t('settings.local.loginSuccessToast'))
    }
  }, [isLocalRunning, queryClient, t, wasAwaitingLogin])

  useEffect(() => {
    if (!activeAuthUrl) {
      setQrDataUrl(null)
      return
    }
    let cancelled = false
    QRCode.toDataURL(activeAuthUrl, {
      width: 176,
      margin: 2,
      color: { dark: '#000000', light: '#ffffff' }
    })
      .then((url) => {
        if (!cancelled) {
          setQrDataUrl(url)
        }
      })
      .catch(() => {
        if (!cancelled) {
          setQrDataUrl(null)
        }
      })
    return () => {
      cancelled = true
    }
  }, [activeAuthUrl])

  const loginMutation = useMutation({
    mutationFn: (payload: LocalTailscaleLoginRequest) =>
      api.post<LocalTailscaleLoginResponse>('/api/tailscale/local/login', payload),
    onSuccess: (res) => {
      if (res.already_running || res.backend_state === 'Running') {
        setLoginAuthUrl(null)
        setWasAwaitingLogin(false)
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }).catch(() => undefined)
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
        toast.success(t('settings.local.alreadyRunningToast'))
        return
      }
      if (res.auth_url) {
        setLoginAuthUrl(res.auth_url)
        setWasAwaitingLogin(true)
      } else if (res.message) {
        toast.info(res.message)
      }
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }).catch(() => undefined)
    },
    onError: (err: unknown) => {
      toast.error(t('settings.local.loginFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const discoveryToggleMutation = useMutation({
    mutationFn: (nextEnabled: boolean) => {
      if (!config) {
        return Promise.reject(new Error('Tailscale configuration has not loaded yet'))
      }
      const payload: UpdateTailscaleConfigRequest = {
        enabled: config.enabled,
        provider: config.provider || 'tailscale',
        api_base_url: config.api_base_url || 'https://api.tailscale.com',
        tailnet: config.tailnet || '-',
        preferred_server_url: config.preferred_server_url ?? '',
        auth_enabled: config.auth_enabled ?? false,
        auto_provision_role: config.auto_provision_role ?? '',
        discovery_enabled: nextEnabled,
        ssh_deploy_enabled: config.ssh_deploy_enabled,
        ssh_default_user: config.ssh_default_user,
        auth_mode: config.auth_mode,
        oauth_client_id: config.oauth_client_id,
        bare_metal_default_tags: config.bare_metal_default_tags,
        headscale_user: config.headscale_user
      }
      return api.put<TailscaleAdminConfigResponse>('/api/tailscale/config', payload)
    },
    onSuccess: (updated) => {
      queryClient.setQueryData(['tailscale', 'config'], updated)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }).catch(() => undefined)
      toast.success(t('settings.savedToast'))
    },
    onError: (err: unknown) => {
      toast.error(t('settings.saveFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const copyText = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('copied'))
    } catch {
      toast.error(t('settings.local.copyFailed'))
    }
  }

  const handleStartLogin = () => {
    const trimmedControlUrl = controlUrl.trim()
    const trimmedHostname = hostname.trim()
    loginMutation.mutate({
      control_url: trimmedControlUrl || undefined,
      hostname: trimmedHostname || undefined
    })
  }

  if (isLoading) {
    return (
      <Card>
        <CardHeader>
          <Skeleton className="h-5 w-48" />
          <Skeleton className="h-4 w-72" />
        </CardHeader>
        <CardContent className="space-y-3">
          <Skeleton className="h-20 w-full" />
        </CardContent>
      </Card>
    )
  }

  const discoveryEnabled = localStatus?.discovery_enabled ?? config?.discovery_enabled ?? true
  const pendingCount = localStatus?.pending_knocks_count ?? overview?.pending_knocks_count ?? 0
  const showKnockListenHint = Boolean(
    isLocalRunning &&
      localStatus?.self_node?.https_ready &&
      localStatus.server_tailnet_url &&
      localStatus.knock_url === localStatus.server_tailnet_url
  )

  return (
    <Card>
      <CardHeader className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div className="space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <CardTitle className="flex items-center gap-2">
              <Network aria-hidden="true" className="size-4 text-muted-foreground" />
              {t('settings.local.cardTitle')}
            </CardTitle>
            <TailscaleLocalHeaderBadges
              isControlOnly={isControlOnly}
              isLocalRunning={isLocalRunning}
              isNeedsLogin={isNeedsLogin}
              localStatus={localStatus}
              overview={overview}
              t={t}
            />
          </div>
          <CardDescription>{t('settings.local.cardDescription')}</CardDescription>
        </div>

        {isAdmin && pendingCount > 0 && (
          <Button
            className="shrink-0 border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 dark:text-amber-400"
            onClick={onOpenDiscovery}
            size="sm"
            type="button"
            variant="outline"
          >
            <Bell aria-hidden="true" className="size-3.5" />
            {t('settings.local.pendingApprovalsButton', { count: pendingCount })}
          </Button>
        )}
      </CardHeader>

      <CardContent className="space-y-4">
        {localStatus?.error && (
          <div
            className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-destructive text-xs"
            role="alert"
          >
            <AlertTriangle aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
            <span>{localStatus.error}</span>
          </div>
        )}

        {isLocalRunning && localStatus && (
          <TailscaleLocalRunningContent
            config={config}
            discoveryEnabled={discoveryEnabled}
            discoveryPending={discoveryToggleMutation.isPending}
            isAdmin={isAdmin}
            isConfigLoading={isConfigLoading}
            localStatus={localStatus}
            onCopy={copyText}
            onToggleDiscovery={(checked) => discoveryToggleMutation.mutate(checked)}
            overview={overview}
            showKnockListenHint={showKnockListenHint}
            t={t}
          />
        )}

        {isNeedsLogin && localStatus && (
          <TailscaleLocalNeedsLoginContent
            activeAuthUrl={activeAuthUrl}
            advancedOpen={advancedOpen}
            controlUrl={controlUrl}
            hostname={hostname}
            isAdmin={isAdmin}
            localStatus={localStatus}
            loginPending={loginMutation.isPending}
            onAdvancedOpenChange={setAdvancedOpen}
            onControlUrlChange={setControlUrl}
            onCopy={copyText}
            onHostnameChange={setHostname}
            onStartLogin={handleStartLogin}
            qrDataUrl={qrDataUrl}
            t={t}
          />
        )}

        {isControlOnly && (
          <div className="flex items-start gap-2.5 rounded-lg border border-blue-500/30 bg-blue-500/5 p-3.5 text-blue-700 text-xs dark:text-blue-300">
            <ShieldCheck aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
            <div className="space-y-1">
              <p className="font-medium">{t('settings.local.controlOnlyTitle')}</p>
              <p className="opacity-90">{t('settings.local.controlOnlyDesc')}</p>
            </div>
          </div>
        )}

        {!(isLocalRunning || isControlOnly || isNeedsLogin) && (
          <TailscaleLocalUnavailableContent onCopy={copyText} t={t} />
        )}
      </CardContent>
    </Card>
  )
}

interface TailscaleSshDeploySettingsCardProps {
  config: TailscaleAdminConfigResponse | undefined
  isLoading: boolean
  localConnected: boolean
}

export function TailscaleSshDeploySettingsCard({
  config,
  isLoading,
  localConnected
}: TailscaleSshDeploySettingsCardProps) {
  const { t } = useTranslation('tailscale')
  const queryClient = useQueryClient()

  const [defaultUser, setDefaultUser] = useState('root')
  const [aclOpen, setAclOpen] = useState(false)

  useEffect(() => {
    if (config?.ssh_default_user) {
      setDefaultUser(config.ssh_default_user)
    } else if (config) {
      setDefaultUser('root')
    }
  }, [config])

  const sshDeployEnabled = Boolean(config?.ssh_deploy_enabled)
  const savedDefaultUser = config?.ssh_default_user || 'root'
  const trimmedUser = defaultUser.trim()
  const userValid = SSH_USERNAME_RE.test(trimmedUser)
  const userDirty = trimmedUser !== savedDefaultUser

  const updateMutation = useMutation({
    mutationFn: (patch: { ssh_default_user?: string; ssh_deploy_enabled?: boolean }) => {
      if (!config) {
        return Promise.reject(new Error('Tailscale configuration has not loaded yet'))
      }
      const payload: UpdateTailscaleConfigRequest = {
        enabled: config.enabled,
        provider: config.provider || 'tailscale',
        api_base_url: config.api_base_url || 'https://api.tailscale.com',
        tailnet: config.tailnet || '-',
        preferred_server_url: config.preferred_server_url ?? '',
        auth_enabled: config.auth_enabled ?? false,
        auto_provision_role: config.auto_provision_role ?? '',
        discovery_enabled: config.discovery_enabled ?? true,
        ssh_deploy_enabled: patch.ssh_deploy_enabled ?? sshDeployEnabled,
        ssh_default_user: patch.ssh_default_user ?? savedDefaultUser,
        auth_mode: config.auth_mode,
        oauth_client_id: config.oauth_client_id,
        bare_metal_default_tags: config.bare_metal_default_tags,
        headscale_user: config.headscale_user
      }
      return api.put<TailscaleAdminConfigResponse>('/api/tailscale/config', payload)
    },
    onSuccess: (updated) => {
      queryClient.setQueryData(['tailscale', 'config'], updated)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }).catch(() => undefined)
      toast.success(t('settings.savedToast'))
    },
    onError: (err: unknown) => {
      toast.error(t('settings.saveFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const copyAclExample = async () => {
    try {
      await navigator.clipboard.writeText(TAILSCALE_SSH_ACL_EXAMPLE)
      toast.success(t('copied'))
    } catch {
      toast.error(t('settings.local.copyFailed'))
    }
  }

  const handleSaveDefaultUser = () => {
    if (!config) {
      return
    }
    if (!userValid) {
      toast.error(t('settings.sshDeploy.invalidUserError'))
      return
    }
    updateMutation.mutate({ ssh_default_user: trimmedUser })
  }

  return (
    <Card>
      <CardHeader className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div className="space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <CardTitle className="flex items-center gap-2">
              <Zap aria-hidden="true" className="size-4 text-muted-foreground" />
              {t('settings.sshDeploy.cardTitle')}
            </CardTitle>
            <Badge className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400" variant="outline">
              {t('settings.sshDeploy.optInBadge')}
            </Badge>
            {sshDeployEnabled ? (
              <Badge
                className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                variant="outline"
              >
                {t('settings.sshDeploy.enabledBadge')}
              </Badge>
            ) : (
              <Badge variant="secondary">{t('settings.sshDeploy.disabledBadge')}</Badge>
            )}
            {config?.ssh_install_script_custom && (
              <Badge variant="outline">{t('settings.sshDeploy.customScriptBadge')}</Badge>
            )}
          </div>
          <CardDescription>{t('settings.sshDeploy.cardDescription')}</CardDescription>
        </div>

        <div className="flex shrink-0 items-center gap-2.5 pt-0.5">
          <label className="font-medium text-xs" htmlFor="tailscale-ssh-deploy-enabled">
            {t('settings.sshDeploy.enableSwitchLabel')}
          </label>
          <Switch
            aria-label={t('settings.sshDeploy.enableSwitchLabel')}
            checked={sshDeployEnabled}
            disabled={!config || isLoading || updateMutation.isPending}
            id="tailscale-ssh-deploy-enabled"
            onCheckedChange={(checked) => {
              if (!config) {
                return
              }
              updateMutation.mutate({ ssh_deploy_enabled: Boolean(checked) })
            }}
          />
        </div>
      </CardHeader>

      <CardContent className="space-y-4">
        <div
          className="flex items-start gap-2.5 rounded-lg border border-red-500/30 bg-red-500/5 p-3.5 text-red-700 text-xs dark:border-red-500/35 dark:text-red-300"
          role="alert"
        >
          <ShieldAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
          <div className="space-y-1">
            <p className="font-semibold">{t('settings.sshDeploy.securityWarningTitle')}</p>
            <p className="leading-relaxed opacity-90">{t('settings.sshDeploy.securityWarningDesc')}</p>
          </div>
        </div>

        {!localConnected && (
          <div className="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/5 p-3 text-amber-800 text-xs dark:text-amber-300">
            <Info aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
            <span>{t('settings.sshDeploy.localRequiredHint')}</span>
          </div>
        )}

        <div className="grid gap-4 sm:grid-cols-2 sm:items-end">
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <label className="font-medium text-sm" htmlFor="tailscale-ssh-default-user">
                {t('settings.sshDeploy.defaultUserLabel')}
              </label>
              <span className="font-mono text-[11px] text-muted-foreground">
                {t('settings.sshDeploy.currentDefaultUser', { user: savedDefaultUser })}
              </span>
            </div>
            <div className="flex items-center gap-2">
              <Input
                aria-invalid={trimmedUser.length > 0 && !userValid}
                autoComplete="off"
                className="font-mono text-xs"
                disabled={!config || isLoading || updateMutation.isPending}
                id="tailscale-ssh-default-user"
                onChange={(e) => setDefaultUser(e.target.value)}
                placeholder="root"
                value={defaultUser}
              />
              <Button
                disabled={!config || isLoading || updateMutation.isPending || !(userDirty && userValid)}
                onClick={handleSaveDefaultUser}
                size="sm"
                type="button"
                variant="outline"
              >
                <Save aria-hidden="true" className="size-3.5" />
                {t('settings.sshDeploy.saveUser')}
              </Button>
            </div>
            <p className="text-muted-foreground text-xs">
              {trimmedUser.length > 0 && !userValid
                ? t('settings.sshDeploy.invalidUserError')
                : t('settings.sshDeploy.defaultUserHint')}
            </p>
          </div>

          <div className="rounded-lg border bg-muted/30 px-3 py-2.5 text-xs">
            <p className="font-medium text-foreground">{t('settings.sshDeploy.hostKeyPinTitle')}</p>
            <p className="mt-0.5 text-muted-foreground">{t('settings.sshDeploy.hostKeyPinDesc')}</p>
          </div>
        </div>

        <Collapsible onOpenChange={setAclOpen} open={aclOpen}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <CollapsibleTrigger
              render={
                <button
                  className="inline-flex items-center gap-1.5 font-medium text-muted-foreground text-xs transition-colors hover:text-foreground"
                  type="button"
                />
              }
            >
              <ChevronDown
                aria-hidden="true"
                className={cn('size-3.5 transition-transform', aclOpen && 'rotate-180')}
              />
              {t('settings.sshDeploy.aclExampleToggle')}
            </CollapsibleTrigger>
            <Button onClick={copyAclExample} size="xs" type="button" variant="outline">
              <Copy aria-hidden="true" className="size-3" />
              {t('settings.sshDeploy.copyAcl')}
            </Button>
          </div>
          <CollapsibleContent className="mt-2.5 space-y-2">
            <p className="text-muted-foreground text-xs">{t('settings.sshDeploy.aclExampleHint')}</p>
            <ScrollArea className="w-full rounded-lg border bg-zinc-950">
              <pre className="p-3 font-mono text-xs text-zinc-100 leading-relaxed">
                <code>{TAILSCALE_SSH_ACL_EXAMPLE}</code>
              </pre>
            </ScrollArea>
          </CollapsibleContent>
        </Collapsible>
      </CardContent>
    </Card>
  )
}

interface TailscaleHttpsCompanionCardProps {
  isAdmin: boolean
  isLoading: boolean
  localStatus: LocalTailscaleStatusResponse | undefined
  overview: TailnetOverviewResponse | undefined
}

function getServeButtonLabel(isPending: boolean, serveHttpsActive: boolean, t: TFunction): string {
  if (isPending) {
    return t('settings.httpsCompanion.serveUpdating')
  }
  if (serveHttpsActive) {
    return t('settings.httpsCompanion.disableServeButton')
  }
  return t('settings.httpsCompanion.enableServeButton')
}

function getPairingButtonLabel(isPending: boolean, hasPairing: boolean, t: TFunction): string {
  if (isPending) {
    return t('settings.httpsCompanion.generatingQr')
  }
  if (hasPairing) {
    return t('settings.httpsCompanion.regenerateQrButton')
  }
  return t('settings.httpsCompanion.generateQrButton')
}

function PairingActionIcon({ hasPairing, isPending }: { hasPairing: boolean; isPending: boolean }) {
  if (isPending) {
    return <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
  }
  if (hasPairing) {
    return <RefreshCw aria-hidden="true" className="size-3.5" />
  }
  return <QrCode aria-hidden="true" className="size-3.5" />
}

function HttpsStatusBadge({
  httpsReady,
  serveHttpsActive,
  t
}: {
  httpsReady: boolean
  serveHttpsActive: boolean
  t: TFunction
}) {
  if (serveHttpsActive) {
    return (
      <Badge
        className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
        variant="outline"
      >
        <Lock aria-hidden="true" className="size-3" />
        {t('settings.httpsCompanion.serveActiveBadge')}
      </Badge>
    )
  }
  if (httpsReady) {
    return (
      <Badge
        className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
        variant="outline"
      >
        <ShieldCheck aria-hidden="true" className="size-3" />
        {t('settings.httpsCompanion.httpsReadyBadge')}
      </Badge>
    )
  }
  return (
    <Badge className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400" variant="outline">
      {t('settings.httpsCompanion.httpOnlyBadge')}
    </Badge>
  )
}

function TailscaleHttpsServePanel({
  certDomains,
  effectiveTailnetUrl,
  fallbackCommand,
  fallbackOpen,
  httpsReady,
  isAdmin,
  localRunning,
  localStatus,
  onCopy,
  onFallbackOpenChange,
  onToggleServe,
  serveCanConfigure,
  serveHttpsActive,
  servePending,
  t
}: {
  certDomains: string[]
  effectiveTailnetUrl: string
  fallbackCommand: string
  fallbackOpen: boolean
  httpsReady: boolean
  isAdmin: boolean
  localRunning: boolean
  localStatus: LocalTailscaleStatusResponse | undefined
  onCopy: (text: string) => void
  onFallbackOpenChange: (open: boolean) => void
  onToggleServe: (enable: boolean) => void
  serveCanConfigure: boolean
  serveHttpsActive: boolean
  servePending: boolean
  t: TFunction
}) {
  return (
    <div className="flex flex-col justify-between gap-4 rounded-lg border bg-muted/20 p-4">
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Globe aria-hidden="true" className="size-4 text-muted-foreground" />
            <h3 className="font-semibold text-sm">{t('settings.httpsCompanion.serveSectionTitle')}</h3>
          </div>
          <Badge variant={serveHttpsActive ? 'outline' : 'secondary'}>
            {serveHttpsActive
              ? t('settings.httpsCompanion.serveStatusEnabled')
              : t('settings.httpsCompanion.serveStatusDisabled')}
          </Badge>
        </div>

        <p className="text-muted-foreground text-xs leading-relaxed">{t('settings.httpsCompanion.serveSectionDesc')}</p>

        <div className="space-y-2 rounded-md border bg-background/70 p-3 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="text-muted-foreground">{t('settings.httpsCompanion.httpsReadyLabel')}</span>
            <span
              className={cn(
                'font-medium',
                httpsReady ? 'text-emerald-700 dark:text-emerald-400' : 'text-amber-700 dark:text-amber-400'
              )}
            >
              {httpsReady ? t('settings.httpsCompanion.yesHttps') : t('settings.httpsCompanion.noHttpOnly')}
            </span>
          </div>
          <div className="flex flex-col gap-1 border-t pt-2">
            <span className="text-muted-foreground">{t('settings.httpsCompanion.certDomainsLabel')}</span>
            {certDomains.length > 0 ? (
              <div className="flex flex-wrap gap-1.5">
                {certDomains.map((domain) => (
                  <Badge className="font-mono text-[11px]" key={domain} variant="outline">
                    {domain}
                  </Badge>
                ))}
              </div>
            ) : (
              <span className="text-muted-foreground">
                {localRunning
                  ? t('settings.httpsCompanion.noCertDomainsHint')
                  : t('settings.httpsCompanion.localNotRunningCertHint')}
              </span>
            )}
          </div>
        </div>

        {effectiveTailnetUrl && (
          <CopyableSnippet
            label={t('settings.httpsCompanion.activeTailnetUrlLabel')}
            onCopy={onCopy}
            value={effectiveTailnetUrl}
          />
        )}

        {localRunning && certDomains.length === 0 && (
          <div className="flex items-start gap-2 rounded-md border border-amber-500/35 bg-amber-500/5 p-2.5 text-amber-800 text-xs dark:text-amber-300">
            <AlertTriangle aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
            <span>{t('settings.httpsCompanion.enableHttpsCertsDnsHint')}</span>
          </div>
        )}

        {!serveCanConfigure && (
          <Collapsible onOpenChange={onFallbackOpenChange} open={fallbackOpen}>
            <CollapsibleTrigger
              render={
                <button
                  className="inline-flex items-center gap-1.5 font-medium text-muted-foreground text-xs transition-colors hover:text-foreground"
                  type="button"
                />
              }
            >
              <ChevronDown
                aria-hidden="true"
                className={cn('size-3.5 transition-transform', fallbackOpen && 'rotate-180')}
              />
              {t('settings.httpsCompanion.fallbackCommandToggle')}
            </CollapsibleTrigger>
            <CollapsibleContent className="mt-2 space-y-2">
              <p className="text-[11px] text-muted-foreground">
                {localStatus?.socket_detected && !localStatus.socket_writable
                  ? t('settings.httpsCompanion.readOnlyServeHint')
                  : t('settings.httpsCompanion.manualServeHint')}
              </p>
              <CopyableSnippet
                label={t('settings.httpsCompanion.fallbackCommandLabel')}
                onCopy={onCopy}
                value={fallbackCommand}
              />
            </CollapsibleContent>
          </Collapsible>
        )}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3">
        <span className="text-[11px] text-muted-foreground">{t('settings.httpsCompanion.noFunnelGuarantee')}</span>
        {isAdmin && (
          <Button
            disabled={!serveCanConfigure || servePending}
            onClick={() => onToggleServe(!serveHttpsActive)}
            size="sm"
            type="button"
            variant={serveHttpsActive ? 'outline' : 'default'}
          >
            {servePending ? (
              <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
            ) : (
              <Lock aria-hidden="true" className="size-3.5" />
            )}
            {getServeButtonLabel(servePending, serveHttpsActive, t)}
          </Button>
        )}
      </div>
    </div>
  )
}

function TailscaleIosPairingPanel({
  atsBlocked,
  effectiveTailnetUrl,
  isAdmin,
  minutes,
  onCopy,
  onEnableServe,
  onGeneratePairing,
  pairing,
  pairingExpired,
  pairingPending,
  qrDataUrl,
  seconds,
  serveCanConfigure,
  serveHttpsActive,
  servePending,
  t
}: {
  atsBlocked: boolean
  effectiveTailnetUrl: string
  isAdmin: boolean
  minutes: number
  onCopy: (text: string) => void
  onEnableServe: () => void
  onGeneratePairing: () => void
  pairing: TailscaleCompanionPairingResponse | null
  pairingExpired: boolean
  pairingPending: boolean
  qrDataUrl: string | null
  seconds: number
  serveCanConfigure: boolean
  serveHttpsActive: boolean
  servePending: boolean
  t: TFunction
}) {
  return (
    <div className="flex flex-col justify-between gap-4 rounded-lg border bg-muted/20 p-4">
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <QrCode aria-hidden="true" className="size-4 text-muted-foreground" />
            <h3 className="font-semibold text-sm">{t('settings.httpsCompanion.iosSectionTitle')}</h3>
          </div>
          {pairing?.tailnet_name && (
            <Badge className="font-mono text-[11px]" variant="outline">
              {pairing.tailnet_name}
            </Badge>
          )}
        </div>

        <p className="text-muted-foreground text-xs leading-relaxed">{t('settings.httpsCompanion.iosSectionDesc')}</p>

        {atsBlocked && (
          <div
            className="space-y-2 rounded-md border border-amber-500/40 bg-amber-500/10 p-3 text-amber-800 text-xs dark:text-amber-300"
            role="alert"
          >
            <div className="flex items-start gap-2">
              <AlertTriangle aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
              <div className="space-y-0.5">
                <p className="font-semibold">{t('settings.httpsCompanion.atsWarningTitle')}</p>
                <p className="opacity-90">{t('settings.httpsCompanion.atsWarningDesc')}</p>
              </div>
            </div>
            {isAdmin && serveCanConfigure && !serveHttpsActive && (
              <Button disabled={servePending} onClick={onEnableServe} size="xs" type="button" variant="outline">
                {servePending ? (
                  <Loader2 aria-hidden="true" className="size-3 animate-spin" />
                ) : (
                  <Lock aria-hidden="true" className="size-3" />
                )}
                {t('settings.httpsCompanion.enableServeShortcut')}
              </Button>
            )}
          </div>
        )}

        {pairing && qrDataUrl ? (
          <div className="flex flex-col items-center gap-4 rounded-lg border bg-background p-3.5 sm:flex-row sm:items-start">
            <div className="shrink-0 rounded-lg border bg-white p-2">
              <img
                alt={t('settings.httpsCompanion.iosQrAlt')}
                className={cn('size-40', pairingExpired && 'opacity-35')}
                height={160}
                src={qrDataUrl}
                width={160}
              />
            </div>
            <div className="min-w-0 flex-1 space-y-2.5 text-xs">
              <div className="flex flex-wrap items-center gap-1.5">
                {pairing.https_ready && !atsBlocked ? (
                  <Badge
                    className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                    variant="outline"
                  >
                    <ShieldCheck aria-hidden="true" className="size-3" />
                    {t('settings.httpsCompanion.atsReadyBadge')}
                  </Badge>
                ) : (
                  <Badge
                    className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400"
                    variant="outline"
                  >
                    <AlertTriangle aria-hidden="true" className="size-3" />
                    {t('settings.httpsCompanion.atsBlockedBadge')}
                  </Badge>
                )}

                <span
                  className={cn(
                    'inline-flex items-center gap-1 font-mono text-[11px] tabular-nums',
                    pairingExpired ? 'text-destructive' : 'text-muted-foreground'
                  )}
                >
                  <Clock aria-hidden="true" className="size-3" />
                  {pairingExpired
                    ? t('settings.httpsCompanion.qrExpired')
                    : t('settings.httpsCompanion.qrExpiresIn', {
                        time: `${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`
                      })}
                </span>
              </div>

              <CopyableSnippet
                label={t('settings.httpsCompanion.pairingServerUrlLabel')}
                onCopy={onCopy}
                value={pairing.server_url}
              />

              <ol className="list-decimal space-y-0.5 pl-4 text-[11px] text-muted-foreground">
                <li>{t('settings.httpsCompanion.iosStep1')}</li>
                <li>{t('settings.httpsCompanion.iosStep2')}</li>
                <li>{t('settings.httpsCompanion.iosStep3')}</li>
              </ol>
            </div>
          </div>
        ) : (
          <div className="flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed bg-background/60 px-4 py-6 text-center">
            <Smartphone aria-hidden="true" className="size-7 text-muted-foreground" />
            <p className="font-medium text-xs">{t('settings.httpsCompanion.qrEmptyTitle')}</p>
            <p className="max-w-xs text-[11px] text-muted-foreground">
              {effectiveTailnetUrl
                ? t('settings.httpsCompanion.qrEmptyDescReady')
                : t('settings.httpsCompanion.qrEmptyDescNoUrl')}
            </p>
          </div>
        )}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3">
        <span className="text-[11px] text-muted-foreground">{t('settings.httpsCompanion.qrTtlNote')}</span>
        <Button
          disabled={!effectiveTailnetUrl || pairingPending}
          onClick={onGeneratePairing}
          size="sm"
          type="button"
          variant={pairing ? 'outline' : 'default'}
        >
          <PairingActionIcon hasPairing={Boolean(pairing)} isPending={pairingPending} />
          {getPairingButtonLabel(pairingPending, Boolean(pairing), t)}
        </Button>
      </div>
    </div>
  )
}

export function TailscaleHttpsCompanionCard({
  isAdmin,
  isLoading,
  localStatus,
  overview
}: TailscaleHttpsCompanionCardProps) {
  const { t } = useTranslation('tailscale')
  const queryClient = useQueryClient()

  const [pairing, setPairing] = useState<TailscaleCompanionPairingResponse | null>(null)
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null)
  const [secondsLeft, setSecondsLeft] = useState(0)
  const [fallbackOpen, setFallbackOpen] = useState(false)
  const mountedRef = useRef(true)
  const pairingSeqRef = useRef(0)
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null)

  const clearTimer = useCallback(() => {
    if (timerRef.current) {
      clearInterval(timerRef.current)
      timerRef.current = null
    }
  }, [])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      clearTimer()
    }
  }, [clearTimer])

  const copyText = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('copied'))
    } catch {
      toast.error(t('settings.local.copyFailed'))
    }
  }

  const companionPairingMutation = useMutation({
    mutationFn: () => api.post<TailscaleCompanionPairingResponse>('/api/tailscale/companion-pairing', {}),
    onSuccess: async (data) => {
      const seq = ++pairingSeqRef.current
      try {
        const dataUrl = await QRCode.toDataURL(data.qr_payload, {
          width: 224,
          margin: 2,
          color: { dark: '#000000', light: '#ffffff' }
        })
        if (!mountedRef.current || seq !== pairingSeqRef.current) {
          return
        }
        const initialSeconds = Math.max(0, data.expires_in_secs)
        setPairing(data)
        setQrDataUrl(dataUrl)
        setSecondsLeft(initialSeconds)
        clearTimer()
        if (initialSeconds > 0) {
          timerRef.current = setInterval(() => {
            if (!mountedRef.current) {
              clearTimer()
              return
            }
            setSecondsLeft((prev) => {
              if (prev <= 1) {
                clearTimer()
                return 0
              }
              return prev - 1
            })
          }, 1000)
        }
      } catch {
        if (mountedRef.current && seq === pairingSeqRef.current) {
          toast.error(t('settings.httpsCompanion.qrRenderFailed'))
        }
      }
    },
    onError: (err: unknown) => {
      if (!mountedRef.current) {
        return
      }
      toast.error(t('settings.httpsCompanion.pairingFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const serveMutation = useMutation({
    mutationFn: (payload: ConfigureLocalTailscaleServeRequest) =>
      api.post<ConfigureLocalTailscaleServeResponse>('/api/tailscale/local/serve', payload),
    onSuccess: async (res, variables) => {
      await Promise.allSettled([
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }),
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] })
      ])
      toast.success(
        res.message ||
          (variables.enable
            ? t('settings.httpsCompanion.serveEnabledToast')
            : t('settings.httpsCompanion.serveDisabledToast'))
      )
      if (mountedRef.current && variables.enable && pairing && !pairing.https_ready) {
        companionPairingMutation.mutate()
      }
    },
    onError: (err: unknown) => {
      toast.error(t('settings.httpsCompanion.serveActionFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  if (isLoading) {
    return (
      <Card>
        <CardHeader>
          <Skeleton className="h-5 w-60" />
          <Skeleton className="h-4 w-80" />
        </CardHeader>
        <CardContent>
          <Skeleton className="h-36 w-full" />
        </CardContent>
      </Card>
    )
  }

  const localRunning = Boolean(localStatus?.socket_detected && localStatus.backend_state === 'Running')
  const certDomains = Array.isArray(localStatus?.cert_domains) ? localStatus.cert_domains : []
  const serveHttpsActive = Boolean(localStatus?.serve_https_active)
  const serveCanConfigure = Boolean(localStatus?.serve_can_configure)
  const effectiveTailnetUrl = localStatus?.server_tailnet_url || overview?.server_tailnet_url || ''
  const httpsReady = Boolean(
    localStatus?.self_node?.https_ready || serveHttpsActive || effectiveTailnetUrl.startsWith('https://')
  )
  const fallbackCommand = localStatus?.serve_fallback_command || 'tailscale serve --bg http://127.0.0.1:9527'
  const pairingExpired = Boolean(pairing && qrDataUrl && secondsLeft === 0 && !companionPairingMutation.isPending)
  const minutes = Math.floor(secondsLeft / 60)
  const seconds = secondsLeft % 60
  const atsBlocked = Boolean(pairing && (pairing.ats_warning === 'http_only_ats_blocked' || !pairing.https_ready))

  return (
    <Card>
      <CardHeader className="flex flex-col gap-2 sm:flex-row sm:items-start sm:justify-between">
        <div className="space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <CardTitle className="flex items-center gap-2">
              <Smartphone aria-hidden="true" className="size-4 text-muted-foreground" />
              {t('settings.httpsCompanion.cardTitle')}
            </CardTitle>
            <HttpsStatusBadge httpsReady={httpsReady} serveHttpsActive={serveHttpsActive} t={t} />
          </div>
          <CardDescription>{t('settings.httpsCompanion.cardDescription')}</CardDescription>
        </div>
      </CardHeader>

      <CardContent>
        <div className="grid gap-4 lg:grid-cols-2">
          <TailscaleHttpsServePanel
            certDomains={certDomains}
            effectiveTailnetUrl={effectiveTailnetUrl}
            fallbackCommand={fallbackCommand}
            fallbackOpen={fallbackOpen}
            httpsReady={httpsReady}
            isAdmin={isAdmin}
            localRunning={localRunning}
            localStatus={localStatus}
            onCopy={copyText}
            onFallbackOpenChange={setFallbackOpen}
            onToggleServe={(enable) => serveMutation.mutate({ enable })}
            serveCanConfigure={serveCanConfigure}
            serveHttpsActive={serveHttpsActive}
            servePending={serveMutation.isPending}
            t={t}
          />

          <TailscaleIosPairingPanel
            atsBlocked={atsBlocked}
            effectiveTailnetUrl={effectiveTailnetUrl}
            isAdmin={isAdmin}
            minutes={minutes}
            onCopy={copyText}
            onEnableServe={() => serveMutation.mutate({ enable: true })}
            onGeneratePairing={() => companionPairingMutation.mutate()}
            pairing={pairing}
            pairingExpired={pairingExpired}
            pairingPending={companionPairingMutation.isPending}
            qrDataUrl={qrDataUrl}
            seconds={seconds}
            serveCanConfigure={serveCanConfigure}
            serveHttpsActive={serveHttpsActive}
            servePending={serveMutation.isPending}
            t={t}
          />
        </div>
      </CardContent>
    </Card>
  )
}
