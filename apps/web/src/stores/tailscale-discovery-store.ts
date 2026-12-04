import { create } from 'zustand'

interface TailscaleDiscoveryStoreState {
  pendingCount: number
  setPendingCount: (count: number) => void
}

export const useTailscaleDiscoveryStore = create<TailscaleDiscoveryStoreState>((set) => ({
  pendingCount: 0,
  setPendingCount: (count) => set({ pendingCount: Math.max(0, count) })
}))
