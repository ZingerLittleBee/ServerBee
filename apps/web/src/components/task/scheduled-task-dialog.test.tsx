import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ScheduledTask } from '@/hooks/use-scheduled-tasks'
import type { ServerResponse } from '@/lib/api-schema'
import { CAP_EXEC } from '@/lib/capabilities'
import { ScheduledTaskDialog } from './scheduled-task-dialog'

const mockCreateMutate = vi.fn()
const mockUpdateMutate = vi.fn()
const mockToastError = vi.fn()
const mockUseServerList = vi.fn()

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: (...args: unknown[]) => mockToastError(...args)
  }
}))

vi.mock('@/hooks/use-scheduled-tasks', () => ({
  useCreateScheduledTask: () => ({ isPending: false, mutate: mockCreateMutate }),
  useUpdateScheduledTask: () => ({ isPending: false, mutate: mockUpdateMutate })
}))

vi.mock('@/lib/server-catalog', () => ({
  useServerList: () => mockUseServerList()
}))

vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: ({
    checked,
    disabled,
    onCheckedChange
  }: {
    checked?: boolean
    disabled?: boolean
    onCheckedChange?: (checked: boolean) => void
  }) => (
    <input
      checked={Boolean(checked)}
      data-testid="server-checkbox"
      disabled={disabled}
      onChange={() => onCheckedChange?.(!checked)}
      type="checkbox"
    />
  )
}))

describe('ScheduledTaskDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockUseServerList.mockReturnValue({
      data: [
        {
          capabilities: CAP_EXEC,
          effective_capabilities: CAP_EXEC,
          id: 'srv-1',
          name: 'Web 1'
        }
      ] as ServerResponse[]
    })
  })

  afterEach(() => {
    cleanup()
  })

  it('blocks submission and disables submit button when cron expression is invalid', () => {
    const onClose = vi.fn()
    const { container } = render(<ScheduledTaskDialog onClose={onClose} />)

    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Daily Backup' } })
    fireEvent.change(screen.getByLabelText('Cron Expression'), { target: { value: '* * *' } })
    fireEvent.change(screen.getByLabelText('tasks.command'), { target: { value: 'echo ok' } })
    fireEvent.click(screen.getByTestId('server-checkbox'))

    expect(screen.getByText('Invalid cron expression')).toBeInTheDocument()

    const submitButton = screen.getByRole('button', { name: 'Create' })
    expect(submitButton).toBeDisabled()

    // Even a direct programmatic form submission must be blocked by handleSubmit
    const form = container.querySelector('form')
    expect(form).not.toBeNull()
    if (form) {
      fireEvent.submit(form)
    }

    expect(mockCreateMutate).not.toHaveBeenCalled()
    expect(mockToastError).toHaveBeenCalledWith('Invalid cron expression')
  })

  it('submits once the cron expression is corrected to a valid format', () => {
    const onClose = vi.fn()
    render(<ScheduledTaskDialog onClose={onClose} />)

    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Daily Backup' } })
    fireEvent.change(screen.getByLabelText('Cron Expression'), { target: { value: 'bad' } })
    fireEvent.change(screen.getByLabelText('tasks.command'), { target: { value: 'echo ok' } })
    fireEvent.click(screen.getByTestId('server-checkbox'))

    expect(screen.getByRole('button', { name: 'Create' })).toBeDisabled()

    fireEvent.change(screen.getByLabelText('Cron Expression'), { target: { value: '0 0 2 * * *' } })
    expect(screen.queryByText('Invalid cron expression')).not.toBeInTheDocument()

    const submitButton = screen.getByRole('button', { name: 'Create' })
    expect(submitButton).not.toBeDisabled()

    fireEvent.click(submitButton)
    expect(mockCreateMutate).toHaveBeenCalledWith(
      expect.objectContaining({
        command: 'echo ok',
        cron_expression: '0 0 2 * * *',
        name: 'Daily Backup',
        server_ids: ['srv-1']
      }),
      expect.any(Object)
    )
  })

  it('handles stale ineligible server IDs, selects all CAP_EXEC servers, and toggles Select All / Deselect All', () => {
    mockUseServerList.mockReturnValue({
      data: [
        { capabilities: CAP_EXEC, effective_capabilities: CAP_EXEC, id: 'srv-1', name: 'Exec 1' },
        { capabilities: 0, effective_capabilities: 0, id: 'srv-stale', name: 'Disabled 1' }
      ] as ServerResponse[]
    })

    const existingTask: ScheduledTask = {
      command: 'echo hi',
      created_at: '2026-01-01T00:00:00Z',
      cron_expression: '0 0 * * * *',
      enabled: true,
      id: 'task-1',
      last_run_at: null,
      name: 'Existing Task',
      next_run_at: null,
      retry_count: 0,
      retry_interval: 60,
      server_ids: ['srv-stale'],
      task_type: 'scheduled',
      timeout: 300
    }

    render(<ScheduledTaskDialog onClose={vi.fn()} task={existingTask} />)

    // Even though selectedServerIds.length === execEnabledServers.length (1 === 1),
    // the only selected ID is ineligible, so the button must still offer Select All.
    const selectBtn = screen.getByRole('button', { name: 'tasks.select_all' })
    expect(selectBtn).not.toBeDisabled()

    fireEvent.click(selectBtn)

    // Clicking Select All selects eligible exec servers and switches label to Deselect All.
    expect(screen.getByRole('button', { name: 'tasks.deselect_all' })).toBeInTheDocument()
    expect(screen.getByLabelText('Exec 1')).toBeChecked()
    expect(screen.getByLabelText('Disabled 1')).not.toBeChecked()

    // Clicking Deselect All clears the selection and switches back to Select All.
    fireEvent.click(screen.getByRole('button', { name: 'tasks.deselect_all' }))
    expect(screen.getByRole('button', { name: 'tasks.select_all' })).toBeInTheDocument()
    expect(screen.getByLabelText('Exec 1')).not.toBeChecked()
  })

  it('disables the Select All button when no servers have CAP_EXEC enabled', () => {
    mockUseServerList.mockReturnValue({
      data: [{ capabilities: 0, effective_capabilities: 0, id: 'srv-1', name: 'Disabled 1' }] as ServerResponse[]
    })

    render(<ScheduledTaskDialog onClose={vi.fn()} />)

    const selectBtn = screen.getByRole('button', { name: 'tasks.select_all' })
    expect(selectBtn).toBeDisabled()
  })
})
