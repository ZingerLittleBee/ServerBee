import { Circle, Trash2 } from 'lucide-react'
import { memo, useCallback, useEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { cn } from '@/lib/utils'
import { type DockerLogLine, useDockerLogs } from '../hooks/use-docker-logs'

const BOTTOM_THRESHOLD_PX = 24

interface ContainerLogsProps {
  containerId: string
  serverId: string
}

const LogLineItem = memo(function LogLineItem({ entry }: { entry: DockerLogLine }) {
  return (
    <code className={cn('block leading-relaxed', entry.stream === 'stderr' && 'text-red-500 dark:text-red-400')}>
      {entry.timestamp && <span className="mr-2 text-muted-foreground">{entry.timestamp}</span>}
      {entry.plainMessage}
    </code>
  )
})

export function ContainerLogs({ serverId, containerId }: ContainerLogsProps) {
  const { t } = useTranslation('docker')
  const scrollRef = useRef<HTMLDivElement>(null)
  const followRef = useRef(true)
  const isAtBottomRef = useRef(true)

  const { logs, isConnected, clearLogs } = useDockerLogs({
    serverId,
    containerId,
    follow: true,
    tail: 100
  })

  useEffect(() => {
    const el = scrollRef.current
    if (!el) {
      return
    }
    const handleScroll = () => {
      isAtBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < BOTTOM_THRESHOLD_PX
    }
    el.addEventListener('scroll', handleScroll, { passive: true })
    return () => {
      el.removeEventListener('scroll', handleScroll)
    }
  }, [])

  const lastEntryId = logs.at(-1)?.id ?? 0
  useEffect(() => {
    if (lastEntryId === 0 || !followRef.current || !isAtBottomRef.current) {
      return
    }
    const frameId = requestAnimationFrame(() => {
      const el = scrollRef.current
      if (el && followRef.current && isAtBottomRef.current) {
        el.scrollTop = el.scrollHeight
      }
    })
    return () => cancelAnimationFrame(frameId)
  }, [lastEntryId])

  const handleFollowChange = useCallback((checked: boolean) => {
    followRef.current = checked
    if (checked) {
      isAtBottomRef.current = true
      requestAnimationFrame(() => {
        const el = scrollRef.current
        if (el && followRef.current) {
          el.scrollTop = el.scrollHeight
        }
      })
    }
  }, [])

  const handleClear = useCallback(() => {
    isAtBottomRef.current = true
    clearLogs()
  }, [clearLogs])

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-3">
          <h4 className="font-medium text-sm">{t('logs.title')}</h4>
          <div className="flex items-center gap-1.5">
            <Circle
              aria-hidden="true"
              className={cn('size-2', isConnected ? 'fill-green-500 text-green-500' : 'fill-muted text-muted')}
            />
            <span className="text-muted-foreground text-xs">
              {isConnected ? t('logs.connected') : t('logs.disconnected')}
            </span>
          </div>
        </div>
        <div className="flex items-center gap-3">
          <div className="flex items-center gap-2">
            <Switch defaultChecked onCheckedChange={handleFollowChange} size="sm" />
            <Label className="text-xs">{t('logs.follow')}</Label>
          </div>
          <Button onClick={handleClear} size="sm" variant="ghost">
            <Trash2 aria-hidden="true" className="size-3.5" />
            {t('logs.clear')}
          </Button>
        </div>
      </div>

      <div className="h-[300px] overflow-y-auto rounded-lg border bg-muted/30 p-3 font-mono text-xs" ref={scrollRef}>
        {logs.length === 0 ? (
          <p className="text-muted-foreground">{t('logs.empty')}</p>
        ) : (
          <pre className="whitespace-pre-wrap break-all">
            {logs.map((entry) => (
              <LogLineItem entry={entry} key={entry.id} />
            ))}
          </pre>
        )}
      </div>
    </div>
  )
}
