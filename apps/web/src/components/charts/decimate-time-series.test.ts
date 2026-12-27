import { describe, expect, it } from 'vitest'
import { decimateTimeSeries } from './decimate-time-series'

describe('decimateTimeSeries', () => {
  it('preserves a sharp spike in the first interior bucket instead of skipping it', () => {
    const data = [
      { id: 0, value: 0 },
      { id: 1, value: 100 },
      { id: 2, value: 0 },
      { id: 3, value: 0 },
      { id: 4, value: 0 },
      { id: 5, value: 0 },
      { id: 6, value: 0 },
      { id: 7, value: 0 },
      { id: 8, value: 0 },
      { id: 9, value: 0 }
    ]

    const result = decimateTimeSeries(data, 5, ['value'])

    expect(result).toHaveLength(5)
    expect(result[0]?.id).toBe(0)
    expect(result[1]?.id).toBe(1)
    expect(result.at(-1)?.id).toBe(9)
  })

  it('never duplicates the final data point and returns strictly increasing indices', () => {
    const cases: [number, number][] = [
      [4, 3],
      [5, 3],
      [10, 5],
      [25, 7],
      [100, 12]
    ]

    for (const [len, maxPoints] of cases) {
      const data = Array.from({ length: len }, (_, idx) => ({
        idx,
        value: Math.sin(idx * 0.7) * 50 + (idx === 1 ? 200 : 0)
      }))

      const result = decimateTimeSeries(data, maxPoints, ['value'])

      expect(result).toHaveLength(maxPoints)
      expect(result[0]?.idx).toBe(0)
      expect(result.at(-1)?.idx).toBe(len - 1)

      const indices = result.map((point) => point.idx)
      for (let i = 1; i < indices.length; i += 1) {
        expect(indices[i]).toBeGreaterThan(indices[i - 1])
      }
    }
  })

  it('keeps the best interior point when decimating to 3 points', () => {
    const data = [
      { idx: 0, value: 0 },
      { idx: 1, value: 5 },
      { idx: 2, value: 90 },
      { idx: 3, value: 5 },
      { idx: 4, value: 0 }
    ]

    const result = decimateTimeSeries(data, 3, ['value'])

    expect(result.map((p) => p.idx)).toEqual([0, 2, 4])
  })
})
