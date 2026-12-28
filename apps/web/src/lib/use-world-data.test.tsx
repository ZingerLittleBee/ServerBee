import { renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const VALID_TOPOLOGY = {
  type: 'Topology',
  objects: {
    countries: {
      type: 'GeometryCollection',
      geometries: [
        {
          type: 'Point',
          coordinates: [139.6917, 35.6895],
          properties: { name: 'Japan' }
        }
      ]
    }
  },
  arcs: []
}

describe('useWorldDataStandalone', () => {
  let consoleErrorSpy: ReturnType<typeof vi.spyOn>

  beforeEach(() => {
    vi.resetModules()
    consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => undefined)
  })

  afterEach(() => {
    consoleErrorSpy.mockRestore()
    vi.unstubAllGlobals()
  })

  it('rejects non-2xx responses and retries on subsequent mount instead of caching failure forever', async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        new Response(JSON.stringify(VALID_TOPOLOGY), {
          status: 500,
          headers: { 'Content-Type': 'application/json' }
        })
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify(VALID_TOPOLOGY), {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        })
      )
    vi.stubGlobal('fetch', fetchMock)

    const { useWorldDataStandalone } = await import('./use-world-data')

    const first = renderHook(() => useWorldDataStandalone())
    await waitFor(() => expect(first.result.current.isLoading).toBe(false))
    expect(first.result.current.worldData).toBeNull()
    expect(fetchMock).toHaveBeenCalledTimes(1)
    first.unmount()

    const second = renderHook(() => useWorldDataStandalone())
    await waitFor(() => expect(second.result.current.isLoading).toBe(false))
    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(second.result.current.worldData?.features).toHaveLength(1)
    expect(second.result.current.worldData?.features[0]?.properties?.name).toBe('Japan')
    second.unmount()
  })

  it('retries after a network rejection and caches once a fetch succeeds', async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValueOnce(
        new Response(JSON.stringify(VALID_TOPOLOGY), {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        })
      )
    vi.stubGlobal('fetch', fetchMock)

    const { useWorldDataStandalone } = await import('./use-world-data')

    const first = renderHook(() => useWorldDataStandalone())
    await waitFor(() => expect(first.result.current.isLoading).toBe(false))
    expect(first.result.current.worldData).toBeNull()
    first.unmount()

    const second = renderHook(() => useWorldDataStandalone())
    await waitFor(() => expect(second.result.current.isLoading).toBe(false))
    expect(second.result.current.worldData?.features).toHaveLength(1)
    expect(fetchMock).toHaveBeenCalledTimes(2)
    second.unmount()

    // Subsequent mount must reuse the cached FeatureCollection without fetching again.
    const third = renderHook(() => useWorldDataStandalone())
    expect(third.result.current.isLoading).toBe(false)
    expect(third.result.current.worldData?.features).toHaveLength(1)
    expect(fetchMock).toHaveBeenCalledTimes(2)
    third.unmount()
  })
})
