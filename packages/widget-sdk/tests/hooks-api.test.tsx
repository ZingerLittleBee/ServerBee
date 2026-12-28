import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { renderHook, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { request, useApiMutation, useApiQuery } from '../src/hooks/escape-hatch'

describe('api hooks', () => {
  let qc: QueryClient
  beforeEach(() => {
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    global.fetch = vi.fn<typeof fetch>().mockResolvedValue(
      new Response(JSON.stringify({ data: { hello: 'world' } }), {
        headers: { 'Content-Type': 'application/json' },
        status: 200
      })
    )
  })

  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={qc}>{children}</QueryClientProvider>
  )

  it('useApiQuery unwraps {data}', async () => {
    const { result } = renderHook(() => useApiQuery<{ hello: string }>('/api/test'), { wrapper })
    await waitFor(() => expect(result.current.data).toEqual({ hello: 'world' }))
  })

  it('useApiMutation calls fetch with method+body', async () => {
    const { result } = renderHook(() => useApiMutation<{ ok: true }, { x: number }>('POST', '/api/do'), { wrapper })
    await result.current.mutateAsync({ x: 1 })
    expect(global.fetch).toHaveBeenCalledWith(
      '/api/do',
      expect.objectContaining({ method: 'POST', credentials: 'include' })
    )
  })

  it('useApiQuery sorts params for stable URL + cache key', async () => {
    const { result: out1 } = renderHook(() => useApiQuery<{ hello: string }>('/api/test', { params: { b: 2, a: 1 } }), {
      wrapper
    })
    await waitFor(() => expect(out1.current.data).toEqual({ hello: 'world' }))
    const { result: out2 } = renderHook(() => useApiQuery<{ hello: string }>('/api/test', { params: { a: 1, b: 2 } }), {
      wrapper
    })
    await waitFor(() => expect(out2.current.data).toEqual({ hello: 'world' }))

    // Both should hit the same URL: a before b.
    const calledUrls = (global.fetch as unknown as { mock: { calls: unknown[][] } }).mock.calls.map(
      (call) => call[0] as string
    )
    expect(calledUrls.every((u) => u === '/api/test?a=1&b=2')).toBe(true)
  })

  it('preserves falsy JSON bodies (false, 0, empty string) with content-type header', async () => {
    for (const [value, serialized] of [
      [false, 'false'],
      [0, '0'],
      ['', '""']
    ] as const) {
      global.fetch = vi
        .fn<typeof fetch>()
        .mockResolvedValue(new Response(JSON.stringify({ ok: true }), { status: 200 }))
      await request('POST', '/api/falsy', value)
      expect(global.fetch).toHaveBeenCalledWith('/api/falsy', {
        method: 'POST',
        credentials: 'include',
        headers: { 'content-type': 'application/json' },
        body: serialized
      })
    }
  })

  it('handles 204 No Content and empty 200 responses without throwing SyntaxError', async () => {
    global.fetch = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }))
    await expect(request<void>('DELETE', '/api/item/1')).resolves.toBeUndefined()

    global.fetch = vi.fn<typeof fetch>().mockResolvedValue(new Response('', { status: 200 }))
    await expect(request<void>('POST', '/api/item/1/ack')).resolves.toBeUndefined()
  })
})
