import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import type { TFunction } from 'i18next'
import {
  AlertTriangle,
  Bell,
  Box,
  Check,
  CheckCircle2,
  ChevronDown,
  Clock,
  Copy,
  ExternalLink,
  Laptop,
  Loader2,
  Plus,
  Radio,
  RefreshCw,
  Search,
  Settings,
  ShieldCheck,
  SlidersHorizontal,
  Terminal,
  X,
  Zap
} from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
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
import { Skeleton } from '@/components/ui/skeleton'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import { api } from '@/lib/api-client'
import type {
  ApproveTailscaleKnockRequest,
  ApproveTailscaleKnockResponse,
  BatchApproveTailscaleKnocksRequest,
  BatchApproveTailscaleKnocksResponse,
  LocalTailscaleStatusResponse,
  RejectTailscaleKnockResponse,
  ServerGroup,
  TailnetDeviceItem,
  TailnetOverviewResponse,
  TailscaleDiscoveryItem,
  TailscaleDiscoveryListResponse
} from '@/lib/api-schema'
import { refreshServerCatalog } from '@/lib/server-catalog'
import {
  evaluateKeyExpiry,
  formatCountdown,
  isSshDeployEligibleDevice,
  isZeroTimestamp,
  sanitizeTailscaleTags,
  UNIVERSAL_TAILSCALE_INSTALL_CMD
} from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'
import { useTailscaleDiscoveryStore } from '@/stores/tailscale-discovery-store'

const TAG_SPLIT_RE = /[\s,]+/

interface TailscaleDiscoveryTabProps {
  discoveries: TailscaleDiscoveryListResponse | undefined
  discoveriesLoading: boolean
  groups: ServerGroup[] | undefined
  isAdmin?: boolean
  localStatus: LocalTailscaleStatusResponse | undefined
  onCloseDialog: () => void
  onOpenBareMetal?: () => void
  onPrefillDevice: (device: TailnetDeviceItem) => void
  onRefresh: () => void
  onStartSshDeploy?: (device: TailnetDeviceItem) => void
  onSwitchManual: () => void
  overview: TailnetOverviewResponse | undefined
  overviewFetching: boolean
  overviewLoading: boolean
  sshDeployEnabled?: boolean
}

function useTickingNow(enabled: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!enabled) {
      return
    }
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [enabled])
  return now
}

function normalizeOsBucket(os?: string | null): 'linux' | 'macos' | 'windows' | 'other' {
  const lowered = (os ?? '').toLowerCase()
  if (
    lowered.includes('linux') ||
    lowered.includes('ubuntu') ||
    lowered.includes('debian') ||
    lowered.includes('alpine')
  ) {
    return 'linux'
  }
  if (lowered.includes('mac') || lowered.includes('darwin')) {
    return 'macos'
  }
  if (lowered.includes('win')) {
    return 'windows'
  }
  return 'other'
}

function formatLastSeenShort(
  lastSeen: string | null | undefined,
  t: (key: string, opts?: Record<string, unknown>) => string
): string {
  if (isZeroTimestamp(lastSeen)) {
    return t('peers.never')
  }
  const diffSecs = Math.max(0, Math.floor((Date.now() - Date.parse(lastSeen as string)) / 1000))
  if (diffSecs < 60) {
    return t('peers.justNow')
  }
  const mins = Math.floor(diffSecs / 60)
  if (mins < 60) {
    return t('peers.minutesAgo', { count: mins })
  }
  const hours = Math.floor(mins / 60)
  if (hours < 24) {
    return t('peers.hoursAgo', { count: hours })
  }
  return t('peers.daysAgo', { count: Math.floor(hours / 24) })
}

function ConflictResolveDialog({
  groups,
  isPending,
  item,
  onClose,
  onConfirm,
  onReject
}: {
  groups: ServerGroup[] | undefined
  isPending: boolean
  item: TailscaleDiscoveryItem | null
  onClose: () => void
  onConfirm: (knockId: string, body: ApproveTailscaleKnockRequest) => void
  onReject: (knockId: string) => void
}) {
  const { t } = useTranslation(['tailscale', 'common'])
  const [choice, setChoice] = useState<'re_enroll' | 'create_new'>('re_enroll')
  const [newName, setNewName] = useState('')
  const [newGroupId, setNewGroupId] = useState('')

  useEffect(() => {
    if (item) {
      setChoice('re_enroll')
      setNewName(`${item.hostname}-new`)
      setNewGroupId('')
    }
  }, [item])

  if (!item) {
    return null
  }

  const identityText =
    item.user_login || item.user_display_name || (item.tags.length > 0 ? item.tags.join(', ') : item.remote_addr)

  const handleConfirm = () => {
    if (choice === 're_enroll' && item.conflict_server_id) {
      onConfirm(item.knock_id, {
        mode: 're_enroll',
        target_server_id: item.conflict_server_id
      })
      return
    }
    onConfirm(item.knock_id, {
      mode: 'create_new',
      name: newName.trim() || item.hostname,
      group_id: newGroupId || undefined,
      tags: sanitizeTailscaleTags(item.tags)
    })
  }

  return (
    <Dialog
      onOpenChange={(open) => {
        if (!open) {
          onClose()
        }
      }}
      open={Boolean(item)}
    >
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <AlertTriangle aria-hidden="true" className="size-4 text-amber-600 dark:text-amber-400" />
            {t('discovery.conflict.dialogTitle')}
          </DialogTitle>
          <DialogDescription>
            {t('discovery.conflict.dialogDesc', {
              hostname: item.hostname,
              serverName: item.conflict_server_name || item.conflict_server_id || ''
            })}
          </DialogDescription>
        </DialogHeader>

        <DialogBody className="space-y-4">
          <div className="rounded-lg border bg-muted/30 p-3 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="space-y-0.5">
                <p className="font-medium text-foreground text-sm">{item.hostname}</p>
                <p className="font-mono text-muted-foreground">
                  {item.tailscale_ipv4 || item.tailscale_ipv6 || item.remote_addr}
                </p>
              </div>
              <div className="flex items-center gap-2">
                <Badge
                  className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                  variant="outline"
                >
                  <ShieldCheck aria-hidden="true" className="size-3" />
                  {identityText}
                </Badge>
                <span className="rounded-md border bg-background px-2 py-0.5 font-bold font-mono text-xs tracking-wider">
                  {item.sas_code}
                </span>
              </div>
            </div>
            <div className="mt-2 flex flex-wrap items-center gap-2 border-t pt-2 text-muted-foreground">
              <span>{t('discovery.conflict.matchedExistingLabel')}</span>
              <span className="font-medium text-foreground">
                {item.conflict_server_name || item.conflict_server_id}
              </span>
              <Badge variant={item.conflict_server_online ? 'default' : 'secondary'}>
                {item.conflict_server_online ? t('overview.online') : t('overview.offline')}
              </Badge>
            </div>
          </div>

          <div className="space-y-2.5">
            <button
              className={cn(
                'w-full rounded-lg border p-3.5 text-left transition-colors',
                choice === 're_enroll'
                  ? 'border-primary bg-primary/5 ring-1 ring-primary'
                  : 'border-border hover:bg-muted/40'
              )}
              onClick={() => setChoice('re_enroll')}
              type="button"
            >
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-sm">{t('discovery.conflict.reEnrollTitle')}</span>
                <Badge
                  className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                  variant="outline"
                >
                  {t('discovery.conflict.recommendedBadge')}
                </Badge>
              </div>
              <p className="mt-1 text-muted-foreground text-xs">
                {t('discovery.conflict.reEnrollDesc', {
                  serverName: item.conflict_server_name || item.conflict_server_id || ''
                })}
              </p>
            </button>

            <button
              className={cn(
                'w-full rounded-lg border p-3.5 text-left transition-colors',
                choice === 'create_new'
                  ? 'border-primary bg-primary/5 ring-1 ring-primary'
                  : 'border-border hover:bg-muted/40'
              )}
              onClick={() => setChoice('create_new')}
              type="button"
            >
              <span className="font-medium text-sm">{t('discovery.conflict.createNewTitle')}</span>
              <p className="mt-1 text-muted-foreground text-xs">{t('discovery.conflict.createNewDesc')}</p>
            </button>
          </div>

          {choice === 'create_new' && (
            <div className="grid gap-3 rounded-lg border bg-muted/20 p-3 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="font-medium text-xs" htmlFor="conflict-new-name">
                  {t('discovery.customNameLabel')}
                </label>
                <Input
                  autoComplete="off"
                  id="conflict-new-name"
                  onChange={(e) => setNewName(e.target.value)}
                  value={newName}
                />
              </div>
              <div className="space-y-1">
                <label className="font-medium text-xs" htmlFor="conflict-new-group">
                  {t('discovery.customGroupLabel')}
                </label>
                <Select
                  items={[
                    { value: '__none__', label: t('discovery.noGroup') },
                    ...(groups?.map((g) => ({ value: g.id, label: g.name })) ?? [])
                  ]}
                  onValueChange={(value) => setNewGroupId(!value || value === '__none__' ? '' : value)}
                  value={newGroupId || '__none__'}
                >
                  <SelectTrigger className="w-full" id="conflict-new-group">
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
            </div>
          )}
        </DialogBody>

        <DialogFooter className="sm:justify-between">
          <Button
            disabled={isPending}
            onClick={() => {
              onReject(item.knock_id)
              onClose()
            }}
            type="button"
            variant="ghost"
          >
            {t('discovery.reject')}
          </Button>
          <div className="flex items-center gap-2">
            <Button disabled={isPending} onClick={onClose} type="button" variant="outline">
              {t('common:cancel')}
            </Button>
            <Button disabled={isPending} onClick={handleConfirm} type="button">
              {isPending && <Loader2 aria-hidden="true" className="size-4 animate-spin" />}
              {choice === 're_enroll'
                ? t('discovery.conflict.confirmReEnroll')
                : t('discovery.conflict.confirmCreateNew')}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function KnockInboxCustomizeFields({
  customGroupId,
  customName,
  customRemark,
  customTags,
  groups,
  knockId,
  onCustomGroupIdChange,
  onCustomNameChange,
  onCustomRemarkChange,
  onCustomTagsChange,
  t
}: {
  customGroupId: string
  customName: string
  customRemark: string
  customTags: string
  groups: ServerGroup[] | undefined
  knockId: string
  onCustomGroupIdChange: (value: string) => void
  onCustomNameChange: (value: string) => void
  onCustomRemarkChange: (value: string) => void
  onCustomTagsChange: (value: string) => void
  t: TFunction
}) {
  return (
    <div className="mt-3 grid gap-2.5 border-t pt-3 sm:grid-cols-2">
      <div className="space-y-1">
        <label className="font-medium text-xs" htmlFor={`knock-name-${knockId}`}>
          {t('discovery.customNameLabel')}
        </label>
        <Input
          autoComplete="off"
          className="h-8 text-xs"
          id={`knock-name-${knockId}`}
          onChange={(e) => onCustomNameChange(e.target.value)}
          value={customName}
        />
      </div>
      <div className="space-y-1">
        <label className="font-medium text-xs" htmlFor={`knock-group-${knockId}`}>
          {t('discovery.customGroupLabel')}
        </label>
        <Select
          items={[
            { value: '__none__', label: t('discovery.noGroup') },
            ...(groups?.map((g) => ({ value: g.id, label: g.name })) ?? [])
          ]}
          onValueChange={(value) => onCustomGroupIdChange(!value || value === '__none__' ? '' : value)}
          value={customGroupId || '__none__'}
        >
          <SelectTrigger className="h-8 w-full text-xs" id={`knock-group-${knockId}`}>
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
      <div className="space-y-1">
        <label className="font-medium text-xs" htmlFor={`knock-tags-${knockId}`}>
          {t('discovery.customTagsLabel')}
        </label>
        <Input
          autoComplete="off"
          className="h-8 text-xs"
          id={`knock-tags-${knockId}`}
          onChange={(e) => onCustomTagsChange(e.target.value)}
          placeholder="prod, edge"
          value={customTags}
        />
      </div>
      <div className="space-y-1">
        <label className="font-medium text-xs" htmlFor={`knock-remark-${knockId}`}>
          {t('discovery.customRemarkLabel')}
        </label>
        <Input
          autoComplete="off"
          className="h-8 text-xs"
          id={`knock-remark-${knockId}`}
          onChange={(e) => onCustomRemarkChange(e.target.value)}
          value={customRemark}
        />
      </div>
    </div>
  )
}

function KnockInboxCardActions({
  customizeOpen,
  expired,
  hasConflict,
  isApproving,
  isRejecting,
  onApprove,
  onOpenConflict,
  onReject,
  onToggleCustomize,
  t
}: {
  customizeOpen: boolean
  expired: boolean
  hasConflict: boolean
  isApproving: boolean
  isRejecting: boolean
  onApprove: () => void
  onOpenConflict: () => void
  onReject: () => void
  onToggleCustomize: () => void
  t: TFunction
}) {
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-1.5 sm:justify-end">
      {!hasConflict && (
        <Button
          aria-label={t('discovery.customizeToggle')}
          onClick={onToggleCustomize}
          size="icon-sm"
          title={t('discovery.customizeToggle')}
          type="button"
          variant={customizeOpen ? 'secondary' : 'ghost'}
        >
          <SlidersHorizontal aria-hidden="true" className="size-3.5" />
        </Button>
      )}

      {hasConflict ? (
        <Button
          className="border-amber-500/50 bg-amber-500/15 text-amber-800 hover:bg-amber-500/25 dark:text-amber-300"
          disabled={isApproving || isRejecting || expired}
          onClick={onOpenConflict}
          size="sm"
          type="button"
          variant="outline"
        >
          <AlertTriangle aria-hidden="true" className="size-3.5" />
          {t('discovery.conflict.resolveButton')}
        </Button>
      ) : (
        <Button disabled={isApproving || isRejecting || expired} onClick={onApprove} size="sm" type="button">
          {isApproving ? (
            <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
          ) : (
            <Check aria-hidden="true" className="size-3.5" />
          )}
          {isApproving ? t('discovery.approving') : t('discovery.approve')}
        </Button>
      )}

      <Button disabled={isApproving || isRejecting} onClick={onReject} size="sm" type="button" variant="ghost">
        <X aria-hidden="true" className="size-3.5" />
        {t('discovery.reject')}
      </Button>
    </div>
  )
}

function KnockInboxCard({
  groups,
  isApproving,
  isRejecting,
  item,
  nowMs,
  onApprove,
  onOpenConflict,
  onReject,
  onToggleSelect,
  selected
}: {
  groups: ServerGroup[] | undefined
  isApproving: boolean
  isRejecting: boolean
  item: TailscaleDiscoveryItem
  nowMs: number
  onApprove: (knockId: string, body: ApproveTailscaleKnockRequest) => void
  onOpenConflict: (item: TailscaleDiscoveryItem) => void
  onReject: (knockId: string) => void
  onToggleSelect: (knockId: string, checked: boolean) => void
  selected: boolean
}) {
  const { t } = useTranslation('tailscale')
  const [customizeOpen, setCustomizeOpen] = useState(false)
  const [customName, setCustomName] = useState(item.hostname)
  const [customGroupId, setCustomGroupId] = useState('')
  const [customTags, setCustomTags] = useState(() => sanitizeTailscaleTags(item.tags).join(', '))
  const [customRemark, setCustomRemark] = useState('')

  const hasConflict = Boolean(item.conflict_server_id)
  const countdown = formatCountdown(item.expires_at, nowMs, {
    expiredText: t('discovery.expired'),
    invalidText: '—'
  })
  const identityText =
    item.user_login ||
    item.user_display_name ||
    (item.tags.length > 0 ? item.tags.join(', ') : t('discovery.whoisFallback'))
  const primaryIp = item.tailscale_ipv4 || item.tailscale_ipv6 || item.remote_addr
  const osSummary = [item.os, item.arch].filter(Boolean).join(' / ')

  const handleApproveClick = () => {
    const parsedTags = customTags
      .split(TAG_SPLIT_RE)
      .map((tag) => tag.trim())
      .filter(Boolean)
    onApprove(item.knock_id, {
      mode: 'create_new',
      name: customName.trim() || item.hostname,
      group_id: customGroupId || undefined,
      tags: sanitizeTailscaleTags(parsedTags),
      remark: customRemark.trim() || undefined
    })
  }

  return (
    <div
      className={cn(
        'rounded-lg border p-3.5 transition-colors',
        hasConflict
          ? 'border-amber-500/40 border-l-2 border-l-amber-500 bg-amber-500/5'
          : 'border-l-2 border-l-emerald-500 bg-card'
      )}
    >
      <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div className="flex min-w-0 items-start gap-2.5">
          <div className="pt-0.5">
            <Checkbox
              aria-label={t('discovery.selectKnock', { hostname: item.hostname })}
              checked={!hasConflict && selected}
              disabled={hasConflict || isApproving || isRejecting}
              onCheckedChange={(checked) => onToggleSelect(item.knock_id, Boolean(checked))}
            />
          </div>

          <div className="min-w-0 space-y-1.5">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="font-semibold text-sm">{item.hostname}</span>
              {osSummary && (
                <Badge className="text-[11px]" variant="secondary">
                  {osSummary}
                </Badge>
              )}
              {item.agent_version && (
                <Badge className="font-mono text-[10px]" variant="outline">
                  v{item.agent_version}
                </Badge>
              )}
              {hasConflict && (
                <Badge
                  className="border-amber-500/40 bg-amber-500/15 text-amber-800 dark:text-amber-300"
                  variant="outline"
                >
                  <AlertTriangle aria-hidden="true" className="size-3" />
                  {t('discovery.conflict.badge', {
                    serverName: item.conflict_server_name || item.conflict_server_id || ''
                  })}
                </Badge>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-muted-foreground text-xs">
              <span>{primaryIp}</span>
              {item.dns_name && <span className="truncate">{item.dns_name}</span>}
            </div>

            <div className="flex flex-wrap items-center gap-2 pt-0.5">
              <Badge
                className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                variant="outline"
              >
                <ShieldCheck aria-hidden="true" className="size-3" />
                {t('discovery.whoisBadge', { identity: identityText })}
              </Badge>

              <TooltipProvider>
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <span className="inline-flex cursor-help items-center gap-1.5 rounded-md border bg-muted/60 px-2 py-0.5 font-bold font-mono text-xs tabular-nums tracking-wider">
                        <span className="font-normal text-[10px] text-muted-foreground tracking-normal">SAS</span>
                        {item.sas_code}
                      </span>
                    }
                  />
                  <TooltipContent>{t('discovery.sasTooltip')}</TooltipContent>
                </Tooltip>
              </TooltipProvider>

              <span
                className={cn(
                  'inline-flex items-center gap-1 font-mono text-[11px] tabular-nums',
                  countdown.expired ? 'text-destructive' : 'text-muted-foreground'
                )}
              >
                <Clock aria-hidden="true" className="size-3" />
                {countdown.expired ? countdown.text : t('discovery.expiresIn', { countdown: countdown.text })}
              </span>
            </div>
          </div>
        </div>

        <KnockInboxCardActions
          customizeOpen={customizeOpen}
          expired={countdown.expired}
          hasConflict={hasConflict}
          isApproving={isApproving}
          isRejecting={isRejecting}
          onApprove={handleApproveClick}
          onOpenConflict={() => onOpenConflict(item)}
          onReject={() => onReject(item.knock_id)}
          onToggleCustomize={() => setCustomizeOpen((prev) => !prev)}
          t={t}
        />
      </div>

      {!hasConflict && customizeOpen && (
        <KnockInboxCustomizeFields
          customGroupId={customGroupId}
          customName={customName}
          customRemark={customRemark}
          customTags={customTags}
          groups={groups}
          knockId={item.knock_id}
          onCustomGroupIdChange={setCustomGroupId}
          onCustomNameChange={setCustomName}
          onCustomRemarkChange={setCustomRemark}
          onCustomTagsChange={setCustomTags}
          t={t}
        />
      )}
    </div>
  )
}

function getEmptyInboxHint(discoveryEnabled: boolean, localRunning: boolean, t: TFunction): string {
  if (!discoveryEnabled) {
    return t('discovery.inboxDisabledHint')
  }
  if (localRunning) {
    return t('discovery.inboxListeningHint')
  }
  return t('discovery.inboxLocalRequiredHint')
}

function KnockInboxContent({
  allSelectableSelected,
  approvingId,
  batchApprovePending,
  batchGroupId,
  discoveriesLoading,
  discoveryEnabled,
  groups,
  items,
  localRunning,
  nonConflictCount,
  nowMs,
  onApprove,
  onBatchApprove,
  onBatchGroupIdChange,
  onCloseDialog,
  onOpenConflict,
  onReject,
  onToggleSelectAll,
  onToggleSelectOne,
  rejectingId,
  selectedIdsArray,
  selectedKnockIds,
  t
}: {
  allSelectableSelected: boolean
  approvingId: string | null
  batchApprovePending: boolean
  batchGroupId: string
  discoveriesLoading: boolean
  discoveryEnabled: boolean
  groups: ServerGroup[] | undefined
  items: TailscaleDiscoveryItem[]
  localRunning: boolean
  nonConflictCount: number
  nowMs: number
  onApprove: (knockId: string, body: ApproveTailscaleKnockRequest) => void
  onBatchApprove: () => void
  onBatchGroupIdChange: (value: string) => void
  onCloseDialog: () => void
  onOpenConflict: (item: TailscaleDiscoveryItem) => void
  onReject: (knockId: string) => void
  onToggleSelectAll: (checked: boolean) => void
  onToggleSelectOne: (knockId: string, checked: boolean) => void
  rejectingId: string | null
  selectedIdsArray: string[]
  selectedKnockIds: Set<string>
  t: TFunction
}) {
  if (discoveriesLoading && items.length === 0) {
    return (
      <div className="space-y-2">
        <Skeleton className="h-20 w-full" />
      </div>
    )
  }

  if (items.length === 0) {
    return (
      <div className="flex items-center justify-between gap-3 rounded-lg border border-dashed bg-muted/20 px-3.5 py-2.5 text-xs">
        <div className="flex items-center gap-2 text-muted-foreground">
          <Radio
            aria-hidden="true"
            className={cn(
              'size-3.5 shrink-0',
              localRunning && discoveryEnabled ? 'text-emerald-600 dark:text-emerald-400' : 'text-muted-foreground'
            )}
          />
          <span>{getEmptyInboxHint(discoveryEnabled, localRunning, t)}</span>
        </div>
        {!(localRunning && discoveryEnabled) && (
          <Button
            className="shrink-0"
            nativeButton={false}
            onClick={onCloseDialog}
            render={<Link to="/settings/tailscale" />}
            size="xs"
            variant="outline"
          >
            <Settings aria-hidden="true" className="size-3" />
            {t('discovery.openSettings')}
          </Button>
        )}
      </div>
    )
  }

  return (
    <div className="space-y-2.5">
      {nonConflictCount >= 2 && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-muted/40 px-3 py-2">
          <label
            className="flex cursor-pointer items-center gap-2 font-medium text-xs"
            htmlFor="tailscale-select-all-knocks"
          >
            <Checkbox
              checked={allSelectableSelected}
              id="tailscale-select-all-knocks"
              onCheckedChange={(checked) => onToggleSelectAll(Boolean(checked))}
            />
            <span>{t('discovery.selectAllPending', { count: nonConflictCount })}</span>
          </label>

          <div className="flex flex-wrap items-center gap-2">
            <Select
              items={[
                { value: '__none__', label: t('discovery.batchGroupPlaceholder') },
                ...(groups?.map((g) => ({ value: g.id, label: g.name })) ?? [])
              ]}
              onValueChange={(value) => onBatchGroupIdChange(!value || value === '__none__' ? '' : value)}
              value={batchGroupId || '__none__'}
            >
              <SelectTrigger className="h-7 w-36 text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="__none__">{t('discovery.batchGroupPlaceholder')}</SelectItem>
                {groups?.map((group) => (
                  <SelectItem key={group.id} value={group.id}>
                    {group.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>

            <Button
              disabled={selectedIdsArray.length === 0 || batchApprovePending}
              onClick={onBatchApprove}
              size="xs"
              type="button"
            >
              {batchApprovePending ? (
                <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
              ) : (
                <CheckCircle2 aria-hidden="true" className="size-3.5" />
              )}
              {t('discovery.batchApproveButton', { count: selectedIdsArray.length })}
            </Button>
          </div>
        </div>
      )}

      {items.map((item) => (
        <KnockInboxCard
          groups={groups}
          isApproving={approvingId === item.knock_id}
          isRejecting={rejectingId === item.knock_id}
          item={item}
          key={item.knock_id}
          nowMs={nowMs}
          onApprove={onApprove}
          onOpenConflict={onOpenConflict}
          onReject={onReject}
          onToggleSelect={onToggleSelectOne}
          selected={selectedKnockIds.has(item.knock_id)}
        />
      ))}
    </div>
  )
}

function PeerExpiryBadges({ device, t }: { device: TailnetDeviceItem; t: TFunction }) {
  const keyInfo = evaluateKeyExpiry(device.expires, device.key_expiry_disabled)
  return (
    <>
      {keyInfo.state === 'expiring_soon' && (
        <Badge
          className="border-amber-500/30 bg-amber-500/10 text-[10px] text-amber-600 dark:text-amber-400"
          variant="outline"
        >
          {t('overview.keyExpiresInDays', { days: keyInfo.daysRemaining ?? 0 })}
        </Badge>
      )}
      {keyInfo.state === 'expired' && (
        <Badge className="text-[10px]" variant="destructive">
          {t('overview.keyExpired')}
        </Badge>
      )}
    </>
  )
}

function SshReadyPeersList({
  isAdmin,
  onCloseDialog,
  onPrefillDevice,
  onStartSshDeploy,
  peers,
  sshDeployEnabled,
  t
}: {
  isAdmin: boolean
  onCloseDialog: () => void
  onPrefillDevice: (device: TailnetDeviceItem) => void
  onStartSshDeploy?: (device: TailnetDeviceItem) => void
  peers: TailnetDeviceItem[]
  sshDeployEnabled: boolean
  t: TFunction
}) {
  const canDeploy = Boolean(isAdmin && sshDeployEnabled && onStartSshDeploy)
  return (
    <div className="space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <Zap aria-hidden="true" className="size-3.5 text-blue-600 dark:text-blue-400" />
          <p className="font-semibold text-xs">{t('discovery.sshReadyGroupTitle')}</p>
          <Badge
            className="border-blue-500/30 bg-blue-500/10 text-[10px] text-blue-700 tabular-nums dark:text-blue-400"
            variant="outline"
          >
            {peers.length}
          </Badge>
        </div>
      </div>

      {!sshDeployEnabled && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/35 bg-amber-500/5 px-3 py-2 text-amber-800 text-xs dark:text-amber-300">
          <span>{t('discovery.sshDeployOptInDisabledHint')}</span>
          <Button
            className="shrink-0"
            nativeButton={false}
            onClick={onCloseDialog}
            render={<Link to="/settings/tailscale" />}
            size="xs"
            variant="outline"
          >
            <Settings aria-hidden="true" className="size-3" />
            {t('discovery.enableSshInSettings')}
          </Button>
        </div>
      )}

      <div className="divide-y rounded-lg border border-blue-500/25">
        {peers.map((device) => {
          const primaryIp = device.addresses[0] || '—'
          const hostKeysCount = device.ssh_host_keys_count ?? 0
          return (
            <div
              className="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between"
              key={device.id}
            >
              <div className="flex min-w-0 items-start gap-2.5">
                <span aria-hidden="true" className="mt-1.5 size-2 shrink-0 rounded-full bg-emerald-500" />
                <div className="min-w-0 space-y-0.5">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="truncate font-medium text-sm">{device.hostname || device.name}</span>
                    {device.os && (
                      <Badge className="text-[10px]" variant="secondary">
                        {device.os}
                      </Badge>
                    )}
                    <Badge
                      className="border-blue-500/30 bg-blue-500/10 text-[10px] text-blue-700 dark:text-blue-400"
                      variant="outline"
                    >
                      <ShieldCheck aria-hidden="true" className="size-3" />
                      {hostKeysCount > 0
                        ? t('sshDeploy.hostKeysVerifiedCount', { count: hostKeysCount })
                        : t('discovery.sshReadyBadge')}
                    </Badge>
                    <PeerExpiryBadges device={device} t={t} />
                  </div>
                  <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 font-mono text-[11px] text-muted-foreground">
                    <span>{primaryIp}</span>
                    {device.tags.map((tag) => (
                      <span key={tag}>{tag}</span>
                    ))}
                  </div>
                </div>
              </div>

              <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                {device.pending_knock_id ? (
                  <Badge
                    className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400"
                    variant="outline"
                  >
                    {t('discovery.pendingAboveBadge')}
                  </Badge>
                ) : (
                  <>
                    <Button disabled={!canDeploy} onClick={() => onStartSshDeploy?.(device)} size="xs" type="button">
                      <Zap aria-hidden="true" className="size-3" />
                      {t('discovery.oneClickDeployButton')}
                    </Button>
                    <Button onClick={() => onPrefillDevice(device)} size="xs" type="button" variant="outline">
                      <Plus aria-hidden="true" className="size-3" />
                      {t('discovery.prefillButton')}
                    </Button>
                  </>
                )}
              </div>
            </div>
          )
        })}
      </div>
    </div>
  )
}

function StandardOnlinePeersList({
  hasSshReadyPeers,
  onPrefillDevice,
  peers,
  t
}: {
  hasSshReadyPeers: boolean
  onPrefillDevice: (device: TailnetDeviceItem) => void
  peers: TailnetDeviceItem[]
  t: TFunction
}) {
  return (
    <div className="space-y-1.5">
      {hasSshReadyPeers && (
        <p className="font-medium text-muted-foreground text-xs">
          {t('discovery.onlineUnlinkedGroupTitle', { count: peers.length })}
        </p>
      )}
      <div className="divide-y rounded-lg border">
        {peers.map((device) => (
          <div
            className="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between"
            key={device.id}
          >
            <div className="flex min-w-0 items-start gap-2.5">
              <span aria-hidden="true" className="mt-1.5 size-2 shrink-0 rounded-full bg-emerald-500" />
              <div className="min-w-0 space-y-0.5">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="truncate font-medium text-sm">{device.hostname || device.name}</span>
                  {device.os && (
                    <Badge className="text-[10px]" variant="secondary">
                      {device.os}
                    </Badge>
                  )}
                  <PeerExpiryBadges device={device} t={t} />
                </div>
                <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 font-mono text-[11px] text-muted-foreground">
                  <span>{device.addresses[0] || '—'}</span>
                  {device.tags.map((tag) => (
                    <span key={tag}>{tag}</span>
                  ))}
                </div>
              </div>
            </div>

            <div className="shrink-0">
              {device.pending_knock_id ? (
                <Badge
                  className="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400"
                  variant="outline"
                >
                  {t('discovery.pendingAboveBadge')}
                </Badge>
              ) : (
                <Button onClick={() => onPrefillDevice(device)} size="xs" type="button" variant="outline">
                  <Plus aria-hidden="true" className="size-3" />
                  {t('discovery.prefillButton')}
                </Button>
              )}
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}

function TailnetPeersContent({
  isAdmin,
  linkedDevices,
  offlineExpanded,
  offlineOrAttention,
  onCloseDialog,
  onOfflineExpandedChange,
  onPrefillDevice,
  onStartSshDeploy,
  onSwitchManual,
  osFilter,
  overviewConfigured,
  overviewLoading,
  search,
  sshDeployEnabled,
  sshReadyPeers,
  standardOnlineUnlinked,
  t
}: {
  isAdmin: boolean
  linkedDevices: TailnetDeviceItem[]
  offlineExpanded: boolean
  offlineOrAttention: TailnetDeviceItem[]
  onCloseDialog: () => void
  onOfflineExpandedChange: (open: boolean) => void
  onPrefillDevice: (device: TailnetDeviceItem) => void
  onStartSshDeploy?: (device: TailnetDeviceItem) => void
  onSwitchManual: () => void
  osFilter: 'all' | 'linux' | 'macos' | 'windows' | 'other'
  overviewConfigured: boolean
  overviewLoading: boolean
  search: string
  sshDeployEnabled: boolean
  sshReadyPeers: TailnetDeviceItem[]
  standardOnlineUnlinked: TailnetDeviceItem[]
  t: TFunction
}) {
  if (overviewLoading) {
    return (
      <div className="space-y-2">
        <Skeleton className="h-12 w-full" />
        <Skeleton className="h-12 w-full" />
        <Skeleton className="h-12 w-full" />
      </div>
    )
  }

  if (!overviewConfigured) {
    return (
      <div className="flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed p-6 text-center">
        <Laptop aria-hidden="true" className="size-8 text-muted-foreground" />
        <p className="font-medium text-sm">{t('discovery.notConnectedTitle')}</p>
        <p className="max-w-sm text-muted-foreground text-xs">{t('discovery.notConnectedDesc')}</p>
        <div className="mt-1 flex flex-wrap items-center justify-center gap-2">
          <Button
            nativeButton={false}
            onClick={onCloseDialog}
            render={<Link to="/settings/tailscale" />}
            size="sm"
            variant="outline"
          >
            <Settings aria-hidden="true" className="size-3.5" />
            {t('discovery.openSettings')}
          </Button>
          <Button onClick={onSwitchManual} size="sm" type="button">
            {t('discovery.switchToManual')}
          </Button>
        </div>
      </div>
    )
  }

  return (
    <div className="space-y-4">
      {sshReadyPeers.length > 0 && (
        <SshReadyPeersList
          isAdmin={isAdmin}
          onCloseDialog={onCloseDialog}
          onPrefillDevice={onPrefillDevice}
          onStartSshDeploy={onStartSshDeploy}
          peers={sshReadyPeers}
          sshDeployEnabled={sshDeployEnabled}
          t={t}
        />
      )}

      {standardOnlineUnlinked.length > 0 && (
        <StandardOnlinePeersList
          hasSshReadyPeers={sshReadyPeers.length > 0}
          onPrefillDevice={onPrefillDevice}
          peers={standardOnlineUnlinked}
          t={t}
        />
      )}

      {standardOnlineUnlinked.length === 0 && sshReadyPeers.length === 0 && (
        <div className="rounded-lg border border-dashed px-4 py-5 text-center text-muted-foreground text-xs">
          {search || osFilter !== 'all' ? t('settings.devices.noFilterMatch') : t('discovery.noUnlinkedOnline')}
        </div>
      )}

      {linkedDevices.length > 0 && (
        <div className="space-y-1.5">
          <p className="font-medium text-muted-foreground text-xs">
            {t('discovery.linkedGroupTitle', { count: linkedDevices.length })}
          </p>
          <div className="divide-y rounded-lg border opacity-75">
            {linkedDevices.map((device) => (
              <div className="flex items-center justify-between gap-2 px-3 py-2 text-xs" key={device.id}>
                <div className="flex min-w-0 items-center gap-2">
                  <span
                    aria-hidden="true"
                    className={cn(
                      'size-2 shrink-0 rounded-full',
                      device.online ? 'bg-emerald-500' : 'bg-muted-foreground/40'
                    )}
                  />
                  <span className="truncate font-medium">{device.hostname || device.name}</span>
                  <span className="hidden truncate font-mono text-muted-foreground sm:inline">
                    {device.addresses[0] || ''}
                  </span>
                </div>
                {device.matched_server_id && (
                  <Link
                    className="inline-flex shrink-0 items-center gap-1 font-medium text-primary hover:underline"
                    onClick={onCloseDialog}
                    params={{ id: device.matched_server_id }}
                    search={{ range: 'realtime' }}
                    to="/servers/$id"
                  >
                    <span>{device.matched_server_name || device.matched_server_id}</span>
                    <ExternalLink aria-hidden="true" className="size-3" />
                  </Link>
                )}
              </div>
            ))}
          </div>
        </div>
      )}

      {offlineOrAttention.length > 0 && (
        <Collapsible onOpenChange={onOfflineExpandedChange} open={offlineExpanded}>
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
              className={cn('size-3.5 transition-transform', offlineExpanded && 'rotate-180')}
            />
            {t('discovery.offlineToggle', { count: offlineOrAttention.length })}
          </CollapsibleTrigger>
          <CollapsibleContent className="mt-2 divide-y rounded-lg border">
            {offlineOrAttention.map((device) => (
              <div className="flex items-center justify-between gap-2 px-3 py-2 text-xs" key={device.id}>
                <div className="flex min-w-0 items-center gap-2">
                  <span aria-hidden="true" className="size-2 shrink-0 rounded-full bg-muted-foreground/40" />
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="truncate font-medium">{device.hostname || device.name}</span>
                      {!device.authorized && (
                        <Badge className="text-[10px]" variant="destructive">
                          {t('settings.devices.unauthorized')}
                        </Badge>
                      )}
                    </div>
                    <p className="font-mono text-[11px] text-muted-foreground">
                      {device.addresses[0] || '—'} · {formatLastSeenShort(device.last_seen, t)}
                    </p>
                  </div>
                </div>
                <Button onClick={() => onPrefillDevice(device)} size="xs" type="button" variant="ghost">
                  <Plus aria-hidden="true" className="size-3" />
                  {t('discovery.prefillButton')}
                </Button>
              </div>
            ))}
          </CollapsibleContent>
        </Collapsible>
      )}
    </div>
  )
}

export function TailscaleDiscoveryTab({
  discoveries,
  discoveriesLoading,
  groups,
  isAdmin = true,
  localStatus,
  onCloseDialog,
  onOpenBareMetal,
  onPrefillDevice,
  onRefresh,
  onStartSshDeploy,
  onSwitchManual,
  overview,
  overviewFetching,
  overviewLoading,
  sshDeployEnabled = false
}: TailscaleDiscoveryTabProps) {
  const { t } = useTranslation('tailscale')
  const queryClient = useQueryClient()

  const [selectedKnockIds, setSelectedKnockIds] = useState<Set<string>>(() => new Set())
  const [batchGroupId, setBatchGroupId] = useState('')
  const [conflictItem, setConflictItem] = useState<TailscaleDiscoveryItem | null>(null)
  const [approvingId, setApprovingId] = useState<string | null>(null)
  const [rejectingId, setRejectingId] = useState<string | null>(null)
  const [search, setSearch] = useState('')
  const [osFilter, setOsFilter] = useState<'all' | 'linux' | 'macos' | 'windows' | 'other'>('all')
  const [offlineExpanded, setOfflineExpanded] = useState(false)

  const items = useMemo(() => (Array.isArray(discoveries?.items) ? discoveries.items : []), [discoveries])
  const nowMs = useTickingNow(items.length > 0)

  const nonConflictItems = useMemo(() => items.filter((item) => !item.conflict_server_id), [items])

  useEffect(() => {
    setSelectedKnockIds((prev) => {
      const validIds = new Set(nonConflictItems.map((item) => item.knock_id))
      const next = new Set<string>()
      for (const id of prev) {
        if (validIds.has(id)) {
          next.add(id)
        }
      }
      return next.size === prev.size ? prev : next
    })
  }, [nonConflictItems])

  const syncAfterMutation = async (remainingDelta?: number) => {
    if (typeof remainingDelta === 'number') {
      useTailscaleDiscoveryStore.getState().setPendingCount(Math.max(0, items.length - remainingDelta))
    }
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }),
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }),
      queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }),
      refreshServerCatalog(queryClient)
    ])
  }

  const approveMutation = useMutation({
    mutationFn: ({ body, knockId }: { body: ApproveTailscaleKnockRequest; knockId: string }) =>
      api.post<ApproveTailscaleKnockResponse>(`/api/tailscale/discoveries/${knockId}/approve`, body),
    onMutate: ({ knockId }) => {
      setApprovingId(knockId)
    },
    onSuccess: async (res) => {
      setConflictItem(null)
      toast.success(
        res.mode === 're_enroll'
          ? t('discovery.reEnrollSuccessToast', { name: res.server_name })
          : t('discovery.approveSuccessToast', { name: res.server_name })
      )
      await syncAfterMutation(1)
    },
    onError: (err: unknown) => {
      toast.error(t('discovery.approveFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    },
    onSettled: () => {
      setApprovingId(null)
    }
  })

  const batchApproveMutation = useMutation({
    mutationFn: (payload: BatchApproveTailscaleKnocksRequest) =>
      api.post<BatchApproveTailscaleKnocksResponse>('/api/tailscale/discoveries/batch-approve', payload),
    onSuccess: async (res) => {
      setSelectedKnockIds(new Set())
      if (res.approved.length > 0) {
        toast.success(t('discovery.batchApproveSuccessToast', { count: res.approved.length }))
      }
      if (res.failed.length > 0) {
        toast.warning(t('discovery.batchApprovePartialWarning', { count: res.failed.length }))
      }
      await syncAfterMutation(res.approved.length)
    },
    onError: (err: unknown) => {
      toast.error(t('discovery.batchApproveFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const rejectMutation = useMutation({
    mutationFn: (knockId: string) =>
      api.post<RejectTailscaleKnockResponse>(`/api/tailscale/discoveries/${knockId}/reject`, {}),
    onMutate: (knockId) => {
      setRejectingId(knockId)
    },
    onSuccess: async () => {
      toast.success(t('discovery.rejectSuccessToast'))
      await syncAfterMutation(1)
    },
    onError: (err: unknown) => {
      toast.error(t('discovery.rejectFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    },
    onSettled: () => {
      setRejectingId(null)
    }
  })

  const copyCommand = async () => {
    try {
      await navigator.clipboard.writeText(UNIVERSAL_TAILSCALE_INSTALL_CMD)
      toast.success(t('copied'))
    } catch {
      toast.error(t('settings.local.copyFailed'))
    }
  }

  const devices = useMemo(() => (Array.isArray(overview?.devices) ? overview.devices : []), [overview])

  const filteredDevices = useMemo(() => {
    const q = search.trim().toLowerCase()
    return devices.filter((device) => {
      if (osFilter !== 'all' && normalizeOsBucket(device.os) !== osFilter) {
        return false
      }
      if (!q) {
        return true
      }
      return (
        device.name.toLowerCase().includes(q) ||
        (device.hostname ?? '').toLowerCase().includes(q) ||
        device.addresses.some((addr) => addr.toLowerCase().includes(q)) ||
        (device.matched_server_name ?? '').toLowerCase().includes(q) ||
        device.tags.some((tag) => tag.toLowerCase().includes(q))
      )
    })
  }, [devices, osFilter, search])

  const onlineUnlinked = useMemo(
    () => filteredDevices.filter((d) => !d.matched_server_id && d.online && d.authorized),
    [filteredDevices]
  )
  const sshReadyPeers = useMemo(() => onlineUnlinked.filter((d) => isSshDeployEligibleDevice(d)), [onlineUnlinked])
  const standardOnlineUnlinked = useMemo(
    () => onlineUnlinked.filter((d) => !isSshDeployEligibleDevice(d)),
    [onlineUnlinked]
  )
  const linkedDevices = useMemo(() => filteredDevices.filter((d) => Boolean(d.matched_server_id)), [filteredDevices])
  const offlineOrAttention = useMemo(
    () => filteredDevices.filter((d) => !(d.matched_server_id || (d.online && d.authorized))),
    [filteredDevices]
  )

  const allSelectableSelected =
    nonConflictItems.length > 0 && nonConflictItems.every((item) => selectedKnockIds.has(item.knock_id))

  const toggleSelectAll = (checked: boolean) => {
    if (checked) {
      setSelectedKnockIds(new Set(nonConflictItems.map((item) => item.knock_id)))
    } else {
      setSelectedKnockIds(new Set())
    }
  }

  const toggleSelectOne = (knockId: string, checked: boolean) => {
    setSelectedKnockIds((prev) => {
      const next = new Set(prev)
      if (checked) {
        next.add(knockId)
      } else {
        next.delete(knockId)
      }
      return next
    })
  }

  const localRunning = Boolean(localStatus?.socket_detected && localStatus.backend_state === 'Running')
  const discoveryEnabled = discoveries?.discovery_enabled ?? localStatus?.discovery_enabled ?? true
  const selectedIdsArray = [...selectedKnockIds]

  return (
    <div className="space-y-5">
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Bell aria-hidden="true" className="size-4 text-amber-600 dark:text-amber-400" />
            <h3 className="font-semibold text-sm">{t('discovery.inboxTitle')}</h3>
            {items.length > 0 && (
              <Badge
                className="border-amber-500/40 bg-amber-500/15 text-amber-800 tabular-nums dark:text-amber-300"
                variant="outline"
              >
                {items.length}
              </Badge>
            )}
          </div>
          <Button disabled={overviewFetching} onClick={onRefresh} size="xs" type="button" variant="ghost">
            <RefreshCw aria-hidden="true" className={cn('size-3.5', overviewFetching && 'animate-spin')} />
            {t('refresh')}
          </Button>
        </div>

        <KnockInboxContent
          allSelectableSelected={allSelectableSelected}
          approvingId={approvingId}
          batchApprovePending={batchApproveMutation.isPending}
          batchGroupId={batchGroupId}
          discoveriesLoading={discoveriesLoading}
          discoveryEnabled={discoveryEnabled}
          groups={groups}
          items={items}
          localRunning={localRunning}
          nonConflictCount={nonConflictItems.length}
          nowMs={nowMs}
          onApprove={(knockId, body) => approveMutation.mutate({ knockId, body })}
          onBatchApprove={() =>
            batchApproveMutation.mutate({
              knock_ids: selectedIdsArray,
              group_id: batchGroupId || undefined
            })
          }
          onBatchGroupIdChange={setBatchGroupId}
          onCloseDialog={onCloseDialog}
          onOpenConflict={setConflictItem}
          onReject={(knockId) => rejectMutation.mutate(knockId)}
          onToggleSelectAll={toggleSelectAll}
          onToggleSelectOne={toggleSelectOne}
          rejectingId={rejectingId}
          selectedIdsArray={selectedIdsArray}
          selectedKnockIds={selectedKnockIds}
          t={t}
        />
      </div>

      <div className="space-y-2 rounded-lg border bg-muted/30 p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Terminal aria-hidden="true" className="size-3.5 text-muted-foreground" />
            <span className="font-medium text-xs">{t('discovery.universalCommandTitle')}</span>
          </div>
          <Badge variant="secondary">{t('discovery.universalCommandBadge')}</Badge>
        </div>
        <div className="flex min-w-0 items-start gap-2 rounded-md border bg-background px-2.5 py-2">
          <code className="min-w-0 flex-1 break-all font-mono text-xs">{UNIVERSAL_TAILSCALE_INSTALL_CMD}</code>
          <Button
            aria-label={t('copy')}
            className="shrink-0"
            onClick={copyCommand}
            size="icon-xs"
            type="button"
            variant="outline"
          >
            <Copy aria-hidden="true" className="size-3.5" />
          </Button>
        </div>
        <p className="text-[11px] text-muted-foreground">{t('discovery.universalCommandHint')}</p>
        {isAdmin && onOpenBareMetal && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-2.5">
            <span className="text-muted-foreground text-xs">{t('discovery.bareMetalPrompt')}</span>
            <Button onClick={onOpenBareMetal} size="xs" type="button" variant="outline">
              <Box aria-hidden="true" className="size-3.5" />
              {t('discovery.bareMetalButton')}
            </Button>
          </div>
        )}
      </div>

      <div className="space-y-3">
        <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex items-center gap-2">
            <Laptop aria-hidden="true" className="size-4 text-muted-foreground" />
            <h3 className="font-semibold text-sm">{t('discovery.peersTitle')}</h3>
            {overview?.source === 'localapi' && (
              <Badge
                className="border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                variant="outline"
              >
                {t('settings.sourceLocalApi')}
              </Badge>
            )}
            {overview?.source === 'control_api' && <Badge variant="secondary">{t('settings.sourceControlApi')}</Badge>}
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            {(['all', 'linux', 'macos'] as const).map((bucket) => (
              <Button
                key={bucket}
                onClick={() => setOsFilter(bucket)}
                size="xs"
                type="button"
                variant={osFilter === bucket ? 'secondary' : 'ghost'}
              >
                {t(`discovery.osFilter.${bucket}`)}
              </Button>
            ))}
          </div>
        </div>

        <div className="relative">
          <Search
            aria-hidden="true"
            className="absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
          />
          <Input
            aria-label={t('settings.devices.searchPlaceholder')}
            className="h-8 pl-8 text-xs"
            onChange={(e) => setSearch(e.target.value)}
            placeholder={t('settings.devices.searchPlaceholder')}
            value={search}
          />
        </div>

        <TailnetPeersContent
          isAdmin={isAdmin}
          linkedDevices={linkedDevices}
          offlineExpanded={offlineExpanded}
          offlineOrAttention={offlineOrAttention}
          onCloseDialog={onCloseDialog}
          onOfflineExpandedChange={setOfflineExpanded}
          onPrefillDevice={onPrefillDevice}
          onStartSshDeploy={onStartSshDeploy}
          onSwitchManual={onSwitchManual}
          osFilter={osFilter}
          overviewConfigured={Boolean(overview?.configured)}
          overviewLoading={overviewLoading}
          search={search}
          sshDeployEnabled={sshDeployEnabled}
          sshReadyPeers={sshReadyPeers}
          standardOnlineUnlinked={standardOnlineUnlinked}
          t={t}
        />
      </div>

      <ConflictResolveDialog
        groups={groups}
        isPending={approveMutation.isPending || rejectMutation.isPending}
        item={conflictItem}
        onClose={() => setConflictItem(null)}
        onConfirm={(knockId, body) => approveMutation.mutate({ knockId, body })}
        onReject={(knockId) => rejectMutation.mutate(knockId)}
      />
    </div>
  )
}
