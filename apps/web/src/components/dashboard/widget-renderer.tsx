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
  UptimeTimelineConfig,
  WidgetTypeId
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

interface BuiltinWidgetRenderContext {
  config: Record<string, unknown>
  servers: ServerMetrics[]
  title: string | null
}

const BUILTIN_WIDGET_RENDERERS: Record<WidgetTypeId, (ctx: BuiltinWidgetRenderContext) => ReactNode> = {
  'stat-number': ({ config, servers, title }) => (
    <StatNumberWidget config={config as unknown as StatNumberConfig} servers={servers} title={title} />
  ),
  'metric-card': ({ config, servers }) => (
    <MetricCardWidget config={config as unknown as MetricCardConfig} servers={servers} />
  ),
  'server-cards': ({ config, servers }) => (
    <ServerCardsWidget config={config as unknown as ServerCardsConfig} servers={servers} />
  ),
  gauge: ({ config, servers }) => <GaugeWidget config={config as unknown as GaugeConfig} servers={servers} />,
  'line-chart': ({ config, servers, title }) => (
    <LineChartWidget config={config as unknown as LineChartConfig} servers={servers} title={title} />
  ),
  'multi-line': ({ config, servers, title }) => (
    <MultiLineWidget config={config as unknown as MultiLineConfig} servers={servers} title={title} />
  ),
  'top-n': ({ config, servers }) => <TopNWidget config={config as unknown as TopNConfig} servers={servers} />,
  'alert-list': ({ config, servers }) => (
    <AlertListWidget config={config as unknown as AlertListConfig} servers={servers} />
  ),
  'service-status': ({ config }) => <ServiceStatusWidget config={config as unknown as ServiceStatusConfig} />,
  'traffic-bar': ({ config, servers }) => (
    <TrafficBarWidget config={config as unknown as TrafficBarConfig} servers={servers} />
  ),
  'disk-io': ({ config, servers }) => <DiskIoWidget config={config as unknown as DiskIoConfig} servers={servers} />,
  'server-map': ({ config, servers }) => (
    <ServerMapWidget config={config as unknown as ServerMapConfig} servers={servers} />
  ),
  markdown: ({ config }) => <MarkdownWidget config={config as unknown as MarkdownConfig} />,
  'uptime-timeline': ({ config, servers }) => (
    <UptimeTimelineWidget config={config as unknown as UptimeTimelineConfig} servers={servers} />
  ),
  'network-quality': ({ config }) => <NetworkQualityWidget config={config as unknown as NetworkQualityConfig} />,
  'network-latency': ({ config }) => <NetworkLatencyWidget config={config as unknown as NetworkLatencyConfig} />,
  'network-overview': ({ config }) => <NetworkOverviewWidget config={config as unknown as NetworkOverviewConfig} />
}

function isBuiltinWidgetType(widgetType: string): widgetType is WidgetTypeId {
  return Object.hasOwn(BUILTIN_WIDGET_RENDERERS, widgetType)
}

function WidgetContent({ isEditing = false, widget, servers }: WidgetRendererProps) {
  const config = useMemo(() => parseCachedWidgetConfig(widget.config_json), [widget.config_json])

  if (widget.widget_type === 'module') {
    return <ModuleWidgetHost isEditing={isEditing} widget={widget} />
  }

  if (isBuiltinWidgetType(widget.widget_type)) {
    return BUILTIN_WIDGET_RENDERERS[widget.widget_type]({
      config,
      servers,
      title: widget.title
    })
  }

  return (
    <DashboardCard className="flex h-full items-center justify-center bg-card text-muted-foreground text-sm">
      Unknown widget type: {widget.widget_type}
    </DashboardCard>
  )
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
    (next.widget.widget_type === 'module' &&
      (Boolean(prev.isEditing) !== Boolean(next.isEditing) ||
        prev.widget.module_id !== next.widget.module_id ||
        prev.widget.grid_w !== next.widget.grid_w ||
        prev.widget.grid_h !== next.widget.grid_h)) ||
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
      key={`${widget.id}-${widget.widget_type}-${widget.module_id ?? ''}-${widget.title ?? ''}-${contentConfigFingerprint(widget.config_json)}`}
    >
      <MemoizedWidgetContent isEditing={isEditing} servers={servers} widget={widget} />
    </WidgetErrorBoundary>
  )
}
