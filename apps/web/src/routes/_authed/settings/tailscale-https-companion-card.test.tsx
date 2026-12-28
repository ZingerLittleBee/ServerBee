import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { LocalTailscaleStatusResponse, TailscaleCompanionPairingResponse } from '@/lib/api-schema'

const mockPost = vi.fn()
const mockQrToDataURL = vi.fn()

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    info: vi.fn(),
    success: vi.fn()
  }
}))

vi.mock('qrcode', () => ({
  default: {
    toDataURL: (...args: unknown[]) => mockQrToDataURL(...args)
  }
}))

vi.mock('@/lib/api-client', () => ({
  api: {
    get: vi.fn(),
    post: (path: string, body: unknown) => mockPost(path, body),
    put: vi.fn()
  }
}))

const { TailscaleHttpsCompanionCard } = await import('./tailscale-local-section')

const LOCAL_STATUS = {
  backend_state: 'Running',
  cert_domains: ['box.example.ts.net'],
  online_peer_count: 1,
  peer_count: 1,
  self_node: {
    dns_name: 'box.example.ts.net',
    hostname: 'box',
    https_ready: true,
    tailnet_name: 'example.ts.net',
    tailscale_ips: ['100.64.0.1']
  },
  serve_can_configure: true,
  serve_https_active: true,
  server_tailnet_url: 'https://box.example.ts.net',
  socket_detected: true,
  socket_writable: true
} as LocalTailscaleStatusResponse

const PAIRING_RESPONSE: TailscaleCompanionPairingResponse = {
  ats_warning: null,
  code: 'abc',
  expires_in_secs: 60,
  https_ready: true,
  qr_payload: 'serverbee://pair?code=abc',
  server_url: 'https://box.example.ts.net',
  tailnet_name: 'example.ts.net'
}

function renderCard() {
  const qc = new QueryClient({
    defaultOptions: {
      mutations: { gcTime: Number.POSITIVE_INFINITY, retry: false }
    }
  })
  return render(
    <QueryClientProvider client={qc}>
      <TailscaleHttpsCompanionCard isAdmin={true} isLoading={false} localStatus={LOCAL_STATUS} overview={undefined} />
    </QueryClientProvider>
  )
}

describe('TailscaleHttpsCompanionCard', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.useFakeTimers()
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it('does not leak a countdown setInterval when unmounted while QR generation is in flight', async () => {
    let resolveQr!: (value: string) => void
    const qrPromise = new Promise<string>((resolve) => {
      resolveQr = resolve
    })
    mockPost.mockResolvedValueOnce(PAIRING_RESPONSE)
    mockQrToDataURL.mockReturnValueOnce(qrPromise)

    const setIntervalSpy = vi.spyOn(globalThis, 'setInterval')
    try {
      const view = renderCard()
      fireEvent.click(screen.getByRole('button', { name: 'settings.httpsCompanion.generateQrButton' }))

      // Flush api.post resolution so onSuccess reaches `await QRCode.toDataURL(...)`
      await act(async () => {
        await Promise.resolve()
        await Promise.resolve()
      })
      expect(mockQrToDataURL).toHaveBeenCalledOnce()

      // Unmount BEFORE QRCode.toDataURL resolves
      view.unmount()

      await act(async () => {
        resolveQr('data:image/png;base64,AAAA')
        await Promise.resolve()
        await Promise.resolve()
      })

      expect(setIntervalSpy).not.toHaveBeenCalled()
    } finally {
      setIntervalSpy.mockRestore()
    }
  })

  it('ticks down the QR expiry countdown and clears its interval once it reaches zero', async () => {
    mockPost.mockResolvedValueOnce({ ...PAIRING_RESPONSE, expires_in_secs: 2 })
    mockQrToDataURL.mockResolvedValueOnce('data:image/png;base64,AAAA')

    const setIntervalSpy = vi.spyOn(globalThis, 'setInterval')
    const clearIntervalSpy = vi.spyOn(globalThis, 'clearInterval')
    try {
      renderCard()
      fireEvent.click(screen.getByRole('button', { name: 'settings.httpsCompanion.generateQrButton' }))

      await act(async () => {
        await Promise.resolve()
        await Promise.resolve()
        await Promise.resolve()
      })

      expect(setIntervalSpy).toHaveBeenCalledOnce()
      const intervalHandle = setIntervalSpy.mock.results[0]?.value
      expect(clearIntervalSpy).not.toHaveBeenCalled()

      act(() => {
        vi.advanceTimersByTime(1000)
      })
      expect(clearIntervalSpy).not.toHaveBeenCalled()

      act(() => {
        vi.advanceTimersByTime(1000)
      })

      expect(clearIntervalSpy).toHaveBeenCalledWith(intervalHandle)
      expect(screen.getByText('settings.httpsCompanion.qrExpired')).toBeInTheDocument()
    } finally {
      setIntervalSpy.mockRestore()
      clearIntervalSpy.mockRestore()
    }
  })
})
