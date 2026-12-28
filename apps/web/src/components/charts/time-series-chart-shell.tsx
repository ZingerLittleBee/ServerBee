'use client'

import { scaleLinear, scaleTime } from '@visx/scale'
import { bisector, extent } from 'd3-array'
import type { Transition } from 'motion/react'
import {
  Children,
  cloneElement,
  isValidElement,
  memo,
  type ReactElement,
  type ReactNode,
  useCallback,
  useEffect,
  useMemo
} from 'react'
import { DEFAULT_ANIMATION_EASING, DEFAULT_CHART_ENTER_TRANSITION } from './animation'
import { isClipExcludedComponent, isUnderlayComponent } from './chart-child-passthrough'
import { ChartProvider, type LineConfig, type Margin } from './chart-context'
import { isGradientDefComponent, isPatternDefComponent } from './chart-defs'
import { shortDateFmt } from './chart-formatters'
import { type ChartPhase, type ChartStatus, DEFAULT_CHART_STATUS, DEFAULT_Y_DOMAIN_TWEEN_MS } from './chart-phase'
import { ChartRevealClip } from './chart-reveal-clip'
import { decimateTimeSeries, maxRenderPointsForWidth } from './decimate-time-series'
import { filterDataByXDomain } from './filter-data-by-x-domain'
import { generateChartSkeletonData, generateChartSkeletonFromTarget } from './generate-chart-skeleton-data'
import type { ReferenceAreaConfig } from './reference-area-config'
import { useAnimatedYDomains } from './use-animated-y-domains'
import { useChartInteraction } from './use-chart-interaction'
import { useChartPhaseOrchestrator } from './use-chart-phase-orchestrator'
import { buildYScalesFromDomains, DEFAULT_Y_AXIS_ID, getPrimaryYScale, groupLinesByYAxisId } from './y-axis-scales'
import { computeYDomainsByAxis, resolveTimeSeriesYDomain, type YDomain } from './y-domain-utils'

const EMPTY_REFERENCE_AREAS: ReferenceAreaConfig[] = []

function ensureChildKey(child: ReactElement, index: number): ReactElement {
  if (child.key != null) {
    return child
  }
  return cloneElement(child, { key: `chart-child-${index}` })
}

export interface TimeSeriesChartInnerProps {
  animationDuration: number
  animationEasing?: string
  /** Loading vs ready — drives chart phase until transition orchestration lands. */
  chartStatus?: ChartStatus
  children: ReactNode
  /** SVG clipPath id for grow animation. */
  clipPathId: string
  containerRef: React.RefObject<HTMLDivElement | null>
  data: Record<string, unknown>[]
  enterTransition?: Transition
  height: number
  /** Series keys driving y-domain and tooltip (Line / Area configs). */
  lines: LineConfig[]
  margin: Margin
  onPhaseChange?: (phase: ChartPhase) => void
  /** Signature of motion URL state — triggers reveal replay when it changes. */
  revealSignature?: string
  /** Tween y-domain when the visible x-range changes during the ready phase. */
  tweenYDomainOnXDomainChange?: boolean
  width: number
  xDataKey: string
  /** Visible x-domain for brush zoom. When set, y-domain and series use data in this range. */
  xDomain?: [Date, Date]
  /** Full dataset length for x-scale padding when `xDomain` is set. */
  xDomainSlotCount?: number
  /** Animate y-domain on status / data transitions. Default: true */
  yDomainTween?: boolean
  yDomainTweenDuration?: number
  /** Fixed domain for the primary y-axis. */
  yScaleDomain?: YDomain
  /** When set, drives the y-axis max instead of scanning `lines` (e.g. stacked bar totals). */
  yScaleDomainMax?: number
}

export function TimeSeriesChartInner(props: TimeSeriesChartInnerProps) {
  const { width, height } = props
  if (width < 10 || height < 10) {
    return null
  }
  return <TimeSeriesChartCore {...props} />
}

const TimeSeriesChartCore = memo(function TimeSeriesChartCore({
  width,
  height,
  data,
  xDataKey,
  margin,
  animationDuration,
  animationEasing = DEFAULT_ANIMATION_EASING,
  enterTransition,
  revealSignature = '',
  children,
  containerRef,
  lines,
  clipPathId,
  yScaleDomain,
  yScaleDomainMax,
  chartStatus = DEFAULT_CHART_STATUS,
  yDomainTween = true,
  yDomainTweenDuration = DEFAULT_Y_DOMAIN_TWEEN_MS,
  xDomain,
  xDomainSlotCount,
  tweenYDomainOnXDomainChange = false,
  onPhaseChange
}: TimeSeriesChartInnerProps) {
  const innerWidth = width - margin.left - margin.right
  const innerHeight = height - margin.top - margin.bottom

  const resolveYDomain = useCallback(
    (sourceData: Record<string, unknown>[], dataKeys: string[]) => {
      const axisGroups = groupLinesByYAxisId(lines)
      const usesDefaultOnly = axisGroups.size === 1 && axisGroups.has(DEFAULT_Y_AXIS_ID)
      return resolveTimeSeriesYDomain({
        data: sourceData,
        dataKeys,
        domain: usesDefaultOnly ? yScaleDomain : undefined,
        domainMax: usesDefaultOnly ? yScaleDomainMax : undefined
      })
    },
    [lines, yScaleDomain, yScaleDomainMax]
  )

  const skeletonData = useMemo(() => {
    const primaryKey = lines[0]?.dataKey ?? 'value'
    if (data.length === 0) {
      return generateChartSkeletonData({ dataKey: primaryKey })
    }
    return generateChartSkeletonFromTarget(data, primaryKey)
  }, [data, lines])

  const {
    chartPhase,
    plotData,
    revealEpoch,
    concealEpoch,
    isLoaded,
    notifyLoadingPulseComplete,
    notifyRevealConcealComplete,
    notifyYDomainTweenComplete
  } = useChartPhaseOrchestrator({
    animationDuration,
    chartStatus,
    revealSignature,
    skeletonData,
    targetData: data,
    yDomainTweenDuration
  })

  useEffect(() => {
    onPhaseChange?.(chartPhase)
  }, [chartPhase, onPhaseChange])

  const xAccessor = useCallback(
    (d: Record<string, unknown>): Date => {
      const value = d[xDataKey]
      return value instanceof Date ? value : new Date(value as string | number)
    },
    [xDataKey]
  )

  const bisectDate = useMemo(() => bisector<Record<string, unknown>, Date>((d) => xAccessor(d)).left, [xAccessor])

  const visiblePlotData = useMemo(() => {
    if (!xDomain) {
      return plotData
    }
    return filterDataByXDomain(plotData, xDomain, xAccessor)
  }, [plotData, xDomain, xAccessor])

  const xScale = useMemo(() => {
    const minTime = xDomain ? xDomain[0].getTime() : (extent(plotData, (d) => xAccessor(d).getTime())[0] ?? 0)
    const maxTime = xDomain ? xDomain[1].getTime() : (extent(plotData, (d) => xAccessor(d).getTime())[1] ?? minTime)

    return scaleTime({
      range: [0, innerWidth],
      domain: [minTime, maxTime]
    })
  }, [innerWidth, plotData, xAccessor, xDomain])

  // When brushing, keep the full series for path rendering so edge fades stay
  // anchored to the viewport while the line pans through them. Y-domain and
  // interaction still use the filtered visible slice.
  const seriesSourceData = xDomain ? plotData : visiblePlotData

  const renderData = useMemo(() => {
    const valueKeys = lines.map((line) => line.dataKey)
    return decimateTimeSeries(seriesSourceData, maxRenderPointsForWidth(innerWidth), valueKeys)
  }, [seriesSourceData, innerWidth, lines])

  const columnWidth = useMemo(() => {
    const slotCount = xDomain && xDomainSlotCount != null ? xDomainSlotCount : visiblePlotData.length
    if (slotCount < 2) {
      return 0
    }
    return innerWidth / (slotCount - 1)
  }, [innerWidth, visiblePlotData.length, xDomain, xDomainSlotCount])

  const yDomainSkeletonByAxis = useMemo(
    () =>
      computeYDomainsByAxis({
        lines,
        resolveDomain: (dataKeys) => resolveYDomain(skeletonData, dataKeys)
      }),
    [lines, resolveYDomain, skeletonData]
  )

  const yDomainTargetByAxis = useMemo(
    () =>
      computeYDomainsByAxis({
        lines,
        resolveDomain: (dataKeys) => resolveYDomain(xDomain ? visiblePlotData : data, dataKeys)
      }),
    [data, lines, resolveYDomain, visiblePlotData, xDomain]
  )

  const animatedYDomainsByAxis = useAnimatedYDomains({
    chartPhase,
    durationMs: yDomainTweenDuration,
    enabled: yDomainTween,
    onSettled: notifyYDomainTweenComplete,
    skeletonByAxis: yDomainSkeletonByAxis,
    targetByAxis: yDomainTargetByAxis,
    tweenOnTargetChange: yDomainTween || (tweenYDomainOnXDomainChange && xDomain != null)
  })

  const yDomainsForScales = animatedYDomainsByAxis

  const yScales = useMemo(
    () =>
      buildYScalesFromDomains({
        domainsByAxis: yDomainsForScales,
        innerHeight,
        lines
      }),
    [yDomainsForScales, innerHeight, lines]
  )

  const yScale = getPrimaryYScale(yScales, scaleLinear({ range: [innerHeight, 0], domain: [0, 100], nice: true }))

  const dateLabels = useMemo(
    () => visiblePlotData.map((d) => shortDateFmt.format(xAccessor(d))),
    [visiblePlotData, xAccessor]
  )

  const canInteract = isLoaded && chartPhase === 'ready'

  const { tooltipData, setTooltipData, selection, clearSelection, interactionHandlers, interactionStyle } =
    useChartInteraction({
      bisectDate,
      canInteract,
      data: visiblePlotData,
      lines,
      margin,
      xAccessor,
      xScale,
      yScale,
      yScales
    })

  const defsChildren: ReactElement[] = []
  const clipExcludedChildren: ReactElement[] = []
  const underlayChildren: ReactElement[] = []
  const preOverlayChildren: ReactElement[] = []

  Children.forEach(children, (child, index) => {
    if (!isValidElement(child)) {
      return
    }

    const keyedChild = ensureChildKey(child, index)

    if (isGradientDefComponent(keyedChild)) {
      defsChildren.push(keyedChild)
    } else if (isPatternDefComponent(keyedChild)) {
      preOverlayChildren.push(keyedChild)
    } else if (isClipExcludedComponent(keyedChild)) {
      clipExcludedChildren.push(keyedChild)
    } else if (isUnderlayComponent(keyedChild)) {
      underlayChildren.push(keyedChild)
    } else {
      preOverlayChildren.push(keyedChild)
    }
  })

  const contextValue = {
    data: visiblePlotData,
    renderData,
    xScale,
    yScale,
    yScales,
    width,
    height,
    innerWidth,
    innerHeight,
    margin,
    columnWidth,
    tooltipData,
    setTooltipData,
    containerRef,
    lines,
    referenceAreas: EMPTY_REFERENCE_AREAS,
    chartPhase,
    chartStatus,
    yDomainTweenDuration,
    yDomainSkeletonByAxis,
    yDomainTargetByAxis,
    isLoaded,
    animationDuration,
    animationEasing,
    enterTransition,
    revealEpoch,
    notifyLoadingPulseComplete,
    xAccessor,
    dateLabels,
    xDomain,
    xDomainSlotCount,
    selection,
    clearSelection
  }

  const useClipReveal = renderData.length > 1 && innerWidth > 0 && animationDuration > 0
  const isRevealAnimating = chartPhase === 'revealing'
  const isRevealConcealing = chartPhase === 'exitingReady' && animationDuration > 0

  const effectiveEnterTransition: Transition =
    enterTransition ??
    ({
      ...DEFAULT_CHART_ENTER_TRANSITION,
      duration: animationDuration / 1000
    } satisfies Transition)

  return (
    <ChartProvider value={contextValue}>
      <svg aria-hidden="true" height={height} width={width}>
        <defs>
          {defsChildren}
          {useClipReveal ? (
            <ChartRevealClip
              animating={isRevealAnimating || isRevealConcealing}
              clipPathId={clipPathId}
              enterTransition={effectiveEnterTransition}
              height={innerHeight + 20}
              mode={isRevealConcealing ? 'conceal' : 'reveal'}
              onComplete={isRevealConcealing ? notifyRevealConcealComplete : undefined}
              revealEpoch={isRevealConcealing ? concealEpoch : revealEpoch}
              targetWidth={innerWidth}
            />
          ) : null}
        </defs>

        <rect fill="transparent" height={height} width={width} x={0} y={0} />

        <g {...interactionHandlers} style={interactionStyle} transform={`translate(${margin.left},${margin.top})`}>
          <rect fill="transparent" height={innerHeight} width={innerWidth} x={0} y={0} />

          {clipExcludedChildren}
          {underlayChildren}
          {useClipReveal ? <g clipPath={`url(#${clipPathId})`}>{preOverlayChildren}</g> : preOverlayChildren}
        </g>
      </svg>
    </ChartProvider>
  )
})
