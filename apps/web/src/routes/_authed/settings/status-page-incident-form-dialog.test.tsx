import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { IncidentItem, ServerResponse } from '@/lib/api-schema'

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

vi.mock('@/components/ui/select', () => ({
  Select: ({
    items,
    onValueChange,
    value
  }: {
    items?: Record<string, string>
    onValueChange?: (value: string) => void
    value?: string
  }) => (
    <select onChange={(event) => onValueChange?.(event.target.value)} value={value}>
      {Object.entries(items ?? {}).map(([optionValue, label]) => (
        <option key={optionValue} value={optionValue}>
          {label}
        </option>
      ))}
    </select>
  ),
  SelectContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectItem: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectValue: () => <span />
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

const { StatusPageIncidentFormDialog } = await import('./status-page-incident-form-dialog')

const SERVERS = [
  { id: 'srv-1', name: 'Tokyo-01' },
  { id: 'srv-2', name: 'Frankfurt-01' }
] as ServerResponse[]

const INCIDENT_A: IncidentItem = {
  created_at: '2026-04-14T00:00:00Z',
  id: 'inc-1',
  is_public: true,
  resolved_at: null,
  server_ids_json: '["srv-2"]',
  severity: 'critical',
  status: 'monitoring',
  title: 'Database failover in Frankfurt',
  updated_at: '2026-04-14T01:00:00Z'
}

describe('StatusPageIncidentFormDialog', () => {
  afterEach(() => {
    cleanup()
  })

  it('prefills all fields when opened for editing via controlled open prop and resets on create', () => {
    const onClose = vi.fn()
    const onSubmit = vi.fn()

    const { rerender } = render(
      <StatusPageIncidentFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={false}
        pending={false}
        servers={SERVERS}
      />
    )

    rerender(
      <StatusPageIncidentFormDialog
        editing={INCIDENT_A}
        onClose={onClose}
        onSubmit={onSubmit}
        open={true}
        pending={false}
        servers={SERVERS}
      />
    )

    expect(screen.getByLabelText('incidents.field_title')).toHaveValue('Database failover in Frankfurt')
    const selects = screen.getAllByRole('combobox')
    expect(selects[0]).toHaveValue('critical')
    expect(selects[1]).toHaveValue('monitoring')
    expect(screen.getByLabelText('incidents.field_is_public')).toBeChecked()
    expect(screen.getByLabelText('Tokyo-01')).not.toBeChecked()
    expect(screen.getByLabelText('Frankfurt-01')).toBeChecked()

    const form = document.getElementById('incident-form')
    if (!(form instanceof HTMLFormElement)) {
      throw new Error('incident form not found')
    }
    fireEvent.submit(form)

    expect(onSubmit).toHaveBeenCalledWith(
      {
        is_public: true,
        server_ids_json: ['srv-2'],
        severity: 'critical',
        status: 'monitoring',
        title: 'Database failover in Frankfurt'
      },
      'inc-1'
    )

    rerender(
      <StatusPageIncidentFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={false}
        pending={false}
        servers={SERVERS}
      />
    )

    rerender(
      <StatusPageIncidentFormDialog
        editing={null}
        onClose={onClose}
        onSubmit={onSubmit}
        open={true}
        pending={false}
        servers={SERVERS}
      />
    )

    expect(screen.getByLabelText('incidents.field_title')).toHaveValue('')
    expect(screen.getByLabelText('incidents.field_is_public')).not.toBeChecked()
    expect(screen.getByLabelText('Frankfurt-01')).not.toBeChecked()
  })
})
