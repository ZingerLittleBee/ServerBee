import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { formatCountdown, useCountdown } from './use-countdown'

describe('formatCountdown', () => {
  it('formats zero as 0:00', () => {
    expect(formatCountdown(0)).toBe('0:00')
  })

  it('zero-pads seconds under a minute', () => {
    expect(formatCountdown(5)).toBe('0:05')
  })

  it('formats minutes and seconds', () => {
    expect(formatCountdown(65)).toBe('1:05')
  })

  it('formats just under an hour as m:ss', () => {
    expect(formatCountdown(3599)).toBe('59:59')
  })

  it('switches to Hh Mm at one hour', () => {
    expect(formatCountdown(3661)).toBe('1h 1m')
  })

  it('shows zero minutes at a whole hour boundary', () => {
    expect(formatCountdown(7200)).toBe('2h 0m')
  })
})

describe('useCountdown', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-05-01T00:00:00Z'))
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('computes accurate initial countdown when transitioning from null to a timestamp after mount', () => {
    const { result, rerender } = renderHook(({ expiresAt }: { expiresAt: number | null }) => useCountdown(expiresAt), {
      initialProps: { expiresAt: null as number | null }
    })

    expect(result.current).toBeNull()
    expect(vi.getTimerCount()).toBe(0)

    // Advance clock 60 seconds while expiresAt is null
    act(() => {
      vi.advanceTimersByTime(60_000)
    })

    const nowSecs = Math.floor(Date.now() / 1000)
    rerender({ expiresAt: nowSecs + 30 })

    // Must immediately show 30s, not 90s from stale mount-time `now`
    expect(result.current).toBe(30)
  })

  it('ticks down to zero and stops its interval instead of re-rendering forever', () => {
    let renderCount = 0
    const startSecs = Math.floor(Date.now() / 1000)

    const { result } = renderHook(() => {
      renderCount += 1
      return useCountdown(startSecs + 2)
    })

    expect(result.current).toBe(2)
    expect(vi.getTimerCount()).toBe(1)

    act(() => {
      vi.advanceTimersByTime(1000)
    })
    expect(result.current).toBe(1)

    act(() => {
      vi.advanceTimersByTime(1000)
    })
    expect(result.current).toBe(0)
    expect(vi.getTimerCount()).toBe(0)

    const rendersAtZero = renderCount
    act(() => {
      vi.advanceTimersByTime(10_000)
    })
    expect(result.current).toBe(0)
    expect(renderCount).toBe(rendersAtZero)
  })

  it('does not start an interval for an already-expired timestamp', () => {
    const pastSecs = Math.floor(Date.now() / 1000) - 5
    const { result } = renderHook(() => useCountdown(pastSecs))

    expect(result.current).toBe(0)
    expect(vi.getTimerCount()).toBe(0)
  })
})
