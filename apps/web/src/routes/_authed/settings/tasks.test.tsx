import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ServerResponse } from '@/lib/api-schema'
import { CAP_EXEC } from '@/lib/capabilities'

const mockUseServerList = vi.fn()

vi.mock('@tanstack/react-router', () => ({
  createFileRoute: () => (config: Record<string, unknown>) => config
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn()
  }
}))

vi.mock('@/components/task/scheduled-task-list', () => ({
  ScheduledTaskList: () => null
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: ({
    checked,
    disabled,
    onCheckedChange
  }: {
    checked?: boolean
    disabled?: boolean
    onCheckedChange?: () => void
  }) => <input checked={checked} disabled={disabled} onChange={() => onCheckedChange?.()} type="checkbox" />
}))

vi.mock('@/components/ui/input', () => ({
  Input: (props: Record<string, unknown>) => <input {...props} />
}))

vi.mock('@/components/ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/lib/server-catalog', () => ({
  useServerList: () => mockUseServerList()
}))

const { OneshotTaskPanel } = await import('./tasks-page')

function renderPanel() {
  const qc = new QueryClient({
    defaultOptions: {
      queries: { retry: false }
    }
  })
  return render(
    <QueryClientProvider client={qc}>
      <OneshotTaskPanel />
    </QueryClientProvider>
  )
}

describe('OneshotTaskPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    cleanup()
  })

  it('toggles Select All to Deselect All when all CAP_EXEC-enabled servers are selected despite disabled servers', () => {
    const servers = [
      { id: 'srv-1', name: 'Exec-A', capabilities: CAP_EXEC, effective_capabilities: CAP_EXEC },
      { id: 'srv-2', name: 'Exec-B', capabilities: CAP_EXEC, effective_capabilities: CAP_EXEC },
      { id: 'srv-3', name: 'NoExec-C', capabilities: 0, effective_capabilities: 0 }
    ] as ServerResponse[]

    mockUseServerList.mockReturnValue({ data: servers })

    renderPanel()

    const selectAllBtn = screen.getByRole('button', { name: 'tasks.select_all' })
    expect(selectAllBtn).not.toBeDisabled()

    fireEvent.click(selectAllBtn)

    // Must switch to Deselect All even though NoExec-C is unselected
    expect(screen.getByRole('button', { name: 'tasks.deselect_all' })).toBeInTheDocument()
    expect(screen.getByLabelText('Exec-A')).toBeChecked()
    expect(screen.getByLabelText('Exec-B')).toBeChecked()
    expect(screen.getByLabelText('NoExec-C')).not.toBeChecked()

    // Clicking Deselect All clears the selection and switches back to Select All
    fireEvent.click(screen.getByRole('button', { name: 'tasks.deselect_all' }))
    expect(screen.getByRole('button', { name: 'tasks.select_all' })).toBeInTheDocument()
    expect(screen.getByLabelText('Exec-A')).not.toBeChecked()
    expect(screen.getByLabelText('Exec-B')).not.toBeChecked()
  })

  it('disables the Select All button when no servers have CAP_EXEC enabled', () => {
    const servers = [{ id: 'srv-1', name: 'NoExec-A', capabilities: 0, effective_capabilities: 0 }] as ServerResponse[]
    mockUseServerList.mockReturnValue({ data: servers })

    renderPanel()

    const selectAllBtn = screen.getByRole('button', { name: 'tasks.select_all' })
    expect(selectAllBtn).toBeDisabled()
  })
})
