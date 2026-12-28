import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { ChevronDown, ChevronRight, Play, Terminal } from 'lucide-react'
import { type FormEvent, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { PageBody } from '@/components/layout/page-body'
import { ScheduledTaskList } from '@/components/task/scheduled-task-list'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { ScrollArea } from '@/components/ui/scroll-area'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { api } from '@/lib/api-client'
import type { TaskResponse, TaskResult } from '@/lib/api-schema'
import { CAP_EXEC, getEffectiveCapabilityEnabled } from '@/lib/capabilities'
import { formatDateTime } from '@/lib/format'
import { useServerList } from '@/lib/server-catalog'

export const Route = createFileRoute('/_authed/settings/tasks')({
  component: TasksPage
})

function TasksPage() {
  const { t } = useTranslation(['settings', 'common'])

  return (
    <PageBody>
      <Tabs className="max-w-3xl" defaultValue="oneshot">
        <TabsList>
          <TabsTrigger value="oneshot">{t('tasks.tab_oneshot', { defaultValue: 'One-shot' })}</TabsTrigger>
          <TabsTrigger value="scheduled">{t('tasks.tab_scheduled', { defaultValue: 'Scheduled' })}</TabsTrigger>
        </TabsList>
        <TabsContent className="mt-4" value="oneshot">
          <OneshotTaskPanel />
        </TabsContent>
        <TabsContent className="mt-4" value="scheduled">
          <ScheduledTaskList />
        </TabsContent>
      </Tabs>
    </PageBody>
  )
}

export function OneshotTaskPanel() {
  const { t } = useTranslation(['settings', 'common'])
  const queryClient = useQueryClient()
  const [command, setCommand] = useState('')
  const [selectedServerIds, setSelectedServerIds] = useState<string[]>([])
  const [timeout, setTimeout] = useState(30)
  const [expandedTask, setExpandedTask] = useState<string | null>(null)

  const { data: servers } = useServerList()

  const createMutation = useMutation({
    mutationFn: (input: { command: string; server_ids: string[]; timeout: number }) =>
      api.post<TaskResponse>('/api/tasks', input),
    onSuccess: (data) => {
      setExpandedTask(data.id)
      queryClient.invalidateQueries({ queryKey: ['task-results', data.id] }).catch(() => undefined)
    }
  })

  const { data: taskResults, refetch: refetchResults } = useQuery<TaskResult[]>({
    queryKey: ['task-results', expandedTask],
    queryFn: () => api.get<TaskResult[]>(`/api/tasks/${expandedTask}/results`),
    enabled: expandedTask !== null,
    refetchInterval: expandedTask ? 2000 : false
  })

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault()
    if (command.trim().length === 0 || selectedServerIds.length === 0) {
      return
    }
    createMutation.mutate(
      {
        command: command.trim(),
        server_ids: selectedServerIds,
        timeout
      },
      {
        onSuccess: () => {
          toast.success(t('tasks.task_created', { defaultValue: 'Task dispatched' }))
        },
        onError: (err) => {
          toast.error(
            err instanceof Error
              ? err.message
              : t('tasks.task_create_failed', { defaultValue: 'Failed to dispatch task' })
          )
        }
      }
    )
  }

  const toggleServer = (id: string) => {
    setSelectedServerIds((prev) => (prev.includes(id) ? prev.filter((s) => s !== id) : [...prev, id]))
  }

  const execEnabledServers = servers
    ? servers.filter((server) =>
        getEffectiveCapabilityEnabled(server.effective_capabilities, server.capabilities, CAP_EXEC)
      )
    : []
  const allEligibleSelected =
    execEnabledServers.length > 0 && execEnabledServers.every((server) => selectedServerIds.includes(server.id))

  const selectAll = () => {
    if (execEnabledServers.length === 0) {
      return
    }
    setSelectedServerIds(allEligibleSelected ? [] : execEnabledServers.map((server) => server.id))
  }

  return (
    <div className="space-y-6">
      {/* Command form */}
      <div className="rounded-lg border bg-card p-6">
        <h2 className="mb-4 font-semibold text-lg">{t('tasks.execute')}</h2>

        <form className="space-y-4" onSubmit={handleSubmit}>
          <div>
            <label className="mb-1 block font-medium text-sm" htmlFor="command-input">
              {t('tasks.command')}
            </label>
            <div className="flex gap-2">
              <div className="relative flex-1">
                <Terminal aria-hidden="true" className="absolute top-2.5 left-3 size-4 text-muted-foreground" />
                <Input
                  className="pl-9 font-mono"
                  id="command-input"
                  onChange={(e) => setCommand(e.target.value)}
                  placeholder={t('tasks.command_placeholder')}
                  required
                  type="text"
                  value={command}
                />
              </div>
              <Input
                aria-label={t('tasks.timeout')}
                autoComplete="off"
                className="w-20"
                min={1}
                name="timeout"
                onChange={(e) => setTimeout(Number.parseInt(e.target.value, 10) || 30)}
                title={t('tasks.timeout')}
                type="number"
                value={timeout}
              />
            </div>
          </div>

          <div>
            <div className="mb-2 flex items-center justify-between">
              <span className="font-medium text-sm">{t('tasks.target_servers')}</span>
              <Button
                disabled={execEnabledServers.length === 0}
                onClick={selectAll}
                size="sm"
                type="button"
                variant="ghost"
              >
                {allEligibleSelected ? t('tasks.deselect_all') : t('tasks.select_all')}
              </Button>
            </div>
            {!servers || servers.length === 0 ? (
              <p className="text-muted-foreground text-sm">{t('tasks.no_servers')}</p>
            ) : (
              <div className="grid grid-cols-2 gap-1">
                {servers.map((srv) => {
                  const execEnabled = getEffectiveCapabilityEnabled(
                    srv.effective_capabilities,
                    srv.capabilities,
                    CAP_EXEC
                  )
                  return (
                    // biome-ignore lint/a11y/noLabelWithoutControl: Checkbox renders as a labelable button element
                    <label
                      className={`flex items-center gap-2 rounded-md border px-3 py-2 text-sm transition-colors has-[:checked]:border-primary has-[:checked]:bg-primary/5 ${
                        execEnabled ? 'cursor-pointer' : 'cursor-not-allowed opacity-50'
                      }`}
                      key={srv.id}
                      title={execEnabled ? undefined : t('tasks.exec_disabled')}
                    >
                      <Checkbox
                        checked={selectedServerIds.includes(srv.id)}
                        disabled={!execEnabled}
                        onCheckedChange={() => toggleServer(srv.id)}
                      />
                      {srv.name}
                    </label>
                  )
                })}
              </div>
            )}
          </div>

          <Button
            disabled={createMutation.isPending || selectedServerIds.length === 0 || command.trim().length === 0}
            type="submit"
          >
            <Play className="size-4" />
            {t('tasks.execute_count', {
              count: selectedServerIds.length,
              plural: selectedServerIds.length !== 1 ? 's' : ''
            })}
          </Button>
        </form>
      </div>

      {/* Results */}
      {createMutation.data && (
        <div className="rounded-lg border bg-card">
          <button
            className="flex w-full items-center justify-between px-6 py-4 text-left"
            onClick={() => {
              setExpandedTask((prev) => (prev === createMutation.data.id ? null : createMutation.data.id))
              refetchResults().catch(() => undefined)
            }}
            type="button"
          >
            <div>
              <p className="font-medium text-sm">
                <code>{createMutation.data.command}</code>
              </p>
              <p className="text-muted-foreground text-xs">
                {formatDateTime(createMutation.data.created_at)} |{' '}
                {t('tasks.server_count', { count: createMutation.data.server_ids.length })}
              </p>
            </div>
            {expandedTask === createMutation.data.id ? (
              <ChevronDown className="size-4" />
            ) : (
              <ChevronRight className="size-4" />
            )}
          </button>

          {expandedTask === createMutation.data.id && (
            <div className="border-t">
              {!taskResults || taskResults.length === 0 ? (
                <output className="flex items-center gap-2 px-6 py-4 text-muted-foreground text-sm">
                  <span
                    aria-hidden="true"
                    className="size-3 animate-spin rounded-full border-2 border-current border-t-transparent"
                  />
                  {t('tasks.waiting')}
                </output>
              ) : (
                <div className="divide-y">
                  {taskResults.map((result) => {
                    const serverName = servers?.find((s) => s.id === result.server_id)?.name ?? result.server_id
                    const isSkipped = result.exit_code === -2
                    return (
                      <div className="px-6 py-3" key={result.id}>
                        <div className="mb-1 flex items-center gap-2">
                          <span className="font-medium text-sm">{serverName}</span>
                          {isSkipped ? (
                            <span className="rounded bg-muted px-1.5 py-0.5 text-muted-foreground text-xs">
                              {t('tasks.skipped')}
                            </span>
                          ) : (
                            <span
                              className={`rounded px-1.5 py-0.5 text-xs ${
                                result.exit_code === 0
                                  ? 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                                  : 'bg-red-500/10 text-red-600 dark:text-red-400'
                              }`}
                            >
                              {t('tasks.exit_code', { code: result.exit_code })}
                            </span>
                          )}
                        </div>
                        {isSkipped ? (
                          <p className="text-muted-foreground text-xs italic">{t('tasks.exec_disabled')}</p>
                        ) : (
                          <ScrollArea className="max-h-40 rounded-md bg-muted/50">
                            <pre className="whitespace-pre-wrap p-2 font-mono text-xs">
                              {result.output || t('tasks.no_output')}
                            </pre>
                          </ScrollArea>
                        )}
                      </div>
                    )
                  })}
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  )
}
