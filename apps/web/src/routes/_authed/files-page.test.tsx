import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ServerResponse } from '@/lib/api-schema'
import { CAP_FILE } from '@/lib/capabilities'

const mockUseServer = vi.fn()
const mockUseFileList = vi.fn()

vi.mock('@tanstack/react-router', () => ({
  createFileRoute: () => (config: Record<string, unknown>) => ({
    ...config,
    fullPath: '/_authed/files/$serverId',
    useParams: () => ({ serverId: 'srv-12345678' }),
    useSearch: () => ({ path: '/' })
  }),
  Link: ({ children }: { children?: ReactNode }) => <a href="/servers/srv-12345678">{children}</a>,
  useNavigate: () => vi.fn()
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key
  })
}))

vi.mock('sonner', () => ({
  toast: { error: vi.fn(), success: vi.fn() }
}))

vi.mock('@/components/file/file-breadcrumb', () => ({
  FileBreadcrumb: () => <div data-testid="file-breadcrumb" />
}))

vi.mock('@/components/file/file-browser', () => ({
  FileBrowser: () => <div data-testid="file-browser" />
}))

vi.mock('@/components/file/file-context-menu', () => ({
  FileContextMenu: () => null
}))

vi.mock('@/components/file/file-preview', () => ({
  FilePreview: () => <div data-testid="file-preview" />
}))

vi.mock('@/components/file/file-upload-dialog', () => ({
  FileUploadDialog: () => null
}))

vi.mock('@/components/file/mkdir-dialog', () => ({
  MkdirDialog: () => null
}))

vi.mock('@/components/file/rename-dialog', () => ({
  RenameDialog: () => null
}))

vi.mock('@/components/file/transfer-bar', () => ({
  TransferBar: () => null
}))

vi.mock('@/components/server/capability-disabled-notice', () => ({
  CapabilityDisabledNotice: () => <div data-testid="capability-disabled-notice" />
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/hooks/use-api', () => ({
  useServer: (id: string) => mockUseServer(id)
}))

vi.mock('@/hooks/use-auth', () => ({
  useAuth: () => ({ user: { role: 'admin' } })
}))

vi.mock('@/hooks/use-file-api', () => ({
  useFileDeleteMutation: () => ({ isPending: false, mutate: vi.fn() }),
  useFileList: (serverId: string, path: string, enabled?: boolean) => mockUseFileList(serverId, path, enabled),
  useStartDownloadMutation: () => ({ isPending: false, mutate: vi.fn() })
}))

const { FilesPage } = await import('./files.$serverId')

function renderPage() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={qc}>
      <FilesPage />
    </QueryClientProvider>
  )
}

describe('FilesPage', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockUseFileList.mockReturnValue({ data: [], error: null, isError: false, isLoading: false })
  })

  afterEach(() => {
    cleanup()
  })

  it('gates useFileList until server capabilities resolve and renders CapabilityDisabledNotice when CAP_FILE is disabled', () => {
    mockUseServer.mockReturnValue({ data: undefined, isError: false, isLoading: true })

    const { rerender } = renderPage()

    expect(mockUseFileList).toHaveBeenLastCalledWith('srv-12345678', '/', false)
    expect(screen.getByText('common:loading')).toBeInTheDocument()
    expect(screen.queryByTestId('file-browser')).not.toBeInTheDocument()

    mockUseServer.mockReturnValue({
      data: {
        id: 'srv-12345678',
        capabilities: 0,
        effective_capabilities: 0
      } as ServerResponse,
      isError: false,
      isLoading: false
    })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    rerender(
      <QueryClientProvider client={qc}>
        <FilesPage />
      </QueryClientProvider>
    )

    expect(mockUseFileList).toHaveBeenLastCalledWith('srv-12345678', '/', false)
    expect(screen.getByTestId('capability-disabled-notice')).toBeInTheDocument()
  })

  it('renders an accessible error alert with Retry when useServer fails and enables useFileList once recovered', () => {
    const mockRefetch = vi.fn().mockResolvedValue(undefined)
    mockUseServer.mockReturnValue({
      data: undefined,
      error: new Error('Server unreachable'),
      isError: true,
      isFetching: false,
      isLoading: false,
      refetch: mockRefetch
    })

    const { rerender } = renderPage()

    expect(mockUseFileList).toHaveBeenLastCalledWith('srv-12345678', '/', false)
    expect(screen.getByRole('alert')).toHaveTextContent('Server unreachable')
    expect(screen.queryByTestId('file-browser')).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(mockRefetch).toHaveBeenCalledOnce()

    mockUseServer.mockReturnValue({
      data: {
        id: 'srv-12345678',
        capabilities: CAP_FILE,
        effective_capabilities: CAP_FILE
      } as ServerResponse,
      error: null,
      isError: false,
      isFetching: false,
      isLoading: false,
      refetch: mockRefetch
    })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    rerender(
      <QueryClientProvider client={qc}>
        <FilesPage />
      </QueryClientProvider>
    )

    expect(mockUseFileList).toHaveBeenLastCalledWith('srv-12345678', '/', true)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(screen.getByTestId('file-browser')).toBeInTheDocument()
  })
})
