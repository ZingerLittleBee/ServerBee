import { useCallback, useEffect, useRef, useState } from 'react'

type TerminalStatus = 'closed' | 'connected' | 'connecting' | 'error'

interface TerminalMessage {
  data?: string
  error?: string
  session_id?: string
  type: string
}

const BASE64_CHUNK_SIZE = 32_768
const utf8Encoder = new TextEncoder()

function encodeUtf8Base64(text: string): string {
  const bytes = utf8Encoder.encode(text)
  let binary = ''
  for (let i = 0; i < bytes.length; i += BASE64_CHUNK_SIZE) {
    binary += String.fromCharCode(...bytes.subarray(i, i + BASE64_CHUNK_SIZE))
  }
  return btoa(binary)
}

function decodeBase64Bytes(base64: string): Uint8Array {
  const binary = atob(base64)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i)
  }
  return bytes
}

function decodeOutputChunk(base64: string, decoder: TextDecoder): string | null {
  try {
    return decoder.decode(decodeBase64Bytes(base64), { stream: true })
  } catch {
    console.warn('Terminal WS: invalid base64 data')
    return null
  }
}

export function useTerminalWs(serverId: string) {
  const wsRef = useRef<WebSocket | null>(null)
  const [status, setStatus] = useState<TerminalStatus>('closed')
  const [error, setError] = useState<string | null>(null)
  const onDataRef = useRef<((data: string) => void) | null>(null)

  // Detach all handlers before closing so a stale socket's async onerror/onclose
  // (common under StrictMode double-invoke or rapid reconnects) can no longer
  // mutate state and clobber the live connection's status/error.
  const teardown = useCallback((ws: WebSocket | null) => {
    if (!ws) {
      return
    }
    ws.onopen = null
    ws.onmessage = null
    ws.onerror = null
    ws.onclose = null
    ws.close()
  }, [])

  const connect = useCallback(() => {
    teardown(wsRef.current)

    setStatus('connecting')
    setError(null)

    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
    const url = `${protocol}//${window.location.host}/api/ws/terminal/${serverId}`
    const ws = new WebSocket(url)
    const utf8Decoder = new TextDecoder('utf-8')

    ws.onopen = () => {
      setStatus('connected')
      setError(null)
    }

    ws.onmessage = (event) => {
      let msg: TerminalMessage
      try {
        msg = JSON.parse(event.data as string)
      } catch {
        console.warn('Terminal WS: invalid JSON', event.data)
        return
      }
      switch (msg.type) {
        case 'output': {
          if (typeof msg.data === 'string' && onDataRef.current) {
            const decoded = decodeOutputChunk(msg.data, utf8Decoder)
            if (decoded && decoded.length > 0) {
              onDataRef.current(decoded)
            }
          }
          break
        }
        case 'started':
          break
        case 'error':
          setError(msg.error ?? 'Unknown error')
          break
        case 'session':
          break
        default:
          break
      }
    }

    ws.onerror = () => {
      setStatus('error')
      setError('WebSocket connection failed')
    }

    ws.onclose = () => {
      const trailing = utf8Decoder.decode()
      if (trailing.length > 0 && onDataRef.current) {
        onDataRef.current(trailing)
      }
      setStatus('closed')
    }

    wsRef.current = ws
  }, [serverId, teardown])

  const disconnect = useCallback(() => {
    teardown(wsRef.current)
    wsRef.current = null
    setStatus('closed')
  }, [teardown])

  const sendInput = useCallback((data: string) => {
    if (wsRef.current?.readyState === WebSocket.OPEN) {
      const encoded = encodeUtf8Base64(data)
      wsRef.current.send(JSON.stringify({ type: 'input', data: encoded }))
    }
  }, [])

  const sendResize = useCallback((rows: number, cols: number) => {
    if (wsRef.current?.readyState === WebSocket.OPEN) {
      wsRef.current.send(JSON.stringify({ type: 'resize', rows, cols }))
    }
  }, [])

  const onData = useCallback((callback: (data: string) => void) => {
    onDataRef.current = callback
  }, [])

  useEffect(() => {
    return () => {
      teardown(wsRef.current)
      wsRef.current = null
    }
  }, [teardown])

  return { connect, disconnect, error, onData, sendInput, sendResize, status }
}
