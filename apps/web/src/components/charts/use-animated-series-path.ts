'use client'

import type { CurveFactory } from 'd3-shape'
import { animate, useReducedMotion } from 'motion/react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { LINE_LOADING_PULSE_EASE } from './line-loading-timing'
import {
  computeSeriesPathPoints,
  interpolateSeriesPathPoints,
  type SeriesPathPoint,
  seriesAreaPathFromPoints,
  seriesPathFromPoints,
  seriesPathTransitionSignature
} from './series-path-utils'

export interface UseAnimatedSeriesPathOptions {
  /**
   * Baseline y for a closed area path (`seriesAreaPathFromPoints`). When set,
   * the hook also returns `areaPathD` that morphs with the stroke.
   */
  baselineY?: number
  chartPhase: string
  curve: CurveFactory
  dataKey: string
  durationMs: number
  enabled: boolean
  innerWidth: number
  renderData: Record<string, unknown>[]
  xAccessor: (datum: Record<string, unknown>) => Date
  xScale: (value: Date) => number | undefined
  yScale: (value: number) => number | undefined
}

const EMPTY_POINTS: SeriesPathPoint[] = []

export function useAnimatedSeriesPath({
  baselineY,
  renderData,
  xAccessor,
  xScale,
  yScale,
  dataKey,
  curve,
  chartPhase,
  durationMs,
  innerWidth,
  enabled
}: UseAnimatedSeriesPathOptions) {
  const reducedMotion = useReducedMotion()
  const [animatedPoints, setAnimatedPoints] = useState<SeriesPathPoint[] | null>(null)
  const displayedPointsRef = useRef<SeriesPathPoint[] | null>(null)
  const animatingRef = useRef(false)

  const xScaleDomain = useMemo(() => {
    if (!enabled) {
      return [new Date(0), new Date(0)] as [Date, Date]
    }
    const scaleWithDomain = xScale as { domain?: () => [Date, Date] }
    return scaleWithDomain.domain?.() ?? [new Date(0), new Date(0)]
  }, [enabled, xScale])

  const transitionSignature = useMemo(() => {
    if (!enabled) {
      return ''
    }
    return seriesPathTransitionSignature({
      renderData,
      xAccessor,
      dataKey,
      innerWidth,
      xDomainMin: xScaleDomain[0]?.getTime?.() ?? 0,
      xDomainMax: xScaleDomain[1]?.getTime?.() ?? 0
    })
  }, [enabled, renderData, xAccessor, dataKey, innerWidth, xScaleDomain])

  const targetPoints = useMemo(
    () => (enabled ? computeSeriesPathPoints(renderData, xAccessor, xScale, yScale, dataKey) : EMPTY_POINTS),
    [enabled, renderData, xAccessor, xScale, yScale, dataKey]
  )

  const targetPointsRef = useRef(targetPoints)
  targetPointsRef.current = targetPoints
  const prevTransitionSignatureRef = useRef(transitionSignature)
  const hasData = renderData.length > 0

  useEffect(() => {
    const shouldAnimate = enabled && !reducedMotion && chartPhase === 'ready' && durationMs > 0 && hasData

    if (!shouldAnimate) {
      animatingRef.current = false
      setAnimatedPoints(null)
      displayedPointsRef.current = targetPointsRef.current
      prevTransitionSignatureRef.current = transitionSignature
      return
    }

    if (prevTransitionSignatureRef.current === transitionSignature) {
      setAnimatedPoints(null)
      displayedPointsRef.current = targetPointsRef.current
      return
    }
    prevTransitionSignatureRef.current = transitionSignature

    const fromPoints = displayedPointsRef.current ?? targetPointsRef.current
    if (fromPoints.length === 0) {
      displayedPointsRef.current = targetPointsRef.current
      setAnimatedPoints(null)
      return
    }

    animatingRef.current = true
    const fromSnapshot = fromPoints

    const control = animate(0, 1, {
      duration: durationMs / 1000,
      ease: [...LINE_LOADING_PULSE_EASE],
      onUpdate: (progress) => {
        const next = interpolateSeriesPathPoints(fromSnapshot, targetPointsRef.current, progress)
        displayedPointsRef.current = next
        setAnimatedPoints(next)
      },
      onComplete: () => {
        animatingRef.current = false
        displayedPointsRef.current = targetPointsRef.current
        setAnimatedPoints(null)
      }
    })

    return () => {
      control.stop()
      animatingRef.current = false
    }
  }, [transitionSignature, chartPhase, durationMs, enabled, reducedMotion, hasData])

  useEffect(() => {
    if (!animatingRef.current) {
      displayedPointsRef.current = targetPoints
    }
  }, [targetPoints])

  const activePoints = animatedPoints ?? targetPoints
  const pathD = useMemo(
    () => (enabled ? seriesPathFromPoints(activePoints, curve) : ''),
    [enabled, activePoints, curve]
  )
  const areaPathD = useMemo(() => {
    if (!enabled || baselineY == null) {
      return ''
    }
    return seriesAreaPathFromPoints(activePoints, curve, baselineY)
  }, [enabled, activePoints, baselineY, curve])

  return {
    areaPathD,
    pathD,
    isPathAnimating: animatedPoints != null
  }
}
