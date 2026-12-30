'use client'

import { ParentSize } from '@visx/responsive'
import type { TransformMatrix } from '@visx/zoom'
import { Zoom } from '@visx/zoom'
import { geoMercator, geoPath } from 'd3-geo'
import type { FeatureCollection, Geometry } from 'geojson'
import type { Transition } from 'motion/react'
import React, { memo, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { cn } from '@/lib/utils'
import {
  type ChoroplethFeature,
  type ChoroplethFeatureProperties,
  ChoroplethInteractionShell,
  ChoroplethStableProvider,
  ChoroplethZoomContext,
  type Margin,
  useChoroplethInteraction,
  type ZoomInstance
} from './choropleth-context'
import { ChoroplethFeature as ChoroplethFeatureLayer } from './choropleth-feature'
import { ChoroplethTooltip as ChoroplethTooltipLayer } from './choropleth-tooltip'

export interface ChoroplethChartProps {
  /** Animation duration in milliseconds. Default: 800 */
  animationDuration?: number
  /** Aspect ratio as "width / height". Default: "16 / 9" */
  aspectRatio?: string
  /** Center coordinates [longitude, latitude]. Default: [0, 20] */
  center?: [number, number]
  /** Child components (ChoroplethFeature, ChoroplethTooltip) */
  children: ReactNode
  /** Additional class name for the container */
  className?: string
  /** GeoJSON FeatureCollection data */
  data: FeatureCollection<Geometry, ChoroplethFeatureProperties>
  /** Motion enter transition (spring or cubic-bezier tween). */
  enterTransition?: Transition
  /** Initial zoom transform */
  initialZoom?: TransformMatrix
  /** Chart margins */
  margin?: Partial<Margin>
  /** Signature of motion URL state — triggers enter replay when it changes. */
  revealSignature?: string
  /** Projection scale. If not provided, auto-calculated based on width */
  scale?: number
  /** Translate offset [x, y]. If not provided, auto-calculated to center */
  translate?: [number, number]
  /** Enable zoom and pan. Default: false */
  zoomEnabled?: boolean
  /** Maximum zoom scale. Default: 4 */
  zoomMax?: number
  /** Minimum zoom scale. Default: 0.5 */
  zoomMin?: number
}

const DEFAULT_MARGIN: Margin = { top: 0, right: 0, bottom: 0, left: 0 }
const DEFAULT_CENTER: [number, number] = [0, 20]

// Known SVG component displayNames
const SVG_COMPONENT_NAMES = new Set(['ChoroplethFeature', 'ChoroplethTooltip'])

const SVG_COMPONENT_TYPES = new Set([ChoroplethFeatureLayer, ChoroplethTooltipLayer])

function resolveComponentType(type: unknown): unknown {
  if (typeof type === 'object' && type !== null && 'type' in type && (type as { type?: unknown }).type) {
    return (type as { type: unknown }).type
  }
  return type
}

function getComponentDisplayName(type: unknown): string | null {
  if (typeof type === 'function') {
    const fn = type as { displayName?: string; name?: string }
    return fn.displayName ?? fn.name ?? null
  }
  if (typeof type === 'object' && type !== null) {
    const wrapped = type as {
      displayName?: string
      type?: { displayName?: string; name?: string }
    }
    if (wrapped.displayName) {
      return wrapped.displayName
    }
    const inner = wrapped.type
    if (typeof inner === 'function') {
      const innerFn = inner as { displayName?: string; name?: string }
      return innerFn.displayName ?? innerFn.name ?? null
    }
  }
  return null
}

function isChoroplethSvgChild(type: unknown): boolean {
  if (SVG_COMPONENT_TYPES.has(type as never)) {
    return true
  }
  const resolved = resolveComponentType(type)
  if (resolved !== type && SVG_COMPONENT_TYPES.has(resolved as never)) {
    return true
  }
  const displayName = getComponentDisplayName(type)
  return displayName !== null && SVG_COMPONENT_NAMES.has(displayName)
}

// HTML elements that should render in overlay layer
const HTML_ELEMENTS = new Set(['div', 'span', 'button', 'p', 'a'])

// Separate children into SVG and overlay layers
function separateChildren(children: ReactNode): {
  svgChildren: React.ReactNode[]
  overlayChildren: React.ReactNode[]
} {
  const childArray = React.Children.toArray(children)
  const svgChildren: React.ReactNode[] = []
  const overlayChildren: React.ReactNode[] = []

  for (const child of childArray) {
    if (!React.isValidElement(child)) {
      svgChildren.push(child)
      continue
    }

    if (isChoroplethSvgChild(child.type)) {
      svgChildren.push(child)
    } else if (typeof child.type === 'string') {
      if (HTML_ELEMENTS.has(child.type)) {
        overlayChildren.push(child)
      } else {
        svgChildren.push(child)
      }
    } else {
      overlayChildren.push(child)
    }
  }

  return { svgChildren, overlayChildren }
}

const DEFAULT_INITIAL_ZOOM: TransformMatrix = {
  scaleX: 1,
  scaleY: 1,
  translateX: 0,
  translateY: 0,
  skewX: 0,
  skewY: 0
}

interface MercatorRenderProps {
  // biome-ignore lint/suspicious/noExplicitAny: visx geo projection bundle
  path: (geo: any) => string | null
  projection: (coords: [number, number]) => [number, number] | null | undefined
}

interface ChoroplethMercatorContentProps {
  animationDuration: number
  containerRef: React.RefObject<HTMLDivElement | null>
  data: FeatureCollection<Geometry, ChoroplethFeatureProperties>
  enterTransition?: Transition
  height: number
  innerHeight: number
  innerWidth: number
  isLoaded: boolean
  margin: Margin
  mercator: MercatorRenderProps
  overlayChildren: React.ReactNode[]
  revealEpoch: number
  svgChildren: React.ReactNode[]
  width: number
  zoom?: ZoomInstance<SVGSVGElement>
}

const ChoroplethSvg = memo(function ChoroplethSvg({
  height,
  width,
  svgChildren,
  zoom
}: {
  height: number
  width: number
  svgChildren: React.ReactNode[]
  zoom?: ZoomInstance<SVGSVGElement>
}) {
  const { setHoveredFeatureIndex, setTooltipData } = useChoroplethInteraction()

  const handleMouseLeave = useCallback(() => {
    setHoveredFeatureIndex(null)
    setTooltipData(null)
  }, [setHoveredFeatureIndex, setTooltipData])

  return (
    <svg
      aria-hidden="true"
      height={height}
      onMouseLeave={handleMouseLeave}
      ref={zoom?.containerRef}
      style={{
        contain: 'layout style paint',
        cursor: zoom?.isDragging ? 'grabbing' : 'grab',
        touchAction: 'none'
      }}
      width={width}
    >
      <g
        style={{
          transition: zoom?.isDragging ? 'none' : 'transform 0.18s ease-out'
        }}
        transform={zoom ? zoom.toString() : undefined}
      >
        {svgChildren}
      </g>
    </svg>
  )
})

const ChoroplethMercatorContent = memo(function ChoroplethMercatorContent({
  mercator,
  data,
  width,
  height,
  innerWidth,
  innerHeight,
  margin,
  animationDuration,
  enterTransition,
  revealEpoch,
  isLoaded,
  containerRef,
  svgChildren,
  overlayChildren,
  zoom
}: ChoroplethMercatorContentProps) {
  const featurePaths = useMemo(
    () => data.features.map((feature) => mercator.path(feature) ?? null) as (string | null)[],
    [data.features, mercator]
  )

  const pathGenerator = useCallback((feature: ChoroplethFeature) => mercator.path(feature) ?? undefined, [mercator])

  const projectPoint = useCallback(
    (coords: [number, number]): [number, number] | null => {
      const projected = mercator.projection(coords)
      if (!projected) {
        return null
      }
      return projected as [number, number]
    },
    [mercator]
  )

  const stableValue = useMemo(
    () => ({
      features: data.features,
      featureCollection: data,
      featurePaths,
      pathGenerator,
      projectPoint,
      width,
      height,
      innerWidth,
      innerHeight,
      margin,
      containerRef,
      isLoaded,
      animationDuration,
      enterTransition,
      revealEpoch
    }),
    [
      animationDuration,
      containerRef,
      data,
      enterTransition,
      featurePaths,
      height,
      innerHeight,
      innerWidth,
      isLoaded,
      margin,
      pathGenerator,
      projectPoint,
      revealEpoch,
      width
    ]
  )

  const zoomValue = useMemo(() => ({ zoom: zoom ?? null }), [zoom])

  return (
    <ChoroplethZoomContext.Provider value={zoomValue}>
      <ChoroplethStableProvider value={stableValue}>
        <ChoroplethInteractionShell>
          <div className="relative h-full w-full" ref={containerRef}>
            <ChoroplethSvg height={height} svgChildren={svgChildren} width={width} zoom={zoom} />
            {overlayChildren}
          </div>
        </ChoroplethInteractionShell>
      </ChoroplethStableProvider>
    </ChoroplethZoomContext.Provider>
  )
})

function ChoroplethChartInner({
  data,
  width,
  height,
  margin,
  animationDuration,
  enterTransition,
  revealSignature = '',
  scale: scaleProp,
  center,
  translate: translateProp,
  zoomEnabled,
  zoomMin,
  zoomMax,
  initialZoom,
  children
}: {
  data: FeatureCollection<Geometry, ChoroplethFeatureProperties>
  width: number
  height: number
  margin: Margin
  animationDuration: number
  enterTransition?: Transition
  revealSignature?: string
  scale?: number
  center: [number, number]
  translate?: [number, number]
  zoomEnabled: boolean
  zoomMin: number
  zoomMax: number
  initialZoom: TransformMatrix
  children: ReactNode
}) {
  const containerRef = useRef<HTMLDivElement>(null)
  const [isLoaded, setIsLoaded] = useState(false)
  const [revealEpoch, setRevealEpoch] = useState(0)

  const innerWidth = width - margin.left - margin.right
  const innerHeight = height - margin.top - margin.bottom

  const scale = scaleProp ?? (innerWidth / 630) * 100
  const centerLon = center[0]
  const centerLat = center[1]
  const translateX = translateProp ? translateProp[0] : innerWidth / 2 + margin.left
  const translateY = translateProp ? translateProp[1] : innerHeight / 2 + margin.top + 50

  const mercator = useMemo<MercatorRenderProps>(() => {
    const projection = geoMercator().scale(scale).translate([translateX, translateY]).center([centerLon, centerLat])
    const path = geoPath().projection(projection)
    return { path, projection }
  }, [centerLon, centerLat, scale, translateX, translateY])

  const { svgChildren, overlayChildren } = useMemo(() => separateChildren(children), [children])

  // biome-ignore lint/correctness/useExhaustiveDependencies: revealSignature
  useEffect(() => {
    setRevealEpoch((n) => n + 1)
    setIsLoaded(false)
    const timeout = setTimeout(() => {
      setIsLoaded(true)
    }, animationDuration)
    return () => clearTimeout(timeout)
  }, [animationDuration, revealSignature])

  if (width < 10 || height < 10) {
    return null
  }

  const mercatorContentProps = {
    animationDuration,
    containerRef,
    data,
    enterTransition,
    height,
    innerHeight,
    innerWidth,
    isLoaded,
    margin,
    mercator,
    overlayChildren,
    revealEpoch,
    svgChildren,
    width
  }

  if (zoomEnabled) {
    return (
      <Zoom<SVGSVGElement>
        height={height}
        initialTransformMatrix={initialZoom}
        scaleXMax={zoomMax}
        scaleXMin={zoomMin}
        scaleYMax={zoomMax}
        scaleYMin={zoomMin}
        wheelDelta={(event) => {
          const zoomScale = event.deltaY > 0 ? 0.95 : 1.05
          return { scaleX: zoomScale, scaleY: zoomScale }
        }}
        width={width}
      >
        {(zoom) => <ChoroplethMercatorContent {...mercatorContentProps} zoom={zoom} />}
      </Zoom>
    )
  }

  return <ChoroplethMercatorContent {...mercatorContentProps} />
}

export function ChoroplethChart({
  data,
  margin: marginProp,
  animationDuration = 800,
  enterTransition,
  revealSignature,
  aspectRatio = '16 / 9',
  scale,
  center = DEFAULT_CENTER,
  translate,
  zoomEnabled = false,
  zoomMin = 0.5,
  zoomMax = 4,
  initialZoom = DEFAULT_INITIAL_ZOOM,
  className = '',
  children
}: ChoroplethChartProps) {
  const margin = useMemo<Margin>(
    () => ({
      top: marginProp?.top ?? DEFAULT_MARGIN.top,
      right: marginProp?.right ?? DEFAULT_MARGIN.right,
      bottom: marginProp?.bottom ?? DEFAULT_MARGIN.bottom,
      left: marginProp?.left ?? DEFAULT_MARGIN.left
    }),
    [marginProp?.top, marginProp?.right, marginProp?.bottom, marginProp?.left]
  )

  return (
    <div className={cn('relative w-full', className)} style={{ aspectRatio }}>
      <ParentSize debounceTime={10}>
        {({ width, height }) =>
          width > 0 && height > 0 ? (
            <ChoroplethChartInner
              animationDuration={animationDuration}
              center={center}
              data={data}
              enterTransition={enterTransition}
              height={height}
              initialZoom={initialZoom}
              margin={margin}
              revealSignature={revealSignature}
              scale={scale}
              translate={translate}
              width={width}
              zoomEnabled={zoomEnabled}
              zoomMax={zoomMax}
              zoomMin={zoomMin}
            >
              {children}
            </ChoroplethChartInner>
          ) : null
        }
      </ParentSize>
    </div>
  )
}

ChoroplethChart.displayName = 'ChoroplethChart'

export default ChoroplethChart
