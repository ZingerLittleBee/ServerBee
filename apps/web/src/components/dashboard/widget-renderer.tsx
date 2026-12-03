import { Component, memo, type ReactNode, useMemo } from 'react'
import { DashboardCard } from '@/components/dashboard/dashboard-card'
import type { ServerMetrics } from '@/lib/server-catalog'
import type {
  AlertListConfig,
  DashboardWidget,
  DiskIoConfig,
  GaugeConfig,
  LineChartConfig,
  MarkdownConfig,
  MetricCardConfig,
  MultiLineConfig,
  NetworkLatencyConfig,
  NetworkOverviewConfig,
  NetworkQualityConfig,
  ServerCardsConfig,
  ServerMapConfig,
  ServiceStatusConfig,
  StatNumberConfig,
  TopNConfig,
  TrafficBarConfig,
  UptimeTimelineConfig
} from '@/lib/widget-types'
import { ModuleWidgetHost } from './module-widget-host'
import { areWidgetServerDependenciesEqual, parseCachedWidgetConfig } from './widget-render-dependencies'
import { AlertListWidget } from './widgets/alert-list'
import { DiskIoWidget } from './widgets/disk-io'
import { GaugeWidget } from './widgets/gauge'
import { LineChartWidget } from './widgets/line-chart-widget'
import { MarkdownWidget } from './widgets/markdown'
import { MetricCardWidget } from './widgets/metric-card'
import { MultiLineWidget } from './widgets/multi-line'
import { NetworkLatencyWidget } from './widgets/network-latency-widget'
import { NetworkOverviewWidget } from './widgets/network-overview-widget'
import { NetworkQualityWidget } from './widgets/network-quality'
import { ServerCardsWidget } from './widgets/server-cards'
import { ServerMapWidget } from './widgets/server-map'
import { ServiceStatusWidget } from './widgets/service-status'
import { StatNumberWidget } from './widgets/stat-number'
import { TopNWidget } from './widgets/top-n'
import { TrafficBarWidget } from './widgets/traffic-bar'
import { UptimeTimelineWidget } from './widgets/uptime-timeline-widget'

interface WidgetRendererProps {
  isEditing?: boolean
  servers: ServerMetrics[]
  widget: DashboardWidget
}

interface ErrorBoundaryProps {
  children: ReactNode
  fallback: ReactNode
}

interface ErrorBoundaryState {
  hasError: boolean
}

// biome-ignore lint/style/useReactFunctionComponents: ErrorBoundary requires class component (no function-based API in React)
class WidgetErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  constructor(props: ErrorBoundaryProps) {
    super(props)
    this.state = { hasError: false }
  }

  static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true }
  }

  render() {
    if (this.state.hasError) {
      return this.props.fallback
    }
    return this.props.children
  }
}

function ErrorFallback() {
  return (
    <DashboardCard className="flex h-full items-center justify-center bg-card p-5 text-destructive text-sm ring-1 ring-destructive/30">
      Widget failed to render
    </DashboardCard>
  )
}

function WidgetContent({ isEditing = false, widget, servers }: WidgetRendererProps) {
  const config = useMemo(() => parseCachedWidgetConfig(widget.config_json), [widget.config_json])

  if (widget.widget_type === 'module') {
    return <ModuleWidgetHost isEditing={isEditing} servers={servers} widget={widget} />
  }

  switch (widget.widget_type) {
    case 'stat-number':
      return <StatNumberWidget config={config as unknown as StatNumberConfig} servers={servers} title={widget.title} />
    case 'metric-card':
      return <MetricCardWidget config={config as unknown as MetricCardConfig} servers={servers} />
    case 'server-cards':
      return <ServerCardsWidget config={config as unknown as ServerCardsConfig} servers={servers} />
    case 'gauge':
      return <GaugeWidget config={config as unknown as GaugeConfig} servers={servers} />
    case 'line-chart':
      return <LineChartWidget config={config as unknown as LineChartConfig} servers={servers} title={widget.title} />
    case 'multi-line':
      return <MultiLineWidget config={config as unknown as MultiLineConfig} servers={servers} title={widget.title} />
    case 'top-n':
      return <TopNWidget config={config as unknown as TopNConfig} servers={servers} />
    case 'alert-list':
      return <AlertListWidget config={config as unknown as AlertListConfig} servers={servers} />
    case 'service-status':
      return <ServiceStatusWidget config={config as unknown as ServiceStatusConfig} />
    case 'traffic-bar':
      return <TrafficBarWidget config={config as unknown as TrafficBarConfig} servers={servers} />
    case 'disk-io':
      return <DiskIoWidget config={config as unknown as DiskIoConfig} servers={servers} />
    case 'server-map':
      return <ServerMapWidget config={config as unknown as ServerMapConfig} servers={servers} />
    case 'markdown':
      return <MarkdownWidget config={config as unknown as MarkdownConfig} />
    case 'uptime-timeline':
      return <UptimeTimelineWidget config={config as unknown as UptimeTimelineConfig} servers={servers} />
    case 'network-quality':
      return <NetworkQualityWidget config={config as unknown as NetworkQualityConfig} servers={servers} />
    case 'network-latency':
      return <NetworkLatencyWidget config={config as unknown as NetworkLatencyConfig} servers={servers} />
    case 'network-overview':
      return <NetworkOverviewWidget config={config as unknown as NetworkOverviewConfig} servers={servers} />
    default:
      return (
        <DashboardCard className="flex h-full items-center justify-center bg-card text-muted-foreground text-sm">
          Unknown widget type: {widget.widget_type}
        </DashboardCard>
      )
  }
}

const MAX_FINGERPRINT_CACHE_SIZE = 200
const configFingerprintCache = new Map<string, string>()

function contentConfigFingerprint(configJson: string): string {
  const cached = configFingerprintCache.get(configJson)
  if (cached !== undefined) {
    return cached
  }
  let fingerprint = configJson
  try {
    const config = JSON.parse(configJson) as Record<string, unknown> | null
    if (config !== null && typeof config === 'object' && !Array.isArray(config) && Object.hasOwn(config, 'is_static')) {
      const { is_static: _isStatic, ...rest } = config
      fingerprint = JSON.stringify(rest)
    }
  } catch {
    fingerprint = configJson
  }
  if (configFingerprintCache.size >= MAX_FINGERPRINT_CACHE_SIZE) {
    const oldestKey = configFingerprintCache.keys().next().value
    if (oldestKey !== undefined) {
      configFingerprintCache.delete(oldestKey)
    }
  }
  configFingerprintCache.set(configJson, fingerprint)
  return fingerprint
}

function areWidgetContentPropsEqual(prev: WidgetRendererProps, next: WidgetRendererProps): boolean {
  if (
    prev.widget.id !== next.widget.id ||
    prev.widget.widget_type !== next.widget.widget_type ||
    prev.widget.title !== next.widget.title ||
    (next.widget.widget_type === 'module' && Boolean(prev.isEditing) !== Boolean(next.isEditing)) ||
    (prev.widget.config_json !== next.widget.config_json &&
      contentConfigFingerprint(prev.widget.config_json) !== contentConfigFingerprint(next.widget.config_json))
  ) {
    return false
  }

  return areWidgetServerDependenciesEqual(next.widget, prev.servers, next.servers)
}

const MemoizedWidgetContent = memo(WidgetContent, areWidgetContentPropsEqual)

export function WidgetRenderer({ isEditing = false, widget, servers }: WidgetRendererProps) {
  return (
    <WidgetErrorBoundary
      fallback={<ErrorFallback />}
      key={`${widget.id}-${widget.widget_type}-${widget.title ?? ''}-${contentConfigFingerprint(widget.config_json)}`}
    >
      <MemoizedWidgetContent isEditing={isEditing} servers={servers} widget={widget} />
    </WidgetErrorBoundary>
  )
}
