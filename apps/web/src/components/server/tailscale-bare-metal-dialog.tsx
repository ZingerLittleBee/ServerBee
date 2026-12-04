import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  AlertTriangle,
  ArrowRight,
  Box,
  Check,
  CheckCircle2,
  ChevronDown,
  Clock,
  Copy,
  ExternalLink,
  KeyRound,
  Loader2,
  Radio,
  RotateCcw,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Terminal
} from 'lucide-react'
import { type FormEvent, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import {
  AgentCapabilityPicker,
  ALL_AGENT_CAPABILITY_KEYS,
  DEFAULT_AGENT_CAPABILITY_KEYS,
  resolveAgentCapabilitySelection
} from '@/components/server/agent-capability-picker'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { CollapsibleContent } from '@/components/ui/collapsible-content'
import { Collapsible } from '@/components/ui/collapsible-root'
import { CollapsibleTrigger } from '@/components/ui/collapsible-trigger'
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { subscribeBrowserMessage } from '@/hooks/use-servers-ws'
import { api } from '@/lib/api-client'
import type {
  BareMetalErrorCode,
  BareMetalOnboardingMode,
  GenerateBareMetalScriptRequest,
  GenerateBareMetalScriptResponse,
  LocalTailscaleStatusResponse,
  ServerGroup,
  TailnetOverviewResponse,
  TailscaleAdminConfigResponse,
  TailscaleDiscoveryListResponse
} from '@/lib/api-schema'
import { refreshServerCatalog } from '@/lib/server-catalog'
import {
  extractBareMetalErrorCode,
  isTailscaleControlConfigured,
  parseTailscaleAclTags,
  RFC1123_HOSTNAME_RE,
  TAILSCALE_TAG_OWNERS_ACL_EXAMPLE
} from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'

const SERVER_TAG_SPLIT_RE = /[\s,]+/
const SERVER_TAG_VALID_RE = /^[A-Za-z0-9_.-]+$/

function parseServerTags(raw: string): { error: string | null; tags: string[] } {
  const parts = raw
    .split(SERVER_TAG_SPLIT_RE)
    .map((item) => item.trim())
    .filter(Boolean)
  const seen = new Set<string>()
  const tags: string[] = []
  for (const tag of parts) {
    if (tag.length > 16) {
      return { tags: [], error: 'tags_validation_too_long' }
    }
    if (!SERVER_TAG_VALID_RE.test(tag)) {
      return { tags: [], error: 'tags_validation_invalid_char' }
    }
    if (seen.has(tag)) {
      continue
    }
    seen.add(tag)
    tags.push(tag)
  }
  if (tags.length > 8) {
    return { tags: [], error: 'tags_validation_too_many' }
  }
  return { tags, error: null }
}

function formatCountdown(expiresAt: string, nowMs: number): { expired: boolean; text: string } {
  const target = Date.parse(expiresAt)
  if (Number.isNaN(target)) {
    return { expired: false, text: '10:00' }
  }
  const diffSecs = Math.floor((target - nowMs) / 1000)
  if (diffSecs <= 0) {
    return { expired: true, text: '00:00' }
  }
  const mins = Math.floor(diffSecs / 60)
  const secs = diffSecs % 60
  return {
    expired: false,
    text: `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`
  }
}

interface BareMetalErrorState {
  code: BareMetalErrorCode | null
  message: string
}

interface TailscaleBareMetalPanelProps {
  config: TailscaleAdminConfigResponse | undefined
  discoveries: TailscaleDiscoveryListResponse | undefined
  groups: ServerGroup[] | undefined
  localStatus: LocalTailscaleStatusResponse | undefined
  onClose: () => void
  onOpenDiscoveryTab?: () => void
  overview: TailnetOverviewResponse | undefined
}

export function TailscaleBareMetalPanel({
  config,
  discoveries,
  groups,
  localStatus,
  onClose,
  onOpenDiscoveryTab,
  overview
}: TailscaleBareMetalPanelProps) {
  const { t } = useTranslation(['tailscale', 'servers', 'common'])
  const { t: tServers } = useTranslation('servers')
  const queryClient = useQueryClient()

  const [mode, setMode] = useState<BareMetalOnboardingMode>('knock')
  const [hostname, setHostname] = useState('')
  const [aclTagsInput, setAclTagsInput] = useState('')
  const [tagsInitialized, setTagsInitialized] = useState(false)
  const [serverName, setServerName] = useState('')
  const [groupId, setGroupId] = useState('')
  const [serverTagsInput, setServerTagsInput] = useState('')
  const [remark, setRemark] = useState('')
  const [capsOpen, setCapsOpen] = useState(false)
  const [selectedCaps, setSelectedCaps] = useState<Set<string>>(() => new Set(DEFAULT_AGENT_CAPABILITY_KEYS))

  const [issued, setIssued] = useState<GenerateBareMetalScriptResponse | null>(null)
  const [issuedHostname, setIssuedHostname] = useState('')
  const [errorState, setErrorState] = useState<BareMetalErrorState | null>(null)
  const [copiedCommand, setCopiedCommand] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())

  const [stagePeerJoined, setStagePeerJoined] = useState(false)
  const [stageRegisteredOrKnocked, setStageRegisteredOrKnocked] = useState(false)
  const [stageOnline, setStageOnline] = useState(false)

  const baselineDeviceIdsRef = useRef<Set<string>>(new Set())
  const baselineKnockIdsRef = useRef<Set<string>>(new Set())

  useEffect(() => {
    if (!tagsInitialized && config) {
      setAclTagsInput((config.bare_metal_default_tags ?? []).join(', '))
      setTagsInitialized(true)
    }
  }, [config, tagsInitialized])

  const countdown = useMemo(
    () => (issued ? formatCountdown(issued.expires_at, nowMs) : { expired: false, text: '' }),
    [issued, nowMs]
  )

  const trackingActive = Boolean(issued && !stageOnline && !countdown.expired)

  useEffect(() => {
    if (!trackingActive) {
      return
    }
    const timer = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [trackingActive])

  useEffect(() => {
    if (!trackingActive) {
      return
    }
    const poll = setInterval(() => {
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      if (issued?.onboarding_mode === 'knock') {
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }).catch(() => undefined)
      }
    }, 4000)
    return () => clearInterval(poll)
  }, [issued?.onboarding_mode, queryClient, trackingActive])

  useEffect(() => {
    if (!issued) {
      return
    }
    const unsubOnline = subscribeBrowserMessage('server_online', (msg) => {
      if (issued.onboarding_mode === 'offer' && issued.server_id && msg.server_id === issued.server_id) {
        setStagePeerJoined(true)
        setStageRegisteredOrKnocked(true)
        setStageOnline(true)
      }
    })
    const unsubAuthority = subscribeBrowserMessage('agent_authority_changed', (msg) => {
      const authority = msg.agent_authority as { status?: string } | undefined
      if (
        issued.onboarding_mode === 'offer' &&
        issued.server_id &&
        msg.server_id === issued.server_id &&
        authority?.status === 'claimed'
      ) {
        setStagePeerJoined(true)
        setStageRegisteredOrKnocked(true)
        setStageOnline(true)
      }
    })
    const unsubDiscovery = subscribeBrowserMessage('tailscale_discovery_changed', () => {
      if (issued.onboarding_mode === 'knock') {
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }).catch(() => undefined)
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }).catch(() => undefined)
      }
    })
    return () => {
      unsubOnline()
      unsubAuthority()
      unsubDiscovery()
    }
  }, [issued, queryClient])

  useEffect(() => {
    if (!issued) {
      return
    }
    const normalizedHost = issuedHostname.trim().toLowerCase()
    const currentDevices = Array.isArray(overview?.devices) ? overview.devices : []
    const matchedDevice = currentDevices.find((device) => {
      const isNew = !baselineDeviceIdsRef.current.has(device.id)
      const hostMatch =
        Boolean(normalizedHost) &&
        ((device.hostname ?? '').toLowerCase() === normalizedHost || device.name.toLowerCase().startsWith(normalizedHost))
      return (isNew && (!normalizedHost || hostMatch)) || (hostMatch && Boolean(device.online))
    })
    if (matchedDevice) {
      setStagePeerJoined(true)
      if (issued.onboarding_mode === 'knock' && matchedDevice.matched_server_id && matchedDevice.online) {
        setStageRegisteredOrKnocked(true)
        setStageOnline(true)
      }
    }

    if (issued.onboarding_mode === 'knock') {
      const currentKnocks = Array.isArray(discoveries?.items) ? discoveries.items : []
      const matchedKnock = currentKnocks.find((item) => {
        const isNew = !baselineKnockIdsRef.current.has(item.knock_id)
        const hostMatch = Boolean(normalizedHost) && item.hostname.toLowerCase() === normalizedHost
        return isNew || hostMatch
      })
      if (matchedKnock) {
        setStagePeerJoined(true)
        setStageRegisteredOrKnocked(true)
      }
    }
  }, [discoveries, issued, issuedHostname, overview])

  const controlConfigured = isTailscaleControlConfigured(config)
  const isOauthTailscale = config?.provider === 'tailscale' && config?.auth_mode === 'oauth'
  const effectiveTailnetUrl = localStatus?.server_tailnet_url || overview?.server_tailnet_url || config?.preferred_server_url || ''
  const capabilitySelection = resolveAgentCapabilitySelection(selectedCaps)

  const trimmedHostname = hostname.trim()
  const hostnameValid = !trimmedHostname || RFC1123_HOSTNAME_RE.test(trimmedHostname)
  const parsedAclTags = parseTailscaleAclTags(aclTagsInput)
  const effectiveOfferName = serverName.trim() || trimmedHostname

  const generateMutation = useMutation({
    mutationFn: (payload: GenerateBareMetalScriptRequest) =>
      api.post<GenerateBareMetalScriptResponse>('/api/tailscale/bare-metal-script', payload),
    onSuccess: async (res) => {
      baselineDeviceIdsRef.current = new Set((overview?.devices ?? []).map((device) => device.id))
      baselineKnockIdsRef.current = new Set((discoveries?.items ?? []).map((item) => item.knock_id))
      setErrorState(null)
      setStagePeerJoined(false)
      setStageRegisteredOrKnocked(false)
      setStageOnline(false)
      setCopiedCommand(false)
      setNowMs(Date.now())
      setIssuedHostname(trimmedHostname)
      setIssued(res)
      if (res.onboarding_mode === 'offer') {
        try {
          await refreshServerCatalog(queryClient)
        } catch {}
      }
    },
    onError: (err: unknown) => {
      const code = extractBareMetalErrorCode(err)
      const message = err instanceof Error ? err.message : t('bareMetal.generateFailed')
      setErrorState({ code, message })
      toast.error(t('bareMetal.generateFailed'), { description: message })
    }
  })

  const copyText = async (value: string, markCommand = false) => {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('copied'))
      if (markCommand) {
        setCopiedCommand(true)
        setTimeout(() => setCopiedCommand(false), 2000)
      }
    } catch {
      toast.error(t('settings.local.copyFailed'))
    }
  }

  const handleGenerate = (e: FormEvent) => {
    e.preventDefault()
    if (!hostnameValid) {
      toast.error(t('bareMetal.hostnameInvalid'))
      return
    }
    if (parsedAclTags.invalid.length > 0) {
      toast.error(t('settings.bareMetalTagsInvalid', { tags: parsedAclTags.invalid.join(', ') }))
      return
    }
    if (mode === 'offer' && !effectiveOfferName) {
      toast.error(t('bareMetal.offerNameRequired'))
      return
    }
    const parsedSrvTags = parseServerTags(serverTagsInput)
    if (mode === 'offer' && parsedSrvTags.error) {
      toast.error(t(`servers:${parsedSrvTags.error}`))
      return
    }

    const payload: GenerateBareMetalScriptRequest = {
      onboarding_mode: mode,
      hostname: trimmedHostname || undefined,
      tags: parsedAclTags.tags.length > 0 ? parsedAclTags.tags : undefined,
      capabilities: capabilitySelection.isDefault ? undefined : capabilitySelection.keys
    }

    if (mode === 'offer') {
      payload.server_name = effectiveOfferName
      payload.group_id = groupId || undefined
      payload.server_tags = parsedSrvTags.tags.length > 0 ? parsedSrvTags.tags : undefined
      payload.remark = remark.trim() || undefined
    }

    generateMutation.mutate(payload)
  }

  const handleReset = () => {
    setIssued(null)
    setErrorState(null)
    setStagePeerJoined(false)
    setStageRegisteredOrKnocked(false)
    setStageOnline(false)
    setCopiedCommand(false)
  }

  const toggleCap = (key: string) => {
    setSelectedCaps((prev) => {
      const next = new Set(prev)
      if (next.has(key)) {
        next.delete(key)
      } else {
        next.add(key)
      }
      return next
    })
  }

  if (issued) {
    const isOfferMode = issued.onboarding_mode === 'offer'
    const steps = [
      {
        key: 'join',
        label: t('bareMetal.stages.joinTailnet'),
        done: stagePeerJoined,
        active: !stagePeerJoined && !countdown.expired
      },
      {
        key: 'enroll',
        label: isOfferMode ? t('bareMetal.stages.registerAgent') : t('bareMetal.stages.knockInbox'),
        done: stageRegisteredOrKnocked,
        active: stagePeerJoined && !stageRegisteredOrKnocked && !countdown.expired
      },
      {
        key: 'online',
        label: isOfferMode ? t('bareMetal.stages.onlineOffer') : t('bareMetal.stages.onlineKnock'),
        done: stageOnline,
        active: stageRegisteredOrKnocked && !stageOnline && !countdown.expired
      }
    ]

    return (
      <>
        <DialogBody className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/5 px-3.5 py-2.5 text-xs">
            <div className="flex items-center gap-2 text-amber-800 dark:text-amber-300">
              <AlertTriangle aria-hidden="true" className="size-4 shrink-0" />
              <span>{t('bareMetal.shownOnceWarning')}</span>
            </div>
            <Badge
              className={cn(
                'shrink-0 font-mono text-[11px] tabular-nums',
                countdown.expired
                  ? 'border-destructive/40 bg-destructive/10 text-destructive'
                  : 'border-amber-500/40 bg-amber-500/15 text-amber-800 dark:text-amber-300'
              )}
              variant="outline"
            >
              <Clock aria-hidden="true" className="size-3" />
              {countdown.expired
                ? t('bareMetal.expiredBadge')
                : t('bareMetal.expiresCountdown', { time: countdown.text })}
            </Badge>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 text-xs">
            <Badge variant="secondary">
              {issued.provider === 'headscale' ? t('settings.providerHeadscale') : t('settings.providerTailscale')}
            </Badge>
            <Badge variant="outline">
              {isOfferMode ? t('bareMetal.modeOfferTitle') : t('bareMetal.modeKnockTitle')}
            </Badge>
            {issued.auth_key_id && (
              <Badge className="font-mono text-[10px]" variant="outline">
                Key ID: {issued.auth_key_id}
              </Badge>
            )}
            {issued.tags.map((tag) => (
              <Badge className="font-mono text-[10px]" key={tag} variant="outline">
                {tag}
              </Badge>
            ))}
          </div>

          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <span className="flex items-center gap-1.5 font-medium text-xs">
                <Terminal aria-hidden="true" className="size-3.5 text-muted-foreground" />
                {t('bareMetal.commandLabel')}
              </span>
              <span className="truncate font-mono text-[11px] text-muted-foreground">{issued.tailnet_server_url}</span>
            </div>
            <div className="flex min-w-0 items-start gap-2 rounded-lg border bg-muted/40 p-3">
              <code className="min-w-0 flex-1 break-all font-mono text-xs leading-relaxed">{issued.command}</code>
              <Button
                className="shrink-0"
                onClick={() => copyText(issued.command, true)}
                size="sm"
                type="button"
                variant="outline"
              >
                {copiedCommand ? <Check aria-hidden="true" className="size-3.5" /> : <Copy aria-hidden="true" className="size-3.5" />}
                {copiedCommand ? t('servers:add_server.copied') : t('copy')}
              </Button>
            </div>
          </div>

          <div className="space-y-3 rounded-lg border bg-card p-3.5">
            <div className="flex items-center justify-between gap-2">
              <span className="font-semibold text-xs">{t('bareMetal.liveProgressTitle')}</span>
              {!stageOnline && !countdown.expired && (
                <span className="inline-flex items-center gap-1.5 text-[11px] text-muted-foreground">
                  <Loader2 aria-hidden="true" className="size-3 animate-spin" />
                  {t('bareMetal.liveTracking')}
                </span>
              )}
            </div>

            <div className="grid gap-2 sm:grid-cols-3">
              {steps.map((step, index) => (
                <div
                  className={cn(
                    'flex items-center gap-2 rounded-md border px-2.5 py-2 text-xs transition-colors',
                    step.done
                      ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                      : step.active
                        ? 'border-primary/40 bg-primary/5 text-foreground'
                        : 'border-border bg-muted/20 text-muted-foreground'
                  )}
                  key={step.key}
                >
                  {step.done ? (
                    <CheckCircle2 aria-hidden="true" className="size-3.5 shrink-0" />
                  ) : step.active ? (
                    <Loader2 aria-hidden="true" className="size-3.5 shrink-0 animate-spin" />
                  ) : (
                    <span className="flex size-4 shrink-0 items-center justify-center rounded-full border font-mono text-[10px]">
                      {index + 1}
                    </span>
                  )}
                  <span className="truncate font-medium">{step.label}</span>
                </div>
              ))}
            </div>

            {stageOnline && isOfferMode && issued.server_id ? (
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-emerald-500/40 bg-emerald-500/10 px-3 py-2 text-emerald-700 text-xs dark:text-emerald-300">
                <div className="flex items-center gap-2 font-medium">
                  <CheckCircle2 aria-hidden="true" className="size-4 shrink-0" />
                  <span>{t('bareMetal.offerOnlineBanner')}</span>
                </div>
                <Button
                  nativeButton={false}
                  onClick={onClose}
                  render={<a href={`/servers/${issued.server_id}?range=realtime`} />}
                  size="xs"
                  variant="outline"
                >
                  {t('servers:add_server.view_server')}
                  <ExternalLink aria-hidden="true" className="size-3" />
                </Button>
              </div>
            ) : !isOfferMode && stageRegisteredOrKnocked && !stageOnline ? (
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-emerald-500/40 bg-emerald-500/10 px-3 py-2 text-emerald-700 text-xs dark:text-emerald-300">
                <div className="flex items-center gap-2 font-medium">
                  <Radio aria-hidden="true" className="size-4 shrink-0" />
                  <span>{t('bareMetal.knockArrivedBanner')}</span>
                </div>
                {onOpenDiscoveryTab && (
                  <Button onClick={onOpenDiscoveryTab} size="xs" type="button" variant="outline">
                    {t('bareMetal.openInboxButton')}
                    <ArrowRight aria-hidden="true" className="size-3" />
                  </Button>
                )}
              </div>
            ) : (
              <p className="text-muted-foreground text-xs">
                {isOfferMode ? t('bareMetal.waitingOfferHint') : t('bareMetal.waitingKnockHint')}
              </p>
            )}
          </div>
        </DialogBody>

        <DialogFooter>
          <Button onClick={handleReset} type="button" variant="outline">
            <RotateCcw aria-hidden="true" className="size-3.5" />
            {t('bareMetal.generateAnother')}
          </Button>
          {!isOfferMode && onOpenDiscoveryTab && (
            <Button onClick={onOpenDiscoveryTab} type="button" variant="outline">
              {t('bareMetal.openInboxButton')}
              <ArrowRight aria-hidden="true" className="size-3.5" />
            </Button>
          )}
          <Button onClick={onClose} type="button">
            {t('servers:add_server.done')}
          </Button>
        </DialogFooter>
      </>
    )
  }

  return (
    <form className="flex min-h-0 flex-1 flex-col gap-4" onSubmit={handleGenerate}>
      <DialogBody className="space-y-4">
        <div className="flex items-start gap-2.5 rounded-lg border border-blue-500/30 bg-blue-500/5 p-3 text-blue-700 text-xs dark:text-blue-300">
          <Box aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
          <span>{t('bareMetal.introBanner')}</span>
        </div>

        {config && !controlConfigured && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/5 px-3 py-2.5 text-amber-800 text-xs dark:text-amber-300">
            <div className="flex items-center gap-2">
              <AlertTriangle aria-hidden="true" className="size-4 shrink-0" />
              <span>{t('bareMetal.controlApiMissingBanner')}</span>
            </div>
            <Button
              className="shrink-0"
              nativeButton={false}
              onClick={onClose}
              render={<Link to="/settings/tailscale" />}
              size="xs"
              variant="outline"
            >
              <Settings aria-hidden="true" className="size-3" />
              {t('discovery.openSettings')}
            </Button>
          </div>
        )}

        {errorState && (
          <div
            className="space-y-2.5 rounded-lg border border-destructive/40 bg-destructive/5 p-3.5 text-xs"
            role="alert"
          >
            <div className="flex items-start gap-2 text-destructive">
              <ShieldAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
              <div className="min-w-0 flex-1 space-y-1">
                <p className="font-semibold">
                  {errorState.code
                    ? t(`bareMetal.errors.${errorState.code}.title`)
                    : t('bareMetal.errors.default.title')}
                </p>
                <p className="opacity-90">
                  {errorState.code
                    ? t(`bareMetal.errors.${errorState.code}.guidance`)
                    : errorState.message}
                </p>
                {errorState.code && errorState.message && (
                  <p className="break-all font-mono text-[11px] opacity-80">{errorState.message}</p>
                )}
              </div>
            </div>

            {errorState.code === 'oauth_scope_missing' && (
              <div className="flex flex-wrap items-center gap-1.5 pl-6">
                <Badge className="font-mono text-[10px]" variant="outline">
                  devices:core:read
                </Badge>
                <Badge className="font-mono text-[10px]" variant="outline">
                  auth_keys:write
                </Badge>
              </div>
            )}

            {errorState.code === 'tag_owners_required' && (
              <div className="space-y-2 pl-6">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="font-medium text-foreground">{t('bareMetal.tagOwnersSnippetTitle')}</span>
                  <div className="flex items-center gap-1.5">
                    {parsedAclTags.tags.length === 0 && (
                      <Button
                        onClick={() => setAclTagsInput('tag:serverbee-agent')}
                        size="xs"
                        type="button"
                        variant="outline"
                      >
                        {t('bareMetal.prefillDefaultTagButton')}
                      </Button>
                    )}
                    <Button
                      onClick={() => copyText(TAILSCALE_TAG_OWNERS_ACL_EXAMPLE)}
                      size="xs"
                      type="button"
                      variant="outline"
                    >
                      <Copy aria-hidden="true" className="size-3" />
                      {t('bareMetal.copyTagOwnersAcl')}
                    </Button>
                  </div>
                </div>
                <pre className="overflow-x-auto rounded-md border bg-zinc-950 p-2.5 font-mono text-[11px] text-zinc-100 leading-relaxed">
                  <code>{TAILSCALE_TAG_OWNERS_ACL_EXAMPLE}</code>
                </pre>
              </div>
            )}

            {(errorState.code === 'control_api_not_configured' ||
              errorState.code === 'oauth_scope_missing' ||
              errorState.code === 'headscale_user_not_found' ||
              errorState.code === 'headscale_user_ambiguous') && (
              <div className="pl-6">
                <Button
                  nativeButton={false}
                  onClick={onClose}
                  render={<Link to="/settings/tailscale" />}
                  size="xs"
                  variant="outline"
                >
                  <Settings aria-hidden="true" className="size-3" />
                  {t('discovery.openSettings')}
                </Button>
              </div>
            )}
          </div>
        )}

        <div className="space-y-2">
          <p className="font-medium text-xs">{t('bareMetal.modeLabel')}</p>
          <div className="grid gap-2.5 sm:grid-cols-2">
            <button
              className={cn(
                'flex flex-col gap-1 rounded-lg border p-3 text-left transition-colors',
                mode === 'knock'
                  ? 'border-primary bg-primary/5 ring-1 ring-primary'
                  : 'border-border hover:bg-muted/40'
              )}
              onClick={() => setMode('knock')}
              type="button"
            >
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-sm">{t('bareMetal.modeKnockTitle')}</span>
                <Badge
                  className="border-emerald-500/30 bg-emerald-500/10 text-[10px] text-emerald-700 dark:text-emerald-400"
                  variant="outline"
                >
                  {t('discovery.conflict.recommendedBadge')}
                </Badge>
              </div>
              <p className="text-muted-foreground text-xs">{t('bareMetal.modeKnockDesc')}</p>
            </button>

            <button
              className={cn(
                'flex flex-col gap-1 rounded-lg border p-3 text-left transition-colors',
                mode === 'offer'
                  ? 'border-primary bg-primary/5 ring-1 ring-primary'
                  : 'border-border hover:bg-muted/40'
              )}
              onClick={() => setMode('offer')}
              type="button"
            >
              <span className="font-medium text-sm">{t('bareMetal.modeOfferTitle')}</span>
              <p className="text-muted-foreground text-xs">{t('bareMetal.modeOfferDesc')}</p>
            </button>
          </div>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1.5">
            <label className="font-medium text-xs" htmlFor="bare-metal-hostname">
              {t('bareMetal.hostnameLabel')}
            </label>
            <Input
              aria-invalid={!hostnameValid}
              autoComplete="off"
              className="font-mono text-xs"
              id="bare-metal-hostname"
              onChange={(e) => setHostname(e.target.value)}
              placeholder="tokyo-bare-01"
              value={hostname}
            />
            <p className={cn('text-[11px]', hostnameValid ? 'text-muted-foreground' : 'text-destructive')}>
              {hostnameValid ? t('bareMetal.hostnameHint') : t('bareMetal.hostnameInvalid')}
            </p>
          </div>

          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <label className="font-medium text-xs" htmlFor="bare-metal-acl-tags">
                {t('bareMetal.aclTagsLabel')}
              </label>
              {isOauthTailscale && (
                <Badge className="text-[10px]" variant="outline">
                  {t('bareMetal.requiredForOauthBadge')}
                </Badge>
              )}
            </div>
            <Input
              aria-invalid={parsedAclTags.invalid.length > 0}
              autoComplete="off"
              className="font-mono text-xs"
              id="bare-metal-acl-tags"
              onChange={(e) => setAclTagsInput(e.target.value)}
              placeholder="tag:serverbee-agent"
              value={aclTagsInput}
            />
            <p
              className={cn(
                'text-[11px]',
                parsedAclTags.invalid.length > 0 ? 'text-destructive' : 'text-muted-foreground'
              )}
            >
              {parsedAclTags.invalid.length > 0
                ? t('settings.bareMetalTagsInvalid', { tags: parsedAclTags.invalid.join(', ') })
                : t('bareMetal.aclTagsHint')}
            </p>
          </div>
        </div>

        {mode === 'offer' && (
          <div className="space-y-3 rounded-lg border bg-muted/20 p-3.5">
            <p className="font-medium text-muted-foreground text-xs uppercase tracking-wider">
              {t('bareMetal.offerDetailsTitle')}
            </p>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1.5">
                <label className="font-medium text-xs" htmlFor="bare-metal-server-name">
                  {t('bareMetal.serverNameLabel')}
                </label>
                <Input
                  autoComplete="off"
                  id="bare-metal-server-name"
                  onChange={(e) => setServerName(e.target.value)}
                  placeholder={trimmedHostname || t('servers:add_server.name_placeholder')}
                  value={serverName}
                />
              </div>

              <div className="space-y-1.5">
                <label className="font-medium text-xs" htmlFor="bare-metal-group">
                  {t('discovery.customGroupLabel')}
                </label>
                <Select
                  items={[
                    { value: '__none__', label: t('discovery.noGroup') },
                    ...(groups?.map((g) => ({ value: g.id, label: g.name })) ?? [])
                  ]}
                  onValueChange={(value) => setGroupId(!value || value === '__none__' ? '' : value)}
                  value={groupId || '__none__'}
                >
                  <SelectTrigger className="w-full" id="bare-metal-group">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="__none__">{t('discovery.noGroup')}</SelectItem>
                    {groups?.map((group) => (
                      <SelectItem key={group.id} value={group.id}>
                        {group.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>

              <div className="space-y-1.5">
                <label className="font-medium text-xs" htmlFor="bare-metal-server-tags">
                  {t('bareMetal.serverTagsLabel')}
                </label>
                <Input
                  autoComplete="off"
                  id="bare-metal-server-tags"
                  onChange={(e) => setServerTagsInput(e.target.value)}
                  placeholder={t('servers:tags_placeholder')}
                  value={serverTagsInput}
                />
              </div>

              <div className="space-y-1.5">
                <label className="font-medium text-xs" htmlFor="bare-metal-remark">
                  {t('discovery.customRemarkLabel')}
                </label>
                <Input
                  autoComplete="off"
                  id="bare-metal-remark"
                  onChange={(e) => setRemark(e.target.value)}
                  placeholder={t('sshDeploy.remarkPlaceholder')}
                  value={remark}
                />
              </div>
            </div>
          </div>
        )}

        <Collapsible onOpenChange={setCapsOpen} open={capsOpen}>
          <div className="flex items-center justify-between gap-2">
            <CollapsibleTrigger
              render={
                <button
                  className="inline-flex items-center gap-1.5 font-medium text-muted-foreground text-xs transition-colors hover:text-foreground"
                  type="button"
                />
              }
            >
              <ChevronDown aria-hidden="true" className={cn('size-3.5 transition-transform', capsOpen && 'rotate-180')} />
              {t('sshDeploy.capabilitiesToggle')}
            </CollapsibleTrigger>
            {!capabilitySelection.isDefault && (
              <Badge className="text-[10px]" variant="secondary">
                {t('sshDeploy.capabilitiesCustomCount', { count: capabilitySelection.keys.length })}
              </Badge>
            )}
          </div>
          <CollapsibleContent className="mt-2.5 rounded-lg border p-3">
            <AgentCapabilityPicker
              hintKey="add_server.caps_hint"
              idPrefix="bare-metal-cap"
              labelKey="add_server.caps_label"
              onReset={() => setSelectedCaps(new Set(DEFAULT_AGENT_CAPABILITY_KEYS))}
              onSelectAll={() => setSelectedCaps(new Set(ALL_AGENT_CAPABILITY_KEYS))}
              onSelectNone={() => setSelectedCaps(new Set())}
              onToggle={toggleCap}
              selected={selectedCaps}
              t={tServers}
            />
          </CollapsibleContent>
        </Collapsible>

        {effectiveTailnetUrl && (
          <div className="flex items-center gap-2 rounded-md border bg-muted/30 px-3 py-2 text-xs">
            <ShieldCheck aria-hidden="true" className="size-3.5 shrink-0 text-emerald-600 dark:text-emerald-400" />
            <span className="truncate text-muted-foreground">
              {t('bareMetal.serverUrlPreview', { url: effectiveTailnetUrl })}
            </span>
          </div>
        )}
      </DialogBody>

      <DialogFooter>
        <Button onClick={onClose} type="button" variant="outline">
          {t('common:cancel')}
        </Button>
        <Button
          disabled={
            generateMutation.isPending ||
            !hostnameValid ||
            parsedAclTags.invalid.length > 0 ||
            (mode === 'offer' && !effectiveOfferName)
          }
          type="submit"
        >
          {generateMutation.isPending ? (
            <Loader2 aria-hidden="true" className="size-4 animate-spin" />
          ) : (
            <KeyRound aria-hidden="true" className="size-4" />
          )}
          {generateMutation.isPending ? t('bareMetal.generatingButton') : t('bareMetal.generateButton')}
        </Button>
      </DialogFooter>
    </form>
  )
}

export function TailscaleBareMetalDialog({
  onClose,
  onOpenDiscoveryTab,
  open
}: {
  onClose: () => void
  onOpenDiscoveryTab?: () => void
  open: boolean
}) {
  const { t } = useTranslation('tailscale')

  const { data: groups } = useQuery<ServerGroup[]>({
    queryKey: ['server-groups'],
    queryFn: () => api.get<ServerGroup[]>('/api/server-groups'),
    staleTime: 60_000,
    enabled: open
  })

  const { data: config } = useQuery<TailscaleAdminConfigResponse>({
    queryKey: ['tailscale', 'config'],
    queryFn: () => api.get<TailscaleAdminConfigResponse>('/api/tailscale/config'),
    staleTime: 30_000,
    retry: false,
    enabled: open
  })

  const { data: overview } = useQuery<TailnetOverviewResponse>({
    queryKey: ['tailscale', 'overview'],
    queryFn: () => api.get<TailnetOverviewResponse>('/api/tailscale/overview'),
    staleTime: 30_000,
    enabled: open
  })

  const { data: localStatus } = useQuery<LocalTailscaleStatusResponse>({
    queryKey: ['tailscale', 'local-status'],
    queryFn: () => api.get<LocalTailscaleStatusResponse>('/api/tailscale/local/status'),
    staleTime: 15_000,
    retry: false,
    enabled: open
  })

  const { data: discoveries } = useQuery<TailscaleDiscoveryListResponse>({
    queryKey: ['tailscale', 'discoveries'],
    queryFn: () => api.get<TailscaleDiscoveryListResponse>('/api/tailscale/discoveries'),
    staleTime: 10_000,
    retry: false,
    enabled: open
  })

  return (
    <Dialog
      onOpenChange={(isOpen) => {
        if (!isOpen) {
          onClose()
        }
      }}
      open={open}
    >
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Box aria-hidden="true" className="size-4 text-muted-foreground" />
            {t('bareMetal.dialogTitle')}
          </DialogTitle>
          <DialogDescription>{t('bareMetal.dialogDescription')}</DialogDescription>
        </DialogHeader>
        <TailscaleBareMetalPanel
          config={config}
          discoveries={discoveries}
          groups={groups}
          localStatus={localStatus}
          onClose={onClose}
          onOpenDiscoveryTab={onOpenDiscoveryTab}
          overview={overview}
        />
      </DialogContent>
    </Dialog>
  )
}
