import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { ArrowLeft, Box, CalendarIcon, CheckCircle2, Copy, ExternalLink, Loader2, Network, Plus } from 'lucide-react'
import { type FormEvent, useEffect, useReducer, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import {
  AgentCapabilityPicker,
  ALL_AGENT_CAPABILITY_KEYS,
  DEFAULT_AGENT_CAPABILITY_KEYS,
  resolveAgentCapabilitySelection
} from '@/components/server/agent-capability-picker'
import { TailscaleBareMetalPanel } from '@/components/server/tailscale-bare-metal-dialog'
import { TailscaleDiscoveryTab } from '@/components/server/tailscale-discovery-tab'
import { TailscaleSshDeployPanel } from '@/components/server/tailscale-ssh-deploy-dialog'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { buttonVariants } from '@/components/ui/button-variants'
import { Calendar } from '@/components/ui/calendar'
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { useAuth } from '@/hooks/use-auth'
import { subscribeBrowserMessage } from '@/hooks/use-servers-ws'
import { api } from '@/lib/api-client'
import type {
  CreateServerRequest,
  CreateServerResponse,
  EnrollmentIssueResponse,
  EnrollmentOfferResponse,
  LocalTailscaleStatusResponse,
  ServerGroup,
  TailnetDeviceItem,
  TailnetOverviewResponse,
  TailscaleAdminConfigResponse,
  TailscaleDiscoveryListResponse
} from '@/lib/api-schema'
import { refreshServerCatalog } from '@/lib/server-catalog'
import { formatCountdown, parseServerTags, sanitizeTailscaleTags } from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'
import { randomUUID } from '@/lib/uuid'

export interface AddServerPrefill {
  name?: string
  tags?: string[]
  useTailnetUrl?: boolean
}

const TRAILING_SLASHES_RE = /\/+$/

function formatIsoDate(date: Date): string {
  const year = date.getFullYear()
  const month = String(date.getMonth() + 1).padStart(2, '0')
  const day = String(date.getDate()).padStart(2, '0')
  return `${year}-${month}-${day}`
}

function parseFloatOrNaN(raw: string): number {
  if (!raw) {
    return Number.NaN
  }
  return Number.parseFloat(raw)
}

function parseIntOrNaN(raw: string): number {
  if (!raw) {
    return Number.NaN
  }
  return Number.parseInt(raw, 10)
}

function nullIfBlank(raw: string): string | undefined {
  const trimmed = raw.trim()
  return trimmed || undefined
}

function numberOrUndefined(value: number): number | undefined {
  return Number.isNaN(value) ? undefined : value
}

function Field({ label, children, htmlFor }: { children: React.ReactNode; htmlFor?: string; label: string }) {
  return (
    <div className="space-y-1">
      <label className="font-medium text-sm" htmlFor={htmlFor}>
        {label}
      </label>
      {children}
    </div>
  )
}

interface DatePickerFieldProps {
  ariaLabel: string
  onChange: (value: string) => void
  value: string
}

function DatePickerField({ ariaLabel, onChange, value }: DatePickerFieldProps) {
  const { t } = useTranslation('servers')
  const selected = value ? new Date(`${value}T00:00:00`) : undefined
  return (
    <div>
      <Popover>
        <PopoverTrigger
          render={
            <Button
              aria-label={ariaLabel}
              className="w-full justify-start font-normal"
              type="button"
              variant="outline"
            />
          }
        >
          <CalendarIcon className="size-4 text-muted-foreground" />
          <span className={value ? '' : 'text-muted-foreground'}>
            {value || t('edit_expiration_placeholder', { defaultValue: 'YYYY-MM-DD' })}
          </span>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-auto p-0">
          <Calendar
            captionLayout="dropdown"
            mode="single"
            onSelect={(date) => onChange(date ? formatIsoDate(date) : '')}
            selected={selected}
          />
        </PopoverContent>
      </Popover>
    </div>
  )
}

interface AddServerFormState {
  billingCycle: string
  billingStartDay: string
  currency: string
  expiredAt: string
  groupId: string
  issued: CreateServerResponse | null
  name: string
  onboardingRequestId: string
  prefilledFromTailscale: boolean
  price: string
  publicRemark: string
  remark: string
  selectedCaps: Set<string>
  tagsInput: string
  trafficLimit: string
  trafficLimitType: string
  useTailnetUrl: boolean
}

type AddServerFormAction =
  | { type: 'patch'; value: Partial<AddServerFormState> }
  | { type: 'reset' }
  | { type: 'setCaps'; value: Set<string> }
  | { type: 'setIssued'; value: CreateServerResponse | null }
  | { type: 'toggleCap'; key: string }

function initialAddServerFormState(): AddServerFormState {
  return {
    billingCycle: '',
    billingStartDay: '',
    currency: 'USD',
    expiredAt: '',
    groupId: '',
    issued: null,
    name: '',
    onboardingRequestId: randomUUID(),
    prefilledFromTailscale: false,
    price: '',
    publicRemark: '',
    remark: '',
    selectedCaps: new Set(DEFAULT_AGENT_CAPABILITY_KEYS),
    tagsInput: '',
    trafficLimit: '',
    trafficLimitType: 'sum',
    useTailnetUrl: false
  }
}

function addServerFormReducer(state: AddServerFormState, action: AddServerFormAction): AddServerFormState {
  switch (action.type) {
    case 'patch':
      return { ...state, ...action.value }
    case 'reset':
      return initialAddServerFormState()
    case 'setCaps':
      return { ...state, selectedCaps: action.value }
    case 'setIssued':
      return { ...state, issued: action.value }
    case 'toggleCap': {
      const selectedCaps = new Set(state.selectedCaps)
      if (selectedCaps.has(action.key)) {
        selectedCaps.delete(action.key)
      } else {
        selectedCaps.add(action.key)
      }
      return { ...state, selectedCaps }
    }
    default:
      return state
  }
}

function AddServerIssuedView({
  enrollment,
  installCommand,
  onAnother,
  onClose,
  onCopy,
  onToggleTailnetUrl,
  serverId,
  serverName,
  t,
  tailnetServerUrl,
  useTailnetUrl
}: {
  enrollment: EnrollmentIssueResponse
  installCommand: string
  onAnother: () => void
  onClose: () => void
  onCopy: (value: string) => void
  onToggleTailnetUrl: (checked: boolean) => void
  serverId: string
  serverName: string
  t: TFunction
  tailnetServerUrl: string
  useTailnetUrl: boolean
}) {
  const [connected, setConnected] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())

  useEffect(() => {
    setConnected(false)
  }, [serverId])

  useEffect(() => {
    if (connected) {
      return
    }
    const timer = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [connected])

  useEffect(() => {
    const unsubOnline = subscribeBrowserMessage('server_online', (msg) => {
      if (msg.server_id === serverId) {
        setConnected(true)
      }
    })
    const unsubAuth = subscribeBrowserMessage('agent_authority_changed', (msg) => {
      const authority = msg.agent_authority as { status?: string } | undefined
      if (msg.server_id === serverId && authority?.status === 'claimed') {
        setConnected(true)
      }
    })
    return () => {
      unsubOnline()
      unsubAuth()
    }
  }, [serverId])

  const countdown = formatCountdown(enrollment.expires_at, nowMs)

  return (
    <>
      <DialogBody className="space-y-5">
        <p className="text-muted-foreground text-sm">{t('add_server.description')}</p>

        <div className="space-y-4 rounded-md border border-amber-500/40 bg-amber-500/5 p-4">
          <p className="text-amber-600 text-sm dark:text-amber-500">{t('add_server.shown_once_warning')}</p>

          <div>
            <p className="mb-1 font-medium text-muted-foreground text-xs">{t('add_server.code_label')}</p>
            <div className="flex min-w-0 items-center gap-2">
              <code className="min-w-0 flex-1 truncate rounded-md border bg-muted/50 px-3 py-2 font-mono text-sm">
                {enrollment.code}
              </code>
              <Button
                aria-label={t('add_server.copy')}
                onClick={() => onCopy(enrollment.code)}
                size="icon"
                type="button"
                variant="outline"
              >
                <Copy className="size-4" />
              </Button>
            </div>
          </div>

          {tailnetServerUrl && (
            <div className="flex items-center justify-between gap-3 rounded-md border bg-background/70 px-3 py-2">
              <div className="min-w-0">
                <label className="cursor-pointer font-medium text-xs" htmlFor="add-server-use-tailnet-url">
                  {t('add_server.use_tailnet_url', { defaultValue: 'Use Tailnet Server URL' })}
                </label>
                <p className="truncate font-mono text-[11px] text-muted-foreground">
                  {t('add_server.use_tailnet_url_hint', {
                    defaultValue: 'Enroll agent over Tailscale ({{url}})',
                    url: tailnetServerUrl
                  })}
                </p>
              </div>
              <Switch
                aria-label={t('add_server.use_tailnet_url', { defaultValue: 'Use Tailnet Server URL' })}
                checked={useTailnetUrl}
                id="add-server-use-tailnet-url"
                onCheckedChange={(checked) => onToggleTailnetUrl(Boolean(checked))}
              />
            </div>
          )}

          <div>
            <p className="mb-1 font-medium text-muted-foreground text-xs">{t('add_server.install_command')}</p>
            <div className="flex min-w-0 items-start gap-2">
              <code className="min-w-0 flex-1 break-all rounded-md border bg-muted/50 px-3 py-2 font-mono text-xs">
                {installCommand}
              </code>
              <Button
                aria-label={t('add_server.copy')}
                onClick={() => onCopy(installCommand)}
                size="icon"
                type="button"
                variant="outline"
              >
                <Copy className="size-4" />
              </Button>
            </div>
          </div>

          <div>
            <p className="mb-1 font-medium text-muted-foreground text-xs">{t('add_server.steps_title')}</p>
            <ol className="list-decimal space-y-1 pl-5 text-muted-foreground text-sm">
              <li>{t('add_server.step1')}</li>
              <li>{t('add_server.step2')}</li>
              <li>{t('add_server.step3')}</li>
            </ol>
          </div>
        </div>

        {connected ? (
          <div className="flex items-center justify-between gap-3 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-3.5 py-2.5 text-emerald-700 text-xs dark:text-emerald-300">
            <div className="flex items-center gap-2 font-medium">
              <CheckCircle2 aria-hidden="true" className="size-4 shrink-0" />
              <span>
                {t('add_server.live_connected', {
                  defaultValue: '{{name}} connected and online',
                  name: serverName || serverId
                })}
              </span>
            </div>
            <a
              className={buttonVariants({ size: 'xs', variant: 'outline' })}
              href={`/servers/${serverId}?range=realtime`}
              onClick={onClose}
            >
              {t('add_server.view_server', { defaultValue: 'View server' })}
              <ExternalLink aria-hidden="true" className="size-3" />
            </a>
          </div>
        ) : (
          <div className="flex items-center justify-between gap-3 rounded-lg border bg-muted/40 px-3.5 py-2.5 text-muted-foreground text-xs">
            <div className="flex items-center gap-2">
              <Loader2 aria-hidden="true" className="size-3.5 shrink-0 animate-spin" />
              <span>
                {t('add_server.live_waiting', {
                  defaultValue: 'Waiting for {{name}} to connect…',
                  name: serverName || serverId
                })}
              </span>
            </div>
            {countdown.text && (
              <span className="shrink-0 font-mono tabular-nums">
                {countdown.expired ? t('add_server.live_expired', { defaultValue: 'Expired' }) : countdown.text}
              </span>
            )}
          </div>
        )}
      </DialogBody>

      <DialogFooter>
        <Button onClick={onAnother} type="button" variant="outline">
          {t('add_server.another')}
        </Button>
        <Button onClick={onClose} type="button">
          {t('add_server.done')}
        </Button>
      </DialogFooter>
    </>
  )
}

function AddServerBasicFields({
  dispatch,
  groups,
  state,
  t
}: {
  dispatch: (action: AddServerFormAction) => void
  groups: ServerGroup[] | undefined
  state: AddServerFormState
  t: TFunction
}) {
  return (
    <fieldset className="space-y-3">
      <legend className="mb-1 font-medium text-muted-foreground text-xs uppercase tracking-wider">
        {t('edit_basic')}
      </legend>
      <Field htmlFor="add-server-name" label={t('add_server.name_label')}>
        <Input
          aria-label={t('add_server.name_label')}
          autoComplete="off"
          id="add-server-name"
          name="name"
          onChange={(e) => dispatch({ type: 'patch', value: { name: e.target.value } })}
          placeholder={t('add_server.name_placeholder')}
          required
          type="text"
          value={state.name}
        />
      </Field>
      <Field label={t('add_server.group_label')}>
        <Select
          items={[
            { value: '__none__', label: t('edit_no_group') },
            ...(groups?.map((group) => ({ value: group.id, label: group.name })) ?? [])
          ]}
          onValueChange={(value) =>
            dispatch({ type: 'patch', value: { groupId: value === '__none__' || value === null ? '' : value } })
          }
          value={state.groupId || '__none__'}
        >
          <SelectTrigger className="w-full">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="__none__">{t('edit_no_group')}</SelectItem>
            {groups?.map((group) => (
              <SelectItem key={group.id} value={group.id}>
                {group.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </Field>
      <Field label={t('add_server.tags_label')}>
        <Input
          aria-label={t('add_server.tags_label')}
          autoComplete="off"
          name="tags"
          onChange={(e) => dispatch({ type: 'patch', value: { tagsInput: e.target.value } })}
          placeholder={t('tags_placeholder')}
          type="text"
          value={state.tagsInput}
        />
        <p className="mt-1 text-[11px] text-muted-foreground">{t('tags_hint')}</p>
      </Field>
      <Field label={t('add_server.remark_label')}>
        <Input
          aria-label={t('add_server.remark_label')}
          autoComplete="off"
          name="remark"
          onChange={(e) => dispatch({ type: 'patch', value: { remark: e.target.value } })}
          placeholder={t('edit_remark_placeholder')}
          type="text"
          value={state.remark}
        />
      </Field>
      <Field label={t('add_server.public_remark_label')}>
        <Input
          aria-label={t('add_server.public_remark_label')}
          autoComplete="off"
          name="public_remark"
          onChange={(e) => dispatch({ type: 'patch', value: { publicRemark: e.target.value } })}
          placeholder={t('edit_public_remark_placeholder')}
          type="text"
          value={state.publicRemark}
        />
      </Field>
    </fieldset>
  )
}

function AddServerBillingFields({
  dispatch,
  state,
  t
}: {
  dispatch: (action: AddServerFormAction) => void
  state: AddServerFormState
  t: TFunction
}) {
  return (
    <fieldset className="space-y-3">
      <legend className="mb-1 font-medium text-muted-foreground text-xs uppercase tracking-wider">
        {t('add_server.billing_section')}
      </legend>
      <div className="grid gap-3 sm:grid-cols-3">
        <Field label={t('add_server.price_label')}>
          <Input
            aria-label={t('add_server.price_label')}
            autoComplete="off"
            min="0"
            name="price"
            onChange={(e) => dispatch({ type: 'patch', value: { price: e.target.value } })}
            placeholder="0.00"
            step="0.01"
            type="number"
            value={state.price}
          />
        </Field>
        <Field label={t('add_server.currency_label')}>
          <Select
            onValueChange={(value) => value !== null && dispatch({ type: 'patch', value: { currency: value } })}
            value={state.currency}
          >
            <SelectTrigger className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="USD">USD</SelectItem>
              <SelectItem value="EUR">EUR</SelectItem>
              <SelectItem value="CNY">CNY</SelectItem>
              <SelectItem value="JPY">JPY</SelectItem>
              <SelectItem value="GBP">GBP</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <Field label={t('add_server.billing_cycle_label')}>
          <Select
            items={{
              __none__: t('edit_cycle_none'),
              monthly: t('edit_cycle_monthly'),
              quarterly: t('edit_cycle_quarterly'),
              yearly: t('edit_cycle_yearly')
            }}
            onValueChange={(value) =>
              dispatch({
                type: 'patch',
                value: { billingCycle: value === '__none__' || value === null ? '' : value }
              })
            }
            value={state.billingCycle || '__none__'}
          >
            <SelectTrigger className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="__none__">{t('edit_cycle_none')}</SelectItem>
              <SelectItem value="monthly">{t('edit_cycle_monthly')}</SelectItem>
              <SelectItem value="quarterly">{t('edit_cycle_quarterly')}</SelectItem>
              <SelectItem value="yearly">{t('edit_cycle_yearly')}</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Field label={t('add_server.expired_at_label')}>
        <DatePickerField
          ariaLabel={t('add_server.expired_at_label')}
          onChange={(expiredAt) => dispatch({ type: 'patch', value: { expiredAt } })}
          value={state.expiredAt}
        />
      </Field>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label={t('add_server.traffic_limit_label')}>
          <Input
            aria-label={t('add_server.traffic_limit_label')}
            autoComplete="off"
            min="0"
            name="traffic_limit"
            onChange={(e) => dispatch({ type: 'patch', value: { trafficLimit: e.target.value } })}
            placeholder={t('edit_unlimited')}
            step="0.1"
            type="number"
            value={state.trafficLimit}
          />
        </Field>
        <Field label={t('add_server.traffic_limit_type_label')}>
          <Select
            items={{
              sum: t('edit_limit_total'),
              up: t('edit_limit_upload'),
              down: t('edit_limit_download')
            }}
            onValueChange={(value) => value !== null && dispatch({ type: 'patch', value: { trafficLimitType: value } })}
            value={state.trafficLimitType}
          >
            <SelectTrigger className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="sum">{t('edit_limit_total')}</SelectItem>
              <SelectItem value="up">{t('edit_limit_upload')}</SelectItem>
              <SelectItem value="down">{t('edit_limit_download')}</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Field label={t('add_server.billing_start_day_label')}>
        <Input
          aria-label={t('add_server.billing_start_day_label')}
          autoComplete="off"
          max="28"
          min="1"
          name="billing_start_day"
          onChange={(e) => dispatch({ type: 'patch', value: { billingStartDay: e.target.value } })}
          placeholder={t('edit_billing_start_day_placeholder', {
            defaultValue: 'Leave empty for natural month (1st)'
          })}
          type="number"
          value={state.billingStartDay}
        />
      </Field>
    </fieldset>
  )
}

function resolveRawTailnetUrl(
  tailscaleOverview?: TailnetOverviewResponse,
  localStatus?: LocalTailscaleStatusResponse
): string {
  if (typeof tailscaleOverview?.server_tailnet_url === 'string' && tailscaleOverview.server_tailnet_url.trim()) {
    return tailscaleOverview.server_tailnet_url
  }
  if (typeof localStatus?.server_tailnet_url === 'string') {
    return localStatus.server_tailnet_url
  }
  return ''
}

function AddServerModeTabs({
  activeTab,
  isAdmin,
  onSelectTab,
  pendingKnocksCount,
  t
}: {
  activeTab: 'baremetal' | 'manual' | 'tailscale'
  isAdmin: boolean
  onSelectTab: (tab: 'baremetal' | 'manual' | 'tailscale') => void
  pendingKnocksCount: number
  t: TFunction
}) {
  return (
    <Tabs onValueChange={(value) => onSelectTab(value as 'baremetal' | 'manual' | 'tailscale')} value={activeTab}>
      <TabsList className="w-full">
        <TabsTrigger value="tailscale">
          <Network aria-hidden="true" className="size-3.5" />
          <span>{t('add_server.tab_tailscale', { defaultValue: 'Tailscale Discovery' })}</span>
          {pendingKnocksCount > 0 && (
            <Badge
              className="ml-1 h-4 border-amber-500/40 bg-amber-500/15 px-1.5 text-[10px] text-amber-800 tabular-nums dark:text-amber-300"
              variant="outline"
            >
              {pendingKnocksCount}
            </Badge>
          )}
        </TabsTrigger>
        {isAdmin && (
          <TabsTrigger value="baremetal">
            <Box aria-hidden="true" className="size-3.5" />
            <span>{t('add_server.tab_bare_metal', { defaultValue: 'Bare-Metal (2-in-1)' })}</span>
          </TabsTrigger>
        )}
        <TabsTrigger value="manual">
          <Plus aria-hidden="true" className="size-3.5" />
          <span>{t('add_server.tab_manual', { defaultValue: 'Manual' })}</span>
        </TabsTrigger>
      </TabsList>
    </Tabs>
  )
}

function AddServerReplayView({
  isPending,
  onClose,
  onReplaceOffer,
  replayOffer,
  serverId,
  t
}: {
  isPending: boolean
  onClose: () => void
  onReplaceOffer: (offerId: string) => void
  replayOffer: CreateServerResponse['outstanding_offer']
  serverId: string
  t: TFunction
}) {
  return (
    <>
      <DialogBody className="space-y-4">
        <p className="text-muted-foreground text-sm">{t('add_server.replayed', { serverId })}</p>
        {replayOffer ? (
          <div className="space-y-3 rounded-md border border-amber-500/40 bg-amber-500/5 p-4">
            <p className="text-amber-700 text-sm dark:text-amber-400">{t('add_server.replay_code_lost')}</p>
            <Button disabled={isPending} onClick={() => onReplaceOffer(replayOffer.id)} type="button">
              {t('add_server.replace_offer')}
            </Button>
          </div>
        ) : (
          <p className="text-muted-foreground text-sm">{t('add_server.replay_no_offer')}</p>
        )}
      </DialogBody>
      <DialogFooter>
        <Button onClick={onClose} type="button">
          {t('add_server.done')}
        </Button>
      </DialogFooter>
    </>
  )
}

function AddServerManualForm({
  dispatch,
  groups,
  isPending,
  onBackToTailscale,
  onClose,
  onResetCaps,
  onSelectAllCaps,
  onSelectNoCaps,
  onSubmit,
  onToggleCap,
  state,
  submitDisabled,
  t,
  tailnetServerUrl
}: {
  dispatch: (action: AddServerFormAction) => void
  groups?: ServerGroup[]
  isPending: boolean
  onBackToTailscale: () => void
  onClose: () => void
  onResetCaps: () => void
  onSelectAllCaps: () => void
  onSelectNoCaps: () => void
  onSubmit: (e?: FormEvent) => void
  onToggleCap: (key: string) => void
  state: AddServerFormState
  submitDisabled: boolean
  t: TFunction
  tailnetServerUrl: string
}) {
  return (
    <form className="flex min-h-0 flex-1 flex-col gap-4" onSubmit={onSubmit}>
      <DialogBody className="space-y-4">
        {state.prefilledFromTailscale ? (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/5 px-3 py-2 text-xs">
            <div className="min-w-0 space-y-0.5">
              <p className="font-medium text-emerald-700 dark:text-emerald-400">
                {t('add_server.prefilled_banner_title', {
                  defaultValue: 'Prefilled from Tailnet device'
                })}
              </p>
              {tailnetServerUrl && state.useTailnetUrl && (
                <p className="truncate font-mono text-[11px] text-muted-foreground">
                  {t('add_server.prefilled_tailnet_url', {
                    defaultValue: 'Tailnet Server URL enabled: {{url}}',
                    url: tailnetServerUrl
                  })}
                </p>
              )}
            </div>
            <Button onClick={onBackToTailscale} size="xs" type="button" variant="ghost">
              <ArrowLeft aria-hidden="true" className="size-3" />
              {t('add_server.back_to_tailscale', { defaultValue: 'Back to Tailscale' })}
            </Button>
          </div>
        ) : (
          <p className="text-muted-foreground text-sm">{t('add_server.description')}</p>
        )}

        <AddServerBasicFields dispatch={dispatch} groups={groups} state={state} t={t} />
        <AddServerBillingFields dispatch={dispatch} state={state} t={t} />
        <AgentCapabilityPicker
          hintKey="add_server.caps_hint"
          idPrefix="add-server-cap"
          labelKey="add_server.caps_label"
          onReset={onResetCaps}
          onSelectAll={onSelectAllCaps}
          onSelectNone={onSelectNoCaps}
          onToggle={onToggleCap}
          selected={state.selectedCaps}
          t={t}
        />

        <p className="text-muted-foreground text-xs">{t('add_server.ttl_tip')}</p>
      </DialogBody>

      <DialogFooter>
        <Button onClick={onClose} type="button" variant="outline">
          {t('common:cancel')}
        </Button>
        <Button className={cn(isPending && 'pointer-events-none opacity-70')} disabled={submitDisabled} type="submit">
          <Plus className="size-4" />
          {isPending ? t('add_server.generating') : t('add_server.generate')}
        </Button>
      </DialogFooter>
    </form>
  )
}

function buildCreateServerBody(
  state: AddServerFormState,
  trimmedName: string,
  tags: string[],
  capabilitySelection: ReturnType<typeof resolveAgentCapabilitySelection>
): CreateServerRequest {
  const trafficLimitValue = numberOrUndefined(Math.round(parseFloatOrNaN(state.trafficLimit) * 1024 ** 3))
  return {
    onboarding_request_id: state.onboardingRequestId,
    name: trimmedName,
    group_id: state.groupId || undefined,
    tags: tags.length > 0 ? tags : undefined,
    remark: nullIfBlank(state.remark),
    public_remark: nullIfBlank(state.publicRemark),
    price: numberOrUndefined(parseFloatOrNaN(state.price)),
    currency: state.currency || undefined,
    billing_cycle: state.billingCycle || undefined,
    billing_start_day: numberOrUndefined(parseIntOrNaN(state.billingStartDay)),
    expired_at: state.expiredAt ? `${state.expiredAt}T00:00:00Z` : undefined,
    traffic_limit: trafficLimitValue,
    traffic_limit_type: trafficLimitValue === undefined ? undefined : state.trafficLimitType,
    caps: capabilitySelection.isDefault ? undefined : capabilitySelection.keys
  }
}

function resolveTailscaleDiscoveryReady(
  discoveries?: TailscaleDiscoveryListResponse,
  localStatus?: LocalTailscaleStatusResponse,
  tailscaleOverview?: TailnetOverviewResponse
): { pendingKnocksCount: number; ready: boolean } {
  const pendingKnocksCount = Array.isArray(discoveries?.items) ? discoveries.items.length : 0
  const hasLocalRunning = Boolean(localStatus?.socket_detected && localStatus.backend_state === 'Running')
  const hasOverviewDevices = Array.isArray(tailscaleOverview?.devices) && tailscaleOverview.devices.length > 0
  return {
    pendingKnocksCount,
    ready: pendingKnocksCount > 0 || hasLocalRunning || hasOverviewDevices
  }
}

function useAddServerTabSync({
  dispatch,
  initialPrefill,
  initialTab,
  open,
  setActiveTab,
  setUserPickedTab,
  tailscaleDiscoveryReady,
  userPickedTab
}: {
  dispatch: (action: AddServerFormAction) => void
  initialPrefill: AddServerPrefill | null
  initialTab?: 'baremetal' | 'manual' | 'tailscale'
  open: boolean
  setActiveTab: (tab: 'baremetal' | 'manual' | 'tailscale') => void
  setUserPickedTab: (picked: boolean) => void
  tailscaleDiscoveryReady: boolean
  userPickedTab: boolean
}) {
  useEffect(() => {
    if (!open) {
      return
    }
    if (initialPrefill) {
      dispatch({
        type: 'patch',
        value: {
          name: initialPrefill.name ?? '',
          tagsInput: (initialPrefill.tags ?? []).join(', '),
          useTailnetUrl: Boolean(initialPrefill.useTailnetUrl),
          prefilledFromTailscale: true
        }
      })
      setActiveTab('manual')
      setUserPickedTab(true)
      return
    }
    if (initialTab) {
      setActiveTab(initialTab)
      setUserPickedTab(true)
      return
    }
    setUserPickedTab(false)
  }, [dispatch, initialPrefill, initialTab, open, setActiveTab, setUserPickedTab])

  useEffect(() => {
    if (!open || userPickedTab || initialPrefill || initialTab) {
      return
    }
    if (tailscaleDiscoveryReady) {
      setActiveTab('tailscale')
    }
  }, [initialPrefill, initialTab, open, setActiveTab, tailscaleDiscoveryReady, userPickedTab])
}

function AddServerBodyContent({
  activeTab,
  discoveries,
  discoveriesLoading,
  dispatch,
  groups,
  installCommand,
  isAdmin,
  issued,
  localStatus,
  mutationPending,
  onClose,
  onCopy,
  onOpenBareMetal,
  onOpenManual,
  onOpenTailscale,
  onPrefillDevice,
  onRefreshDiscovery,
  onReplaceReplayOffer,
  onReset,
  onResetCaps,
  onSelectAllCaps,
  onSelectNoCaps,
  onSetSshDeployDevice,
  onSubmit,
  onToggleCap,
  overviewFetching,
  overviewLoading,
  replayOffer,
  replaceReplayPending,
  sshDefaultUser,
  sshDeployDevice,
  sshDeployEnabled,
  state,
  submitDisabled,
  t,
  tailnetServerUrl,
  tailscaleConfig,
  tailscaleOverview
}: {
  activeTab: 'baremetal' | 'manual' | 'tailscale'
  discoveries: TailscaleDiscoveryListResponse | undefined
  discoveriesLoading: boolean
  dispatch: (action: AddServerFormAction) => void
  groups: ServerGroup[] | undefined
  installCommand: string
  isAdmin: boolean
  issued: CreateServerResponse | null
  localStatus: LocalTailscaleStatusResponse | undefined
  mutationPending: boolean
  onClose: () => void
  onCopy: (value: string) => void
  onOpenBareMetal: () => void
  onOpenManual: () => void
  onOpenTailscale: () => void
  onPrefillDevice: (device: TailnetDeviceItem) => void
  onRefreshDiscovery: () => void
  onReplaceReplayOffer: (offerId: string, serverId: string) => void
  onReset: () => void
  onResetCaps: () => void
  onSelectAllCaps: () => void
  onSelectNoCaps: () => void
  onSetSshDeployDevice: (device: TailnetDeviceItem | null) => void
  onSubmit: (e?: FormEvent) => void
  onToggleCap: (key: string) => void
  overviewFetching: boolean
  overviewLoading: boolean
  replayOffer: CreateServerResponse['outstanding_offer']
  replaceReplayPending: boolean
  sshDefaultUser: string
  sshDeployDevice: TailnetDeviceItem | null
  sshDeployEnabled: boolean
  state: AddServerFormState
  submitDisabled: boolean
  t: TFunction
  tailnetServerUrl: string
  tailscaleConfig: TailscaleAdminConfigResponse | undefined
  tailscaleOverview: TailnetOverviewResponse | undefined
}) {
  if (issued?.enrollment) {
    return (
      <AddServerIssuedView
        enrollment={issued.enrollment}
        installCommand={installCommand}
        onAnother={onReset}
        onClose={onClose}
        onCopy={onCopy}
        onToggleTailnetUrl={(checked) => dispatch({ type: 'patch', value: { useTailnetUrl: checked } })}
        serverId={issued.server_id}
        serverName={state.name.trim()}
        t={t}
        tailnetServerUrl={tailnetServerUrl}
        useTailnetUrl={state.useTailnetUrl}
      />
    )
  }

  if (issued?.replayed) {
    return (
      <AddServerReplayView
        isPending={replaceReplayPending}
        onClose={onClose}
        onReplaceOffer={(offerId) => onReplaceReplayOffer(offerId, issued.server_id)}
        replayOffer={replayOffer}
        serverId={issued.server_id}
        t={t}
      />
    )
  }

  if (activeTab === 'baremetal' && isAdmin) {
    return (
      <TailscaleBareMetalPanel
        config={tailscaleConfig}
        discoveries={discoveries}
        groups={groups}
        localStatus={localStatus}
        onClose={onClose}
        onOpenDiscoveryTab={onOpenTailscale}
        overview={tailscaleOverview}
      />
    )
  }

  if (activeTab === 'tailscale') {
    if (sshDeployDevice) {
      return (
        <TailscaleSshDeployPanel
          defaultSshUser={sshDefaultUser}
          device={sshDeployDevice}
          groups={groups}
          onBack={() => onSetSshDeployDevice(null)}
          onClose={onClose}
        />
      )
    }
    return (
      <>
        <DialogBody>
          <TailscaleDiscoveryTab
            discoveries={discoveries}
            discoveriesLoading={discoveriesLoading}
            groups={groups}
            isAdmin={isAdmin}
            localStatus={localStatus}
            onCloseDialog={onClose}
            onOpenBareMetal={isAdmin ? onOpenBareMetal : undefined}
            onPrefillDevice={onPrefillDevice}
            onRefresh={onRefreshDiscovery}
            onStartSshDeploy={(device) => onSetSshDeployDevice(device)}
            onSwitchManual={onOpenManual}
            overview={tailscaleOverview}
            overviewFetching={overviewFetching}
            overviewLoading={overviewLoading}
            sshDeployEnabled={sshDeployEnabled}
          />
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose} type="button" variant="outline">
            {t('add_server.done')}
          </Button>
        </DialogFooter>
      </>
    )
  }

  return (
    <AddServerManualForm
      dispatch={dispatch}
      groups={groups}
      isPending={mutationPending}
      onBackToTailscale={onOpenTailscale}
      onClose={onClose}
      onResetCaps={onResetCaps}
      onSelectAllCaps={onSelectAllCaps}
      onSelectNoCaps={onSelectNoCaps}
      onSubmit={onSubmit}
      onToggleCap={onToggleCap}
      state={state}
      submitDisabled={submitDisabled}
      t={t}
      tailnetServerUrl={tailnetServerUrl}
    />
  )
}

export function AddServerDialog({
  initialPrefill = null,
  initialTab,
  onClose,
  open
}: {
  initialPrefill?: AddServerPrefill | null
  initialTab?: 'baremetal' | 'manual' | 'tailscale'
  onClose: () => void
  open: boolean
}) {
  const { t } = useTranslation(['servers', 'common'])
  const { user } = useAuth()
  const isAdmin = user?.role === 'admin'
  const queryClient = useQueryClient()
  const [state, dispatch] = useReducer(addServerFormReducer, undefined, initialAddServerFormState)
  const [activeTab, setActiveTab] = useState<'baremetal' | 'manual' | 'tailscale'>(initialTab ?? 'manual')
  const [userPickedTab, setUserPickedTab] = useState(Boolean(initialTab || initialPrefill))
  const [sshDeployDevice, setSshDeployDevice] = useState<TailnetDeviceItem | null>(null)

  const { data: groups } = useQuery<ServerGroup[]>({
    queryKey: ['server-groups'],
    queryFn: () => api.get<ServerGroup[]>('/api/server-groups'),
    staleTime: 60_000,
    enabled: open
  })

  const { data: tailscaleConfig } = useQuery<TailscaleAdminConfigResponse>({
    queryKey: ['tailscale', 'config'],
    queryFn: () => api.get<TailscaleAdminConfigResponse>('/api/tailscale/config'),
    staleTime: 30_000,
    retry: false,
    enabled: open && isAdmin
  })

  const {
    data: tailscaleOverview,
    isFetching: overviewFetching,
    isLoading: overviewLoading,
    refetch: refetchOverview
  } = useQuery<TailnetOverviewResponse>({
    queryKey: ['tailscale', 'overview'],
    queryFn: () => api.get<TailnetOverviewResponse>('/api/tailscale/overview'),
    staleTime: 30_000,
    enabled: open
  })

  const { data: localStatus, refetch: refetchLocalStatus } = useQuery<LocalTailscaleStatusResponse>({
    queryKey: ['tailscale', 'local-status'],
    queryFn: () => api.get<LocalTailscaleStatusResponse>('/api/tailscale/local/status'),
    staleTime: 15_000,
    retry: false,
    enabled: open
  })

  const {
    data: discoveries,
    isLoading: discoveriesLoading,
    refetch: refetchDiscoveries
  } = useQuery<TailscaleDiscoveryListResponse>({
    queryKey: ['tailscale', 'discoveries'],
    queryFn: () => api.get<TailscaleDiscoveryListResponse>('/api/tailscale/discoveries'),
    staleTime: 10_000,
    retry: false,
    enabled: open
  })

  const { pendingKnocksCount, ready: tailscaleDiscoveryReady } = resolveTailscaleDiscoveryReady(
    discoveries,
    localStatus,
    tailscaleOverview
  )

  useAddServerTabSync({
    dispatch,
    initialPrefill,
    initialTab,
    open,
    setActiveTab,
    setUserPickedTab,
    tailscaleDiscoveryReady,
    userPickedTab
  })

  const mutation = useMutation({
    mutationFn: (body: CreateServerRequest) => api.post<CreateServerResponse>('/api/servers', body),
    onSuccess: async (data) => {
      dispatch({ type: 'setIssued', value: data })
      await refreshServerCatalog(queryClient).catch(() => undefined)
    },
    onError: (err: unknown) => {
      toast.error(t('add_server.generate_failed'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const replaceReplayOfferMutation = useMutation({
    mutationFn: ({ offerId, serverId }: { offerId: string; serverId: string }) =>
      api.post<EnrollmentOfferResponse>(`/api/servers/${serverId}/agent-authority/offers/${offerId}/replace`, {}),
    onSuccess: (data) => {
      const current = state.issued
      if (!current) {
        return
      }
      dispatch({
        type: 'setIssued',
        value: {
          ...current,
          enrollment: data.enrollment,
          outstanding_offer: {
            id: data.enrollment.id,
            code_prefix: data.enrollment.code_prefix,
            created_at: new Date().toISOString(),
            expires_at: data.enrollment.expires_at
          }
        }
      })
    },
    onError: (err: unknown) => {
      toast.error(t('add_server.replace_failed'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const origin = typeof window !== 'undefined' ? window.location.origin : ''
  const rawTailnetUrl = resolveRawTailnetUrl(tailscaleOverview, localStatus)
  const tailnetServerUrl = rawTailnetUrl.trim().replace(TRAILING_SLASHES_RE, '')
  const effectiveServerUrl = state.useTailnetUrl && tailnetServerUrl ? tailnetServerUrl : origin
  const capabilitySelection = resolveAgentCapabilitySelection(state.selectedCaps)
  const issued = state.issued
  const installCommand = issued?.enrollment
    ? `curl -fsSL https://raw.githubusercontent.com/ZingerLittleBee/ServerBee/main/deploy/install.sh | sudo bash -s -- agent --server-url '${effectiveServerUrl}' --enrollment-code '${issued.enrollment.code}'${capabilitySelection.installArgument}`
    : ''

  const toggleCap = (key: string) => {
    dispatch({ type: 'toggleCap', key })
  }
  const resetCapsToDefault = () => dispatch({ type: 'setCaps', value: new Set(DEFAULT_AGENT_CAPABILITY_KEYS) })
  const selectAllCaps = () => dispatch({ type: 'setCaps', value: new Set(ALL_AGENT_CAPABILITY_KEYS) })
  const selectNoCaps = () => dispatch({ type: 'setCaps', value: new Set() })

  const copy = async (value: string) => {
    await navigator.clipboard.writeText(value).then(
      () => {
        toast.success(t('add_server.copied'))
      },
      () => undefined
    )
  }

  const reset = () => {
    dispatch({ type: 'reset' })
  }

  const handleClose = () => {
    reset()
    setSshDeployDevice(null)
    setUserPickedTab(false)
    setActiveTab('manual')
    onClose()
  }

  const handlePrefillDevice = (device: TailnetDeviceItem) => {
    const cleanTags = sanitizeTailscaleTags(device.tags)
    dispatch({
      type: 'patch',
      value: {
        name: device.hostname || device.name,
        tagsInput: cleanTags.join(', '),
        useTailnetUrl: Boolean(tailnetServerUrl),
        prefilledFromTailscale: true,
        onboardingRequestId: randomUUID()
      }
    })
    setUserPickedTab(true)
    setActiveTab('manual')
  }

  const handleRefreshDiscovery = () => {
    refetchOverview().catch(() => undefined)
    refetchLocalStatus().catch(() => undefined)
    refetchDiscoveries().catch(() => undefined)
  }

  const handleSubmit = (e?: FormEvent) => {
    e?.preventDefault()
    const trimmedName = state.name.trim()
    if (!trimmedName) {
      return
    }
    const parsed = parseServerTags(state.tagsInput, { sort: true })
    if (parsed.error) {
      toast.error(t(parsed.error))
      return
    }
    mutation.mutate(buildCreateServerBody(state, trimmedName, parsed.tags, capabilitySelection))
  }

  const submitDisabled = mutation.isPending || !state.name.trim()
  const replayOffer = issued?.outstanding_offer ?? null
  const inIssuedOrReplay = Boolean(issued?.enrollment || issued?.replayed)
  const showTailscaleView = !inIssuedOrReplay && activeTab === 'tailscale'
  const showBareMetalView = !inIssuedOrReplay && activeTab === 'baremetal'
  const sshDeployEnabled = Boolean(
    localStatus?.ssh_deploy_enabled ?? tailscaleOverview?.ssh_deploy_enabled ?? tailscaleConfig?.ssh_deploy_enabled
  )
  const sshDefaultUser = tailscaleConfig?.ssh_default_user || 'root'

  return (
    <Dialog
      onOpenChange={(isOpen) => {
        if (!isOpen) {
          handleClose()
        }
      }}
      open={open}
    >
      <DialogContent className={cn(showTailscaleView || showBareMetalView ? 'sm:max-w-2xl' : 'sm:max-w-lg')}>
        <DialogHeader>
          <DialogTitle>{t('add_server.title')}</DialogTitle>
        </DialogHeader>

        {!(inIssuedOrReplay || sshDeployDevice) && (
          <AddServerModeTabs
            activeTab={activeTab}
            isAdmin={isAdmin}
            onSelectTab={(tab) => {
              setSshDeployDevice(null)
              setUserPickedTab(true)
              setActiveTab(tab)
            }}
            pendingKnocksCount={pendingKnocksCount}
            t={t}
          />
        )}

        <AddServerBodyContent
          activeTab={activeTab}
          discoveries={discoveries}
          discoveriesLoading={discoveriesLoading}
          dispatch={dispatch}
          groups={groups}
          installCommand={installCommand}
          isAdmin={isAdmin}
          issued={issued}
          localStatus={localStatus}
          mutationPending={mutation.isPending}
          onClose={handleClose}
          onCopy={copy}
          onOpenBareMetal={() => {
            setUserPickedTab(true)
            setActiveTab('baremetal')
          }}
          onOpenManual={() => {
            setUserPickedTab(true)
            setActiveTab('manual')
          }}
          onOpenTailscale={() => {
            setUserPickedTab(true)
            setActiveTab('tailscale')
          }}
          onPrefillDevice={handlePrefillDevice}
          onRefreshDiscovery={handleRefreshDiscovery}
          onReplaceReplayOffer={(offerId, serverId) => replaceReplayOfferMutation.mutate({ offerId, serverId })}
          onReset={reset}
          onResetCaps={resetCapsToDefault}
          onSelectAllCaps={selectAllCaps}
          onSelectNoCaps={selectNoCaps}
          onSetSshDeployDevice={setSshDeployDevice}
          onSubmit={handleSubmit}
          onToggleCap={toggleCap}
          overviewFetching={overviewFetching}
          overviewLoading={overviewLoading}
          replayOffer={replayOffer}
          replaceReplayPending={replaceReplayOfferMutation.isPending}
          sshDefaultUser={sshDefaultUser}
          sshDeployDevice={sshDeployDevice}
          sshDeployEnabled={sshDeployEnabled}
          state={state}
          submitDisabled={submitDisabled}
          t={t}
          tailnetServerUrl={tailnetServerUrl}
          tailscaleConfig={tailscaleConfig}
          tailscaleOverview={tailscaleOverview}
        />
      </DialogContent>
    </Dialog>
  )
}
