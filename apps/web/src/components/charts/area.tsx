'use client'

import { curveMonotoneX } from '@visx/curve'
import { AreaClosed, LinePath } from '@visx/shape'
import { type ComponentProps, type ReactNode, useCallback, useId, useMemo, useRef, useState } from 'react'
import { AreaGradientDefs } from './area-gradient-defs'
import { chartCssVars, useChartStable, useYScale } from './chart-context'
import type { ChartPhase, LoadingStyle } from './chart-phase'
import { type FadeEdges, resolveFadeSides } from './fade-edges'
import { HighlightSegment } from './highlight-segment'
import { type LineLoadingPulseMode, LineLoadingPulseStroke, resolveLineLoadingPulseMode } from './line-loading-pulse'
import { LINE_LOADING_LOOP_PAUSE_MS } from './line-loading-timing'
import { LineLoadingSweep } from './loading-sweep'
import { SeriesHoverDim } from './series-hover-dim'
import { useAnimatedSeriesPath } from './use-animated-series-path'

type CurveFactory = NonNullable<ComponentProps<typeof AreaClosed>['curve']>

export function isAreaDatumDefined(datum: Record<string, unknown>, dataKey: string): boolean {
  const value = datum[dataKey]
  return typeof value === 'number' && Number.isFinite(value)
}

export interface AreaProps {
  /** Whether to animate the area. Default: true */
  animate?: boolean
  /** Curve function. Default: curveMonotoneX */
  curve?: CurveFactory
  /** Key in data to use for y values */
  dataKey: string
  /**
   * Fade the area fill (and stroke) toward transparent at the chart edges.
   * - `true` fades both edges, `false` disables the fade entirely.
   * - `"left"` / `"right"` fades only that side — useful when the opposite
   *   edge butts up against another element you don't want to fade into.
   * Default: false
   */
  fadeEdges?: FadeEdges
  /** Fill color for the area gradient start. Default: var(--chart-line-primary) */
  fill?: string
  /** Fill opacity at the top of the area. Default: 0.4 */
  fillOpacity?: number
  /**
   * Vertical extent of the fill gradient (0–1). `1` fades across the full
   * height; lower values compress the gradient toward the top.
   */
  gradientSpan?: number
  /** Gradient opacity at bottom (0 = fully transparent). Default: 0 */
  gradientToOpacity?: number
  /**
   * Show the loading pulse overlay. Default: follows chart loading phase.
   * Set `false` to disable even during loading.
   */
  loading?: boolean
  /** Override pulse animation mode (loop / exit / enter). */
  loadingPulseMode?: LineLoadingPulseMode
  /** Pulse stroke color while chart is loading. Default: var(--foreground) */
  loadingStroke?: string
  /** Pulse stroke opacity while chart is loading. Default: 0.5 */
  loadingStrokeOpacity?: number
  /**
   * Loading animation while the chart is in loading status: the default
   * traveling `"pulse"`, or a diagonal `"sweep"` shimmer across the skeleton
   * area. Default: `"pulse"`.
   */
  loadingStyle?: LoadingStyle
  /** Whether to show highlight segment on hover. Default: true */
  showHighlight?: boolean
  /** Whether to show the stroke line. Default: true */
  showLine?: boolean
  /** Stroke color for the line. Default: same as fill */
  stroke?: string
  /** Stroke width. Default: 2 */
  strokeWidth?: number
  /** Y-scale group id (Recharts `yAxisId`). Default: `"left"`. */
  yAxisId?: string | number
}

function useAreaLoadingPulseState(
  chartPhase: ChartPhase,
  loading: boolean | undefined,
  loadingPulseMode: LineLoadingPulseMode | undefined,
  notifyLoadingPulseComplete?: () => void
) {
  const phasePulseMode = resolveLineLoadingPulseMode(chartPhase)
  const pulseMode = loading === false ? null : (loadingPulseMode ?? (loading === true ? 'loop' : phasePulseMode))
  const showLoadingPulse = pulseMode != null
  const showSeriesContent = chartPhase === 'revealing' || chartPhase === 'ready' || chartPhase === 'exitingReady'
  const [pulseEpoch, setPulseEpoch] = useState(0)

  const handleLoadingPulseComplete = useCallback(() => {
    if (pulseMode === 'loop') {
      window.setTimeout(() => {
        setPulseEpoch((epoch) => epoch + 1)
      }, LINE_LOADING_LOOP_PAUSE_MS)
      return
    }
    notifyLoadingPulseComplete?.()
  }, [notifyLoadingPulseComplete, pulseMode])

  return {
    handleLoadingPulseComplete,
    pulseMode,
    pulseEpoch,
    showLoadingPulse,
    showSeriesContent
  }
}

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: mirrors Line series layout (fill, stroke, pulse)
export function Area({
  dataKey,
  yAxisId,
  fill = chartCssVars.linePrimary,
  fillOpacity = 0.4,
  stroke,
  strokeWidth = 2,
  curve = curveMonotoneX,
  animate = true,
  showLine = true,
  showHighlight = true,
  gradientToOpacity = 0,
  gradientSpan = 1,
  fadeEdges = false,
  loading,
  loadingStroke = chartCssVars.foreground,
  loadingStrokeOpacity = 0.5,
  loadingPulseMode,
  loadingStyle = 'pulse'
}: AreaProps) {
  // Stable slice only: hover state lives inside `<SeriesHoverDim>` and
  // `<HighlightSegment>` so this component does not re-render on cursor motion.
  // The reveal-clip is a single shared clipPath at the chart-shell level
  // (`time-series-chart-shell.tsx`).
  const {
    renderData,
    xScale,
    innerHeight,
    innerWidth,
    xAccessor,
    chartPhase,
    notifyLoadingPulseComplete,
    yDomainTweenDuration
  } = useChartStable()
  const yScale = useYScale(yAxisId)
  const { handleLoadingPulseComplete, pulseMode, pulseEpoch, showLoadingPulse, showSeriesContent } =
    useAreaLoadingPulseState(chartPhase, loading, loadingPulseMode, notifyLoadingPulseComplete)

  const pathRef = useRef<SVGPathElement>(null)

  // Unique IDs for this area
  const uniqueId = useId()
  const gradientId = `area-gradient-${dataKey}-${uniqueId}`
  const strokeGradientId = `area-stroke-gradient-${dataKey}-${uniqueId}`
  const edgeMaskId = `area-edge-mask-${dataKey}-${uniqueId}`
  const edgeGradientId = `${edgeMaskId}-gradient`

  const isPatternFill = fill.startsWith('url(')
  const showAreaFill = isPatternFill || fillOpacity > 0
  const areaFill = isPatternFill ? fill : `url(#${gradientId})`

  // Resolved stroke color (defaults to fill; pattern URLs need a real color)
  const resolvedStroke = stroke || (isPatternFill ? chartCssVars.linePrimary : fill)

  const getY = useCallback(
    (d: Record<string, unknown>) => {
      const value = d[dataKey]
      return typeof value === 'number' ? (yScale(value) ?? 0) : 0
    },
    [dataKey, yScale]
  )
  const isDefined = useCallback((datum: Record<string, unknown>) => isAreaDatumDefined(datum, dataKey), [dataKey])

  // Same ready-phase data morph as Line — used when range filters refresh data.
  // Gaps disable the morph so AreaClosed/LinePath can respect `defined`.
  const useDataTransitionPath = animate && chartPhase === 'ready' && renderData.every(isDefined)
  const baselineY = useMemo(() => {
    const range = yScale.range() as number[]
    return range[0] ?? innerHeight
  }, [innerHeight, yScale])
  const { pathD: animatedPathD, areaPathD: animatedAreaPathD } = useAnimatedSeriesPath({
    baselineY,
    chartPhase,
    curve,
    dataKey,
    durationMs: yDomainTweenDuration,
    enabled: useDataTransitionPath,
    innerWidth,
    renderData,
    xAccessor,
    xScale,
    yScale
  })

  // The stroke gradient is only emitted when at least one edge fades, so fall
  // back to the resolved solid color otherwise — avoids an invalid url(#...).
  const fadeSides = resolveFadeSides(fadeEdges)
  const useViewportEdgeFade = fadeSides.any && !isPatternFill
  let strokePaint = resolvedStroke
  if (!useViewportEdgeFade && fadeSides.any) {
    strokePaint = `url(#${strokeGradientId})`
  }
  const highlightEnabled = showHighlight && showLine && !showLoadingPulse && showSeriesContent
  const showSeriesStroke = showSeriesContent && showLine
  const visibleStroke = showSeriesStroke ? strokePaint : 'transparent'
  const shouldMeasurePath = showLine && (showSeriesContent || showLoadingPulse)
  const useAnimatedFill = useDataTransitionPath && animatedAreaPathD.length > 0
  const useAnimatedStroke = useDataTransitionPath && animatedPathD.length > 0

  let areaFillLayer: ReactNode = null
  if (showSeriesContent && showAreaFill) {
    areaFillLayer = useAnimatedFill ? (
      <path d={animatedAreaPathD} fill={areaFill} />
    ) : (
      <AreaClosed
        curve={curve}
        data={renderData}
        defined={isDefined}
        fill={areaFill}
        x={(d) => xScale(xAccessor(d)) ?? 0}
        y={getY}
        yScale={yScale}
      />
    )
  }

  let areaStrokeLayer: ReactNode = null
  if (shouldMeasurePath) {
    areaStrokeLayer = useAnimatedStroke ? (
      <path
        d={animatedPathD}
        fill="none"
        ref={pathRef}
        stroke={visibleStroke}
        strokeLinecap="round"
        strokeWidth={strokeWidth}
      />
    ) : (
      <LinePath
        curve={curve}
        data={renderData}
        defined={isDefined}
        innerRef={pathRef}
        stroke={visibleStroke}
        strokeLinecap="round"
        strokeWidth={strokeWidth}
        x={(d) => xScale(xAccessor(d)) ?? 0}
        y={getY}
      />
    )
  }

  const seriesLayers = (
    <>
      {areaFillLayer}
      {areaStrokeLayer}
    </>
  )

  // Sweep style owns all loading modes (loop + the exit/enter transitions),
  // drawing its own silhouette; the pulse covers the default style.
  const sweepLoading = showLoadingPulse && innerWidth > 0 && loadingStyle === 'sweep'
  const pulseLoading = showLoadingPulse && innerWidth > 0 && !sweepLoading
  const pulsePathD = pulseLoading ? (pathRef.current?.getAttribute('d') ?? null) : null

  return (
    <>
      <AreaGradientDefs
        edgeGradientId={edgeGradientId}
        edgeMaskId={edgeMaskId}
        fadeEdges={fadeEdges}
        fill={fill}
        fillOpacity={fillOpacity}
        gradientId={gradientId}
        gradientSpan={gradientSpan}
        gradientToOpacity={gradientToOpacity}
        innerHeight={innerHeight}
        innerWidth={innerWidth}
        isPatternFill={isPatternFill}
        resolvedStroke={resolvedStroke}
        strokeGradientId={strokeGradientId}
      />

      <SeriesHoverDim dimOpacity={0.6} enabled={showHighlight}>
        {useViewportEdgeFade ? <g mask={`url(#${edgeMaskId})`}>{seriesLayers}</g> : seriesLayers}
      </SeriesHoverDim>

      {/* Highlight segment on hover — isolated hover subscriber. */}
      <HighlightSegment
        enabled={highlightEnabled}
        height={innerHeight}
        pathRef={pathRef}
        stroke={resolvedStroke}
        strokeWidth={strokeWidth}
      />

      {sweepLoading ? (
        <LineLoadingSweep
          curve={curve}
          key="loading-sweep"
          mode={pulseMode ?? 'loop'}
          onTransitionComplete={handleLoadingPulseComplete}
          stroke={loadingStroke}
          strokeOpacity={loadingStrokeOpacity}
          strokeWidth={strokeWidth}
          withArea
        />
      ) : null}
      {pulsePathD ? (
        <LineLoadingPulseStroke
          key="loading-pulse"
          loopEpoch={pulseEpoch}
          mode={pulseMode ?? undefined}
          onCycleComplete={handleLoadingPulseComplete}
          pathD={pulsePathD}
          stroke={loadingStroke}
          strokeOpacity={loadingStrokeOpacity}
          strokeWidth={strokeWidth}
        />
      ) : null}
    </>
  )
}

Area.displayName = 'Area'

export default Area
