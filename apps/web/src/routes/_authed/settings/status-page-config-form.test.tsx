import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ServerResponse, StatusPageItem } from '@/lib/api-schema'

const mockGet = vi.fn()
const mockPut = vi.fn()

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key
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

vi.mock('@/components/ui/card', () => ({
  Card: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  CardContent: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <div {...props}>{children}</div>
  ),
  CardDescription: ({ children }: { children?: ReactNode }) => <p>{children}</p>,
  CardHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  CardTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>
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
  Select: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectItem: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectValue: () => null
}))

vi.mock('@/components/ui/skeleton', () => ({
  Skeleton: () => <div data-testid="skeleton" />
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
  }) => <input checked={checked} id={id} onChange={(e) => onCheckedChange?.(e.target.checked)} type="checkbox" />
}))

vi.mock('@/components/ui/textarea', () => ({
  Textarea: (props: Record<string, unknown>) => <textarea {...props} />
}))

vi.mock('./status-page-panel-toggle', () => ({
  StatusPagePanelToggle: () => null
}))

vi.mock('./status-page-server-checkbox-item', () => ({
  StatusPageServerCheckboxItem: () => null
}))

vi.mock('@/lib/api-client', () => ({
  api: {
    get: (path: string) => mockGet(path),
    put: (path: string, body: unknown) => mockPut(path, body)
  }
}))

const { StatusPageConfigForm } = await import('./status-page-config-form')

const SAMPLE_CONFIG: StatusPageItem = {
  created_at: '2026-04-14T00:00:00Z',
  default_layout: 'list',
  description: 'Public status',
  enabled: true,
  group_by_server_group: false,
  id: 'sp-1',
  server_ids_json: '[]',
  show_incidents: true,
  show_ip_quality: false,
  show_maintenance: true,
  show_network: true,
  show_server_detail: true,
  title: 'Status',
  updated_at: '2026-04-14T00:00:00Z',
  uptime_red_threshold: 95,
  uptime_yellow_threshold: 99
}

const SERVERS = [] as ServerResponse[]

function renderWithQueryClient(ui: ReactNode) {
  const qc = new QueryClient({
    defaultOptions: {
      queries: { retry: false }
    }
  })
  return render(<QueryClientProvider client={qc}>{ui}</QueryClientProvider>)
}

describe('StatusPageConfigForm', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    cleanup()
  })

  it('renders an error alert with Retry instead of infinite skeletons when loading fails, and recovers on retry', async () => {
    mockGet.mockRejectedValueOnce(new Error('Service unavailable')).mockResolvedValueOnce(SAMPLE_CONFIG)

    renderWithQueryClient(<StatusPageConfigForm servers={SERVERS} />)

    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('Service unavailable')
    expect(screen.queryAllByTestId('skeleton')).toHaveLength(0)

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))

    expect(await screen.findByLabelText('status_pages.field_title')).toHaveValue('Status')
    expect(mockGet).toHaveBeenCalledTimes(2)
  })

  it('allows setting uptime thresholds to 0 and clearing before typing without snapping back to 100 or 95', async () => {
    const updatedConfig = { ...SAMPLE_CONFIG, uptime_yellow_threshold: 0, uptime_red_threshold: 0 }
    mockGet.mockResolvedValueOnce(SAMPLE_CONFIG).mockResolvedValue(updatedConfig)
    mockPut.mockResolvedValueOnce(updatedConfig)

    renderWithQueryClient(<StatusPageConfigForm servers={SERVERS} />)

    const yellowInput = (await screen.findByLabelText('status_pages.uptime_yellow_label')) as HTMLInputElement
    const redInput = screen.getByLabelText('status_pages.uptime_red_label') as HTMLInputElement

    // Clearing must not snap back to 100 / 95
    fireEvent.change(yellowInput, { target: { value: '' } })
    expect(yellowInput.value).toBe('')

    fireEvent.change(redInput, { target: { value: '' } })
    expect(redInput.value).toBe('')

    // Entering 0 must stay 0 and submit 0
    fireEvent.change(yellowInput, { target: { value: '0' } })
    fireEvent.change(redInput, { target: { value: '0' } })
    expect(yellowInput.value).toBe('0')
    expect(redInput.value).toBe('0')

    const form = yellowInput.closest('form')
    if (!form) {
      throw new Error('form not found')
    }
    fireEvent.submit(form)

    await waitFor(() =>
      expect(mockPut).toHaveBeenCalledWith(
        '/api/status-page',
        expect.objectContaining({
          uptime_yellow_threshold: 0,
          uptime_red_threshold: 0
        })
      )
    )
  })
})
