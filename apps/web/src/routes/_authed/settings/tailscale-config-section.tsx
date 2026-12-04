import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { CheckCircle2, ChevronDown, KeyRound, PlugZap, Save, ShieldCheck, XCircle } from 'lucide-react'
import { type FormEvent, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { CollapsibleContent } from '@/components/ui/collapsible-content'
import { Collapsible } from '@/components/ui/collapsible-root'
import { CollapsibleTrigger } from '@/components/ui/collapsible-trigger'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { api } from '@/lib/api-client'
import type {
  TailscaleAdminConfigResponse,
  TailscaleAuthMode,
  TailscaleConnectionTestResponse,
  TestTailscaleConfigRequest,
  UpdateTailscaleConfigRequest
} from '@/lib/api-schema'
import { parseTailscaleAclTags } from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'

const AUTO_PROVISION_DISABLED_VALUE = '__disabled__'

interface TailscaleConfigSectionProps {
  config: TailscaleAdminConfigResponse | undefined
  defaultCollapsed?: boolean
  isLoading: boolean
}

function TailscaleAuthModeSelector({
  effectiveAuthMode,
  isLoading,
  onSelectAuthMode,
  t
}: {
  effectiveAuthMode: TailscaleAuthMode
  isLoading: boolean
  onSelectAuthMode: (mode: TailscaleAuthMode) => void
  t: TFunction
}) {
  return (
    <div className="space-y-2">
      <p className="font-medium text-sm">{t('settings.authModeLabel')}</p>
      <div className="grid gap-2.5 sm:grid-cols-2">
        <button
          className={cn(
            'flex flex-col gap-1 rounded-lg border p-3 text-left transition-colors',
            effectiveAuthMode === 'api_key'
              ? 'border-primary bg-primary/5 ring-1 ring-primary'
              : 'border-border hover:bg-muted/40'
          )}
          disabled={isLoading}
          onClick={() => onSelectAuthMode('api_key')}
          type="button"
        >
          <div className="flex items-center justify-between gap-2">
            <span className="flex items-center gap-1.5 font-medium text-sm">
              <KeyRound aria-hidden="true" className="size-3.5" />
              {t('settings.authModeApiKey')}
            </span>
          </div>
          <p className="text-muted-foreground text-xs">{t('settings.authModeApiKeyDesc')}</p>
        </button>

        <button
          className={cn(
            'flex flex-col gap-1 rounded-lg border p-3 text-left transition-colors',
            effectiveAuthMode === 'oauth'
              ? 'border-primary bg-primary/5 ring-1 ring-primary'
              : 'border-border hover:bg-muted/40'
          )}
          disabled={isLoading}
          onClick={() => onSelectAuthMode('oauth')}
          type="button"
        >
          <div className="flex items-center justify-between gap-2">
            <span className="flex items-center gap-1.5 font-medium text-sm">
              <ShieldCheck aria-hidden="true" className="size-3.5" />
              {t('settings.authModeOauth')}
            </span>
            <Badge
              className="border-emerald-500/30 bg-emerald-500/10 text-[10px] text-emerald-700 dark:text-emerald-400"
              variant="outline"
            >
              {t('settings.authModeOauthRecommended')}
            </Badge>
          </div>
          <p className="text-muted-foreground text-xs">{t('settings.authModeOauthDesc')}</p>
        </button>
      </div>
    </div>
  )
}

function TailscaleOAuthSecretFields({
  hasOauthClientSecret,
  isLoading,
  oauthClientSecret,
  onOauthClientSecretChange,
  t,
  testResult
}: {
  hasOauthClientSecret: boolean
  isLoading: boolean
  oauthClientSecret: string
  onOauthClientSecretChange: (value: string) => void
  t: TFunction
  testResult: TailscaleConnectionTestResponse | null
}) {
  const oauthSuccess = Boolean(testResult?.success && testResult.auth_mode === 'oauth')
  return (
    <div className="space-y-4">
      <div className="space-y-1.5">
        <div className="flex items-center justify-between gap-2">
          <label className="font-medium text-sm" htmlFor="tailscale-oauth-client-secret">
            {t('settings.oauthClientSecretLabel')}
          </label>
          {hasOauthClientSecret && (
            <Badge
              className="border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
              variant="outline"
            >
              {t('settings.apiKeySavedBadge')}
            </Badge>
          )}
        </div>
        <Input
          autoComplete="new-password"
          disabled={isLoading}
          id="tailscale-oauth-client-secret"
          onChange={(e) => onOauthClientSecretChange(e.target.value)}
          placeholder={
            hasOauthClientSecret ? t('settings.oauthSecretPlaceholderSet') : t('settings.oauthSecretPlaceholderEmpty')
          }
          type="password"
          value={oauthClientSecret}
        />
        <p className="text-muted-foreground text-xs">{t('settings.oauthClientSecretHint')}</p>
      </div>

      <div className="space-y-2 rounded-lg border bg-muted/25 p-3.5 text-xs">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="font-semibold text-foreground">{t('settings.oauthScopesTitle')}</span>
          <span className="text-[11px] text-muted-foreground">{t('settings.oauthTokenRotationNote')}</span>
        </div>
        <div className="flex flex-wrap gap-2">
          <Badge
            className={cn(
              'font-mono text-[11px]',
              oauthSuccess && 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400'
            )}
            variant="outline"
          >
            <CheckCircle2 aria-hidden="true" className="size-3" />
            devices:core:read
          </Badge>
          <Badge
            className={cn(
              'font-mono text-[11px]',
              oauthSuccess &&
                testResult?.can_mint_auth_keys &&
                'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400'
            )}
            variant="outline"
          >
            <CheckCircle2 aria-hidden="true" className="size-3" />
            auth_keys:write
          </Badge>
        </div>
        <p className="text-muted-foreground">{t('settings.oauthScopesHint')}</p>
      </div>
    </div>
  )
}

function TailscaleConnectionTestOutput({
  t,
  testResult
}: {
  t: TFunction
  testResult: TailscaleConnectionTestResponse
}) {
  const showDiag = Boolean(
    testResult.auth_mode || typeof testResult.can_mint_auth_keys === 'boolean' || testResult.resolved_headscale_user
  )
  return (
    <output
      className={`block space-y-2 rounded-md border px-3 py-2.5 text-xs ${
        testResult.success
          ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
          : 'border-destructive/30 bg-destructive/10 text-destructive'
      }`}
    >
      <div className="flex items-center gap-2">
        {testResult.success ? (
          <CheckCircle2 aria-hidden="true" className="size-4 shrink-0" />
        ) : (
          <XCircle aria-hidden="true" className="size-4 shrink-0" />
        )}
        <span>
          {testResult.success
            ? `${t('settings.testSuccess', { count: testResult.device_count })} — ${testResult.message}`
            : testResult.message}
        </span>
      </div>
      {showDiag && (
        <div className="flex flex-wrap items-center gap-1.5 pl-6">
          {testResult.auth_mode && (
            <Badge className="font-mono text-[10px]" variant="outline">
              {t('settings.testDiagAuthMode', {
                mode: testResult.auth_mode === 'oauth' ? t('settings.authModeOauth') : t('settings.authModeApiKey')
              })}
            </Badge>
          )}
          {typeof testResult.can_mint_auth_keys === 'boolean' && (
            <Badge
              className={cn(
                'text-[10px]',
                testResult.can_mint_auth_keys
                  ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-800 dark:text-emerald-300'
                  : 'border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300'
              )}
              variant="outline"
            >
              {testResult.can_mint_auth_keys ? t('settings.testDiagCanMintYes') : t('settings.testDiagCanMintNo')}
            </Badge>
          )}
          {testResult.resolved_headscale_user && (
            <Badge className="font-mono text-[10px]" variant="outline">
              {t('settings.testDiagHeadscaleUser', { user: testResult.resolved_headscale_user })}
            </Badge>
          )}
        </div>
      )}
    </output>
  )
}

function TailscaleServeAuthFields({
  authEnabled,
  autoProvisionRole,
  isLoading,
  onAuthEnabledChange,
  onAutoProvisionRoleChange,
  t
}: {
  authEnabled: boolean
  autoProvisionRole: string
  isLoading: boolean
  onAuthEnabledChange: (checked: boolean) => void
  onAutoProvisionRoleChange: (value: string) => void
  t: TFunction
}) {
  return (
    <div className="space-y-4">
      <h3 className="font-semibold text-sm">{t('settings.authSectionTitle')}</h3>

      <div className="flex items-center justify-between gap-4">
        <div className="space-y-0.5">
          <label className="font-medium text-sm" htmlFor="tailscale-auth-enabled">
            {t('settings.authEnabledLabel')}
          </label>
          <p className="text-muted-foreground text-xs">{t('settings.authEnabledHint')}</p>
        </div>
        <Switch
          aria-label={t('settings.authEnabledLabel')}
          checked={authEnabled}
          disabled={isLoading}
          id="tailscale-auth-enabled"
          onCheckedChange={(checked) => onAuthEnabledChange(Boolean(checked))}
        />
      </div>

      <div className="max-w-sm space-y-1.5">
        <label className="font-medium text-sm" htmlFor="tailscale-auto-provision-role">
          {t('settings.autoProvisionRoleLabel')}
        </label>
        <Select
          items={{
            [AUTO_PROVISION_DISABLED_VALUE]: t('settings.autoProvisionDisabled'),
            member: t('settings.autoProvisionMember')
          }}
          onValueChange={(value) => {
            onAutoProvisionRoleChange(!value || value === AUTO_PROVISION_DISABLED_VALUE ? '' : value)
          }}
          value={autoProvisionRole || AUTO_PROVISION_DISABLED_VALUE}
        >
          <SelectTrigger
            aria-label={t('settings.autoProvisionRoleLabel')}
            className="w-full"
            id="tailscale-auto-provision-role"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={AUTO_PROVISION_DISABLED_VALUE}>{t('settings.autoProvisionDisabled')}</SelectItem>
            <SelectItem value="member">{t('settings.autoProvisionMember')}</SelectItem>
          </SelectContent>
        </Select>
        <p className="text-muted-foreground text-xs">{t('settings.autoProvisionHint')}</p>
      </div>
    </div>
  )
}

function TailscalePreferredUrlField({
  isLoading,
  onChange,
  t,
  value
}: {
  isLoading: boolean
  onChange: (value: string) => void
  t: TFunction
  value: string
}) {
  return (
    <div className="space-y-1.5">
      <label className="font-medium text-sm" htmlFor="tailscale-preferred-server-url">
        {t('settings.preferredServerUrlLabel')}
      </label>
      <Input
        autoComplete="off"
        disabled={isLoading}
        id="tailscale-preferred-server-url"
        onChange={(e) => onChange(e.target.value)}
        placeholder={t('settings.preferredServerUrlPlaceholder')}
        value={value}
      />
      <p className="text-muted-foreground text-xs">{t('settings.preferredServerUrlHint')}</p>
    </div>
  )
}

export function TailscaleConfigSection({ config, defaultCollapsed = false, isLoading }: TailscaleConfigSectionProps) {
  const { t } = useTranslation('tailscale')
  const queryClient = useQueryClient()

  const [open, setOpen] = useState(!defaultCollapsed)
  const [hasToggled, setHasToggled] = useState(false)
  const [enabled, setEnabled] = useState(false)
  const [discoveryEnabled, setDiscoveryEnabled] = useState(true)
  const [provider, setProvider] = useState('tailscale')
  const [authMode, setAuthMode] = useState<TailscaleAuthMode>('api_key')
  const [apiBaseUrl, setApiBaseUrl] = useState('https://api.tailscale.com')
  const [tailnet, setTailnet] = useState('-')
  const [apiKey, setApiKey] = useState('')
  const [oauthClientId, setOauthClientId] = useState('')
  const [oauthClientSecret, setOauthClientSecret] = useState('')
  const [bareMetalDefaultTagsInput, setBareMetalDefaultTagsInput] = useState('')
  const [headscaleUser, setHeadscaleUser] = useState('')
  const [preferredServerUrl, setPreferredServerUrl] = useState('')
  const [authEnabled, setAuthEnabled] = useState(false)
  const [autoProvisionRole, setAutoProvisionRole] = useState('')
  const [testResult, setTestResult] = useState<TailscaleConnectionTestResponse | null>(null)

  useEffect(() => {
    if (!hasToggled) {
      setOpen(!defaultCollapsed)
    }
  }, [defaultCollapsed, hasToggled])

  useEffect(() => {
    if (!config) {
      return
    }
    const nextProvider = config.provider || 'tailscale'
    const nextAuthMode: TailscaleAuthMode =
      nextProvider === 'tailscale' && config.auth_mode === 'oauth' ? 'oauth' : 'api_key'
    setEnabled(config.enabled)
    setDiscoveryEnabled(config.discovery_enabled ?? true)
    setProvider(nextProvider)
    setAuthMode(nextAuthMode)
    setApiBaseUrl(config.api_base_url || 'https://api.tailscale.com')
    setTailnet(config.tailnet || '-')
    setOauthClientId(config.oauth_client_id || '')
    setOauthClientSecret('')
    setBareMetalDefaultTagsInput((config.bare_metal_default_tags ?? []).join(', '))
    setHeadscaleUser(config.headscale_user || '')
    setPreferredServerUrl(config.preferred_server_url || '')
    setAuthEnabled(config.auth_enabled)
    setAutoProvisionRole(config.auto_provision_role || '')
    setApiKey('')
  }, [config])

  const saveMutation = useMutation({
    mutationFn: (payload: UpdateTailscaleConfigRequest) =>
      api.put<TailscaleAdminConfigResponse>('/api/tailscale/config', payload),
    onSuccess: (updated) => {
      setApiKey('')
      setOauthClientSecret('')
      queryClient.setQueryData(['tailscale', 'config'], updated)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }).catch(() => undefined)
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }).catch(() => undefined)
      toast.success(t('settings.savedToast'))
    },
    onError: (err: unknown) => {
      toast.error(t('settings.saveFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const testMutation = useMutation({
    mutationFn: (payload: TestTailscaleConfigRequest) =>
      api.post<TailscaleConnectionTestResponse>('/api/tailscale/test', payload),
    onSuccess: (result) => {
      setTestResult(result)
      if (result.success) {
        toast.success(t('settings.testSuccess', { count: result.device_count }))
      } else {
        toast.error(t('settings.testFailed'), { description: result.message })
      }
    },
    onError: (err: unknown) => {
      const message = err instanceof Error ? err.message : t('settings.testFailed')
      setTestResult({ success: false, device_count: 0, message })
      toast.error(t('settings.testFailed'), { description: message })
    }
  })

  const effectiveAuthMode: TailscaleAuthMode = provider === 'headscale' ? 'api_key' : authMode
  const parsedBareMetalTags = parseTailscaleAclTags(bareMetalDefaultTagsInput)

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault()
    if (!config) {
      return
    }
    if (parsedBareMetalTags.invalid.length > 0) {
      toast.error(t('settings.bareMetalTagsInvalid', { tags: parsedBareMetalTags.invalid.join(', ') }))
      return
    }
    const trimmedKey = apiKey.trim()
    const trimmedOauthSecret = oauthClientSecret.trim()
    saveMutation.mutate({
      enabled,
      discovery_enabled: discoveryEnabled,
      provider,
      auth_mode: effectiveAuthMode,
      api_base_url: apiBaseUrl.trim() || 'https://api.tailscale.com',
      tailnet: tailnet.trim() || '-',
      api_key: trimmedKey ? trimmedKey : undefined,
      oauth_client_id: oauthClientId.trim(),
      oauth_client_secret: trimmedOauthSecret ? trimmedOauthSecret : undefined,
      bare_metal_default_tags: parsedBareMetalTags.tags,
      headscale_user: headscaleUser.trim(),
      preferred_server_url: preferredServerUrl.trim(),
      auth_enabled: authEnabled,
      auto_provision_role: autoProvisionRole,
      ssh_deploy_enabled: config?.ssh_deploy_enabled,
      ssh_default_user: config?.ssh_default_user
    })
  }

  const handleTestConnection = () => {
    const trimmedKey = apiKey.trim()
    const trimmedOauthSecret = oauthClientSecret.trim()
    testMutation.mutate({
      provider,
      auth_mode: effectiveAuthMode,
      api_base_url: apiBaseUrl.trim() || undefined,
      tailnet: tailnet.trim() || undefined,
      api_key: trimmedKey || undefined,
      oauth_client_id: oauthClientId.trim() || undefined,
      oauth_client_secret: trimmedOauthSecret || undefined,
      headscale_user: headscaleUser.trim() || undefined
    })
  }

  return (
    <Card>
      <Collapsible
        onOpenChange={(next) => {
          setHasToggled(true)
          setOpen(next)
        }}
        open={open}
      >
        <CardHeader className="flex flex-row items-start justify-between gap-4">
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <CardTitle>{t('settings.adminCardTitle')}</CardTitle>
              <Badge variant="outline">{t('settings.optionalBadge')}</Badge>
            </div>
            <CardDescription>{t('settings.adminCardDescription')}</CardDescription>
          </div>
          <CollapsibleTrigger
            render={
              <Button size="sm" type="button" variant="ghost">
                <ChevronDown aria-hidden="true" className={cn('size-4 transition-transform', open && 'rotate-180')} />
                {open ? t('settings.collapse') : t('settings.expand')}
              </Button>
            }
          />
        </CardHeader>
        <CollapsibleContent>
          <CardContent>
            <form className="space-y-6" onSubmit={handleSubmit}>
              <div className="flex items-center justify-between gap-4">
                <div className="space-y-0.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-discovery-enabled">
                    {t('settings.discoveryEnabledLabel')}
                  </label>
                  <p className="text-muted-foreground text-xs">{t('settings.discoveryEnabledHint')}</p>
                </div>
                <Switch
                  aria-label={t('settings.discoveryEnabledLabel')}
                  checked={discoveryEnabled}
                  disabled={isLoading}
                  id="tailscale-discovery-enabled"
                  onCheckedChange={(checked) => setDiscoveryEnabled(Boolean(checked))}
                />
              </div>

              <Separator />

              <div className="flex items-center justify-between gap-4">
                <div className="space-y-0.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-enabled">
                    {t('settings.enabledLabel')}
                  </label>
                  <p className="text-muted-foreground text-xs">{t('settings.enabledHint')}</p>
                </div>
                <Switch
                  aria-label={t('settings.enabledLabel')}
                  checked={enabled}
                  disabled={isLoading}
                  id="tailscale-enabled"
                  onCheckedChange={(checked) => setEnabled(Boolean(checked))}
                />
              </div>

              <div className="grid gap-4 sm:grid-cols-2">
                <div className="space-y-1.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-provider">
                    {t('settings.providerLabel')}
                  </label>
                  <Select
                    items={{
                      tailscale: t('settings.providerTailscale'),
                      headscale: t('settings.providerHeadscale')
                    }}
                    onValueChange={(value) => {
                      if (!value) {
                        return
                      }
                      setProvider(value)
                      if (value === 'headscale') {
                        setAuthMode('api_key')
                      } else if (value === 'tailscale' && !apiBaseUrl.trim()) {
                        setApiBaseUrl('https://api.tailscale.com')
                      }
                    }}
                    value={provider}
                  >
                    <SelectTrigger aria-label={t('settings.providerLabel')} className="w-full" id="tailscale-provider">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="tailscale">{t('settings.providerTailscale')}</SelectItem>
                      <SelectItem value="headscale">{t('settings.providerHeadscale')}</SelectItem>
                    </SelectContent>
                  </Select>
                </div>

                <div className="space-y-1.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-tailnet">
                    {t('settings.tailnetLabel')}
                  </label>
                  <Input
                    autoComplete="off"
                    disabled={isLoading}
                    id="tailscale-tailnet"
                    onChange={(e) => setTailnet(e.target.value)}
                    placeholder={t('settings.tailnetPlaceholder')}
                    value={tailnet}
                  />
                  <p className="text-muted-foreground text-xs">{t('settings.tailnetHint')}</p>
                </div>
              </div>

              {provider === 'tailscale' && (
                <TailscaleAuthModeSelector
                  effectiveAuthMode={effectiveAuthMode}
                  isLoading={isLoading}
                  onSelectAuthMode={setAuthMode}
                  t={t}
                />
              )}

              <div className="grid gap-4 sm:grid-cols-2">
                <div className="space-y-1.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-api-base-url">
                    {t('settings.apiBaseUrlLabel')}
                  </label>
                  <Input
                    autoComplete="off"
                    disabled={isLoading}
                    id="tailscale-api-base-url"
                    onChange={(e) => setApiBaseUrl(e.target.value)}
                    placeholder={
                      provider === 'headscale' ? 'https://headscale.example.com' : 'https://api.tailscale.com'
                    }
                    value={apiBaseUrl}
                  />
                  <p className="text-muted-foreground text-xs">
                    {provider === 'headscale'
                      ? t('settings.apiBaseUrlHintHeadscale')
                      : t('settings.apiBaseUrlHintTailscale')}
                  </p>
                </div>

                {effectiveAuthMode === 'api_key' ? (
                  <div className="space-y-1.5">
                    <div className="flex items-center justify-between gap-2">
                      <label className="font-medium text-sm" htmlFor="tailscale-api-key">
                        {t('settings.apiKeyLabel')}
                      </label>
                      {config?.has_api_key && (
                        <Badge
                          className="border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                          variant="outline"
                        >
                          {t('settings.apiKeySavedBadge')}
                        </Badge>
                      )}
                    </div>
                    <Input
                      autoComplete="new-password"
                      disabled={isLoading}
                      id="tailscale-api-key"
                      onChange={(e) => setApiKey(e.target.value)}
                      placeholder={
                        config?.has_api_key ? t('settings.apiKeyPlaceholderSet') : t('settings.apiKeyPlaceholderEmpty')
                      }
                      type="password"
                      value={apiKey}
                    />
                    <p className="text-muted-foreground text-xs">{t('settings.apiKeyHint')}</p>
                  </div>
                ) : (
                  <div className="space-y-1.5">
                    <label className="font-medium text-sm" htmlFor="tailscale-oauth-client-id">
                      {t('settings.oauthClientIdLabel')}
                    </label>
                    <Input
                      autoComplete="off"
                      className="font-mono text-xs"
                      disabled={isLoading}
                      id="tailscale-oauth-client-id"
                      onChange={(e) => setOauthClientId(e.target.value)}
                      placeholder={t('settings.oauthClientIdPlaceholder')}
                      value={oauthClientId}
                    />
                    <p className="text-muted-foreground text-xs">{t('settings.oauthClientIdHint')}</p>
                  </div>
                )}
              </div>

              {effectiveAuthMode === 'oauth' && (
                <TailscaleOAuthSecretFields
                  hasOauthClientSecret={Boolean(config?.has_oauth_client_secret)}
                  isLoading={isLoading}
                  oauthClientSecret={oauthClientSecret}
                  onOauthClientSecretChange={setOauthClientSecret}
                  t={t}
                  testResult={testResult}
                />
              )}

              <div className="grid gap-4 sm:grid-cols-2">
                <div className="space-y-1.5">
                  <label className="font-medium text-sm" htmlFor="tailscale-bare-metal-default-tags">
                    {t('settings.bareMetalDefaultTagsLabel')}
                  </label>
                  <Input
                    aria-invalid={parsedBareMetalTags.invalid.length > 0}
                    autoComplete="off"
                    className="font-mono text-xs"
                    disabled={isLoading}
                    id="tailscale-bare-metal-default-tags"
                    onChange={(e) => setBareMetalDefaultTagsInput(e.target.value)}
                    placeholder="tag:serverbee-agent"
                    value={bareMetalDefaultTagsInput}
                  />
                  <p
                    className={cn(
                      'text-xs',
                      parsedBareMetalTags.invalid.length > 0 ? 'text-destructive' : 'text-muted-foreground'
                    )}
                  >
                    {parsedBareMetalTags.invalid.length > 0
                      ? t('settings.bareMetalTagsInvalid', { tags: parsedBareMetalTags.invalid.join(', ') })
                      : t('settings.bareMetalDefaultTagsHint')}
                  </p>
                </div>

                {provider === 'headscale' ? (
                  <div className="space-y-1.5">
                    <label className="font-medium text-sm" htmlFor="tailscale-headscale-user">
                      {t('settings.headscaleUserLabel')}
                    </label>
                    <Input
                      autoComplete="off"
                      disabled={isLoading}
                      id="tailscale-headscale-user"
                      onChange={(e) => setHeadscaleUser(e.target.value)}
                      placeholder={t('settings.headscaleUserPlaceholder')}
                      value={headscaleUser}
                    />
                    <p className="text-muted-foreground text-xs">{t('settings.headscaleUserHint')}</p>
                  </div>
                ) : (
                  <TailscalePreferredUrlField
                    isLoading={isLoading}
                    onChange={setPreferredServerUrl}
                    t={t}
                    value={preferredServerUrl}
                  />
                )}
              </div>

              {provider === 'headscale' && (
                <TailscalePreferredUrlField
                  isLoading={isLoading}
                  onChange={setPreferredServerUrl}
                  t={t}
                  value={preferredServerUrl}
                />
              )}

              <Separator />

              <TailscaleServeAuthFields
                authEnabled={authEnabled}
                autoProvisionRole={autoProvisionRole}
                isLoading={isLoading}
                onAuthEnabledChange={setAuthEnabled}
                onAutoProvisionRoleChange={setAutoProvisionRole}
                t={t}
              />

              {testResult && <TailscaleConnectionTestOutput t={t} testResult={testResult} />}

              <div className="flex flex-wrap items-center justify-end gap-2">
                <Button
                  disabled={isLoading || testMutation.isPending}
                  onClick={handleTestConnection}
                  size="sm"
                  type="button"
                  variant="outline"
                >
                  <PlugZap aria-hidden="true" className="mr-1.5 size-4" />
                  {testMutation.isPending ? t('settings.testingConnection') : t('settings.testConnection')}
                </Button>
                <Button disabled={!config || isLoading || saveMutation.isPending} size="sm" type="submit">
                  <Save aria-hidden="true" className="mr-1.5 size-4" />
                  {saveMutation.isPending ? t('settings.saving') : t('settings.save')}
                </Button>
              </div>
            </form>
          </CardContent>
        </CollapsibleContent>
      </Collapsible>
    </Card>
  )
}
