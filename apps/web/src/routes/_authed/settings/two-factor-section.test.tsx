import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const mockGet = vi.fn()
const mockPost = vi.fn()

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

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/input', () => ({
  Input: (props: Record<string, unknown>) => <input {...props} />
}))

vi.mock('@/components/ui/skeleton', () => ({
  Skeleton: () => <div data-testid="skeleton" />
}))

vi.mock('@/lib/api-client', () => ({
  api: {
    get: (path: string) => mockGet(path),
    post: (path: string, body?: unknown) => mockPost(path, body)
  }
}))

const { TwoFactorSection } = await import('./two-factor-section')

function renderSection() {
  const qc = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
      mutations: { retry: false }
    }
  })
  return render(
    <QueryClientProvider client={qc}>
      <TwoFactorSection />
    </QueryClientProvider>
  )
}

describe('TwoFactorSection', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockGet.mockResolvedValue({ enabled: true })
  })

  afterEach(() => {
    cleanup()
  })

  it('keeps the disable form open while pending, blocks double submit, and shows inline error on failure', async () => {
    let rejectDisable!: (err: Error) => void
    const pendingPromise = new Promise<never>((_, reject) => {
      rejectDisable = reject
    })
    mockPost.mockReturnValueOnce(pendingPromise)

    renderSection()

    fireEvent.click(await screen.findByRole('button', { name: 'security.disable_2fa' }))

    const passwordInput = screen.getByLabelText('security.current_password')
    fireEvent.change(passwordInput, { target: { value: 'wrong-pass' } })

    const confirmBtn = screen.getByRole('button', { name: 'security.confirm_disable' })
    const form = confirmBtn.closest('form')
    if (!form) {
      throw new Error('disable form not found')
    }
    fireEvent.submit(form)

    // Form stays open while mutation is in flight and confirm button is disabled
    await waitFor(() => expect(confirmBtn).toBeDisabled())
    expect(screen.getByLabelText('security.current_password')).toBeInTheDocument()

    // Attempted double submit while pending must be ignored
    fireEvent.submit(form)
    expect(mockPost).toHaveBeenCalledTimes(1)

    // Reject with wrong-password error -> form stays open and renders inline error
    rejectDisable(new Error('Invalid password'))
    expect(await screen.findByText('Invalid password')).toBeInTheDocument()
    expect(screen.getByLabelText('security.current_password')).toBeInTheDocument()

    // Canceling and reopening clears the stale inline error
    fireEvent.click(screen.getByRole('button', { name: 'common:cancel' }))
    fireEvent.click(screen.getByRole('button', { name: 'security.disable_2fa' }))
    expect(screen.queryByText('Invalid password')).not.toBeInTheDocument()
  })

  it('closes the disable form and resets the password field once disable succeeds', async () => {
    mockPost.mockResolvedValueOnce({ ok: true })

    renderSection()

    fireEvent.click(await screen.findByRole('button', { name: 'security.disable_2fa' }))
    const passwordInput = screen.getByLabelText('security.current_password')
    fireEvent.change(passwordInput, { target: { value: 'correct-pass' } })

    const form = passwordInput.closest('form')
    if (!form) {
      throw new Error('disable form not found')
    }
    fireEvent.submit(form)

    await waitFor(() => expect(screen.queryByLabelText('security.current_password')).not.toBeInTheDocument())
    expect(mockPost).toHaveBeenCalledWith('/api/auth/2fa/disable', { password: 'correct-pass' })
  })

  it('guards enable against double submit, disables Cancel while pending, and clears stale error on cancel and re-setup', async () => {
    mockGet.mockResolvedValue({ enabled: false })
    let rejectEnable!: (err: Error) => void
    const pendingEnable = new Promise<never>((_, reject) => {
      rejectEnable = reject
    })
    mockPost
      .mockResolvedValueOnce({ qr_code_base64: 'AA==', secret: 'SECRET1' })
      .mockReturnValueOnce(pendingEnable)
      .mockResolvedValueOnce({ qr_code_base64: 'BB==', secret: 'SECRET2' })

    renderSection()

    fireEvent.click(await screen.findByRole('button', { name: 'security.setup_2fa' }))

    const codeInput = await screen.findByLabelText('security.enter_code')
    fireEvent.change(codeInput, { target: { value: '123456' } })

    const verifyBtn = screen.getByRole('button', { name: 'security.verify_enable' })
    const cancelBtn = screen.getByRole('button', { name: 'common:cancel' })
    const form = verifyBtn.closest('form')
    if (!form) {
      throw new Error('enable form not found')
    }

    fireEvent.submit(form)

    // Both submit and Cancel must be disabled while enableMutation is pending
    await waitFor(() => expect(verifyBtn).toBeDisabled())
    expect(cancelBtn).toBeDisabled()

    // Programmatic double submit while pending must be ignored
    fireEvent.submit(form)
    expect(mockPost).toHaveBeenCalledTimes(2)
    expect(mockPost).toHaveBeenLastCalledWith('/api/auth/2fa/enable', { code: '123456' })

    // Failure shows inline invalid_code error and re-enables Cancel
    rejectEnable(new Error('Invalid code'))
    expect(await screen.findByText('security.invalid_code')).toBeInTheDocument()
    expect(cancelBtn).not.toBeDisabled()

    // Canceling and starting setup again must not show the stale error
    fireEvent.click(cancelBtn)
    fireEvent.click(await screen.findByRole('button', { name: 'security.setup_2fa' }))
    await screen.findByLabelText('security.enter_code')
    expect(screen.queryByText('security.invalid_code')).not.toBeInTheDocument()
  })
})
