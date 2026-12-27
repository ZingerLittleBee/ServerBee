// @vitest-environment node
import { describe, expect, it } from 'vitest'
import { formatCostAmount } from './cost'

describe('cost utilities', () => {
  it('formats tiny per-second costs without rounding to zero', () => {
    const formatted = formatCostAmount(0.000_001_9, 'USD', { maximumFractionDigits: 8 })
    const digits = formatted.replace(/\D/g, '')

    expect(digits).toContain('0000019')
  })
})
