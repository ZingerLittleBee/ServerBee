// @vitest-environment node
import { describe, expect, it } from 'vitest'
import { countryCodeToFlag, formatBytes, formatSpeed, formatUptime } from './utils'

describe('utils', () => {
  it('converts valid ISO country codes to flag emojis and ignores invalid inputs', () => {
    expect(countryCodeToFlag('US')).toBe('🇺🇸')
    expect(countryCodeToFlag('gb')).toBe('🇬🇧')
    expect(countryCodeToFlag(null)).toBe('')
    expect(countryCodeToFlag('A')).toBe('')
  })

  it('formats byte counts across units and clamps non-positive or NaN inputs', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(-100)).toBe('0 B')
    expect(formatBytes(Number.NaN)).toBe('0 B')
    expect(formatBytes(1536)).toBe('1.5 KB')
    expect(formatBytes(1_073_741_824)).toBe('1.0 GB')
    expect(formatBytes(1_099_511_627_776)).toBe('1.0 TB')
  })

  it('formats transfer speeds with /s suffix', () => {
    expect(formatSpeed(0)).toBe('0 B/s')
    expect(formatSpeed(1024)).toBe('1.0 KB/s')
  })

  it('formats uptime across day, hour, and minute boundaries', () => {
    expect(formatUptime(90_000)).toBe('1d 1h')
    expect(formatUptime(86_400)).toBe('1d 0h')
    expect(formatUptime(3900)).toBe('1h 5m')
    expect(formatUptime(0)).toBe('0m')
  })
})
