import { useCallback, useEffect, useRef, useState } from 'react'
import { stripAnsi } from '@/lib/ansi'
import { WsClient } from '@/lib/ws-client'
import type { DockerLogEntry } from '@/routes/_authed/servers/$serverId/docker/types'

const MAX_LOG_ENTRIES = 1000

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

export function useDockerLogs({
  serverId,
  containerId,
  tail = 100,
  follow = true
}: UseDockerLogsOptions): UseDockerLogsResult {
  const [logs, setLogs] = useState<DockerLogLine[]>([])
  const [isConnected, setIsConnected] = useState(false)
  const pendingRef = useRef<DockerLogLine[]>([])
  const rafIdRef = useRef<number | null>(null)

  useEffect(() => {
    const ws = new WsClient(`/api/ws/docker/logs/${serverId}`)

    const flushPending = () => {
      rafIdRef.current = null
      const batch = pendingRef.current
      if (batch.length === 0) {
        return
      }
      pendingRef.current = []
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
        for (const entry of entries) {
          pendingRef.current.push({
            ...entry,
            id: nextLogLineId++,
            plainMessage: stripAnsi(entry.message)
          })
        }
        if (rafIdRef.current === null) {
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
