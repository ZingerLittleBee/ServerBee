import { useEffect, useState } from 'react'

// Live seconds remaining until `expiresAtSecs` (Unix epoch seconds). Ticks every
// second; returns 0 once elapsed. `null` expiry → null (no countdown).
export function useCountdown(expiresAtSecs: number | null | undefined): number | null {
  const [, setTick] = useState(0)
  const nowSecs = Math.floor(Date.now() / 1000)
  const remaining = expiresAtSecs == null ? null : Math.max(0, expiresAtSecs - nowSecs)
  const isActive = remaining !== null && remaining > 0

  useEffect(() => {
    if (!isActive || expiresAtSecs == null) {
      return
    }
    const id = setInterval(() => {
      const current = Math.floor(Date.now() / 1000)
      setTick((tick) => tick + 1)
      if (current >= expiresAtSecs) {
        clearInterval(id)
      }
    }, 1000)
    return () => clearInterval(id)
  }, [expiresAtSecs, isActive])

  return remaining
}

export function formatCountdown(secs: number): string {
  if (secs >= 3600) {
    const h = Math.floor(secs / 3600)
    const m = Math.floor((secs % 3600) / 60)
    return `${h}h ${m}m`
  }
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}:${s.toString().padStart(2, '0')}`
}
