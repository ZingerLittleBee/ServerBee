import { act, renderHook } from '@testing-library/react'
import { curveLinear } from '@visx/curve'
import { beforeEach, describe, expect, it, vi } from 'vitest'

interface AnimateCallbacks {
  onComplete?: () => void
  onUpdate?: (value: number) => void
}

interface MockControl {
  callbacks: AnimateCallbacks
  stop: ReturnType<typeof vi.fn>
}

const mockControls: MockControl[] = []

vi.mock('motion/react', () => ({
  animate: (_from: number, _to: number, options: AnimateCallbacks) => {
    const control: MockControl = {
      callbacks: options,
      stop: vi.fn()
    }
    mockControls.push(control)
    return { stop: control.stop }
  },
  useReducedMotion: () => false
}))

const { useAnimatedSeriesPath } = await import('./use-animated-series-path')

function makeXScale(minMs: number, maxMs: number) {
  const scale = (value: Date) => {
    const span = maxMs - minMs || 1
    return ((value.getTime() - minMs) / span) * 100
  }
  scale.domain = () => [new Date(minMs), new Date(maxMs)] as [Date, Date]
  return scale
}

function makeYScale(maxVal: number) {
  return (value: number) => 100 - (value / maxVal) * 100
}

const xAccessor = (datum: Record<string, unknown>) => datum.date as Date

describe('useAnimatedSeriesPath', () => {
  beforeEach(() => {
    mockControls.length = 0
  })

  it('does not abort and freeze path morph animation when yScale updates from yDomainTween', () => {
    const t0 = 1_000_000
    const t1 = 1_001_000
    const xScale = makeXScale(t0, t1)
    const initialData = [
      { date: new Date(t0), cpu: 20 },
      { date: new Date(t1), cpu: 40 }
    ]
    const updatedData = [
      { date: new Date(t0), cpu: 50 },
      { date: new Date(t1), cpu: 100 }
    ]

    const { result, rerender } = renderHook(
      ({ data, yMax }: { data: Record<string, unknown>[]; yMax: number }) =>
        useAnimatedSeriesPath({
          baselineY: 100,
          chartPhase: 'ready',
          curve: curveLinear,
          dataKey: 'cpu',
          durationMs: 300,
          enabled: true,
          innerWidth: 100,
          renderData: data,
          xAccessor,
          xScale,
          yScale: makeYScale(yMax)
        }),
      { initialProps: { data: initialData, yMax: 100 } }
    )

    expect(mockControls).toHaveLength(0)
    expect(result.current.isPathAnimating).toBe(false)
    expect(result.current.pathD).toBe('M0,80L100,60')

    // New data arrives; yDomainTween begins at yMax = 100 -> 200.
    rerender({ data: updatedData, yMax: 100 })
    expect(mockControls).toHaveLength(1)
    const activeControl = mockControls[0]

    // First animation frame updates animatedPoints.
    act(() => {
      activeControl.callbacks.onUpdate?.(0.25)
    })
    expect(result.current.isPathAnimating).toBe(true)
    const frame1Path = result.current.pathD

    // Simulate yDomainTween updating yScale on the next frame (yMax: 100 -> 200).
    rerender({ data: updatedData, yMax: 200 })

    // Must NOT stop the active morph animation or spawn a duplicate one.
    expect(activeControl.stop).not.toHaveBeenCalled()
    expect(mockControls).toHaveLength(1)

    // Subsequent onUpdate frames interpolate toward the live yScale (yMax = 200: y=75, 50).
    act(() => {
      activeControl.callbacks.onUpdate?.(0.5)
    })
    expect(result.current.pathD).not.toBe(frame1Path)
    // Midpoint between initial (80, 60) and new target at yMax=200 (75, 50) is (77.5, 55).
    expect(result.current.pathD).toBe('M0,77.5L100,55')

    // Completing the morph settles onto the live target path and clears animation state.
    act(() => {
      activeControl.callbacks.onComplete?.()
    })
    expect(result.current.isPathAnimating).toBe(false)
    expect(result.current.pathD).toBe('M0,75L100,50')
  })

  it('clears animatedPoints instead of freezing if durationMs changes mid-animation', () => {
    const t0 = 1_000_000
    const t1 = 1_001_000
    const xScale = makeXScale(t0, t1)
    const initialData = [
      { date: new Date(t0), cpu: 20 },
      { date: new Date(t1), cpu: 40 }
    ]
    const updatedData = [
      { date: new Date(t0), cpu: 80 },
      { date: new Date(t1), cpu: 100 }
    ]

    const { result, rerender } = renderHook(
      ({ data, durationMs }: { data: Record<string, unknown>[]; durationMs: number }) =>
        useAnimatedSeriesPath({
          chartPhase: 'ready',
          curve: curveLinear,
          dataKey: 'cpu',
          durationMs,
          enabled: true,
          innerWidth: 100,
          renderData: data,
          xAccessor,
          xScale,
          yScale: makeYScale(100)
        }),
      { initialProps: { data: initialData, durationMs: 300 } }
    )

    rerender({ data: updatedData, durationMs: 300 })
    act(() => {
      mockControls[0].callbacks.onUpdate?.(0.5)
    })
    expect(result.current.isPathAnimating).toBe(true)

    rerender({ data: updatedData, durationMs: 500 })
    expect(mockControls[0].stop).toHaveBeenCalledOnce()
    expect(result.current.isPathAnimating).toBe(false)
    expect(result.current.pathD).toBe('M0,20L100,0')
  })
})
