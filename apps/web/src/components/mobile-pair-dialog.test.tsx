import { act, fireEvent, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { MobilePairDialog } from './mobile-pair-dialog'

const mockApiPost = vi.fn()
const mockQrToDataUrl = vi.fn()
const mockToastError = vi.fn()

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: Record<string, unknown>) => (opts?.time ? `${key}:${String(opts.time)}` : key)
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: (...args: unknown[]) => mockToastError(...args)
  }
}))

vi.mock('@/lib/api-client', () => ({
  api: {
    post: (...args: unknown[]) => mockApiPost(...args)
  }
}))

vi.mock('qrcode', () => ({
  default: {
    toDataURL: (...args: unknown[]) => mockQrToDataUrl(...args)
  }
}))

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({
    children,
    onOpenChange,
    open
  }: {
    children?: ReactNode
    onOpenChange?: (open: boolean) => void
    open?: boolean
  }) => (
    <div data-open={String(Boolean(open))} data-testid="pair-dialog-root">
      <button data-testid="open-dialog" onClick={() => onOpenChange?.(true)} type="button">
        open
      </button>
      <button data-testid="close-dialog" onClick={() => onOpenChange?.(false)} type="button">
        close
      </button>
      {open ? children : null}
    </div>
  ),
  DialogContent: ({ children }: { children?: ReactNode }) => <div data-testid="dialog-content">{children}</div>,
  DialogDescription: ({ children }: { children?: ReactNode }) => <p>{children}</p>,
  DialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>,
  DialogTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, reject, resolve }
}

describe('MobilePairDialog', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('does not leak a countdown interval or set state when closed mid-flight', async () => {
    const apiDeferred = deferred<{ code: string; expires_in_secs: number }>()
    mockApiPost.mockReturnValue(apiDeferred.promise)
    mockQrToDataUrl.mockResolvedValue('data:image/png;base64,abc')

    const setIntervalSpy = vi.spyOn(globalThis, 'setInterval')

    render(<MobilePairDialog />)

    // Open dialog, initiating api.post
    fireEvent.click(screen.getByTestId('open-dialog'))
    expect(mockApiPost).toHaveBeenCalledWith('/api/mobile/pair')

    // Close dialog before api.post resolves
    fireEvent.click(screen.getByTestId('close-dialog'))

    // Resolve the stale in-flight request
    await act(async () => {
      apiDeferred.resolve({ code: 'PAIR-123', expires_in_secs: 60 })
      await Promise.resolve()
      await Promise.resolve()
    })

    // No QR generation and no leaked interval should occur after close
    expect(mockQrToDataUrl).not.toHaveBeenCalled()
    expect(setIntervalSpy).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('does not leak a countdown interval when unmounted while QR generation is in-flight', async () => {
    mockApiPost.mockResolvedValue({ code: 'PAIR-456', expires_in_secs: 60 })
    const qrDeferred = deferred<string>()
    mockQrToDataUrl.mockReturnValue(qrDeferred.promise)

    const setIntervalSpy = vi.spyOn(globalThis, 'setInterval')

    const { unmount } = render(<MobilePairDialog />)
    fireEvent.click(screen.getByTestId('open-dialog'))

    // Flush api.post resolution so QRCode.toDataURL is in-flight
    await act(async () => {
      await Promise.resolve()
    })
    expect(mockQrToDataUrl).toHaveBeenCalledTimes(1)

    // Unmount before QR resolves
    unmount()

    await act(async () => {
      qrDeferred.resolve('data:image/png;base64,xyz')
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(setIntervalSpy).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('counts down cleanly and clears the interval when reaching zero', async () => {
    mockApiPost.mockResolvedValue({ code: 'PAIR-789', expires_in_secs: 2 })
    mockQrToDataUrl.mockResolvedValue('data:image/png;base64,ok')

    render(<MobilePairDialog />)
    fireEvent.click(screen.getByTestId('open-dialog'))

    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(screen.getByText('mobile.expires_in:0:02')).toBeInTheDocument()
    expect(vi.getTimerCount()).toBe(1)

    act(() => {
      vi.advanceTimersByTime(1000)
    })
    expect(screen.getByText('mobile.expires_in:0:01')).toBeInTheDocument()

    act(() => {
      vi.advanceTimersByTime(1000)
    })
    expect(screen.getByText('mobile.code_expired')).toBeInTheDocument()
    expect(vi.getTimerCount()).toBe(0)
  })
})
