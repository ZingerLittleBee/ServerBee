import { describe, expect, it } from 'vitest'
import type { DockerLogEntry } from '../types'
import { appendPendingLogEntries, MAX_LOG_ENTRIES } from './use-docker-logs'

function makeEntry(i: number): DockerLogEntry {
  return {
    message: `\u001b[32mline-${i}\u001b[0m`,
    stream: 'stdout',
    timestamp: '2026-12-30T03:00:00.000000000Z'
  }
}

describe('appendPendingLogEntries', () => {
  it('caps pending entries to MAX_LOG_ENTRIES across repeated background batches', () => {
    let pending: DockerLogEntry[] = []
    for (let batch = 0; batch < 100; batch += 1) {
      const incoming = Array.from({ length: 50 }, (_, j) => makeEntry(batch * 50 + j))
      pending = appendPendingLogEntries(pending, incoming)
      expect(pending.length).toBeLessThanOrEqual(MAX_LOG_ENTRIES)
    }
    expect(pending).toHaveLength(MAX_LOG_ENTRIES)
    expect(pending[0]?.message).toContain('line-4000')
    expect(pending.at(-1)?.message).toContain('line-4999')
  })

  it('slices oversized single batches to the newest MAX_LOG_ENTRIES', () => {
    const hugeBatch = Array.from({ length: MAX_LOG_ENTRIES + 250 }, (_, i) => makeEntry(i))
    const pending = appendPendingLogEntries([makeEntry(-1)], hugeBatch)
    expect(pending).toHaveLength(MAX_LOG_ENTRIES)
    expect(pending[0]?.message).toContain('line-250')
    expect(pending.at(-1)?.message).toContain(`line-${MAX_LOG_ENTRIES + 249}`)
  })
})
