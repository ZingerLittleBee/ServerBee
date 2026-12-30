import { useCallback, useEffect, useRef, useState } from 'react'
import { subscribeServerBrowserMessage } from '@/hooks/use-servers-ws'
import type { NetworkProbeResultData } from '@/lib/network-types'

const MAX_POINTS = 200
const TRIM_AT = 250

interface RealtimeData {
  [targetId: string]: NetworkProbeResultData[]
}

interface ScopedRealtimeData {
  data: RealtimeData
  serverId: string
}

const EMPTY_DATA: RealtimeData = {}

export function useNetworkRealtime(serverId: string) {
  const [state, setState] = useState<ScopedRealtimeData>(() => ({ data: EMPTY_DATA, serverId }))
  const dataRef = useRef<ScopedRealtimeData>({ data: EMPTY_DATA, serverId })
  const serverIdRef = useRef(serverId)
  serverIdRef.current = serverId

  // Return an empty buffer immediately when serverId changes so the first
  // render for the new server never leaks the previous server's samples.
  const data = state.serverId === serverId ? state.data : EMPTY_DATA

  useEffect(() => {
    if (dataRef.current.serverId !== serverId) {
      const empty = { data: EMPTY_DATA, serverId }
      dataRef.current = empty
      setState(empty)
    }
  }, [serverId])

  const handleUpdate = useCallback(
    (msg: Record<string, unknown>) => {
      if (msg.server_id !== serverId) {
        return
      }

      // handleWsMessage validated the shape before dispatching.
      const results = msg.results as NetworkProbeResultData[]
      const currentData = dataRef.current.serverId === serverId ? dataRef.current.data : EMPTY_DATA
      const newData = { ...currentData }

      for (const result of results) {
        // Rebuild the array immutably: `newData` is only a shallow copy of the
        // previous state, so pushing in place would mutate the array still held by
        // the last committed React state. This runs on every probe tick.
        const next = [...(newData[result.target_id] ?? []), result]
        newData[result.target_id] = next.length > TRIM_AT ? next.slice(-MAX_POINTS) : next
      }

      const nextState = { data: newData, serverId }
      dataRef.current = nextState
      setState(nextState)
    },
    [serverId]
  )

  useEffect(
    () => (serverId ? subscribeServerBrowserMessage('network_probe_update', serverId, handleUpdate) : undefined),
    [handleUpdate, serverId]
  )

  const reset = useCallback(() => {
    const empty = { data: EMPTY_DATA, serverId: serverIdRef.current }
    dataRef.current = empty
    setState(empty)
  }, [])

  return { data, reset }
}
