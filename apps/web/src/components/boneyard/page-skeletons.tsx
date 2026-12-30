/**
 * Named page-level boneyard skeletons for ServerBee's major loading surfaces.
 *
 * Each component renders the loading branch of one surface: a `BoneSkeleton`
 * whose `name` resolves bones lazily from its generated JSON file (`@/bones`),
 * sized from the captured breakpoint height instead of importing dev-only
 * capture fixtures into production bundles. Names are deterministic and
 * mirrored one-to-one on the dev-only capture surface (`capture-page.tsx`,
 * mounted at /boneyard-capture in dev) — renaming here means renaming there
 * and regenerating bones (`bun run generate:bones`).
 *
 * The two detail skeletons share `ServerDetailFixture` on the capture surface
 * because the public status detail and the authed detail render the same
 * `ServerDetailContent` layout; they stay separate names because their page
 * containers differ (status max-w-6xl vs authed sidebar inset), so each needs
 * its own capture.
 */
import { registerBones } from 'boneyard-js'
import { configureBoneyard } from 'boneyard-js/react'
import { useEffect, useState } from 'react'
import { BoneSkeleton } from './bone-skeleton'

type BoneName =
  | 'status-overview-grid'
  | 'status-overview-list'
  | 'status-server-detail'
  | 'status-network-detail'
  | 'server-detail'
  | 'traffic-overview'
  | 'service-monitor-detail'

interface BoneBreakpointData {
  height: number
  width: number
}

interface BoneJsonModule {
  breakpoints?: Record<string, BoneBreakpointData>
  height?: number
}

// Keep token-derived colors aligned with src/bones/registry.ts so lazy-loaded
// page skeletons match the CLI registry without importing all 7 JSON payloads
// eagerly in src/main.tsx.
configureBoneyard({ animate: 'pulse', color: '#f5f5f5', darkColor: '#262626' })

const BONE_LOADERS: Record<BoneName, () => Promise<{ default: unknown }>> = {
  'status-overview-grid': () => import('@/bones/status-overview-grid.bones.json'),
  'status-overview-list': () => import('@/bones/status-overview-list.bones.json'),
  'status-server-detail': () => import('@/bones/status-server-detail.bones.json'),
  'status-network-detail': () => import('@/bones/status-network-detail.bones.json'),
  'server-detail': () => import('@/bones/server-detail.bones.json'),
  'traffic-overview': () => import('@/bones/traffic-overview.bones.json'),
  'service-monitor-detail': () => import('@/bones/service-monitor-detail.bones.json')
}

const loadedBones = new Map<BoneName, BoneJsonModule>()
const inflightBones = new Map<BoneName, Promise<BoneJsonModule>>()

function loadBone(name: BoneName): Promise<BoneJsonModule> {
  const cached = loadedBones.get(name)
  if (cached) {
    return Promise.resolve(cached)
  }
  const existing = inflightBones.get(name)
  if (existing) {
    return existing
  }
  const promise = BONE_LOADERS[name]()
    .then((mod) => {
      const data = mod.default as BoneJsonModule
      registerBones({ [name]: data as Parameters<typeof registerBones>[0][string] })
      loadedBones.set(name, data)
      inflightBones.delete(name)
      return data
    })
    .catch((error) => {
      inflightBones.delete(name)
      throw error
    })
  inflightBones.set(name, promise)
  return promise
}

function resolveBoneHeight(data: BoneJsonModule | undefined): number | undefined {
  if (!data) {
    return undefined
  }
  if (data.breakpoints) {
    const width = typeof window !== 'undefined' ? window.innerWidth : 1280
    const bps = Object.keys(data.breakpoints)
      .map(Number)
      .sort((a, b) => a - b)
    if (bps.length === 0) {
      return undefined
    }
    const match = [...bps].reverse().find((bp) => width >= bp) ?? bps[0]
    return data.breakpoints[String(match)]?.height
  }
  return data.height
}

function LazyPageBoneSkeleton({ name }: { name: BoneName }) {
  const [boneData, setBoneData] = useState<BoneJsonModule | undefined>(() => loadedBones.get(name))

  useEffect(() => {
    if (boneData) {
      return
    }
    let cancelled = false
    loadBone(name)
      .then((data) => {
        if (!cancelled) {
          setBoneData(data)
        }
      })
      .catch(() => {
        // BoneSkeleton falls back to DefaultFallback when bones fail to load.
      })
    return () => {
      cancelled = true
    }
  }, [boneData, name])

  const height = resolveBoneHeight(boneData)

  return (
    <BoneSkeleton loading name={name}>
      <div aria-hidden="true" style={height ? { height } : undefined} />
    </BoneSkeleton>
  )
}

/** /status — public status overview, grid layout. */
export function StatusOverviewGridSkeleton() {
  return <LazyPageBoneSkeleton name="status-overview-grid" />
}

/** /status — public status overview, list (table) layout. */
export function StatusOverviewListSkeleton() {
  return <LazyPageBoneSkeleton name="status-overview-list" />
}

/** /status/server/$serverId — public server detail. */
export function StatusServerDetailSkeleton() {
  return <LazyPageBoneSkeleton name="status-server-detail" />
}

/** /status/network/$serverId — standalone public network detail. */
export function StatusNetworkSkeleton() {
  return <LazyPageBoneSkeleton name="status-network-detail" />
}

/** /servers/$id — authed server detail (query loading and lazy-page fallback). */
export function ServerDetailSkeleton() {
  return <LazyPageBoneSkeleton name="server-detail" />
}

/** /traffic — authed traffic overview. */
export function TrafficOverviewSkeleton() {
  return <LazyPageBoneSkeleton name="traffic-overview" />
}

/** /service-monitors/$id — authed service monitor detail. */
export function ServiceMonitorDetailSkeleton() {
  return <LazyPageBoneSkeleton name="service-monitor-detail" />
}
