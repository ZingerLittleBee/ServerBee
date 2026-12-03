import { createFileRoute } from '@tanstack/react-router'
import { useCallback, useEffect, useMemo, useReducer, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { AddBlockDrawer, type AddBlockInitialValues } from '@/components/firewall/add-block-drawer'
import { PageBody } from '@/components/layout/page-body'
import { SecurityEventDetailDrawer } from '@/components/security/event-detail-drawer'
import { SecurityEventTable } from '@/components/security/event-table'
import { SecurityKpiCards } from '@/components/security/kpi-cards'
import { type SecurityRangeKey, SecurityRangeToggle } from '@/components/security/range-toggle'
import { SecurityTimelineChart } from '@/components/security/timeline-chart'
import { SiteHeaderActions } from '@/components/site-header'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { useAuth } from '@/hooks/use-auth'
import { type SecurityEventFilters, useSecurityEvents } from '@/hooks/use-security-events'
import type { SecurityEventDto } from '@/lib/api-schema'
import { useServerList } from '@/lib/server-catalog'

export const Route = createFileRoute('/_authed/security/')({
  component: SecurityIndexPage
})

type RangeKey = SecurityRangeKey

const RANGE_HOURS: Record<RangeKey, number> = {
  '24h': 24,
  '7d': 24 * 7,
  '30d': 24 * 30
}

function computeSince(range: RangeKey): string {
  const hours = RANGE_HOURS[range]
  return new Date(Date.now() - hours * 3600 * 1000).toISOString()
}

interface SecurityPageState {
  activeEvent: SecurityEventDto | null
  blockInitial: AddBlockInitialValues | undefined
  blockOpen: boolean
  eventType: string
  firstSeenOnly: boolean
  range: RangeKey
  serverId: string
  severity: string
  sourceIp: string
}

type SecurityPageAction =
  | { type: 'blockSourceIp'; sourceIp: string }
  | { type: 'setActiveEvent'; value: SecurityEventDto | null }
  | { type: 'setBlockOpen'; value: boolean }
  | { type: 'setEventType'; value: string }
  | { type: 'setFirstSeenOnly'; value: boolean }
  | { type: 'setRange'; value: RangeKey }
  | { type: 'setServerId'; value: string }
  | { type: 'setSeverity'; value: string }
  | { type: 'setSourceIp'; value: string }

const INITIAL_SECURITY_PAGE_STATE: SecurityPageState = {
  activeEvent: null,
  blockInitial: undefined,
  blockOpen: false,
  eventType: '',
  firstSeenOnly: false,
  range: '24h',
  serverId: '',
  severity: '',
  sourceIp: ''
}

function securityPageReducer(state: SecurityPageState, action: SecurityPageAction): SecurityPageState {
  switch (action.type) {
    case 'blockSourceIp':
      return { ...state, blockInitial: { target: action.sourceIp, cover_type: 'all' }, blockOpen: true }
    case 'setActiveEvent':
      return { ...state, activeEvent: action.value }
    case 'setBlockOpen':
      return { ...state, blockOpen: action.value }
    case 'setEventType':
      return { ...state, eventType: action.value }
    case 'setFirstSeenOnly':
      return { ...state, firstSeenOnly: action.value }
    case 'setRange':
      return { ...state, range: action.value }
    case 'setServerId':
      return { ...state, serverId: action.value }
    case 'setSeverity':
      return { ...state, severity: action.value }
    case 'setSourceIp':
      return { ...state, sourceIp: action.value }
    default:
      return state
  }
}

function SecurityIndexPage() {
  const { t } = useTranslation('security')
  const [state, dispatch] = useReducer(securityPageReducer, INITIAL_SECURITY_PAGE_STATE)
  const { user } = useAuth()
  const isAdmin = user?.role === 'admin'

  const [debouncedSourceIp, setDebouncedSourceIp] = useState(state.sourceIp)

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedSourceIp(state.sourceIp)
    }, 250)
    return () => window.clearTimeout(timer)
  }, [state.sourceIp])

  const since = useMemo(() => computeSince(state.range), [state.range])

  const filters: SecurityEventFilters = useMemo(
    () => ({
      server_id: state.serverId || null,
      event_type: state.eventType || null,
      severity: state.severity || null,
      source_ip: debouncedSourceIp || null,
      since,
      limit: 100
    }),
    [state.serverId, state.eventType, state.severity, debouncedSourceIp, since]
  )

  const eventsQuery = useSecurityEvents(filters)
  const { fetchNextPage } = eventsQuery

  const handleRangeChange = useCallback((value: RangeKey) => {
    dispatch({ type: 'setRange', value })
  }, [])

  const handleServerChange = useCallback((value: string | null) => {
    dispatch({ type: 'setServerId', value: value === '__all__' ? '' : (value ?? '') })
  }, [])

  const handleEventTypeChange = useCallback((value: string | null) => {
    dispatch({ type: 'setEventType', value: value === '__all__' ? '' : (value ?? '') })
  }, [])

  const handleSeverityChange = useCallback((value: string | null) => {
    dispatch({ type: 'setSeverity', value: value === '__all__' ? '' : (value ?? '') })
  }, [])

  const handleBlockSourceIp = useCallback((event: SecurityEventDto) => {
    dispatch({ type: 'blockSourceIp', sourceIp: event.source_ip })
  }, [])

  const handleFetchNextPage = useCallback(() => {
    fetchNextPage()
  }, [fetchNextPage])

  const handleRowClick = useCallback((event: SecurityEventDto) => {
    dispatch({ type: 'setActiveEvent', value: event })
  }, [])

  const handleSourceIpClick = useCallback((ip: string) => {
    dispatch({ type: 'setSourceIp', value: ip })
  }, [])

  const handleDetailOpenChange = useCallback((open: boolean) => {
    if (!open) {
      dispatch({ type: 'setActiveEvent', value: null })
    }
  }, [])

  const handleBlockOpenChange = useCallback((open: boolean) => {
    dispatch({ type: 'setBlockOpen', value: open })
  }, [])

  const { data: servers } = useServerList()

  const allEvents = useMemo(() => {
    const list: SecurityEventDto[] = []
    for (const page of eventsQuery.data?.pages ?? []) {
      for (const item of page.items) {
        list.push(item)
      }
    }
    return state.firstSeenOnly ? list.filter((event) => event.first_seen) : list
  }, [eventsQuery.data, state.firstSeenOnly])

  return (
    <PageBody>
      <h1 className="sr-only">{t('page_title', { defaultValue: 'Security Events' })}</h1>
      <SiteHeaderActions>
        <SecurityRangeToggle onValueChange={handleRangeChange} value={state.range} />
      </SiteHeaderActions>
      <div className="space-y-4">
        <SecurityKpiCards serverId={filters.server_id} since={since} />

        <div className="flex flex-wrap gap-2 rounded-md border bg-card p-3">
          <Select
            items={[
              { value: '__all__', label: t('filter.server_all', { defaultValue: 'All servers' }) },
              ...(servers ?? []).map((s) => ({ value: s.id, label: s.name }))
            ]}
            onValueChange={handleServerChange}
            value={state.serverId || '__all__'}
          >
            <SelectTrigger className="h-9 w-[180px]">
              <SelectValue placeholder={t('filter.server', { defaultValue: 'All servers' })} />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="__all__">{t('filter.server_all', { defaultValue: 'All servers' })}</SelectItem>
              {servers?.map((s) => (
                <SelectItem key={s.id} value={s.id}>
                  {s.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>

          <Select
            items={[
              { value: '__all__', label: t('filter.event_type_all', { defaultValue: 'All types' }) },
              { value: 'ssh_brute_force', label: t('event_type.ssh_brute_force', { defaultValue: 'SSH Brute Force' }) },
              { value: 'port_scan', label: t('event_type.port_scan', { defaultValue: 'Port Scan' }) },
              { value: 'ssh_login', label: t('event_type.ssh_login', { defaultValue: 'SSH Login' }) }
            ]}
            onValueChange={handleEventTypeChange}
            value={state.eventType || '__all__'}
          >
            <SelectTrigger className="h-9 w-[180px]">
              <SelectValue placeholder={t('filter.event_type', { defaultValue: 'All types' })} />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="__all__">{t('filter.event_type_all', { defaultValue: 'All types' })}</SelectItem>
              <SelectItem value="ssh_brute_force">
                {t('event_type.ssh_brute_force', { defaultValue: 'SSH Brute Force' })}
              </SelectItem>
              <SelectItem value="port_scan">{t('event_type.port_scan', { defaultValue: 'Port Scan' })}</SelectItem>
              <SelectItem value="ssh_login">{t('event_type.ssh_login', { defaultValue: 'SSH Login' })}</SelectItem>
            </SelectContent>
          </Select>

          <Select
            items={[
              { value: '__all__', label: t('filter.severity_all', { defaultValue: 'All severities' }) },
              { value: 'critical', label: t('severity.critical', { defaultValue: 'Critical' }) },
              { value: 'high', label: t('severity.high', { defaultValue: 'High' }) },
              { value: 'medium', label: t('severity.medium', { defaultValue: 'Medium' }) },
              { value: 'low', label: t('severity.low', { defaultValue: 'Low' }) }
            ]}
            onValueChange={handleSeverityChange}
            value={state.severity || '__all__'}
          >
            <SelectTrigger className="h-9 w-[160px]">
              <SelectValue placeholder={t('filter.severity', { defaultValue: 'All severities' })} />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="__all__">{t('filter.severity_all', { defaultValue: 'All severities' })}</SelectItem>
              <SelectItem value="critical">{t('severity.critical', { defaultValue: 'Critical' })}</SelectItem>
              <SelectItem value="high">{t('severity.high', { defaultValue: 'High' })}</SelectItem>
              <SelectItem value="medium">{t('severity.medium', { defaultValue: 'Medium' })}</SelectItem>
              <SelectItem value="low">{t('severity.low', { defaultValue: 'Low' })}</SelectItem>
            </SelectContent>
          </Select>

          <Input
            aria-label={t('filter.source_ip', { defaultValue: 'Source IP' })}
            className="w-[180px]"
            onChange={(e) => dispatch({ type: 'setSourceIp', value: e.target.value })}
            placeholder={t('filter.source_ip', { defaultValue: 'Source IP' })}
            value={state.sourceIp}
          />

          <label className="flex items-center gap-2 text-muted-foreground text-sm">
            <input
              checked={state.firstSeenOnly}
              className="accent-primary"
              onChange={(e) => dispatch({ type: 'setFirstSeenOnly', value: e.target.checked })}
              type="checkbox"
            />
            {t('filter.first_seen_only', { defaultValue: 'First-seen only' })}
          </label>
        </div>

        <SecurityTimelineChart events={allEvents} isLoading={eventsQuery.isLoading} />

        <SecurityEventTable
          events={allEvents}
          hasNextPage={eventsQuery.hasNextPage}
          isFetchingNextPage={eventsQuery.isFetchingNextPage}
          isLoading={eventsQuery.isLoading}
          onBlockSourceIp={isAdmin ? handleBlockSourceIp : undefined}
          onFetchNextPage={handleFetchNextPage}
          onRowClick={handleRowClick}
          onSourceIpClick={handleSourceIpClick}
        />

        <SecurityEventDetailDrawer event={state.activeEvent} onOpenChange={handleDetailOpenChange} />
        <AddBlockDrawer
          initialValues={state.blockInitial}
          onOpenChange={handleBlockOpenChange}
          open={state.blockOpen}
        />
      </div>
    </PageBody>
  )
}
