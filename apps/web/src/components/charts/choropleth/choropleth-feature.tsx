'use client'

import { geoCentroid } from 'd3-geo'
import { motion, useTransform } from 'motion/react'
import { type MouseEvent, memo, useCallback, useMemo } from 'react'
import { useEnterComplete } from '../use-enter-complete'
import { useMountProgress } from '../use-mount-progress'
import {
  type ChoroplethFeature as ChoroplethFeatureType,
  defaultChoroplethColors,
  useChoroplethInteraction,
  useChoroplethStable
} from './choropleth-context'

export interface ChoroplethFeatureProps {
  fadedOpacity?: number
  fill?: string
  getFeatureColor?: (feature: ChoroplethFeatureType, index: number) => string
  getFeaturePattern?: (feature: ChoroplethFeatureType, index: number) => string | null | undefined
  patterns?: React.ReactNode
  stroke?: string
  strokeWidth?: number
}

interface FeatureRecord {
  centroid: { x: number; y: number } | null
  feature: ChoroplethFeatureType
  fill: string
  index: number
  path: string
}

function resolveFeatureFill(
  feature: ChoroplethFeatureType,
  index: number,
  fill: string | undefined,
  getFeatureColor: ChoroplethFeatureProps['getFeatureColor'],
  getFeaturePattern: ChoroplethFeatureProps['getFeaturePattern']
): string {
  const patternId = getFeaturePattern?.(feature, index)
  if (patternId) {
    return `url(#${patternId})`
  }
  if (fill) {
    return fill
  }
  if (getFeatureColor) {
    return getFeatureColor(feature, index)
  }
  return defaultChoroplethColors[index % defaultChoroplethColors.length] ?? 'var(--chart-1)'
}

const BaseFeaturePaths = memo(function BaseFeaturePaths({
  records,
  stroke,
  strokeWidth,
  onPathEnter,
  onPathLeave
}: {
  records: FeatureRecord[]
  stroke: string
  strokeWidth: number
  onPathEnter: (event: MouseEvent<SVGPathElement>) => void
  onPathLeave: () => void
}) {
  return (
    <>
      {records.map((record) => (
        // biome-ignore lint/a11y/noStaticElementInteractions: SVG path used as hover hitbox
        <path
          className="cursor-pointer"
          d={record.path}
          data-feature-index={record.index}
          fill={record.fill}
          key={`base-${record.index}`}
          onMouseEnter={onPathEnter}
          onMouseLeave={onPathLeave}
          stroke={stroke}
          strokeWidth={strokeWidth}
        />
      ))}
    </>
  )
})

const StaticFeatureLayer = memo(function StaticFeatureLayer({
  records,
  recordsByIndex,
  stroke,
  strokeWidth,
  baseOpacity,
  dimOpacity,
  hoveredIndex,
  onPathEnter,
  onPathLeave
}: {
  records: FeatureRecord[]
  recordsByIndex: Map<number, FeatureRecord>
  stroke: string
  strokeWidth: number
  baseOpacity: number
  dimOpacity: number
  hoveredIndex: number | null
  onPathEnter: (event: MouseEvent<SVGPathElement>) => void
  onPathLeave: () => void
}) {
  const isDimmed = hoveredIndex !== null
  const highlighted = isDimmed ? recordsByIndex.get(hoveredIndex) : undefined

  return (
    <>
      <g opacity={isDimmed ? dimOpacity : baseOpacity} style={{ transition: 'opacity 0.18s ease-out' }}>
        <BaseFeaturePaths
          onPathEnter={onPathEnter}
          onPathLeave={onPathLeave}
          records={records}
          stroke={stroke}
          strokeWidth={strokeWidth}
        />
      </g>
      {highlighted ? (
        <path
          d={highlighted.path}
          fill={highlighted.fill}
          key={`highlight-${highlighted.index}`}
          opacity={1}
          pointerEvents="none"
          stroke={stroke}
          strokeWidth={strokeWidth}
        />
      ) : null}
    </>
  )
})

const EnterFeatureLayer = memo(function EnterFeatureLayer({
  records,
  recordsByIndex,
  stroke,
  strokeWidth,
  baseOpacity,
  dimOpacity,
  hoveredIndex,
  onPathEnter,
  onPathLeave,
  revealEpoch
}: {
  records: FeatureRecord[]
  recordsByIndex: Map<number, FeatureRecord>
  stroke: string
  strokeWidth: number
  baseOpacity: number
  dimOpacity: number
  hoveredIndex: number | null
  onPathEnter: (event: MouseEvent<SVGPathElement>) => void
  onPathLeave: () => void
  revealEpoch: number
}) {
  const { enterTransition, animationDuration } = useChoroplethStable()
  const mountProgress = useMountProgress(enterTransition, 0, `choropleth-layer-${revealEpoch}`)
  const enterComplete = useEnterComplete(mountProgress)
  const layerOpacity = useTransform(mountProgress, (t) => t * baseOpacity)

  if (enterComplete) {
    return (
      <StaticFeatureLayer
        baseOpacity={baseOpacity}
        dimOpacity={dimOpacity}
        hoveredIndex={hoveredIndex}
        onPathEnter={onPathEnter}
        onPathLeave={onPathLeave}
        records={records}
        recordsByIndex={recordsByIndex}
        stroke={stroke}
        strokeWidth={strokeWidth}
      />
    )
  }

  return (
    <motion.g
      key={`enter-${revealEpoch}`}
      opacity={layerOpacity}
      transition={{
        duration: animationDuration / 1000,
        ease: 'easeOut'
      }}
    >
      <BaseFeaturePaths
        onPathEnter={onPathEnter}
        onPathLeave={onPathLeave}
        records={records}
        stroke={stroke}
        strokeWidth={strokeWidth}
      />
    </motion.g>
  )
})

export const ChoroplethFeature = memo(function ChoroplethFeature({
  fill,
  stroke = 'var(--background)',
  strokeWidth = 0.5,
  fadedOpacity = 0.4,
  getFeatureColor,
  patterns,
  getFeaturePattern
}: ChoroplethFeatureProps) {
  const { features, featurePaths, pathGenerator, projectPoint, isLoaded, revealEpoch, width, height } =
    useChoroplethStable()
  const { hoveredFeatureIndex, setHoveredFeatureIndex, setTooltipData } = useChoroplethInteraction()

  // Compute geographic centroids once per GeoJSON features reference (independent of viewport size).
  const rawCentroids = useMemo<([number, number] | null)[]>(() => {
    return features.map((feature) => {
      try {
        const centroid = geoCentroid(feature)
        if (centroid && !Number.isNaN(centroid[0]) && !Number.isNaN(centroid[1])) {
          return centroid as [number, number]
        }
      } catch {
        // Some geometries may not have valid centroids
      }
      return null
    })
  }, [features])

  const featureCentroids = useMemo(() => {
    const padding = 60
    return rawCentroids.map((centroid) => {
      if (!centroid) {
        return null
      }
      const projected = projectPoint(centroid)
      if (!projected) {
        return null
      }
      return {
        x: Math.max(padding, Math.min(width - padding, projected[0])),
        y: Math.max(padding, Math.min(height - padding, projected[1]))
      }
    })
  }, [rawCentroids, projectPoint, width, height])

  const { records, recordsByIndex } = useMemo(() => {
    const items: FeatureRecord[] = []
    const byIndex = new Map<number, FeatureRecord>()
    for (let index = 0; index < features.length; index++) {
      const feature = features[index]
      if (!feature) {
        continue
      }

      const path = featurePaths[index] ?? pathGenerator(feature)
      if (!path) {
        continue
      }

      const record: FeatureRecord = {
        index,
        path,
        fill: resolveFeatureFill(feature, index, fill, getFeatureColor, getFeaturePattern),
        feature,
        centroid: featureCentroids[index] ?? null
      }
      items.push(record)
      byIndex.set(index, record)
    }
    return { records: items, recordsByIndex: byIndex }
  }, [featureCentroids, featurePaths, features, fill, getFeatureColor, getFeaturePattern, pathGenerator])

  const handlePathEnter = useCallback(
    (event: MouseEvent<SVGPathElement>) => {
      const index = Number(event.currentTarget.dataset.featureIndex)
      if (Number.isNaN(index)) {
        return
      }
      const record = recordsByIndex.get(index)
      if (!record) {
        return
      }
      setHoveredFeatureIndex(record.index)
      setTooltipData({
        featureIndex: record.index,
        x: record.centroid?.x ?? width / 2,
        y: record.centroid?.y ?? height / 2,
        feature: record.feature
      })
    },
    [height, recordsByIndex, setHoveredFeatureIndex, setTooltipData, width]
  )

  const handlePathLeave = useCallback(() => {
    setHoveredFeatureIndex(null)
    setTooltipData(null)
  }, [setHoveredFeatureIndex, setTooltipData])

  const layerProps = {
    baseOpacity: 0.85,
    dimOpacity: fadedOpacity,
    hoveredIndex: hoveredFeatureIndex,
    onPathEnter: handlePathEnter,
    onPathLeave: handlePathLeave,
    records,
    recordsByIndex,
    stroke,
    strokeWidth
  }

  return (
    <g className="choropleth-features">
      {patterns ? <defs>{patterns}</defs> : null}
      {isLoaded ? (
        <StaticFeatureLayer {...layerProps} />
      ) : (
        <EnterFeatureLayer {...layerProps} revealEpoch={revealEpoch} />
      )}
    </g>
  )
})

ChoroplethFeature.displayName = 'ChoroplethFeature'

export default ChoroplethFeature
