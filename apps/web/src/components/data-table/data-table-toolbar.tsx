'use client'

import type { Column, Table } from '@tanstack/react-table'
import { X } from 'lucide-react'
import * as React from 'react'
import { useTranslation } from 'react-i18next'

import { DataTableFacetedFilter } from '@/components/data-table/data-table-faceted-filter'
import { DataTableViewOptions } from '@/components/data-table/data-table-view-options'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

interface DataTableToolbarProps<TData> extends React.ComponentProps<'div'> {
  table: Table<TData>
  trailingActions?: React.ReactNode
}

export function DataTableToolbar<TData>({
  table,
  children,
  className,
  trailingActions,
  ...props
}: DataTableToolbarProps<TData>) {
  const { t } = useTranslation('common')
  const isFiltered = table.getState().columnFilters.length > 0

  const columns = React.useMemo(() => table.getAllColumns().filter((column) => column.getCanFilter()), [table])

  const onReset = React.useCallback(() => {
    table.resetColumnFilters()
  }, [table])

  return (
    <div
      aria-orientation="horizontal"
      className={cn('flex w-full min-w-0 flex-col gap-2 p-1 sm:flex-row sm:items-start sm:justify-between', className)}
      role="toolbar"
      {...props}
    >
      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
        {columns.map((column) => (
          <DataTableToolbarFilter column={column} key={column.id} />
        ))}
        {isFiltered && (
          <Button
            aria-label={t('table.reset_filters')}
            className="h-8 border-dashed"
            onClick={onReset}
            size="sm"
            variant="outline"
          >
            <X />
            {t('table.reset')}
          </Button>
        )}
        <DataTableViewOptions align="start" table={table} />
        {trailingActions}
      </div>
      {children && <div className="flex w-full flex-wrap items-center justify-end gap-2 sm:w-auto">{children}</div>}
    </div>
  )
}
interface DataTableToolbarFilterProps<TData> {
  column: Column<TData>
}

function DataTableToolbarFilter<TData>({ column }: DataTableToolbarFilterProps<TData>) {
  const columnMeta = column.columnDef.meta
  if (columnMeta?.variant !== 'select' && columnMeta?.variant !== 'multiSelect') {
    return null
  }

  return (
    <DataTableFacetedFilter
      column={column}
      multiple={columnMeta.variant === 'multiSelect'}
      options={columnMeta.options ?? []}
      title={columnMeta.label ?? column.id}
    />
  )
}
