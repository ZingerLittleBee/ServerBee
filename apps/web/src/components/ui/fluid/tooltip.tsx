'use client'

import * as TooltipPrimitive from '@radix-ui/react-tooltip'
import { motion } from 'motion/react'
import { type ReactNode, useEffect, useState } from 'react'
import { fontWeights } from '@/lib/fluid/font-weight'
import { useShape } from '@/lib/fluid/shape-context'
import { exitFallbackMs, spring } from '@/lib/fluid/springs'
import { cn } from '@/lib/utils'

const DEFAULT_DELAY = 200

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

type TooltipSide = 'top' | 'right' | 'bottom' | 'left'

interface TooltipProps {
  children: React.ReactElement
  className?: string
  content: ReactNode
  /** Hover delay before this tooltip opens, in ms. Defaults to 200. */
  delayDuration?: number
  /** When true, forces the tooltip open. When false, forces it closed. When undefined, uses default hover/focus behavior. */
  forceOpen?: boolean
  /** Called when the tooltip's internal open state changes (before forceOpen is applied). */
  onOpenChange?: (open: boolean) => void
  side?: TooltipSide
  sideOffset?: number
}

// ---------------------------------------------------------------------------
// Animation helpers
// ---------------------------------------------------------------------------

function getSlideOffset(side: TooltipSide) {
  switch (side) {
    case 'top':
      return { y: 4 }
    case 'bottom':
      return { y: -4 }
    case 'left':
      return { x: 4 }
    case 'right':
      return { x: -4 }
  }
}

// ---------------------------------------------------------------------------
// Tooltip
// ---------------------------------------------------------------------------

function Tooltip({
  content,
  children,
  side = 'top',
  sideOffset = 8,
  delayDuration,
  className,
  forceOpen,
  onOpenChange: onOpenChangeProp
}: TooltipProps) {
  const [internalOpen, setInternalOpen] = useState(false)
  const open = forceOpen !== undefined ? forceOpen : internalOpen
  const [mounted, setMounted] = useState(false)
  const shape = useShape()

  useEffect(() => {
    if (open) {
      setMounted(true)
    }
  }, [open])

  // Fallback release for the deferred unmount: onAnimationComplete is the
  // primary signal, but rAF-driven animation callbacks can stall in
  // throttled/background tabs. The exit tween runs at spring.fast.exit, so
  // the fallback tracks that tier.
  useEffect(() => {
    if (open) {
      return
    }
    const id = setTimeout(() => setMounted(false), exitFallbackMs(spring.fast))
    return () => clearTimeout(id)
  }, [open])

  const handleExitComplete = () => {
    if (!open) {
      setMounted(false)
    }
  }

  const slideOffset = getSlideOffset(side)

  return (
    <TooltipPrimitive.Provider delayDuration={delayDuration ?? DEFAULT_DELAY}>
      <TooltipPrimitive.Root
        delayDuration={delayDuration}
        onOpenChange={(v) => {
          setInternalOpen(v)
          onOpenChangeProp?.(v)
        }}
        open={open}
      >
        <TooltipPrimitive.Trigger asChild>{children}</TooltipPrimitive.Trigger>
        {mounted && (
          <TooltipPrimitive.Portal forceMount>
            <TooltipPrimitive.Content className="z-50" forceMount side={side} sideOffset={sideOffset}>
              <motion.div
                animate={{
                  opacity: open ? 1 : 0,
                  x: 0,
                  y: 0
                }}
                className={cn(
                  // Trim recenters the label; the padding bump only applies
                  // where text-box is supported, keeping the same overall
                  // height (~26px) as untrimmed browsers.
                  'bg-foreground px-2 py-1 text-[12px] text-background',
                  '[text-box:trim-both_cap_alphabetic] supports-[text-box:trim-both]:py-2',
                  shape.bg,
                  className
                )}
                initial={{ opacity: 0, ...slideOffset }}
                onAnimationComplete={handleExitComplete}
                style={{ fontVariationSettings: fontWeights.medium }}
                transition={open ? spring.fast : spring.fast.exit}
              >
                {content}
              </motion.div>
            </TooltipPrimitive.Content>
          </TooltipPrimitive.Portal>
        )}
      </TooltipPrimitive.Root>
    </TooltipPrimitive.Provider>
  )
}

export { Tooltip }
export type { TooltipProps, TooltipSide }
