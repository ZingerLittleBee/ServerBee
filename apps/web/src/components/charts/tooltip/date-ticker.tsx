'use client'

import { memo } from 'react'

export interface DateTickerProps {
  currentIndex: number
  labels: string[]
}

export const DateTicker = memo(function DateTicker({ currentIndex, labels }: DateTickerProps) {
  const label = labels[currentIndex] ?? labels[0] ?? ''

  return (
    <div className="overflow-hidden rounded-full bg-zinc-900 px-4 py-1 text-white shadow-lg dark:bg-zinc-100 dark:text-zinc-900">
      <div className="flex h-6 items-center justify-center">
        <span className="whitespace-nowrap font-medium text-sm">{label}</span>
      </div>
    </div>
  )
})

DateTicker.displayName = 'DateTicker'

export default DateTicker
