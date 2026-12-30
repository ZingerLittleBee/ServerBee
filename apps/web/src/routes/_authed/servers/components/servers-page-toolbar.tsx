import type { Table } from '@tanstack/react-table'
import { Bell, LayoutGrid, ListChecks, Plus, Search, Table2, Trash2 } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { DataTableToolbar } from '@/components/data-table/data-table-toolbar'
import { SiteHeaderActions } from '@/components/site-header'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import type { ServerMetrics } from '@/lib/server-catalog'

export function ServersPageToolbar({
  batchDeletePending,
  cleanupPending,
  isAdmin,
  onAddServer,
  onBatchDelete,
  onCleanup,
  onOpenDiscoveries,
  onSearchChange,
  onToggleSelectMode,
  onViewModeChange,
  orphanCount,
  pendingDiscoveriesCount = 0,
  search,
  selectedCount,
  selectMode,
  table,
  viewMode
}: {
  batchDeletePending: boolean
  cleanupPending: boolean
  isAdmin: boolean
  onAddServer: () => void
  onBatchDelete: () => void
  onCleanup: () => void
  onOpenDiscoveries?: () => void
  onSearchChange: (value: string) => void
  onToggleSelectMode: () => void
  onViewModeChange: (value: 'grid' | 'table') => void
  orphanCount: number
  pendingDiscoveriesCount?: number
  search: string
  selectedCount: number
  selectMode: boolean
  table?: Table<ServerMetrics>
  viewMode: 'grid' | 'table'
}) {
  const { t } = useTranslation(['servers', 'common'])

  const viewToggle = (
    <ToggleGroup
      multiple={false}
      onValueChange={(value) => value.length > 0 && onViewModeChange(value[0] as 'table' | 'grid')}
      size="default"
      value={[viewMode]}
      variant="outline"
    >
      <ToggleGroupItem aria-label={t('common:a11y.table_view')} value="table">
        <Table2 className="size-4" />
      </ToggleGroupItem>
      <ToggleGroupItem aria-label={t('common:a11y.grid_view')} value="grid">
        <LayoutGrid className="size-4" />
      </ToggleGroupItem>
    </ToggleGroup>
  )

  const cleanupButton = orphanCount > 0 && (
    <AlertDialog>
      <AlertDialogTrigger
        render={
          <Button disabled={cleanupPending} size="default" variant="outline">
            {t('servers:cleanup_orphans')} ({orphanCount})
          </Button>
        }
      />
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t('servers:cleanup_confirm_title')}</AlertDialogTitle>
          <AlertDialogDescription>
            {t('servers:cleanup_confirm_description', { count: orphanCount })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t('common:cancel')}</AlertDialogCancel>
          <AlertDialogAction onClick={onCleanup} variant="destructive">
            {t('servers:cleanup_confirm_action', { count: orphanCount })}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )

  const batchDeleteButton = selectedCount > 0 && (
    <AlertDialog>
      <AlertDialogTrigger
        render={
          <Button disabled={batchDeletePending} size="default" variant="destructive">
            <Trash2 aria-hidden="true" />
            {t('servers:delete_selected', { count: selectedCount })}
          </Button>
        }
      />
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t('servers:batch_delete_confirm_title', { count: selectedCount })}</AlertDialogTitle>
          <AlertDialogDescription>
            {t('servers:batch_delete_confirm_description', { count: selectedCount })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t('common:cancel')}</AlertDialogCancel>
          <AlertDialogAction onClick={onBatchDelete} variant="destructive">
            {t('servers:batch_delete_confirm_action', { count: selectedCount })}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )

  const selectModeButton = viewMode === 'table' && (
    <Button onClick={onToggleSelectMode} size="default" variant={selectMode ? 'secondary' : 'outline'}>
      <ListChecks aria-hidden="true" className="size-4" />
      {selectMode ? t('servers:batch_select_exit') : t('servers:batch_select')}
    </Button>
  )

  const pendingDiscoveriesButton = isAdmin && pendingDiscoveriesCount > 0 && (
    <Button
      className="border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 dark:text-amber-400"
      onClick={onOpenDiscoveries ?? onAddServer}
      size="default"
      type="button"
      variant="outline"
    >
      <Bell aria-hidden="true" className="size-4" />
      <span className="tabular-nums">{t('add_server.pending_discoveries', { count: pendingDiscoveriesCount })}</span>
    </Button>
  )

  const addServerButton = isAdmin && (
    <Button onClick={onAddServer} size="default">
      <Plus className="size-4" />
      {t('add_server.button')}
    </Button>
  )

  return (
    <SiteHeaderActions>
      <div className="flex min-w-0 items-center justify-end gap-2">
        <div className="relative w-40 min-w-0 max-w-[40vw] shrink sm:w-48">
          <Search className="absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            aria-label={t('servers:search_placeholder')}
            autoComplete="off"
            className="h-8 min-w-0 pl-9"
            name="search"
            onChange={(e) => onSearchChange(e.target.value)}
            placeholder={t('servers:search_placeholder')}
            type="text"
            value={search}
          />
        </div>
        {viewMode === 'table' && table && (
          <DataTableToolbar
            className="hidden min-w-0 shrink p-0 md:flex md:w-auto"
            table={table}
            trailingActions={selectModeButton}
          />
        )}
        <div className="flex shrink-0 items-center gap-2">
          {viewToggle}
          {cleanupButton}
          {batchDeleteButton}
          {pendingDiscoveriesButton}
          {addServerButton}
        </div>
      </div>
    </SiteHeaderActions>
  )
}
