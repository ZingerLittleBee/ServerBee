// Tabs keep the previous shadcn/Base UI look; only the active indicator uses
// beUI-style spring layoutId motion (https://beui.dev/components/motion/tabs).

import { MotionConfig, motion, useReducedMotion } from 'motion/react'
import {
  type CSSProperties,
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useId,
  useMemo,
  useState
} from 'react'
import { SPRING_INDICATOR } from '@/lib/ease'
import { cn } from '@/lib/utils'

type TabsListVariant = 'default' | 'line'

interface TabsContextValue {
  animated: boolean
  layoutId: string
  setValue: (value: string) => void
  value: string
}

const TabsContext = createContext<TabsContextValue | null>(null)
const TabsListVariantContext = createContext<TabsListVariant>('default')

function useTabs() {
  const ctx = useContext(TabsContext)
  if (!ctx) {
    throw new Error('Tabs.* must be used inside <Tabs>')
  }
  return ctx
}

export function Tabs({
  animated = true,
  children,
  className,
  defaultValue,
  onValueChange,
  value
}: {
  /** When false, the active indicator snaps with no layoutId spring. Default true. */
  animated?: boolean
  children: ReactNode
  className?: string
  defaultValue?: string
  onValueChange?: (value: string) => void
  value?: string
}) {
  const [internal, setInternal] = useState(defaultValue ?? '')
  const layoutId = useId()
  const reduce = useReducedMotion()
  const controlled = value !== undefined
  const current = controlled ? value : internal
  const setValue = useCallback(
    (next: string) => {
      if (!controlled) {
        setInternal(next)
      }
      onValueChange?.(next)
    },
    [controlled, onValueChange]
  )
  const motionEnabled = animated && !reduce
  const contextValue = useMemo(
    () => ({ animated: motionEnabled, layoutId, setValue, value: current }),
    [current, layoutId, motionEnabled, setValue]
  )

  return (
    <MotionConfig transition={motionEnabled ? SPRING_INDICATOR : { duration: 0 }}>
      <TabsContext.Provider value={contextValue}>
        {/* layoutRoot: indicator layoutId measures in page coordinates; inside
            scrolled containers that would replay scroll as movement. Scope
            projection to the Tabs wrapper so the pill only travels in-list. */}
        <motion.div
          className={cn('flex flex-col gap-2', className)}
          data-slot="tabs"
          layoutRoot={motionEnabled || undefined}
        >
          {children}
        </motion.div>
      </TabsContext.Provider>
    </MotionConfig>
  )
}

export function TabsList({
  children,
  className,
  variant = 'default'
}: {
  children: ReactNode
  className?: string
  variant?: TabsListVariant
}) {
  return (
    <TabsListVariantContext.Provider value={variant}>
      <div
        className={cn(
          'inline-flex h-8 w-fit items-center justify-center rounded-lg p-[3px] text-muted-foreground',
          variant === 'default' && 'bg-muted',
          variant === 'line' && 'gap-1 rounded-none bg-transparent',
          className
        )}
        data-slot="tabs-list"
        data-variant={variant}
        role="tablist"
      >
        {children}
      </div>
    </TabsListVariantContext.Provider>
  )
}

function TabsIndicator({
  animated,
  className,
  layoutId,
  style
}: {
  animated: boolean
  className: string
  layoutId: string
  style?: CSSProperties
}) {
  if (animated) {
    return <motion.span className={className} layoutId={layoutId} style={style} />
  }
  return <span className={className} style={style} />
}

export function TabsTrigger({
  children,
  className,
  indicatorClassName,
  value
}: {
  children: ReactNode
  className?: string
  indicatorClassName?: string
  value: string
}) {
  const { animated, layoutId, setValue, value: current } = useTabs()
  const listVariant = useContext(TabsListVariantContext)
  const active = current === value

  if (listVariant === 'line') {
    return (
      <button
        aria-selected={active}
        className={cn(
          'relative inline-flex h-[calc(100%-1px)] flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-md border border-transparent px-1.5 py-0.5 font-medium text-sm',
          'text-foreground/60 transition-colors hover:text-foreground',
          'focus-visible:border-ring focus-visible:outline-1 focus-visible:outline-ring focus-visible:ring-[3px] focus-visible:ring-ring/50',
          'disabled:pointer-events-none disabled:opacity-50',
          'dark:text-muted-foreground dark:hover:text-foreground',
          "[&_svg:not([class*='size-'])]:size-4 [&_svg]:pointer-events-none [&_svg]:shrink-0",
          active && 'text-foreground dark:text-foreground',
          className
        )}
        data-slot="tabs-trigger"
        onClick={() => setValue(value)}
        role="tab"
        type="button"
      >
        {children}
        {active ? (
          <TabsIndicator
            animated={animated}
            className={cn('absolute inset-x-0 bottom-[-5px] h-0.5 bg-foreground', indicatorClassName)}
            layoutId={layoutId}
          />
        ) : null}
      </button>
    )
  }

  return (
    <div className="relative h-[calc(100%-1px)] flex-1">
      {active ? (
        <TabsIndicator
          animated={animated}
          className={cn(
            'absolute inset-0 rounded-md bg-background shadow-sm',
            'dark:border dark:border-input dark:bg-input/30',
            indicatorClassName
          )}
          layoutId={layoutId}
          style={{ borderRadius: 6 }}
        />
      ) : null}
      <button
        aria-selected={active}
        className={cn(
          'relative z-10 inline-flex h-full w-full items-center justify-center gap-1.5 whitespace-nowrap rounded-md border border-transparent px-1.5 py-0.5 font-medium text-sm',
          'bg-transparent text-foreground/60 transition-colors hover:text-foreground',
          'focus-visible:border-ring focus-visible:outline-1 focus-visible:outline-ring focus-visible:ring-[3px] focus-visible:ring-ring/50',
          'disabled:pointer-events-none disabled:opacity-50',
          'dark:text-muted-foreground dark:hover:text-foreground',
          "[&_svg:not([class*='size-'])]:size-4 [&_svg]:pointer-events-none [&_svg]:shrink-0",
          active && 'text-foreground dark:text-foreground',
          className
        )}
        data-slot="tabs-trigger"
        onClick={() => setValue(value)}
        role="tab"
        type="button"
      >
        {children}
      </button>
    </div>
  )
}

export function TabsContent({
  children,
  className,
  value
}: {
  children: ReactNode
  className?: string
  value: string
}) {
  const { value: current } = useTabs()
  const active = current === value
  const [hasBeenActive, setHasBeenActive] = useState(active)

  if (active && !hasBeenActive) {
    setHasBeenActive(true)
  }

  if (!(active || hasBeenActive)) {
    return null
  }

  return (
    <div className={cn('flex-1 text-sm outline-none', className)} data-slot="tabs-content" hidden={!active}>
      {children}
    </div>
  )
}
