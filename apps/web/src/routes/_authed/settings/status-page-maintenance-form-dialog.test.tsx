import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { MaintenanceItem, ServerResponse } from '@/lib/api-schema'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/dialog', () => ({
  // Mirrors @base-ui/react/dialog: controlled `open` transitions never fire `onOpenChange(true)`.
  Dialog: ({ children, open }: { children?: ReactNode; open?: boolean }) => (open ? <div>{children}</div> : null),
  DialogContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogDescription: ({ children }: { children?: ReactNode }) => <p>{children}</p>,
  DialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>
}))

vi.mock('@/components/ui/input', () => ({
  Input: (props: Record<string, unknown>) => <input {...props} />
}))

vi.mock('@/components/ui/label', () => ({
  Label: ({ children, htmlFor }: { children?: ReactNode; htmlFor?: string }) => (
    <label htmlFor={htmlFor}>{children}</label>
  )
}))

vi.mock('@/components/ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/switch', () => ({
  Switch: ({
    checked,
    id,
    onCheckedChange
  }: {
    checked?: boolean
    id?: string
    onCheckedChange?: (checked: boolean) => void
  }) => (
    <input checked={checked} id={id} onChange={(event) => onCheckedChange?.(event.target.checked)} type="checkbox" />
  )
}))

vi.mock('@/components/ui/textarea', () => ({
  Textarea: (props: Record<string, unknown>) => <textarea {...props} />
}))

vi.mock('./status-page-server-checkbox-item', () => ({
  StatusPageServerCheckboxItem: ({
    checked,
    name,
    onToggle
  }: {
    checked: boolean
    name: string
    onToggle: () => void
  }) => (
    <label>
      <input checked={checked} onChange={onToggle} type="checkbox" />
      {name}
    </label>
  )
}))

const { StatusPageMaintenanceFormDialog, isoToDatetimeLocal } = await import('./status-page-maintenance-form-dialog')

const SERVERS = [
  { id: 'srv-1', name: 'Tokyo-01' },
  { id: 'srv-2', name: 'Frankfurt-01' }
] as ServerResponse[]

const MAINTENANCE_A: MaintenanceItem = {
  active: false,
  created_at: '2026-04-14T00:00:00Z',
  description: 'Kernel security patching',
  end_at: '2026-05-01T04:00:00Z',
  id: 'mnt-1',
  is_public: true,
  server_ids_json: '["srv-1"]',
  start_at: '2026-05-01T02:00:00Z',
  title: 'May Patch Window',
  updated_at: '2026-04-14T01:00:00Z'
}

describe('StatusPageMaintenanceFormDialog', () => {
  afterEach(() => {
    cleanup()
  })

  it('prefills all fields when opened for editing via controlled open prop and resets on create', () => {
    const onClose = vi.fn()
    const onSubmit = vi.fn()

    const { rerender } = render(
      <StatusPageMaintenanceFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={false}
        pending={false}
        servers={SERVERS}
      />
    )

    rerender(
      <StatusPageMaintenanceFormDialog
        editing={MAINTENANCE_A}
        onClose={onClose}
        onSubmit={onSubmit}
        open={true}
        pending={false}
        servers={SERVERS}
      />
    )

    expect(screen.getByLabelText('maintenance.field_title')).toHaveValue('May Patch Window')
    expect(screen.getByLabelText('maintenance.field_description')).toHaveValue('Kernel security patching')
    expect(screen.getByLabelText('maintenance.field_start')).toHaveValue(isoToDatetimeLocal(MAINTENANCE_A.start_at))
    expect(screen.getByLabelText('maintenance.field_end')).toHaveValue(isoToDatetimeLocal(MAINTENANCE_A.end_at))
    expect(screen.getByLabelText('maintenance.field_active')).not.toBeChecked()
    expect(screen.getByLabelText('maintenance.field_is_public')).toBeChecked()
    expect(screen.getByLabelText('Tokyo-01')).toBeChecked()
    expect(screen.getByLabelText('Frankfurt-01')).not.toBeChecked()

    const form = document.getElementById('maintenance-form')
    if (!(form instanceof HTMLFormElement)) {
      throw new Error('maintenance form not found')
    }
    fireEvent.submit(form)

    // Saving without changing the timestamps must preserve the exact UTC instants in any timezone.
    expect(onSubmit).toHaveBeenCalledWith(
      {
        active: false,
        description: 'Kernel security patching',
        end_at: '2026-05-01T04:00:00.000Z',
        is_public: true,
        server_ids_json: ['srv-1'],
        start_at: '2026-05-01T02:00:00.000Z',
        title: 'May Patch Window'
      },
      'mnt-1'
    )

    rerender(
      <StatusPageMaintenanceFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={false}
        pending={false}
        servers={SERVERS}
      />
    )

    rerender(
      <StatusPageMaintenanceFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={true}
        pending={false}
        servers={SERVERS}
      />
    )

    expect(screen.getByLabelText('maintenance.field_title')).toHaveValue('')
    expect(screen.getByLabelText('maintenance.field_description')).toHaveValue('')
    expect(screen.getByLabelText('maintenance.field_active')).toBeChecked()
    expect(screen.getByLabelText('maintenance.field_is_public')).not.toBeChecked()
    expect(screen.getByLabelText('Tokyo-01')).not.toBeChecked()
  })

  it('preserves exact UTC instants for RFC3339 timestamps with non-zero timezone offsets', () => {
    const onSubmit = vi.fn()
    const offsetItem: MaintenanceItem = {
      ...MAINTENANCE_A,
      // 11:00+09:00 === 02:00:00.000Z, 13:00+09:00 === 04:00:00.000Z
      start_at: '2026-05-01T11:00:00+09:00',
      end_at: '2026-05-01T13:00:00+09:00'
    }

    render(
      <StatusPageMaintenanceFormDialog
        editing={offsetItem}
        onClose={vi.fn()}
        onSubmit={onSubmit}
        open={true}
        pending={false}
        servers={SERVERS}
      />
    )

    const form = document.getElementById('maintenance-form')
    if (!(form instanceof HTMLFormElement)) {
      throw new Error('maintenance form not found')
    }
    fireEvent.submit(form)

    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({
        start_at: '2026-05-01T02:00:00.000Z',
        end_at: '2026-05-01T04:00:00.000Z'
      }),
      'mnt-1'
    )
  })

  it('formats isoToDatetimeLocal using local calendar components instead of slicing the UTC string', () => {
    const getFullYearSpy = vi.spyOn(Date.prototype, 'getFullYear').mockReturnValue(2026)
    const getMonthSpy = vi.spyOn(Date.prototype, 'getMonth').mockReturnValue(3) // April (0-indexed)
    const getDateSpy = vi.spyOn(Date.prototype, 'getDate').mockReturnValue(30)
    const getHoursSpy = vi.spyOn(Date.prototype, 'getHours').mockReturnValue(19)
    const getMinutesSpy = vi.spyOn(Date.prototype, 'getMinutes').mockReturnValue(5)
    try {
      expect(isoToDatetimeLocal('2026-05-01T02:05:00Z')).toBe('2026-04-30T19:05')
    } finally {
      getFullYearSpy.mockRestore()
      getMonthSpy.mockRestore()
      getDateSpy.mockRestore()
      getHoursSpy.mockRestore()
      getMinutesSpy.mockRestore()
    }
  })
})
