import { getRouteApi, Link } from '@tanstack/react-router'
import { AlertTriangle, ArrowLeft } from 'lucide-react'
import { useEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { CapabilityDisabledNotice } from '@/components/server/capability-disabled-notice'
import { TerminalView } from '@/components/terminal/terminal-view'
import { Button } from '@/components/ui/button'
import { useServer } from '@/hooks/use-api'
import { useTerminalWs } from '@/hooks/use-terminal-ws'
import { CAP_TERMINAL, getEffectiveCapabilityEnabled } from '@/lib/capabilities'

const routeApi = getRouteApi('/_authed/terminal/$serverId')

function statusColor(status: string): string {
  if (status === 'connected') {
    return 'bg-green-500'
  }
  if (status === 'connecting') {
    return 'bg-yellow-500'
  }
  return 'bg-red-500'
}

function statusLabelKey(status: string): 'status_connected' | 'status_connecting' | 'status_closed' {
  if (status === 'connected') {
    return 'status_connected'
  }
  if (status === 'connecting') {
    return 'status_connecting'
  }
  return 'status_closed'
}

export function TerminalPage() {
  const { t } = useTranslation(['terminal', 'common'])
  const { serverId } = routeApi.useParams()
  const { data: server, error: serverError, isError, isFetching, isLoading, refetch } = useServer(serverId)
  const terminalDisabled =
    !!server && !getEffectiveCapabilityEnabled(server.effective_capabilities, server.capabilities, CAP_TERMINAL)
  const canConnect = !!server && !terminalDisabled
  const { connect, disconnect, error, onData, sendInput, sendResize, status } = useTerminalWs(serverId)
  const writeRef = useRef<((data: string) => void) | null>(null)

  useEffect(() => {
    onData((data) => {
      if (writeRef.current) {
        writeRef.current(data)
      }
    })
  }, [onData])

  useEffect(() => {
    // Wait until server capabilities load, and don't open the PTY socket when
    // the server has the terminal capability disabled — it would only be
    // rejected server-side. Show the notice instead.
    if (!canConnect) {
      return
    }
    connect()
    return () => {
      disconnect()
    }
  }, [canConnect, connect, disconnect])

  const renderBody = () => {
    if (terminalDisabled) {
      return <CapabilityDisabledNotice />
    }
    if (isError && !server) {
      return (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6 text-center" role="alert">
          <AlertTriangle aria-hidden="true" className="size-8 text-destructive" />
          <p className="max-w-md text-destructive text-sm">
            {serverError instanceof Error ? serverError.message : t('common:errors.data_load_failed')}
          </p>
          <Button
            disabled={isFetching}
            onClick={() => {
              Promise.resolve(refetch?.()).catch(() => undefined)
            }}
            size="sm"
            type="button"
            variant="outline"
          >
            {t('common:retry', { defaultValue: 'Retry' })}
          </Button>
        </div>
      )
    }
    if (isLoading && !server) {
      return (
        <div className="flex min-h-0 flex-1 items-center justify-center p-6 text-muted-foreground text-sm">
          {t('common:loading')}
        </div>
      )
    }
    return (
      <div className="min-h-0 flex-1 p-1 sm:p-2">
        <TerminalView onData={sendInput} onResize={sendResize} writeRef={writeRef} />
      </div>
    )
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 sm:gap-3 sm:px-4">
        <Link params={{ id: serverId }} search={{ range: 'realtime' }} to="/servers/$id">
          <Button size="sm" variant="ghost">
            <ArrowLeft className="size-4" />
            {t('back')}
          </Button>
        </Link>
        <h1 className="font-semibold text-base sm:text-lg">{t('title')}</h1>
        <span className="text-muted-foreground text-xs sm:text-sm">{serverId.slice(0, 8)}...</span>
        {isLoading && !server && (
          <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-2">
            <span className="inline-block size-2 animate-pulse rounded-full bg-muted-foreground" />
            <span className="text-muted-foreground text-xs">{t('common:loading')}</span>
          </div>
        )}
        {canConnect && (
          <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-2">
            <span className={`inline-block size-2 rounded-full ${statusColor(status)}`} />
            <span className="text-muted-foreground text-xs">{t(statusLabelKey(status))}</span>
            {error && status !== 'connected' && status !== 'connecting' && (
              <span className="text-red-500 text-xs">{error}</span>
            )}
            {status === 'closed' && (
              <Button onClick={connect} size="sm" variant="outline">
                {t('reconnect')}
              </Button>
            )}
          </div>
        )}
      </div>
      {renderBody()}
    </div>
  )
}
