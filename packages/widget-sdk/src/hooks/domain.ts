import { type UseQueryResult, useQuery } from '@tanstack/react-query'
import { request, useApiMutation, useApiQuery } from './escape-hatch'

export interface AlertEvent {
  alert_key: string
  count: number
  event_at: string
  resolved_at: string | null
  rule_id: string
  rule_name: string
  server_id: string
  server_name: string
  status: string
}

export interface ServiceMonitor {
  config_json: string
  consecutive_failures: number
  created_at: string
  enabled: boolean
  id: string
  interval: number
  last_checked_at: string | null
  last_status: boolean | null
  monitor_type: string
  name: string
  notification_group_id: string | null
  retry_count: number
  server_ids_json: string | null
  target: string
  updated_at: string
}

export function useAlerts(opts?: { limit?: number }) {
  return useApiQuery<AlertEvent[]>('/api/alert-events', {
    params: { limit: opts?.limit ?? 20 }
  })
}

export function useServiceMonitors() {
  return useApiQuery<ServiceMonitor[]>('/api/service-monitors')
}

export interface DailyTraffic {
  bytes_in: number
  bytes_out: number
  date: string
}

export interface HourlyTraffic {
  bytes_in: number
  bytes_out: number
  hour: string
}

export interface TrafficPrediction {
  estimated_percent: number
  estimated_total: number
  will_exceed: boolean
}

export interface TrafficResponse {
  bytes_in: number
  bytes_out: number
  bytes_total: number
  cycle_end: string
  cycle_start: string
  daily: DailyTraffic[]
  hourly: HourlyTraffic[]
  prediction: TrafficPrediction | null
  traffic_limit: number | null
  traffic_limit_type: string | null
  usage_percent: number | null
}

export interface TrafficPoint {
  rx: number
  ts: number
  tx: number
}

const DEFAULT_TRAFFIC_DAYS = 30
const POSITIVE_INT_RE = /^\d+$/
const DURATION_RE = /^(\d+)(s|m|h|d)$/

const DURATION_UNIT_MS: Record<string, number> = {
  s: 1000,
  m: 60_000,
  h: 3_600_000,
  d: 86_400_000
}

function parseDurationMs(range: string): number | null {
  const match = DURATION_RE.exec(range.trim())
  if (!match) {
    return null
  }
  const amount = Number(match[1])
  const unitMs = DURATION_UNIT_MS[match[2]]
  if (!Number.isFinite(amount) || amount <= 0 || !unitMs) {
    return null
  }
  return amount * unitMs
}

function parseTrafficDays(range: string | number | undefined): number | null {
  if (range === undefined) {
    return DEFAULT_TRAFFIC_DAYS
  }
  if (typeof range === 'number') {
    if (!Number.isFinite(range) || range <= 0) {
      return null
    }
    return Math.max(1, Math.round(range))
  }
  const trimmed = range.trim()
  if (POSITIVE_INT_RE.test(trimmed)) {
    const days = Number(trimmed)
    return Number.isFinite(days) && days > 0 ? days : null
  }
  const durationMs = parseDurationMs(trimmed)
  if (durationMs === null) {
    return null
  }
  return Math.max(1, Math.ceil(durationMs / DURATION_UNIT_MS.d))
}

function extractTrafficPoints(rows: DailyTraffic[]): TrafficPoint[] {
  const points: TrafficPoint[] = []
  for (const row of rows) {
    const ts = Date.parse(row.date.includes('T') ? row.date : `${row.date}T00:00:00Z`)
    if (Number.isFinite(ts) && Number.isFinite(row.bytes_in) && Number.isFinite(row.bytes_out)) {
      points.push({ ts, rx: row.bytes_in, tx: row.bytes_out })
    }
  }
  return points
}

export function useTraffic(serverId: string | null, range?: string | number): UseQueryResult<TrafficPoint[]> {
  const hasServerId = Boolean(serverId)
  const days = parseTrafficDays(range)
  const sliceDays = range === undefined ? null : days

  return useQuery<TrafficResponse | DailyTraffic[], Error, TrafficPoint[]>({
    queryKey: hasServerId ? ['widget-api', 'traffic', 'server', serverId] : ['widget-api', 'traffic', 'overview', days],
    queryFn: () => {
      if (hasServerId) {
        return request<TrafficResponse>('GET', `/api/servers/${encodeURIComponent(serverId ?? '')}/traffic`)
      }
      const params = new URLSearchParams({ days: String(days ?? DEFAULT_TRAFFIC_DAYS) })
      return request<DailyTraffic[]>('GET', `/api/traffic/overview/daily?${params.toString()}`)
    },
    select: (data) => {
      const rows = Array.isArray(data) ? data : (data.daily ?? [])
      const scopedRows = sliceDays !== null ? rows.slice(-sliceDays) : rows
      return extractTrafficPoints(scopedRows)
    },
    enabled: days !== null
  })
}

export interface UptimeEntry {
  date: string
  downtime_incidents: number
  online_minutes: number
  total_minutes: number
}

export function useUptime(serverId: string | null, days = 30) {
  return useApiQuery<UptimeEntry[]>(`/api/servers/${serverId ?? ''}/uptime-daily`, {
    params: { days },
    enabled: Boolean(serverId)
  })
}

export type HistoryInterval = 'auto' | 'raw' | 'hourly'

export interface ServerRecord {
  cpu: number
  disk_io_json: string | null
  disk_used: number
  gpu_usage: number | null
  id: number
  load1: number
  load5: number
  load15: number
  mem_used: number
  net_in_speed: number
  net_in_transfer: number
  net_out_speed: number
  net_out_transfer: number
  process_count: number
  server_id: string
  swap_used: number
  tcp_conn: number
  temperature: number | null
  time: string
  udp_conn: number
}

export interface HistoryPoint {
  ts: number
  value: number
}

function readRecordValue(record: ServerRecord, field: string): number | null {
  switch (field) {
    case 'cpu':
      return record.cpu
    case 'mem_used':
      return record.mem_used
    case 'swap_used':
      return record.swap_used
    case 'disk_used':
      return record.disk_used
    case 'net_in_speed':
    case 'net_in':
      return record.net_in_speed
    case 'net_out_speed':
    case 'net_out':
      return record.net_out_speed
    case 'network':
      return record.net_in_speed + record.net_out_speed
    case 'net_in_transfer':
      return record.net_in_transfer
    case 'net_out_transfer':
      return record.net_out_transfer
    case 'load1':
      return record.load1
    case 'load5':
      return record.load5
    case 'load15':
      return record.load15
    case 'tcp_conn':
      return record.tcp_conn
    case 'udp_conn':
      return record.udp_conn
    case 'process_count':
      return record.process_count
    case 'temperature':
      return record.temperature
    case 'gpu_usage':
      return record.gpu_usage
    default:
      return null
  }
}

function extractHistoryPoints(records: ServerRecord[], field: string): HistoryPoint[] {
  const points: HistoryPoint[] = []
  for (const record of records) {
    const ts = Date.parse(record.time)
    const value = readRecordValue(record, field)
    if (Number.isFinite(ts) && value !== null && Number.isFinite(value)) {
      points.push({ ts, value })
    }
  }
  return points
}

export function useHistory(
  serverId: string | null,
  field: string,
  range = '1h',
  opts?: { interval?: HistoryInterval }
): UseQueryResult<HistoryPoint[]> {
  const normalizedRange = range.trim()
  const durationMs = parseDurationMs(normalizedRange)
  const interval = opts?.interval ?? 'auto'
  return useQuery<ServerRecord[], Error, HistoryPoint[]>({
    queryKey: ['widget-api', 'history', serverId, normalizedRange, interval],
    queryFn: () => {
      const to = new Date()
      const from = new Date(to.getTime() - (durationMs ?? 3_600_000))
      const params = new URLSearchParams({
        from: from.toISOString(),
        to: to.toISOString(),
        interval
      })
      return request<ServerRecord[]>(
        'GET',
        `/api/servers/${encodeURIComponent(serverId ?? '')}/records?${params.toString()}`
      )
    },
    select: (records) => extractHistoryPoints(records, field),
    enabled: Boolean(serverId) && durationMs !== null
  })
}

export function useGeoIp() {
  const status = useApiQuery<{ installed: boolean; source?: string }>('/api/geoip/status')
  const download = useApiMutation<{ success: boolean }>('POST', '/api/geoip/download', {
    invalidateQueryKeys: [['widget-api', '/api/geoip/status']]
  })
  return { status, download }
}
