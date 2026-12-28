import { fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { CAP_EXEC } from '@/lib/capabilities'
import { ScheduledTaskDialog } from './scheduled-task-dialog'

const mockCreateMutate = vi.fn()
const mockUpdateMutate = vi.fn()
const mockToastError = vi.fn()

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
  useServerList: () => ({
    data: [
      {
        capabilities: CAP_EXEC,
        effective_capabilities: CAP_EXEC,
        id: 'srv-1',
        name: 'Web 1'
      }
    ]
  })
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

describe('ScheduledTaskDialog cron validation', () => {
  beforeEach(() => {
    vi.clearAllMocks()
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
})
