import { fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ScheduledTask, ScheduledTaskResult } from '@/hooks/use-scheduled-tasks'
import { ScheduledTaskList } from './scheduled-task-list'

const mockState = vi.hoisted(() => ({
  results: [] as ScheduledTaskResult[],
  tasks: [] as ScheduledTask[]
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key
  })
}))

vi.mock('@/hooks/use-scheduled-tasks', () => ({
  useDeleteScheduledTask: () => ({ isPending: false, mutate: vi.fn() }),
  useRunScheduledTask: () => ({ isPending: false, mutate: vi.fn() }),
  useScheduledTaskResults: (taskId: string | null) => ({
    data: taskId ? mockState.results : undefined
  }),
  useScheduledTasks: () => ({
    data: mockState.tasks,
    isLoading: false
  }),
  useUpdateScheduledTask: () => ({ isPending: false, mutate: vi.fn() })
}))

vi.mock('@/lib/server-catalog', () => ({
  useServerList: () => ({
    data: [
      { id: 'srv-1', name: 'Node 1' },
      { id: 'srv-2', name: 'Node 2' }
    ]
  })
}))

const sampleTask: ScheduledTask = {
  command: 'uptime',
  created_at: '2026-03-20T00:00:00Z',
  cron_expression: '0 0 * * * *',
  enabled: true,
  id: 'task-1',
  last_run_at: null,
  name: 'Uptime Check',
  next_run_at: null,
  retry_count: 0,
  retry_interval: 60,
  server_ids: ['srv-1', 'srv-2'],
  task_type: 'scheduled',
  timeout: 60
}

function makeResult(overrides: Partial<ScheduledTaskResult>): ScheduledTaskResult {
  return {
    attempt: 1,
    exit_code: 0,
    finished_at: '2026-03-20T01:00:05Z',
    id: 1,
    output: '',
    run_id: 'run-1',
    server_id: 'srv-1',
    started_at: '2026-03-20T01:00:00Z',
    task_id: 'task-1',
    ...overrides
  }
}

describe('ScheduledTaskList run summary badge', () => {
  beforeEach(() => {
    mockState.tasks = [sampleTask]
    mockState.results = []
  })

  it('shows a yellow skipped badge instead of red "0 failed" for capability-denied runs (exit_code -2)', () => {
    mockState.results = [makeResult({ exit_code: -2, id: 1, server_id: 'srv-1' })]

    render(<ScheduledTaskList />)
    fireEvent.click(screen.getByText('Uptime Check'))

    expect(screen.queryByText('0 failed')).not.toBeInTheDocument()
    const badge = screen.getByText('1 skipped')
    expect(badge.className).toContain('text-yellow-600')
    expect(badge.className).not.toContain('text-red-600')
  })

  it('shows skipped badge when a run has both OK and capability-denied servers', () => {
    mockState.results = [
      makeResult({ exit_code: 0, id: 1, server_id: 'srv-1' }),
      makeResult({ exit_code: -2, id: 2, server_id: 'srv-2' })
    ]

    render(<ScheduledTaskList />)
    fireEvent.click(screen.getByText('Uptime Check'))

    expect(screen.queryByText('0 failed')).not.toBeInTheDocument()
    const badge = screen.getByText('1 skipped')
    expect(badge.className).toContain('text-yellow-600')
  })

  it('shows both failed and skipped counts in red when failures and capability denials both occur', () => {
    mockState.results = [
      makeResult({ exit_code: 1, id: 1, server_id: 'srv-1' }),
      makeResult({ exit_code: -2, id: 2, server_id: 'srv-2' })
    ]

    render(<ScheduledTaskList />)
    fireEvent.click(screen.getByText('Uptime Check'))

    const badge = screen.getByText('1 failed, 1 skipped')
    expect(badge.className).toContain('text-red-600')
  })

  it('shows green OK badge when all servers succeed', () => {
    mockState.results = [
      makeResult({ exit_code: 0, id: 1, server_id: 'srv-1' }),
      makeResult({ exit_code: 0, id: 2, server_id: 'srv-2' })
    ]

    render(<ScheduledTaskList />)
    fireEvent.click(screen.getByText('Uptime Check'))

    const okBadges = screen.getAllByText('OK')
    expect(okBadges[0].className).toContain('text-emerald-600')
  })
})
