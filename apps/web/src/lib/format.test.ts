import { describe, expect, it } from 'vitest'
import { activeLocale, formatDate, formatDateShort, formatDateTime } from './format'

describe('format helpers (cached Intl.DateTimeFormat parity)', () => {
  const sample = new Date('2026-06-15T14:32:45.000Z')
  const locale = activeLocale()

  it('matches Intl.DateTimeFormat for formatDate', () => {
    expect(formatDate(sample)).toBe(
      new Intl.DateTimeFormat(locale, { month: 'long', day: 'numeric', year: 'numeric' }).format(sample)
    )
    expect(formatDate(sample, { month: 'short' })).toBe(
      new Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric', year: 'numeric' }).format(sample)
    )
    expect(formatDate(undefined)).toBe('')
  })

  it('matches Date.prototype.toLocaleDateString for formatDateShort', () => {
    expect(formatDateShort(sample)).toBe(sample.toLocaleDateString(locale))
    expect(formatDateShort(sample, { timeZone: 'UTC' })).toBe(sample.toLocaleDateString(locale, { timeZone: 'UTC' }))
    expect(formatDateShort(null)).toBe('')
  })

  it('matches Date.prototype.toLocaleString for formatDateTime including hour12-only options', () => {
    expect(formatDateTime(sample)).toBe(sample.toLocaleString(locale))
    expect(formatDateTime(sample, { hour12: false })).toBe(sample.toLocaleString(locale, { hour12: false }))
    expect(
      formatDateTime(sample, {
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit'
      })
    ).toBe(
      sample.toLocaleString(locale, {
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit'
      })
    )
    expect(formatDateTime(null)).toBe('')
  })
})
