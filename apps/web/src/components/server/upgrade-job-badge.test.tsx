import { render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { UpgradeJob } from '@/stores/upgrade-jobs-store'
import { UpgradeJobBadge } from './upgrade-job-badge'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

function makeJob(overrides: Partial<UpgradeJob> = {}): UpgradeJob {
  return {
    backup_path: null,
    error: null,
    finished_at: null,
    job_id: 'job-1',
    server_id: 'srv-1',
    stage: 'installing',
    started_at: '2026-03-20T00:00:00Z',
    status: 'running',
    target_version: '1.2.3',
    ...overrides
  }
}

describe('UpgradeJobBadge', () => {
  it('renders nothing when job is null or undefined', () => {
    const { container } = render(<UpgradeJobBadge job={null} />)
    expect(container.firstChild).toBeNull()
  })

  it('renders a check icon (not a frozen spinner) when upgrade succeeded', () => {
    const { container } = render(<UpgradeJobBadge job={makeJob({ status: 'succeeded' })} />)
    const svg = container.querySelector('svg')

    expect(svg).not.toBeNull()
    expect(svg?.classList.contains('lucide-circle-check')).toBe(true)
    expect(svg?.classList.contains('lucide-loader-circle')).toBe(false)
    expect(svg?.classList.contains('animate-spin')).toBe(false)
  })

  it('renders a spinning loader and stage label while upgrade is running', () => {
    const { container } = render(<UpgradeJobBadge job={makeJob({ stage: 'downloading', status: 'running' })} />)
    const svg = container.querySelector('svg')

    expect(svg).not.toBeNull()
    expect(svg?.classList.contains('lucide-loader-circle')).toBe(true)
    expect(svg?.classList.contains('animate-spin')).toBe(true)
    expect(screen.getByText('upgrade_stage_downloading')).toBeInTheDocument()
  })

  it('renders alert icon for failed and clock icon for timeout', () => {
    const { container, rerender } = render(<UpgradeJobBadge job={makeJob({ status: 'failed' })} />)
    expect(container.querySelector('svg')?.classList.contains('lucide-circle-alert')).toBe(true)

    rerender(<UpgradeJobBadge job={makeJob({ status: 'timeout' })} />)
    expect(container.querySelector('svg')?.classList.contains('lucide-clock')).toBe(true)
  })
})
