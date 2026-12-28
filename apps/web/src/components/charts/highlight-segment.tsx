'use client'

import { motion } from 'motion/react'
import { type RefObject, useId } from 'react'
import { useChartStable } from './chart-context'
import { useHighlightSegment } from './use-highlight-segment'

// Hover-highlight overlay: re-strokes the base path `d`, clipped to a vertical
// band whose x/width spring to track the hovered point, so only the segment
// around the dot shows brighter. Owns the `useHighlightSegment` subscription
// so the parent <Area> / <Line> can stay on the stable context slice.

export interface HighlightSegmentProps {
  /** Caller already gated `showHighlight && showLine`; this just routes through. */
  enabled: boolean
  /** Plot height — the clip band spans it fully. */
  height: number
  /** Ref to the rendered base stroke `<path>` — its `d` is re-used verbatim. */
  pathRef: RefObject<SVGPathElement | null>
  stroke: string
  strokeWidth: number
}

export function HighlightSegment({ enabled, pathRef, stroke, strokeWidth, height }: HighlightSegmentProps) {
  const { isLoaded } = useChartStable()
  const { xSpring, widthSpring, isActive } = useHighlightSegment({ enabled })
  const clipId = useId()
  if (!(enabled && isActive && isLoaded && pathRef.current)) {
    return null
  }
  return (
    <>
      <defs>
        <clipPath id={clipId}>
          <motion.rect height={height} width={widthSpring} x={xSpring} y={0} />
        </clipPath>
      </defs>
      <motion.path
        animate={{ opacity: 1 }}
        clipPath={`url(#${clipId})`}
        d={pathRef.current.getAttribute('d') || ''}
        exit={{ opacity: 0 }}
        fill="none"
        initial={{ opacity: 0 }}
        stroke={stroke}
        strokeLinecap="round"
        strokeWidth={strokeWidth}
        transition={{ duration: 0.4, ease: 'easeInOut' }}
      />
    </>
  )
}

HighlightSegment.displayName = 'HighlightSegment'

export default HighlightSegment
