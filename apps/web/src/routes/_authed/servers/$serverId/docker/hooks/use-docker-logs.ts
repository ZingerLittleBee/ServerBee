import { useCallback, useEffect, useRef, useState } from 'react'
import { stripAnsi } from '@/lib/ansi'
import { WsClient } from '@/lib/ws-client'
import type { DockerLogEntry } from '@/routes/_authed/servers/$serverId/docker/types'

export const MAX_LOG_ENTRIES = 1000

let nextLogLineId = 1

export interface DockerLogLine extends DockerLogEntry {
  id: number
  plainMessage: string
}

interface DockerLogSessionMessage {
  session_id: string
  type: 'session'
}

interface DockerLogEntriesMessage {
  entries: DockerLogEntry[]
  type: 'logs'
}

interface UseDockerLogsOptions {
  containerId: string
  follow?: boolean
  serverId: string
  tail?: number
}

interface UseDockerLogsResult {
  clearLogs: () => void
  isConnected: boolean
  logs: DockerLogLine[]
}

/**
 * Append incoming raw log entries while enforcing the MAX_LOG_ENTRIES cap
 * immediately so backgrounded tabs (where rAF is paused) never grow pendingRef
 * unboundedly and never run stripAnsi on lines that will be discarded before flush.
 */
export function appendPendingLogEntries(
  pending: DockerLogEntry[],
  incoming: readonly DockerLogEntry[],
  maxEntries = MAX_LOG_ENTRIES
): DockerLogEntry[] {
  if (incoming.length === 0) {
    return pending
  }
  if (incoming.length >= maxEntries) {
    return incoming.slice(-maxEntries)
  }
  const overflow = pending.length + incoming.length - maxEntries
  if (overflow > 0) {
    pending.splice(0, overflow)
  }
  for (const entry of incoming) {
    pending.push(entry)
  }
  return pending
}

export function useDockerLogs({
  serverId,
  containerId,
  tail = 100,
  follow = true
}: UseDockerLogsOptions): UseDockerLogsResult {
  const [logs, setLogs] = useState<DockerLogLine[]>([])
  const [isConnected, setIsConnected] = useState(false)
  const pendingRef = useRef<DockerLogEntry[]>([])
  const rafIdRef = useRef<number | null>(null)

  useEffect(() => {
    const ws = new WsClient(`/api/ws/docker/logs/${serverId}`)

    const flushPending = () => {
      rafIdRef.current = null
      const rawBatch = pendingRef.current
      if (rawBatch.length === 0) {
        return
      }
      pendingRef.current = []
      const batch: DockerLogLine[] = rawBatch.map((entry) => ({
        ...entry,
        id: nextLogLineId++,
        plainMessage: stripAnsi(entry.message)
      }))
      setLogs((prev) => {
        const updated = prev.length === 0 ? batch : [...prev, ...batch]
        return updated.length > MAX_LOG_ENTRIES ? updated.slice(-MAX_LOG_ENTRIES) : updated
      })
    }

    ws.onConnectionStateChange((state) => {
      setIsConnected(state === 'connected')
    })

    ws.onMessage((raw) => {
      const msg = raw as DockerLogSessionMessage | DockerLogEntriesMessage
      if (msg.type === 'session') {
        ws.send({
          type: 'subscribe',
          container_id: containerId,
          tail,
          follow
        })
      } else if (msg.type === 'logs') {
        const entries = (msg as DockerLogEntriesMessage).entries
        pendingRef.current = appendPendingLogEntries(pendingRef.current, entries, MAX_LOG_ENTRIES)
        if (rafIdRef.current === null && pendingRef.current.length > 0) {
          rafIdRef.current = requestAnimationFrame(flushPending)
        }
      }
    })

    return () => {
      if (rafIdRef.current !== null) {
        cancelAnimationFrame(rafIdRef.current)
        rafIdRef.current = null
      }
      pendingRef.current = []
      ws.close()
    }
  }, [serverId, containerId, tail, follow])

  const clearLogs = useCallback(() => {
    if (rafIdRef.current !== null) {
      cancelAnimationFrame(rafIdRef.current)
      rafIdRef.current = null
    }
    pendingRef.current = []
    setLogs([])
  }, [])

  return { logs, isConnected, clearLogs }
}
