import { useMutation, useQueryClient } from '@tanstack/react-query'
import {
  AlertTriangle,
  Bell,
  CheckCircle2,
  ChevronDown,
  Copy,
  ExternalLink,
  Info,
  Loader2,
  LogIn,
  Network,
  Radio,
  Save,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  Zap
} from 'lucide-react'
import QRCode from 'qrcode'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { CollapsibleContent } from '@/components/ui/collapsible-content'
import { Collapsible } from '@/components/ui/collapsible-root'
import { CollapsibleTrigger } from '@/components/ui/collapsible-trigger'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { api } from '@/lib/api-client'
import type {
  LocalTailscaleLoginRequest,
  LocalTailscaleLoginResponse,
  LocalTailscaleStatusResponse,
  TailnetOverviewResponse,
  TailscaleAdminConfigResponse,
  UpdateTailscaleConfigRequest
} from '@/lib/api-schema'
import { SSH_USERNAME_RE, TAILSCALE_SSH_ACL_EXAMPLE } from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'

interface TailscaleLocalSectionProps {
  config: TailscaleAdminConfigResponse | undefined
  isAdmin: boolean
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

export function TailscaleLocalSection({
  config,
  isAdmin,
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
  const activeAuthUrl = isLocalRunning ? null : loginAuthUrl || localStatus?.auth_url || null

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
      const payload: UpdateTailscaleConfigRequest = {
        enabled: config?.enabled ?? false,
        provider: config?.provider || 'tailscale',
        api_base_url: config?.api_base_url || 'https://api.tailscale.com',
        tailnet: config?.tailnet || '-',
        preferred_server_url: config?.preferred_server_url ?? '',
        auth_enabled: config?.auth_enabled ?? false,
        auto_provision_role: config?.auto_provision_role ?? '',
        discovery_enabled: nextEnabled,
        ssh_deploy_enabled: config?.ssh_deploy_enabled,
        ssh_default_user: config?.ssh_default_user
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
            {isControlOnly && (
              <Badge className="border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-400" variant="outline">
                {t('settings.local.statusControlApiOnly')}
              </Badge>
            )}
            {isNeedsLogin && (
              <Badge
                className="border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-400"
                variant="outline"
              >
                {localStatus?.socket_writable
                  ? t('settings.local.statusNeedsLogin', { state: localStatus.backend_state })
                  : t('settings.local.statusReadOnlySocket')}
              </Badge>
            )}
            {!(isLocalRunning || isControlOnly || isNeedsLogin) && (
              <Badge variant="secondary">{t('settings.local.statusUnavailable')}</Badge>
            )}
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
                    onCopy={copyText}
                    value={localStatus.server_tailnet_url}
                  />
                )}
                {localStatus.knock_url && (
                  <CopyableSnippet
                    label={t('settings.local.knockUrlLabel')}
                    onCopy={copyText}
                    value={localStatus.knock_url}
                  />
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
                  disabled={discoveryToggleMutation.isPending}
                  id="tailscale-local-discovery-enabled"
                  onCheckedChange={(checked) => discoveryToggleMutation.mutate(Boolean(checked))}
                />
              </div>
            )}
          </div>
        )}

        {isNeedsLogin && localStatus && (
          <div className="space-y-4">
            {localStatus.socket_writable ? (
              <div className="space-y-4 rounded-lg border bg-muted/20 p-4">
                <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                  <div className="space-y-1">
                    <p className="font-medium text-sm">{t('settings.local.needsLoginTitle')}</p>
                    <p className="text-muted-foreground text-xs">{t('settings.local.needsLoginDesc')}</p>
                  </div>
                  {isAdmin && (
                    <Button
                      className="shrink-0"
                      disabled={loginMutation.isPending}
                      onClick={handleStartLogin}
                      size="sm"
                      type="button"
                    >
                      {loginMutation.isPending ? (
                        <Loader2 aria-hidden="true" className="size-4 animate-spin" />
                      ) : (
                        <LogIn aria-hidden="true" className="size-4" />
                      )}
                      {loginMutation.isPending
                        ? t('settings.local.loggingIn')
                        : activeAuthUrl
                          ? t('settings.local.regenerateAuthUrl')
                          : t('settings.local.loginButton')}
                    </Button>
                  )}
                </div>

                {isAdmin && (
                  <Collapsible onOpenChange={setAdvancedOpen} open={advancedOpen}>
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
                          onChange={(e) => setControlUrl(e.target.value)}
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
                          onChange={(e) => setHostname(e.target.value)}
                          placeholder="serverbee"
                          value={hostname}
                        />
                        <p className="text-[11px] text-muted-foreground">{t('settings.local.hostnameHint')}</p>
                      </div>
                    </CollapsibleContent>
                  </Collapsible>
                )}

                {activeAuthUrl && (
                  <div className="flex flex-col gap-4 rounded-lg border bg-background p-4 sm:flex-row sm:items-center sm:justify-between">
                    <div className="min-w-0 flex-1 space-y-3">
                      <div className="space-y-1">
                        <p className="font-medium text-sm">{t('settings.local.authReadyTitle')}</p>
                        <p className="text-muted-foreground text-xs">{t('settings.local.authReadyDesc')}</p>
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          nativeButton={false}
                          render={<a href={activeAuthUrl} rel="noopener noreferrer" target="_blank" />}
                          size="sm"
                        >
                          <ExternalLink aria-hidden="true" className="size-3.5" />
                          {t('settings.local.openAuthLink')}
                        </Button>
                        <Button onClick={() => copyText(activeAuthUrl)} size="sm" type="button" variant="outline">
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
                        <img
                          alt={t('settings.local.authQrAlt')}
                          className="size-36"
                          height={144}
                          src={qrDataUrl}
                          width={144}
                        />
                      </div>
                    )}
                  </div>
                )}
              </div>
            ) : (
              <div className="space-y-3 rounded-lg border border-amber-500/40 bg-amber-500/5 p-4">
                <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                  <div className="flex items-start gap-2.5">
                    <ShieldAlert
                      aria-hidden="true"
                      className="mt-0.5 size-4 shrink-0 text-amber-600 dark:text-amber-400"
                    />
                    <div className="space-y-1">
                      <p className="font-medium text-amber-800 text-sm dark:text-amber-300">
                        {t('settings.local.readOnlyTitle')}
                      </p>
                      <p className="text-amber-700/90 text-xs dark:text-amber-300/90">
                        {t('settings.local.readOnlyDesc', {
                          path: localStatus.socket_path || '/var/run/tailscale/tailscaled.sock'
                        })}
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

                <div className="grid gap-3 sm:grid-cols-2">
                  <CopyableSnippet
                    label={t('settings.local.readOnlyHostFix')}
                    onCopy={copyText}
                    value={OPERATOR_FIX_CMD}
                  />
                  <CopyableSnippet
                    label={t('settings.local.readOnlyDockerFix')}
                    onCopy={copyText}
                    value={DOCKER_MOUNT_HINT}
                  />
                </div>
              </div>
            )}
          </div>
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
          <div className="space-y-3 rounded-lg border border-dashed p-4">
            <div className="flex items-start gap-2.5">
              <Terminal aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
              <div className="space-y-1">
                <p className="font-medium text-sm">{t('settings.local.unavailableTitle')}</p>
                <p className="text-muted-foreground text-xs">{t('settings.local.unavailableDesc')}</p>
              </div>
            </div>
            <div className="grid gap-3 sm:grid-cols-2">
              <CopyableSnippet
                label={t('settings.local.unavailableHostHint')}
                onCopy={copyText}
                value="sudo tailscale up"
              />
              <CopyableSnippet
                label={t('settings.local.unavailableDockerHint')}
                onCopy={copyText}
                value={DOCKER_MOUNT_HINT}
              />
            </div>
            <div className="flex items-center gap-1.5 text-muted-foreground text-xs">
              <CheckCircle2 aria-hidden="true" className="size-3.5 shrink-0" />
              <span>{t('settings.local.unavailableFallbackHint')}</span>
            </div>
          </div>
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
      const payload: UpdateTailscaleConfigRequest = {
        enabled: config?.enabled ?? false,
        provider: config?.provider || 'tailscale',
        api_base_url: config?.api_base_url || 'https://api.tailscale.com',
        tailnet: config?.tailnet || '-',
        preferred_server_url: config?.preferred_server_url ?? '',
        auth_enabled: config?.auth_enabled ?? false,
        auto_provision_role: config?.auto_provision_role ?? '',
        discovery_enabled: config?.discovery_enabled ?? true,
        ssh_deploy_enabled: patch.ssh_deploy_enabled ?? sshDeployEnabled,
        ssh_default_user: patch.ssh_default_user ?? savedDefaultUser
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
            <Badge
              className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400"
              variant="outline"
            >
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
            disabled={isLoading || updateMutation.isPending}
            id="tailscale-ssh-deploy-enabled"
            onCheckedChange={(checked) => updateMutation.mutate({ ssh_deploy_enabled: Boolean(checked) })}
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
                disabled={isLoading || updateMutation.isPending}
                id="tailscale-ssh-default-user"
                onChange={(e) => setDefaultUser(e.target.value)}
                placeholder="root"
                value={defaultUser}
              />
              <Button
                disabled={isLoading || updateMutation.isPending || !userDirty || !userValid}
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
              <ChevronDown aria-hidden="true" className={cn('size-3.5 transition-transform', aclOpen && 'rotate-180')} />
              {t('settings.sshDeploy.aclExampleToggle')}
            </CollapsibleTrigger>
            <Button onClick={copyAclExample} size="xs" type="button" variant="outline">
              <Copy aria-hidden="true" className="size-3" />
              {t('settings.sshDeploy.copyAcl')}
            </Button>
          </div>
          <CollapsibleContent className="mt-2.5 space-y-2">
            <p className="text-muted-foreground text-xs">{t('settings.sshDeploy.aclExampleHint')}</p>
            <pre className="overflow-x-auto rounded-lg border bg-zinc-950 p-3 font-mono text-xs text-zinc-100 leading-relaxed">
              <code>{TAILSCALE_SSH_ACL_EXAMPLE}</code>
            </pre>
          </CollapsibleContent>
        </Collapsible>
      </CardContent>
    </Card>
  )
}
