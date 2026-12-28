import { QueryClient } from '@tanstack/react-query'
import { act, renderHook } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { handleWsMessage } from '@/hooks/use-servers-ws'
import { useNetworkRealtime } from './use-network-realtime'

describe('useNetworkRealtime', () => {
  it('resets the realtime probe buffer immediately when serverId changes without leaking previous server samples', () => {
    const queryClient = new QueryClient()
    const observedRenders: Array<{ keys: string[]; serverId: string }> = []

    const { result, rerender } = renderHook(
      ({ serverId }: { serverId: string }) => {
        const hook = useNetworkRealtime(serverId)
        observedRenders.push({ keys: Object.keys(hook.data), serverId })
        return hook
      },
      { initialProps: { serverId: 'server-a' } }
    )

    act(() => {
      handleWsMessage(
        {
          type: 'network_probe_update',
          server_id: 'server-a',
          results: [
            {
              avg_latency: 15,
              max_latency: 18,
              min_latency: 12,
              packet_loss: 0,
              packet_received: 5,
              packet_sent: 5,
              target_id: 'target-a',
              timestamp: '2026-12-27T02:00:00.000Z'
            }
          ]
        },
        queryClient
      )
    })

    expect(result.current.data['target-a']).toHaveLength(1)
    expect(result.current.data['target-a'][0]?.avg_latency).toBe(15)

    // Switch to server-b: even on the very first render with server-b, server-a's data must not be exposed.
    rerender({ serverId: 'server-b' })
    expect(result.current.data).toEqual({})
    const serverBRenders = observedRenders.filter((entry) => entry.serverId === 'server-b')
    expect(serverBRenders.length).toBeGreaterThan(0)
    expect(serverBRenders[0]?.keys).toEqual([])

    // Incoming samples for server-b must not be merged with server-a's buffer.
    act(() => {
      handleWsMessage(
        {
          type: 'network_probe_update',
          server_id: 'server-b',
          results: [
            {
              avg_latency: 42,
              max_latency: 45,
              min_latency: 40,
              packet_loss: 0,
              packet_received: 5,
              packet_sent: 5,
              target_id: 'target-b',
              timestamp: '2026-12-27T02:00:05.000Z'
            }
          ]
        },
        queryClient
      )
    })

    expect(Object.keys(result.current.data)).toEqual(['target-b'])
    expect(result.current.data['target-b'][0]?.avg_latency).toBe(42)

    // Switching back to server-a starts clean rather than resurrecting stale samples.
    rerender({ serverId: 'server-a' })
    expect(result.current.data).toEqual({})
  })
})
