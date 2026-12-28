import { useCallback, useState } from 'react'

export const STATUS_LAYOUT_STORAGE_KEY = 'serverbee.status.layout'

export type StatusLayout = 'grid' | 'list'

function isStatusLayout(value: string | null): value is StatusLayout {
  return value === 'grid' || value === 'list'
}

/** Persisted layout choice; null when unset, invalid, or storage is unavailable. */
export function readStoredStatusLayout(): StatusLayout | null {
  try {
    const stored = localStorage.getItem(STATUS_LAYOUT_STORAGE_KEY)
    return isStatusLayout(stored) ? stored : null
  } catch {
    // localStorage may be unavailable (private mode / disabled storage)
    return null
  }
}

/**
 * Effective status-overview layout: the persisted choice wins, then the
 * status-page config default, then 'grid'.
 *
 * The initial state reads storage synchronously so the very first render —
 * including the loading skeleton — already matches the layout the loaded
 * page will render (no skeleton → content layout jump).
 */
export function useStatusLayout(defaultLayout: StatusLayout | null | undefined) {
  const [override, setOverride] = useState<StatusLayout | null>(() => readStoredStatusLayout())
  const layout: StatusLayout = override ?? defaultLayout ?? 'grid'

  const onLayoutChange = useCallback((next: StatusLayout) => {
    setOverride(next)
    try {
      localStorage.setItem(STATUS_LAYOUT_STORAGE_KEY, next)
    } catch {
      // ignore storage failures (private mode / quota)
    }
  }, [])

  return [layout, onLayoutChange] as const
}
