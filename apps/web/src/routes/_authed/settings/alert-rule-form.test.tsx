import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import type { ReactElement, ReactNode } from 'react'
import { cloneElement } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: { defaultValue?: string }) => options?.defaultValue ?? key
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn()
  }
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: ({ checked, onCheckedChange }: { checked?: boolean; onCheckedChange?: (checked: boolean) => void }) => (
    <input checked={checked} onChange={(event) => onCheckedChange?.(event.target.checked)} type="checkbox" />
  )
}))

vi.mock('@/components/ui/collapsible-root', () => ({
  Collapsible: ({ children, open }: { children?: ReactNode; open?: boolean }) => (
    <div data-open={open ? 'true' : 'false'}>{children}</div>
  )
}))

vi.mock('@/components/ui/collapsible-trigger', () => ({
  CollapsibleTrigger: ({
    children,
    render
  }: {
    children?: ReactNode
    render?: ReactElement<{ children?: ReactNode }>
  }) => (render ? cloneElement(render, {}, children) : <div>{children}</div>)
}))

vi.mock('@/components/ui/collapsible-content', () => ({
  CollapsibleContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/input', () => ({
  Input: (props: Record<string, unknown>) => <input {...props} />
}))

vi.mock('@/components/ui/textarea', () => ({
  Textarea: (props: Record<string, unknown>) => <textarea {...props} />
}))

vi.mock('@/components/ui/select', () => ({
  Select: ({
    items,
    onValueChange,
    value
  }: {
    items?: Array<{ label: string; value: string }> | Record<string, string>
    onValueChange?: (value: string) => void
    value?: string
  }) => {
    const options = Array.isArray(items)
      ? items
      : Object.entries(items ?? {}).map(([optionValue, label]) => ({ label, value: optionValue }))

    return (
      <select onChange={(event) => onValueChange?.(event.target.value)} value={value}>
        {options.map((item) => (
          <option key={item.value} value={item.value}>
            {item.label}
          </option>
        ))}
      </select>
    )
  },
  SelectContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectItem: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectValue: () => <span />
}))

const { AlertRuleForm } = await import('./alert-rule-form')

describe('AlertRuleForm', () => {
  afterEach(() => {
    cleanup()
  })

  it('exposes ssh_brute_force_detected and port_scan_detected and submits block_source_ip actions', () => {
    const onSubmit = vi.fn()

    render(
      <AlertRuleForm
        createPending={false}
        groups={[]}
        onCancel={vi.fn()}
        onSubmit={onSubmit}
        servers={[{ id: 'srv-1', name: 'Node A' }]}
      />
    )

    expect(screen.queryByRole('button', { name: 'Auto-block source IP' })).toBeNull()

    const selects = screen.getAllByRole('combobox')
    const ruleTypeSelect = selects.find((el) =>
      Array.from((el as HTMLSelectElement).options).some((option) => option.value === 'cpu')
    )
    expect(ruleTypeSelect).toBeDefined()

    const optionValues = Array.from((ruleTypeSelect as HTMLSelectElement).options).map((option) => option.value)
    expect(optionValues).toContain('ssh_brute_force_detected')
    expect(optionValues).toContain('port_scan_detected')

    fireEvent.change(ruleTypeSelect as HTMLSelectElement, { target: { value: 'ssh_brute_force_detected' } })

    const autoBlockButton = screen.getByRole('button', { name: 'Auto-block source IP' })
    expect(autoBlockButton).toBeInTheDocument()

    fireEvent.click(autoBlockButton)
    fireEvent.change(screen.getByLabelText('alerts.rule_name'), { target: { value: 'SSH Guard' } })
    fireEvent.change(screen.getByLabelText('Auto-block comment'), { target: { value: 'Brute force ban' } })

    const form = autoBlockButton.closest('form')
    if (!form) {
      throw new Error('alert rule form not found')
    }
    fireEvent.submit(form)

    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({
        actions: [
          {
            comment: 'Brute force ban',
            cover_type: 'all',
            server_ids_json: null,
            type: 'block_source_ip'
          }
        ],
        name: 'SSH Guard',
        rules: [expect.objectContaining({ rule_type: 'ssh_brute_force_detected' })]
      })
    )
  })

  it('also enables auto-block for port_scan_detected and hides it when switched back to cpu', () => {
    const onSubmit = vi.fn()

    render(<AlertRuleForm createPending={false} groups={[]} onCancel={vi.fn()} onSubmit={onSubmit} servers={[]} />)

    const ruleTypeSelect = screen
      .getAllByRole('combobox')
      .find((el) => Array.from((el as HTMLSelectElement).options).some((option) => option.value === 'cpu'))

    fireEvent.change(ruleTypeSelect as HTMLSelectElement, { target: { value: 'port_scan_detected' } })
    expect(screen.getByRole('button', { name: 'Auto-block source IP' })).toBeInTheDocument()

    fireEvent.change(ruleTypeSelect as HTMLSelectElement, { target: { value: 'cpu' } })
    expect(screen.queryByRole('button', { name: 'Auto-block source IP' })).toBeNull()
  })
})
