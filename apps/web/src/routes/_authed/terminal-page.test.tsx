import { cleanup, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ServerResponse } from '@/lib/api-schema'
import { CAP_TERMINAL } from '@/lib/capabilities'

const mockUseServer = vi.fn()
const mockConnect = vi.fn()
const mockDisconnect = vi.fn()
const mockOnData = vi.fn()

vi.mock('@tanstack/react-router', () => ({
  getRouteApi: () => ({
    useParams: () => ({ serverId: 'srv-12345678' })
  }),
  Link: ({ children }: { children?: ReactNode }) => <a href="/servers/srv-12345678">{children}</a>
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('@/components/server/capability-disabled-notice', () => ({
  CapabilityDisabledNotice: () => <div data-testid="capability-disabled-notice" />
}))

vi.mock('@/components/terminal/terminal-view', () => ({
  TerminalView: () => <div data-testid="terminal-view" />
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/hooks/use-api', () => ({
  useServer: (id: string) => mockUseServer(id)
}))

vi.mock('@/hooks/use-terminal-ws', () => ({
  useTerminalWs: () => ({
    connect: mockConnect,
    disconnect: mockDisconnect,
    error: null,
    onData: mockOnData,
    sendInput: vi.fn(),
    sendResize: vi.fn(),
    status: 'closed'
  })
}))

const { TerminalPage } = await import('./terminal.$serverId-page')

describe('TerminalPage', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    cleanup()
  })

  it('does not open the PTY WebSocket before server capabilities finish loading, and stays disconnected if CAP_TERMINAL is disabled', () => {
    mockUseServer.mockReturnValue({ data: undefined, isLoading: true })

    const { rerender } = render(<TerminalPage />)

    expect(mockConnect).not.toHaveBeenCalled()
    expect(screen.queryByRole('button', { name: 'reconnect' })).not.toBeInTheDocument()

    // Server resolves with CAP_TERMINAL disabled
    mockUseServer.mockReturnValue({
      data: {
        id: 'srv-12345678',
        capabilities: 0,
        effective_capabilities: 0
      } as ServerResponse,
      isLoading: false
    })

    rerender(<TerminalPage />)

    expect(mockConnect).not.toHaveBeenCalled()
    expect(screen.getByTestId('capability-disabled-notice')).toBeInTheDocument()
  })

  it('connects once server loads with CAP_TERMINAL enabled and disconnects on unmount', () => {
    mockUseServer.mockReturnValue({ data: undefined, isLoading: true })

    const { rerender, unmount } = render(<TerminalPage />)
    expect(mockConnect).not.toHaveBeenCalled()

    mockUseServer.mockReturnValue({
      data: {
        id: 'srv-12345678',
        capabilities: CAP_TERMINAL,
        effective_capabilities: CAP_TERMINAL
      } as ServerResponse,
      isLoading: false
    })

    rerender(<TerminalPage />)

    expect(mockConnect).toHaveBeenCalledOnce()
    expect(screen.getByTestId('terminal-view')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'reconnect' })).toBeInTheDocument()

    unmount()
    expect(mockDisconnect).toHaveBeenCalledOnce()
  })
})
