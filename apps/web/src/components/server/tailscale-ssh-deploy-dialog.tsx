import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import type { TFunction } from 'i18next'
import {
  AlertTriangle,
  ArrowLeft,
  CheckCircle2,
  ChevronDown,
  Copy,
  ExternalLink,
  Loader2,
  RotateCcw,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Square,
  Terminal,
  Zap
} from 'lucide-react'
import {
  type Dispatch,
  type FormEvent,
  type RefObject,
  type SetStateAction,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState
} from 'react'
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
import { buttonVariants } from '@/components/ui/button-variants'
import { CollapsibleContent } from '@/components/ui/collapsible-content'
import { Collapsible } from '@/components/ui/collapsible-root'
import { CollapsibleTrigger } from '@/components/ui/collapsible-trigger'
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { ScrollArea } from '@/components/ui/scroll-area'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { subscribeBrowserMessage } from '@/hooks/use-servers-ws'
import { ApiError, api } from '@/lib/api-client'
import type {
  CancelTailscaleSshDeployResponse,
  ServerGroup,
  SshDeployDoneEvent,
  SshDeployLogLine,
  SshDeployStatusEvent,
  StartTailscaleSshDeployRequest,
  StartTailscaleSshDeployResponse,
  TailnetDeviceItem,
  TailscaleSshDeployJobResponse
} from '@/lib/api-schema'
import { refreshServerCatalog } from '@/lib/server-catalog'
import {
  isSshDeployTerminalStatus,
  SSH_USERNAME_RE,
  sanitizeTailscaleTags,
  TAILSCALE_SSH_ACL_EXAMPLE,
  UNIVERSAL_TAILSCALE_INSTALL_CMD
} from '@/lib/tailscale-types'
import { cn } from '@/lib/utils'

const TAG_SPLIT_RE = /[\s,]+/
const QUICK_SSH_USERS = ['root', 'ubuntu', 'debian'] as const
const NON_RETRYABLE_HTTP_STATUSES = new Set([401, 403, 404])

function getHttpErrorStatus(err: unknown): number | null {
  if (err instanceof ApiError) {
    return err.status
  }
  if (err && typeof err === 'object' && 'status' in err && typeof err.status === 'number') {
    return err.status
  }
  return null
}

function isNonRetryableHttpStatus(status: number | null): status is number {
  return status !== null && NON_RETRYABLE_HTTP_STATUSES.has(status)
}

function nonRetryableErrorCodeForStatus(status: number): string {
  switch (status) {
    case 401:
      return 'unauthorized'
    case 403:
      return 'forbidden'
    case 404:
      return 'job_not_found'
    default:
      return 'install_failed'
  }
}

const DEPLOY_STEPS = ['connecting', 'verifying_host_key', 'awaiting_check', 'installing', 'waiting_online'] as const

interface ActiveDeployState {
  checkUrl: string | null
  errorCode: string | null
  errorMessage: string | null
  exitCode: number | null
  finishedAt: string | null
  jobId: string
  lastActiveStep: number
  logs: SshDeployLogLine[]
  sawCheckMode: boolean
  serverId: string | null
  serverName: string
  sshUser: string
  status: string
  targetHostname: string
  targetIp: string
}

function stepIndexForStatus(status: string): number {
  switch (status) {
    case 'pending':
    case 'connecting':
      return 0
    case 'verifying_host_key':
      return 1
    case 'awaiting_check':
      return 2
    case 'installing':
      return 3
    case 'waiting_online':
      return 4
    case 'succeeded':
      return 5
    default:
      return -1
  }
}

function mergeLogs(existing: SshDeployLogLine[], incoming: SshDeployLogLine[]): SshDeployLogLine[] {
  if (incoming.length === 0) {
    return existing
  }
  const bySeq = new Map<number, SshDeployLogLine>()
  for (const line of existing) {
    bySeq.set(line.seq, line)
  }
  for (const line of incoming) {
    bySeq.set(line.seq, line)
  }
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq)
}

function formatLogTime(timestamp: string): string {
  const parsed = Date.parse(timestamp)
  if (Number.isNaN(parsed)) {
    return '--:--:--'
  }
  const d = new Date(parsed)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}:${String(d.getSeconds()).padStart(2, '0')}`
}

function tryParseJson<T>(raw: string): T | null {
  try {
    return JSON.parse(raw) as T
  } catch {
    return null
  }
}

interface SseFrameState {
  dataLines: string[]
  eventId: string
  eventName: string
  finished: boolean
  lastSeq: number
}

function flushSseFrame(
  frame: SseFrameState,
  handlers: {
    onDone: (event: SshDeployDoneEvent) => void
    onLog: (line: SshDeployLogLine) => void
    onStatus: (event: SshDeployStatusEvent) => void
  }
) {
  if (frame.dataLines.length === 0) {
    frame.eventName = 'message'
    frame.eventId = ''
    return
  }
  const rawData = frame.dataLines.join('\n')
  const currentEvent = frame.eventName
  const currentId = frame.eventId
  frame.eventName = 'message'
  frame.eventId = ''
  frame.dataLines = []

  const parsedId = Number.parseInt(currentId, 10)
  if (!Number.isNaN(parsedId) && parsedId > frame.lastSeq) {
    frame.lastSeq = parsedId
  }

  const parsed = tryParseJson<Record<string, unknown>>(rawData)
  if (!parsed) {
    return
  }
  if (typeof parsed.seq === 'number' && parsed.seq > frame.lastSeq) {
    frame.lastSeq = parsed.seq
  }
  if (currentEvent === 'status') {
    handlers.onStatus(parsed as unknown as SshDeployStatusEvent)
  } else if (currentEvent === 'log') {
    handlers.onLog(parsed as unknown as SshDeployLogLine)
  } else if (currentEvent === 'done') {
    frame.finished = true
    handlers.onDone(parsed as unknown as SshDeployDoneEvent)
  }
}

function applySseLine(
  rawLine: string,
  frame: SseFrameState,
  handlers: {
    onDone: (event: SshDeployDoneEvent) => void
    onLog: (line: SshDeployLogLine) => void
    onStatus: (event: SshDeployStatusEvent) => void
  }
) {
  const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine
  if (line === '') {
    flushSseFrame(frame, handlers)
    return
  }
  if (line.startsWith(':')) {
    return
  }
  const colonIndex = line.indexOf(':')
  const field = colonIndex === -1 ? line : line.slice(0, colonIndex)
  let fieldValue = colonIndex === -1 ? '' : line.slice(colonIndex + 1)
  if (fieldValue.startsWith(' ')) {
    fieldValue = fieldValue.slice(1)
  }
  if (field === 'event') {
    frame.eventName = fieldValue || 'message'
  } else if (field === 'data') {
    frame.dataLines.push(fieldValue)
  } else if (field === 'id') {
    frame.eventId = fieldValue
  }
}

async function consumeSshDeploySse({
  jobId,
  onDone,
  onLog,
  onStatus,
  signal,
  sinceSeq
}: {
  jobId: string
  onDone: (event: SshDeployDoneEvent) => void
  onLog: (line: SshDeployLogLine) => void
  onStatus: (event: SshDeployStatusEvent) => void
  signal: AbortSignal
  sinceSeq: number
}): Promise<{ finished: boolean; lastSeq: number }> {
  const query = sinceSeq > 0 ? `?since_seq=${sinceSeq}` : ''
  const headers: Record<string, string> = {
    Accept: 'text/event-stream'
  }
  if (sinceSeq > 0) {
    headers['Last-Event-ID'] = String(sinceSeq)
  }

  const response = await fetch(`/api/tailscale/ssh-deploy/${encodeURIComponent(jobId)}/stream${query}`, {
    method: 'GET',
    credentials: 'include',
    headers,
    signal
  })

  if (!response.ok) {
    const text = await response.text().catch(() => response.statusText)
    const parsed = tryParseJson<{ error?: { code?: string; message?: string } }>(text)
    const code = parsed?.error?.code
    const message =
      typeof parsed?.error?.message === 'string' && parsed.error.message.length > 0
        ? parsed.error.message
        : text || `SSE stream failed with HTTP ${response.status}`
    throw new ApiError(message, response.status, code)
  }

  const body = response.body
  if (!body) {
    throw new Error('SSE stream body is unavailable')
  }

  const reader = body.getReader()
  const decoder = new TextDecoder('utf-8')
  const frame: SseFrameState = {
    eventName: 'message',
    eventId: '',
    dataLines: [],
    lastSeq: sinceSeq,
    finished: false
  }
  const handlers = { onDone, onLog, onStatus }
  let buffer = ''

  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) {
        buffer += decoder.decode()
        break
      }
      buffer += decoder.decode(value, { stream: true })
      let newlineIndex = buffer.indexOf('\n')
      while (newlineIndex !== -1) {
        applySseLine(buffer.slice(0, newlineIndex), frame, handlers)
        buffer = buffer.slice(newlineIndex + 1)
        newlineIndex = buffer.indexOf('\n')
      }
    }
    flushSseFrame(frame, handlers)
  } finally {
    reader.releaseLock()
  }

  return { finished: frame.finished, lastSeq: frame.lastSeq }
}

function getStepIndicatorClass({
  isCancelledStep,
  isCurrent,
  isDone,
  isErrorStep,
  isSkippedCheck,
  step
}: {
  isCancelledStep: boolean
  isCurrent: boolean
  isDone: boolean
  isErrorStep: boolean
  isSkippedCheck: boolean
  step: (typeof DEPLOY_STEPS)[number]
}): string {
  if (isCurrent) {
    return step === 'awaiting_check'
      ? 'border-amber-500/50 bg-amber-500/15 text-amber-800 dark:text-amber-300'
      : 'border-primary/40 bg-primary/10 text-foreground'
  }
  if (isSkippedCheck) {
    return 'border-border bg-muted/40 text-muted-foreground'
  }
  if (isDone) {
    return 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400'
  }
  if (isErrorStep) {
    return 'border-destructive/50 bg-destructive/10 text-destructive'
  }
  if (isCancelledStep) {
    return 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400'
  }
  return 'border-border bg-muted/20 text-muted-foreground'
}

function StepIndicator({
  lastActiveStep,
  sawCheckMode,
  status
}: {
  lastActiveStep: number
  sawCheckMode: boolean
  status: string
}) {
  const { t } = useTranslation('tailscale')
  const currentIdx = stepIndexForStatus(status)
  const isFailed = status === 'failed'
  const isCancelled = status === 'cancelled'
  const isSucceeded = status === 'succeeded'
  const isAborted = isFailed || isCancelled

  const labels: Record<(typeof DEPLOY_STEPS)[number], string> = {
    connecting: t('sshDeploy.steps.connecting'),
    verifying_host_key: t('sshDeploy.steps.verifyingHostKey'),
    awaiting_check: t('sshDeploy.steps.checkMode'),
    installing: t('sshDeploy.steps.installing'),
    waiting_online: t('sshDeploy.steps.waitingOnline')
  }

  return (
    <div className="grid grid-cols-5 gap-1.5">
      {DEPLOY_STEPS.map((step, index) => {
        const isCurrent = !(isAborted || isSucceeded) && currentIdx === index
        const isDone = isSucceeded || (!isAborted && currentIdx > index) || (isAborted && index < lastActiveStep)
        const isErrorStep = isFailed && index === lastActiveStep
        const isCancelledStep = isCancelled && index === lastActiveStep
        const isSkippedCheck = step === 'awaiting_check' && !sawCheckMode && isDone

        return (
          <div
            className={cn(
              'flex items-center justify-center gap-1 rounded-md border px-1.5 py-1.5 text-center font-medium text-[11px] transition-colors',
              getStepIndicatorClass({ isCancelledStep, isCurrent, isDone, isErrorStep, isSkippedCheck, step })
            )}
            key={step}
          >
            {isCurrent && <Loader2 aria-hidden="true" className="size-3 shrink-0 animate-spin" />}
            {isDone && !isSkippedCheck && <CheckCircle2 aria-hidden="true" className="size-3 shrink-0" />}
            {isErrorStep && <AlertTriangle aria-hidden="true" className="size-3 shrink-0" />}
            <span className="truncate">{labels[step]}</span>
          </div>
        )
      })}
    </div>
  )
}

function DeployErrorActionCard({
  errorCode,
  errorMessage,
  exitCode,
  logs,
  onCloseDialog,
  onCopyText,
  onRetry,
  onRetryAsRoot,
  onShowSchemeB,
  showSchemeB
}: {
  errorCode: string | null
  errorMessage: string | null
  exitCode: number | null
  logs: SshDeployLogLine[]
  onCloseDialog: () => void
  onCopyText: (text: string) => void
  onRetry: () => void
  onRetryAsRoot: () => void
  onShowSchemeB: () => void
  showSchemeB: boolean
}) {
  const { t } = useTranslation('tailscale')
  const normalizedCode = errorCode || 'install_failed'
  const isHostKeyMismatch = normalizedCode === 'host_key_mismatch'
  const showAclSnippet = normalizedCode === 'acl_denied'
  const showRootRetry = normalizedCode === 'sudo_required'
  const showSchemeBAction =
    normalizedCode === 'acl_denied' ||
    normalizedCode === 'sudo_required' ||
    normalizedCode === 'install_failed' ||
    normalizedCode === 'timeout' ||
    normalizedCode === 'device_not_ready'

  const titleKey = `sshDeploy.errors.${normalizedCode}.title`
  const guidanceKey = `sshDeploy.errors.${normalizedCode}.guidance`
  const title = t(titleKey, { defaultValue: t('sshDeploy.errors.default.title') })
  const guidance = t(guidanceKey, { defaultValue: t('sshDeploy.errors.default.guidance') })

  const recentErrorLines = useMemo(() => {
    if (normalizedCode !== 'install_failed') {
      return []
    }
    const stderrLines = logs.filter((l) => l.stream === 'stderr' && l.text.trim().length > 0)
    const source = stderrLines.length > 0 ? stderrLines : logs.filter((l) => l.text.trim().length > 0)
    return source.slice(-3)
  }, [logs, normalizedCode])

  return (
    <div
      className={cn(
        'space-y-3 rounded-lg border p-3.5 text-xs',
        isHostKeyMismatch
          ? 'border-destructive/60 bg-destructive/10 text-destructive'
          : 'border-destructive/40 bg-destructive/5 text-destructive'
      )}
      role="alert"
    >
      <div className="flex items-start gap-2.5">
        {isHostKeyMismatch ? (
          <ShieldAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
        ) : (
          <AlertTriangle aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
        )}
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <p className="font-semibold text-sm">{title}</p>
            <Badge className="font-mono text-[10px]" variant="destructive">
              {normalizedCode}
            </Badge>
            {exitCode !== null && (
              <Badge className="font-mono text-[10px]" variant="outline">
                {t('sshDeploy.exitCode', { code: exitCode })}
              </Badge>
            )}
          </div>
          <p className="text-foreground/85 leading-relaxed">{guidance}</p>
          {errorMessage && <p className="break-all font-mono text-[11px] opacity-90">{errorMessage}</p>}
        </div>
      </div>

      {recentErrorLines.length > 0 && (
        <div className="rounded-md border border-destructive/30 bg-zinc-950 p-2.5 font-mono text-[11px] text-red-300">
          {recentErrorLines.map((line) => (
            <div className="break-all" key={line.seq}>
              {line.text}
            </div>
          ))}
        </div>
      )}

      {showAclSnippet && (
        <div className="space-y-1.5 rounded-md border bg-background p-2.5 text-foreground">
          <div className="flex items-center justify-between gap-2">
            <span className="font-medium text-[11px]">{t('sshDeploy.aclSnippetLabel')}</span>
            <Button onClick={() => onCopyText(TAILSCALE_SSH_ACL_EXAMPLE)} size="xs" type="button" variant="outline">
              <Copy aria-hidden="true" className="size-3" />
              {t('settings.sshDeploy.copyAcl')}
            </Button>
          </div>
          <ScrollArea className="w-full rounded bg-zinc-950">
            <pre className="p-2 font-mono text-[11px] text-zinc-100">
              <code>{TAILSCALE_SSH_ACL_EXAMPLE}</code>
            </pre>
          </ScrollArea>
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 pt-0.5">
        {normalizedCode === 'ssh_deploy_disabled' && (
          <Button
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
        {showRootRetry && (
          <Button onClick={onRetryAsRoot} size="xs" type="button">
            <RotateCcw aria-hidden="true" className="size-3" />
            {t('sshDeploy.retryAsRoot')}
          </Button>
        )}
        {!isHostKeyMismatch && normalizedCode !== 'ssh_deploy_disabled' && (
          <Button onClick={onRetry} size="xs" type="button" variant="outline">
            <RotateCcw aria-hidden="true" className="size-3" />
            {t('sshDeploy.retry')}
          </Button>
        )}
        {showSchemeBAction && (
          <Button onClick={onShowSchemeB} size="xs" type="button" variant={showSchemeB ? 'secondary' : 'outline'}>
            <Terminal aria-hidden="true" className="size-3" />
            {t('sshDeploy.fallbackToSchemeB')}
          </Button>
        )}
      </div>

      {showSchemeB && (
        <div className="space-y-2 rounded-md border bg-background p-3 text-foreground">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="font-medium text-xs">{t('discovery.universalCommandTitle')}</span>
            <Badge variant="secondary">{t('discovery.universalCommandBadge')}</Badge>
          </div>
          <div className="flex min-w-0 items-start gap-2 rounded-md border bg-muted/40 px-2.5 py-2">
            <code className="min-w-0 flex-1 break-all font-mono text-xs">{UNIVERSAL_TAILSCALE_INSTALL_CMD}</code>
            <Button
              aria-label={t('copy')}
              className="shrink-0"
              onClick={() => onCopyText(UNIVERSAL_TAILSCALE_INSTALL_CMD)}
              size="icon-xs"
              type="button"
              variant="outline"
            >
              <Copy aria-hidden="true" className="size-3.5" />
            </Button>
          </div>
          <p className="text-[11px] text-muted-foreground">{t('sshDeploy.schemeBFallbackHint')}</p>
        </div>
      )}
    </div>
  )
}

function mergeStatusIntoJob(
  prev: ActiveDeployState | null,
  activeJobId: string,
  ev: SshDeployStatusEvent
): ActiveDeployState | null {
  if (!prev || prev.jobId !== activeJobId) {
    return prev
  }
  const nextStep = stepIndexForStatus(ev.status)
  return {
    ...prev,
    status: ev.status,
    serverId: ev.server_id ?? prev.serverId,
    checkUrl: ev.check_url,
    errorCode: ev.error_code ?? prev.errorCode,
    errorMessage: ev.error_message ?? prev.errorMessage,
    exitCode: ev.exit_code ?? prev.exitCode,
    sawCheckMode: prev.sawCheckMode || ev.status === 'awaiting_check' || Boolean(ev.check_url),
    lastActiveStep:
      nextStep >= 0 ? Math.max(prev.lastActiveStep, Math.min(nextStep, DEPLOY_STEPS.length - 1)) : prev.lastActiveStep
  }
}

function mergeDoneIntoJob(
  prev: ActiveDeployState | null,
  activeJobId: string,
  ev: SshDeployDoneEvent
): ActiveDeployState | null {
  if (!prev || prev.jobId !== activeJobId) {
    return prev
  }
  return {
    ...prev,
    status: ev.status,
    serverId: ev.server_id ?? prev.serverId,
    checkUrl: null,
    errorCode: ev.error_code ?? prev.errorCode,
    errorMessage: ev.error_message ?? prev.errorMessage,
    exitCode: ev.exit_code ?? prev.exitCode,
    finishedAt: ev.finished_at
  }
}

function waitAbortable(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, ms)
    signal.addEventListener(
      'abort',
      () => {
        clearTimeout(timer)
        resolve()
      },
      { once: true }
    )
  })
}

function useSshDeployStream({
  activeJobId,
  applyJobSnapshot,
  lastSeqRef,
  setActiveJob,
  setStreamWarning,
  t,
  terminalRef
}: {
  activeJobId: string | null
  applyJobSnapshot: (snapshot: TailscaleSshDeployJobResponse) => void
  lastSeqRef: RefObject<number>
  setActiveJob: Dispatch<SetStateAction<ActiveDeployState | null>>
  setStreamWarning: (warning: string | null) => void
  t: TFunction
  terminalRef: RefObject<boolean>
}) {
  useEffect(() => {
    if (!activeJobId) {
      return
    }
    const controller = new AbortController()
    let active = true
    let retryDelayMs = 1500

    const shouldStop = () => !active || controller.signal.aborted || terminalRef.current

    const failNonRetryable = (status: number, err: unknown) => {
      terminalRef.current = true
      setStreamWarning(null)
      const errorMessage = err instanceof Error && err.message ? err.message : `HTTP ${status}`
      const errorCode = nonRetryableErrorCodeForStatus(status)
      setActiveJob((prev) => {
        if (!prev || prev.jobId !== activeJobId) {
          return prev
        }
        return {
          ...prev,
          status: 'failed',
          checkUrl: null,
          errorCode,
          errorMessage,
          finishedAt: new Date().toISOString()
        }
      })
    }

    const pollSnapshot = async (): Promise<boolean> => {
      try {
        const snapshot = await api.get<TailscaleSshDeployJobResponse>(
          `/api/tailscale/ssh-deploy/${encodeURIComponent(activeJobId)}`,
          { signal: controller.signal }
        )
        applyJobSnapshot(snapshot)
        if (isSshDeployTerminalStatus(snapshot.status)) {
          setStreamWarning(null)
          return true
        }
      } catch (err) {
        if (!active || controller.signal.aborted) {
          return true
        }
        const httpStatus = getHttpErrorStatus(err)
        if (isNonRetryableHttpStatus(httpStatus)) {
          failNonRetryable(httpStatus, err)
          return true
        }
      }
      return false
    }

    const connectStreamOnce = async (): Promise<'done' | 'retry' | 'reset_retry'> => {
      try {
        setStreamWarning(null)
        const result = await consumeSshDeploySse({
          jobId: activeJobId,
          sinceSeq: lastSeqRef.current,
          signal: controller.signal,
          onStatus: (ev) => {
            lastSeqRef.current = Math.max(lastSeqRef.current, ev.seq)
            if (isSshDeployTerminalStatus(ev.status)) {
              terminalRef.current = true
            }
            setActiveJob((prev) => mergeStatusIntoJob(prev, activeJobId, ev))
          },
          onLog: (line) => {
            lastSeqRef.current = Math.max(lastSeqRef.current, line.seq)
            setActiveJob((prev) =>
              prev && prev.jobId === activeJobId ? { ...prev, logs: mergeLogs(prev.logs, [line]) } : prev
            )
          },
          onDone: (ev) => {
            lastSeqRef.current = Math.max(lastSeqRef.current, ev.seq)
            terminalRef.current = true
            setActiveJob((prev) => mergeDoneIntoJob(prev, activeJobId, ev))
          }
        })
        lastSeqRef.current = Math.max(lastSeqRef.current, result.lastSeq)
        return result.finished || shouldStop() ? 'done' : 'reset_retry'
      } catch (err) {
        if (shouldStop()) {
          return 'done'
        }
        const httpStatus = getHttpErrorStatus(err)
        if (isNonRetryableHttpStatus(httpStatus)) {
          failNonRetryable(httpStatus, err)
          return 'done'
        }
        setStreamWarning(t('sshDeploy.reconnectingHint'))
        return 'retry'
      }
    }

    const runStream = async () => {
      while (!shouldStop()) {
        const outcome = await connectStreamOnce()
        if (outcome === 'done') {
          break
        }
        if (outcome === 'reset_retry') {
          retryDelayMs = 1500
        }
        if (shouldStop() || (await pollSnapshot())) {
          break
        }
        await waitAbortable(retryDelayMs, controller.signal)
        retryDelayMs = Math.min(retryDelayMs * 2, 5000)
      }
    }

    runStream().catch(() => undefined)
    return () => {
      active = false
      controller.abort()
    }
  }, [activeJobId, applyJobSnapshot, lastSeqRef, setActiveJob, setStreamWarning, t, terminalRef])
}

function SshDeployConfigForm({
  capabilitySelection,
  capsOpen,
  groupId,
  groups,
  initialName,
  onCapsOpenChange,
  onGroupIdChange,
  onRemarkChange,
  onResetCaps,
  onSelectAllCaps,
  onSelectNoCaps,
  onServerNameChange,
  onSshUserChange,
  onSubmit,
  onTagsInputChange,
  onToggleCap,
  remark,
  selectedCaps,
  serverName,
  sshUser,
  sshUserValid,
  t,
  tServers,
  tagsInput,
  trimmedSshUser
}: {
  capabilitySelection: ReturnType<typeof resolveAgentCapabilitySelection>
  capsOpen: boolean
  groupId: string
  groups: ServerGroup[] | undefined
  initialName: string
  onCapsOpenChange: (open: boolean) => void
  onGroupIdChange: (value: string) => void
  onRemarkChange: (value: string) => void
  onResetCaps: () => void
  onSelectAllCaps: () => void
  onSelectNoCaps: () => void
  onServerNameChange: (value: string) => void
  onSshUserChange: (value: string) => void
  onSubmit: (e: FormEvent) => void
  onTagsInputChange: (value: string) => void
  onToggleCap: (key: string) => void
  remark: string
  selectedCaps: Set<string>
  serverName: string
  sshUser: string
  sshUserValid: boolean
  t: TFunction
  tServers: TFunction
  tagsInput: string
  trimmedSshUser: string
}) {
  return (
    <form className="space-y-4" id="tailscale-ssh-deploy-form" onSubmit={onSubmit}>
      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-1.5">
          <label className="font-medium text-xs" htmlFor="ssh-deploy-user">
            {t('sshDeploy.sshUserLabel')}
          </label>
          <Input
            aria-invalid={trimmedSshUser.length > 0 && !sshUserValid}
            autoComplete="off"
            className="font-mono text-xs"
            id="ssh-deploy-user"
            onChange={(e) => onSshUserChange(e.target.value)}
            placeholder="root"
            required
            value={sshUser}
          />
          <div className="flex flex-wrap items-center gap-1">
            {QUICK_SSH_USERS.map((preset) => (
              <button
                className={cn(
                  'rounded border px-1.5 py-0.5 font-mono text-[10px] transition-colors',
                  trimmedSshUser === preset
                    ? 'border-primary/40 bg-primary/10 text-foreground'
                    : 'border-border bg-muted/40 text-muted-foreground hover:text-foreground'
                )}
                key={preset}
                onClick={() => onSshUserChange(preset)}
                type="button"
              >
                {preset}
              </button>
            ))}
          </div>
          <p className="text-[11px] text-muted-foreground">
            {trimmedSshUser.length > 0 && !sshUserValid
              ? t('settings.sshDeploy.invalidUserError')
              : t('sshDeploy.sshUserHint')}
          </p>
        </div>

        <div className="space-y-1.5">
          <label className="font-medium text-xs" htmlFor="ssh-deploy-name">
            {t('sshDeploy.serverNameLabel')}
          </label>
          <Input
            autoComplete="off"
            id="ssh-deploy-name"
            onChange={(e) => onServerNameChange(e.target.value)}
            placeholder={initialName}
            required
            value={serverName}
          />
          <p className="text-[11px] text-muted-foreground">{t('sshDeploy.serverNameHint')}</p>
        </div>
      </div>

      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-1.5">
          <label className="font-medium text-xs" htmlFor="ssh-deploy-group">
            {t('discovery.customGroupLabel')}
          </label>
          <Select
            items={[
              { value: '__none__', label: t('discovery.noGroup') },
              ...(groups?.map((group) => ({ value: group.id, label: group.name })) ?? [])
            ]}
            onValueChange={(value) => onGroupIdChange(!value || value === '__none__' ? '' : value)}
            value={groupId || '__none__'}
          >
            <SelectTrigger className="w-full" id="ssh-deploy-group">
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
          <label className="font-medium text-xs" htmlFor="ssh-deploy-tags">
            {t('discovery.customTagsLabel')}
          </label>
          <Input
            autoComplete="off"
            id="ssh-deploy-tags"
            onChange={(e) => onTagsInputChange(e.target.value)}
            placeholder="prod, edge"
            value={tagsInput}
          />
        </div>
      </div>

      <div className="space-y-1.5">
        <label className="font-medium text-xs" htmlFor="ssh-deploy-remark">
          {t('discovery.customRemarkLabel')}
        </label>
        <Input
          autoComplete="off"
          id="ssh-deploy-remark"
          onChange={(e) => onRemarkChange(e.target.value)}
          placeholder={t('sshDeploy.remarkPlaceholder')}
          value={remark}
        />
      </div>

      <Collapsible onOpenChange={onCapsOpenChange} open={capsOpen}>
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
          {!capabilitySelection.isDefault && (
            <Badge className="ml-1 text-[10px]" variant="secondary">
              {t('sshDeploy.capabilitiesCustomCount', { count: capabilitySelection.keys.length })}
            </Badge>
          )}
        </CollapsibleTrigger>
        <CollapsibleContent className="mt-2.5">
          <AgentCapabilityPicker
            hintKey="add_server.caps_hint"
            idPrefix="ssh-deploy-cap"
            labelKey="add_server.caps_label"
            onReset={onResetCaps}
            onSelectAll={onSelectAllCaps}
            onSelectNone={onSelectNoCaps}
            onToggle={onToggleCap}
            selected={selectedCaps}
            t={tServers}
          />
        </CollapsibleContent>
      </Collapsible>

      <p className="text-[11px] text-muted-foreground">{t('sshDeploy.adrNote')}</p>
    </form>
  )
}

function SshDeployProgressView({
  activeJob,
  isTerminal,
  onClose,
  onCopyText,
  onResetToConfig,
  onRetryAsRoot,
  onToggleSchemeB,
  scrollAreaRef,
  showSchemeB,
  streamWarning,
  t
}: {
  activeJob: ActiveDeployState
  isTerminal: boolean
  onClose: () => void
  onCopyText: (value: string) => void
  onResetToConfig: () => void
  onRetryAsRoot: () => void
  onToggleSchemeB: () => void
  scrollAreaRef: RefObject<HTMLDivElement | null>
  showSchemeB: boolean
  streamWarning: string | null
  t: TFunction
}) {
  return (
    <div className="space-y-3.5">
      <StepIndicator
        lastActiveStep={activeJob.lastActiveStep}
        sawCheckMode={activeJob.sawCheckMode}
        status={activeJob.status}
      />

      {activeJob.status === 'awaiting_check' && activeJob.checkUrl && (
        <div className="space-y-2.5 rounded-lg border border-amber-500/50 bg-amber-500/10 p-3.5 text-amber-900 text-xs dark:text-amber-200">
          <div className="flex flex-col gap-2.5 sm:flex-row sm:items-center sm:justify-between">
            <div className="flex items-start gap-2.5">
              <ShieldCheck aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-amber-600 dark:text-amber-400" />
              <div className="space-y-0.5">
                <p className="font-semibold text-sm">{t('sshDeploy.checkModeTitle')}</p>
                <p className="opacity-90">{t('sshDeploy.checkModeDesc')}</p>
              </div>
            </div>
            <div className="flex shrink-0 flex-wrap items-center gap-1.5">
              <a
                className={buttonVariants({ size: 'xs' })}
                href={activeJob.checkUrl}
                rel="noopener noreferrer"
                target="_blank"
              >
                <ExternalLink aria-hidden="true" className="size-3" />
                {t('sshDeploy.openCheckUrl')}
              </a>
              <Button onClick={() => onCopyText(activeJob.checkUrl || '')} size="xs" type="button" variant="outline">
                <Copy aria-hidden="true" className="size-3" />
                {t('copy')}
              </Button>
            </div>
          </div>
          <p className="truncate font-mono text-[11px] opacity-80">{activeJob.checkUrl}</p>
        </div>
      )}

      <div className="overflow-hidden rounded-lg border border-zinc-800 bg-zinc-950 text-zinc-100">
        <div className="flex items-center justify-between gap-2 border-zinc-800 border-b bg-zinc-900/80 px-3 py-2 text-xs">
          <div className="flex min-w-0 items-center gap-2">
            <Terminal aria-hidden="true" className="size-3.5 shrink-0 text-zinc-400" />
            <span className="truncate font-mono text-zinc-200">
              {activeJob.sshUser}@{activeJob.targetIp}:22
            </span>
            <Badge
              className={cn(
                'font-mono text-[10px]',
                activeJob.status === 'succeeded' && 'border-emerald-500/40 bg-emerald-500/15 text-emerald-300',
                activeJob.status === 'failed' && 'border-red-500/40 bg-red-500/15 text-red-300',
                activeJob.status === 'awaiting_check' && 'border-amber-500/40 bg-amber-500/15 text-amber-300',
                activeJob.status === 'cancelled' && 'border-zinc-600 bg-zinc-800 text-zinc-300',
                !isTerminal &&
                  activeJob.status !== 'awaiting_check' &&
                  'border-blue-500/40 bg-blue-500/15 text-blue-300'
              )}
              variant="outline"
            >
              {t(`sshDeploy.statuses.${activeJob.status}`, { defaultValue: activeJob.status })}
            </Badge>
          </div>
          <Button
            className="h-6 border-zinc-700 bg-zinc-900 px-2 text-[11px] text-zinc-200 hover:bg-zinc-800 hover:text-white"
            disabled={activeJob.logs.length === 0}
            onClick={() =>
              onCopyText(activeJob.logs.map((l) => `[${formatLogTime(l.timestamp)}] ${l.text}`).join('\n'))
            }
            size="xs"
            type="button"
            variant="outline"
          >
            <Copy aria-hidden="true" className="size-3" />
            {t('sshDeploy.copyLogs')}
          </Button>
        </div>

        <div ref={scrollAreaRef}>
          <ScrollArea className="h-64 w-full" contentClassName="p-3 font-mono text-xs leading-relaxed">
            {activeJob.logs.length === 0 ? (
              <div className="flex items-center gap-2 text-zinc-400">
                <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
                <span>{t('sshDeploy.terminalInitializing')}</span>
              </div>
            ) : (
              <div className="space-y-0.5">
                {activeJob.logs.map((line) => (
                  <div className="flex items-start gap-2 break-all" key={line.seq}>
                    <span className="shrink-0 select-none text-zinc-500 tabular-nums">
                      {formatLogTime(line.timestamp)}
                    </span>
                    <span
                      className={cn(
                        'min-w-0 flex-1 whitespace-pre-wrap',
                        line.stream === 'stderr' && 'text-amber-300',
                        line.stream === 'system' && 'text-sky-300',
                        line.stream !== 'stderr' && line.stream !== 'system' && 'text-zinc-100'
                      )}
                    >
                      {line.text}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </ScrollArea>
        </div>
      </div>

      {streamWarning && !isTerminal && (
        <div className="flex items-center gap-2 text-muted-foreground text-xs">
          <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
          <span>{streamWarning}</span>
        </div>
      )}

      {activeJob.status === 'succeeded' && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-3.5 py-2.5 text-emerald-700 text-xs dark:text-emerald-300">
          <div className="flex items-center gap-2 font-medium">
            <CheckCircle2 aria-hidden="true" className="size-4 shrink-0" />
            <span>{t('sshDeploy.succeededBanner', { name: activeJob.serverName })}</span>
          </div>
          {activeJob.serverId && (
            <Button
              nativeButton={false}
              onClick={onClose}
              render={<Link params={{ id: activeJob.serverId }} search={{ range: 'realtime' }} to="/servers/$id" />}
              size="xs"
              variant="outline"
            >
              {t('sshDeploy.viewServer')}
              <ExternalLink aria-hidden="true" className="size-3" />
            </Button>
          )}
        </div>
      )}

      {activeJob.status === 'cancelled' && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-amber-800 text-xs dark:text-amber-300">
          <span>{t('sshDeploy.cancelledBanner')}</span>
          <Button onClick={onResetToConfig} size="xs" type="button" variant="outline">
            <RotateCcw aria-hidden="true" className="size-3" />
            {t('sshDeploy.configureAgain')}
          </Button>
        </div>
      )}

      {activeJob.status === 'failed' && (
        <DeployErrorActionCard
          errorCode={activeJob.errorCode}
          errorMessage={activeJob.errorMessage}
          exitCode={activeJob.exitCode}
          logs={activeJob.logs}
          onCloseDialog={onClose}
          onCopyText={onCopyText}
          onRetry={onResetToConfig}
          onRetryAsRoot={onRetryAsRoot}
          onShowSchemeB={onToggleSchemeB}
          showSchemeB={showSchemeB}
        />
      )}
    </div>
  )
}

function SshDeployFooterActions({
  activeJob,
  cancelPending,
  isTerminal,
  onBack,
  onCancel,
  onClose,
  serverName,
  sshUserValid,
  startPending,
  t,
  tServers
}: {
  activeJob: ActiveDeployState | null
  cancelPending: boolean
  isTerminal: boolean
  onBack?: () => void
  onCancel: (jobId: string) => void
  onClose: () => void
  serverName: string
  sshUserValid: boolean
  startPending: boolean
  t: TFunction
  tServers: TFunction
}) {
  if (!activeJob) {
    return (
      <>
        <Button onClick={onBack ?? onClose} type="button" variant="outline">
          {onBack ? t('sshDeploy.backToDiscovery') : tServers('common:cancel')}
        </Button>
        <Button
          disabled={startPending || !(sshUserValid && serverName.trim())}
          form="tailscale-ssh-deploy-form"
          type="submit"
        >
          {startPending ? (
            <Loader2 aria-hidden="true" className="size-4 animate-spin" />
          ) : (
            <Zap aria-hidden="true" className="size-4" />
          )}
          {startPending ? t('sshDeploy.starting') : t('sshDeploy.startDeploy')}
        </Button>
      </>
    )
  }

  if (!isTerminal) {
    return (
      <>
        <Button disabled={cancelPending} onClick={() => onCancel(activeJob.jobId)} type="button" variant="destructive">
          {cancelPending ? (
            <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
          ) : (
            <Square aria-hidden="true" className="size-3.5" />
          )}
          {cancelPending ? t('sshDeploy.cancelling') : t('sshDeploy.cancelDeploy')}
        </Button>
        <Button onClick={onClose} type="button" variant="outline">
          {t('sshDeploy.closeInBackground')}
        </Button>
      </>
    )
  }

  return (
    <>
      <div>
        {onBack && (
          <Button onClick={onBack} type="button" variant="outline">
            <ArrowLeft aria-hidden="true" className="size-3.5" />
            {t('sshDeploy.backToDiscovery')}
          </Button>
        )}
      </div>
      <Button onClick={onClose} type="button">
        {tServers('add_server.done')}
      </Button>
    </>
  )
}

export interface TailscaleSshDeployPanelProps {
  defaultSshUser?: string
  device: TailnetDeviceItem
  groups?: ServerGroup[]
  onBack?: () => void
  onClose: () => void
  onDeployed?: (serverId: string | null) => void
}

export function TailscaleSshDeployPanel({
  defaultSshUser = 'root',
  device,
  groups: providedGroups,
  onBack,
  onClose,
  onDeployed
}: TailscaleSshDeployPanelProps) {
  const { t } = useTranslation('tailscale')
  const { t: tServers } = useTranslation(['servers', 'common'])
  const queryClient = useQueryClient()

  const { data: fetchedGroups } = useQuery<ServerGroup[]>({
    queryKey: ['server-groups'],
    queryFn: () => api.get<ServerGroup[]>('/api/server-groups'),
    staleTime: 60_000,
    enabled: !providedGroups
  })
  const groups = providedGroups ?? fetchedGroups

  const initialName = device.hostname || device.name
  const initialTags = useMemo(() => sanitizeTailscaleTags(device.tags).join(', '), [device.tags])

  const [sshUser, setSshUser] = useState(defaultSshUser || 'root')
  const [serverName, setServerName] = useState(initialName)
  const [groupId, setGroupId] = useState('')
  const [tagsInput, setTagsInput] = useState(initialTags)
  const [remark, setRemark] = useState('')
  const [selectedCaps, setSelectedCaps] = useState<Set<string>>(() => new Set(DEFAULT_AGENT_CAPABILITY_KEYS))
  const [capsOpen, setCapsOpen] = useState(false)
  const [activeJob, setActiveJob] = useState<ActiveDeployState | null>(null)
  const [streamWarning, setStreamWarning] = useState<string | null>(null)
  const [showSchemeB, setShowSchemeB] = useState(false)

  const scrollAreaRef = useRef<HTMLDivElement | null>(null)
  const lastSeqRef = useRef(0)
  const terminalRef = useRef(false)
  const completedNotifiedRef = useRef<string | null>(null)
  const prevDeviceIdRef = useRef(device.id)
  const sshUserDirtyRef = useRef(false)
  const latestDeviceRef = useRef(device)
  latestDeviceRef.current = device
  const latestDefaultSshUserRef = useRef(defaultSshUser)
  latestDefaultSshUserRef.current = defaultSshUser

  useEffect(() => {
    if (prevDeviceIdRef.current === device.id) {
      return
    }
    prevDeviceIdRef.current = device.id
    sshUserDirtyRef.current = false
    const currentDevice = latestDeviceRef.current
    setSshUser(latestDefaultSshUserRef.current || 'root')
    setServerName(currentDevice.hostname || currentDevice.name)
    setGroupId('')
    setTagsInput(sanitizeTailscaleTags(currentDevice.tags).join(', '))
    setRemark('')
    setSelectedCaps(new Set(DEFAULT_AGENT_CAPABILITY_KEYS))
    setActiveJob(null)
    setStreamWarning(null)
    setShowSchemeB(false)
    lastSeqRef.current = 0
    terminalRef.current = false
    completedNotifiedRef.current = null
  }, [device.id])

  useEffect(() => {
    if (!(activeJob || sshUserDirtyRef.current)) {
      setSshUser(defaultSshUser || 'root')
    }
  }, [activeJob, defaultSshUser])

  const syncCatalogAfterSuccess = useCallback(
    async (serverId: string | null, hostname: string) => {
      if (completedNotifiedRef.current === activeJob?.jobId) {
        return
      }
      if (activeJob?.jobId) {
        completedNotifiedRef.current = activeJob.jobId
      }
      toast.success(t('sshDeploy.successToast', { name: hostname }))
      onDeployed?.(serverId)
      await Promise.allSettled([
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'overview'] }),
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'local-status'] }),
        queryClient.invalidateQueries({ queryKey: ['tailscale', 'discoveries'] }),
        refreshServerCatalog(queryClient)
      ])
    },
    [activeJob?.jobId, onDeployed, queryClient, t]
  )

  const applyJobSnapshot = useCallback((snapshot: TailscaleSshDeployJobResponse) => {
    const isTerminal = isSshDeployTerminalStatus(snapshot.status)
    terminalRef.current = isTerminal
    for (const line of snapshot.logs) {
      if (line.seq > lastSeqRef.current) {
        lastSeqRef.current = line.seq
      }
    }
    setActiveJob((prev) => {
      const nextStep = stepIndexForStatus(snapshot.status)
      const prevLastStep = prev?.lastActiveStep ?? 0
      return {
        jobId: snapshot.job_id,
        serverId: snapshot.server_id,
        serverName: snapshot.server_name,
        targetHostname: snapshot.target_hostname,
        targetIp: snapshot.target_ip,
        sshUser: snapshot.ssh_user,
        status: snapshot.status,
        checkUrl: snapshot.check_url,
        errorCode: snapshot.error_code,
        errorMessage: snapshot.error_message,
        exitCode: snapshot.exit_code,
        finishedAt: snapshot.finished_at,
        sawCheckMode: Boolean(prev?.sawCheckMode || snapshot.status === 'awaiting_check' || snapshot.check_url),
        lastActiveStep:
          nextStep >= 0 ? Math.max(prevLastStep, Math.min(nextStep, DEPLOY_STEPS.length - 1)) : prevLastStep,
        logs: mergeLogs(prev?.logs ?? [], snapshot.logs)
      }
    })
  }, [])

  const activeJobId = activeJob?.jobId ?? null
  const activeStatus = activeJob?.status ?? ''
  const activeServerId = activeJob?.serverId ?? null
  const activeHostname = activeJob?.targetHostname ?? initialName
  const isTerminal = activeJob ? isSshDeployTerminalStatus(activeJob.status) : false

  useEffect(() => {
    if (activeStatus === 'succeeded' && activeJobId) {
      syncCatalogAfterSuccess(activeServerId, activeHostname).catch(() => undefined)
    }
  }, [activeHostname, activeJobId, activeServerId, activeStatus, syncCatalogAfterSuccess])

  useEffect(() => {
    if (!activeServerId || activeStatus !== 'waiting_online') {
      return
    }
    const unsubOnline = subscribeBrowserMessage('server_online', (msg) => {
      if (msg.server_id === activeServerId) {
        api
          .get<TailscaleSshDeployJobResponse>(`/api/tailscale/ssh-deploy/${encodeURIComponent(activeJobId || '')}`)
          .then(applyJobSnapshot)
          .catch(() => undefined)
      }
    })
    return () => unsubOnline()
  }, [activeJobId, activeServerId, activeStatus, applyJobSnapshot])

  useSshDeployStream({
    activeJobId,
    applyJobSnapshot,
    lastSeqRef,
    setActiveJob,
    setStreamWarning,
    t,
    terminalRef
  })

  const logCount = activeJob?.logs.length ?? 0
  useEffect(() => {
    if (logCount === 0) {
      return
    }
    const viewport = scrollAreaRef.current?.querySelector('[data-slot="scroll-area-viewport"]')
    if (viewport instanceof HTMLElement) {
      viewport.scrollTop = viewport.scrollHeight
    }
  }, [logCount])

  const startMutation = useMutation({
    mutationFn: (payload: StartTailscaleSshDeployRequest) =>
      api.post<StartTailscaleSshDeployResponse>('/api/tailscale/ssh-deploy', payload),
    onSuccess: (res) => {
      lastSeqRef.current = 0
      terminalRef.current = isSshDeployTerminalStatus(res.status)
      completedNotifiedRef.current = null
      setShowSchemeB(false)
      setStreamWarning(null)
      setActiveJob({
        jobId: res.job_id,
        serverId: res.server_id,
        serverName: serverName.trim() || res.target_hostname,
        targetHostname: res.target_hostname,
        targetIp: res.target_ip,
        sshUser: res.ssh_user,
        status: res.status,
        checkUrl: null,
        errorCode: null,
        errorMessage: null,
        exitCode: null,
        finishedAt: null,
        sawCheckMode: false,
        lastActiveStep: 0,
        logs: []
      })
    },
    onError: (err: unknown) => {
      toast.error(t('sshDeploy.startFailedToast'), {
        description: err instanceof Error ? err.message : undefined
      })
    }
  })

  const cancelMutation = useMutation({
    mutationFn: (jobId: string) =>
      api.post<CancelTailscaleSshDeployResponse>(`/api/tailscale/ssh-deploy/${encodeURIComponent(jobId)}/cancel`, {}),
    onSuccess: (res) => {
      if (res.cancelled || isSshDeployTerminalStatus(res.status)) {
        terminalRef.current = true
        setActiveJob((prev) =>
          prev
            ? {
                ...prev,
                status: res.status,
                checkUrl: null
              }
            : prev
        )
        toast.info(t('sshDeploy.cancelledToast'))
      }
    },
    onError: (err: unknown) => {
      toast.error(t('sshDeploy.cancelFailedToast'), {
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

  const trimmedSshUser = sshUser.trim()
  const sshUserValid = SSH_USERNAME_RE.test(trimmedSshUser)
  const capabilitySelection = resolveAgentCapabilitySelection(selectedCaps)

  const launchDeploy = (overrideUser?: string) => {
    const userToUse = (overrideUser ?? trimmedSshUser).trim()
    if (!SSH_USERNAME_RE.test(userToUse)) {
      toast.error(t('settings.sshDeploy.invalidUserError'))
      return
    }
    const parsedTags = sanitizeTailscaleTags(
      tagsInput
        .split(TAG_SPLIT_RE)
        .map((tag) => tag.trim())
        .filter(Boolean)
    )
    const payload: StartTailscaleSshDeployRequest = {
      device_id: device.stable_id || device.id,
      ssh_user: userToUse,
      name: serverName.trim() || undefined,
      group_id: groupId || undefined,
      tags: parsedTags.length > 0 ? parsedTags : undefined,
      remark: remark.trim() || undefined,
      capabilities:
        !capabilitySelection.isDefault && capabilitySelection.keys.length > 0 ? capabilitySelection.keys : undefined
    }
    startMutation.mutate(payload)
  }

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault()
    launchDeploy()
  }

  const handleResetToConfig = () => {
    terminalRef.current = true
    setActiveJob(null)
    setShowSchemeB(false)
    setStreamWarning(null)
  }

  const handleRetryAsRoot = () => {
    sshUserDirtyRef.current = true
    setSshUser('root')
    launchDeploy('root')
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

  const primaryIp = device.addresses[0] || '—'
  const hostKeysCount = device.ssh_host_keys_count ?? 0

  return (
    <>
      <DialogBody className="space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-muted/30 px-3.5 py-2.5">
          <div className="min-w-0 space-y-0.5">
            <div className="flex flex-wrap items-center gap-1.5">
              <Zap aria-hidden="true" className="size-3.5 shrink-0 text-blue-600 dark:text-blue-400" />
              <span className="truncate font-semibold text-sm">{device.hostname || device.name}</span>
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
                  : t('sshDeploy.hostKeysVerified')}
              </Badge>
            </div>
            <p className="font-mono text-muted-foreground text-xs">
              {primaryIp}:22{device.name && device.name !== device.hostname ? ` · ${device.name}` : ''}
            </p>
          </div>
          {onBack && !activeJob && (
            <Button onClick={onBack} size="xs" type="button" variant="ghost">
              <ArrowLeft aria-hidden="true" className="size-3" />
              {t('sshDeploy.backToDiscovery')}
            </Button>
          )}
        </div>

        {activeJob ? (
          <SshDeployProgressView
            activeJob={activeJob}
            isTerminal={isTerminal}
            onClose={onClose}
            onCopyText={copyText}
            onResetToConfig={handleResetToConfig}
            onRetryAsRoot={handleRetryAsRoot}
            onToggleSchemeB={() => setShowSchemeB((prev) => !prev)}
            scrollAreaRef={scrollAreaRef}
            showSchemeB={showSchemeB}
            streamWarning={streamWarning}
            t={t}
          />
        ) : (
          <SshDeployConfigForm
            capabilitySelection={capabilitySelection}
            capsOpen={capsOpen}
            groupId={groupId}
            groups={groups}
            initialName={initialName}
            onCapsOpenChange={setCapsOpen}
            onGroupIdChange={setGroupId}
            onRemarkChange={setRemark}
            onResetCaps={() => setSelectedCaps(new Set(DEFAULT_AGENT_CAPABILITY_KEYS))}
            onSelectAllCaps={() => setSelectedCaps(new Set(ALL_AGENT_CAPABILITY_KEYS))}
            onSelectNoCaps={() => setSelectedCaps(new Set())}
            onServerNameChange={setServerName}
            onSshUserChange={(value) => {
              sshUserDirtyRef.current = true
              setSshUser(value)
            }}
            onSubmit={handleSubmit}
            onTagsInputChange={setTagsInput}
            onToggleCap={toggleCap}
            remark={remark}
            selectedCaps={selectedCaps}
            serverName={serverName}
            sshUser={sshUser}
            sshUserValid={sshUserValid}
            t={t}
            tagsInput={tagsInput}
            trimmedSshUser={trimmedSshUser}
            tServers={tServers}
          />
        )}
      </DialogBody>

      <DialogFooter className="sm:justify-between">
        <SshDeployFooterActions
          activeJob={activeJob}
          cancelPending={cancelMutation.isPending}
          isTerminal={isTerminal}
          onBack={onBack}
          onCancel={(jobId) => cancelMutation.mutate(jobId)}
          onClose={onClose}
          serverName={serverName}
          sshUserValid={sshUserValid}
          startPending={startMutation.isPending}
          t={t}
          tServers={tServers}
        />
      </DialogFooter>
    </>
  )
}

export function TailscaleSshDeployDialog({
  defaultSshUser = 'root',
  device,
  groups,
  onClose,
  onDeployed,
  open
}: {
  defaultSshUser?: string
  device: TailnetDeviceItem | null
  groups?: ServerGroup[]
  onClose: () => void
  onDeployed?: (serverId: string | null) => void
  open: boolean
}) {
  const { t } = useTranslation('tailscale')

  return (
    <Dialog
      onOpenChange={(isOpen) => {
        if (!isOpen) {
          onClose()
        }
      }}
      open={open && Boolean(device)}
    >
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Terminal aria-hidden="true" className="size-4 text-muted-foreground" />
            {t('sshDeploy.dialogTitle')}
          </DialogTitle>
        </DialogHeader>
        {open && device && (
          <TailscaleSshDeployPanel
            defaultSshUser={defaultSshUser}
            device={device}
            groups={groups}
            onClose={onClose}
            onDeployed={onDeployed}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}
