'use client'

import type { FeatureCollection, Geometry } from 'geojson'
import { useEffect, useState } from 'react'
import { feature } from 'topojson-client'
import type { GeometryCollection, Topology } from 'topojson-specification'

interface CountryProperties {
  name: string
  [key: string]: unknown
}

interface WorldTopology extends Topology {
  objects: {
    [key: string]: GeometryCollection<CountryProperties>
  }
}

// Served same-origin from `public/` (embedded into the server binary), so the
// map works in intranet/offline deployments where GitHub raw is unreachable.
const WORLD_DATA_URL = `${import.meta.env.BASE_URL}world-countries.json`

// Global cache to avoid refetching across component mounts
let globalWorldDataCache: FeatureCollection<Geometry, CountryProperties> | null = null
let globalFetchPromise: Promise<FeatureCollection<Geometry, CountryProperties> | null> | null = null

function fetchWorldData(): Promise<FeatureCollection<Geometry, CountryProperties> | null> {
  // Return cached data if available
  if (globalWorldDataCache) {
    return Promise.resolve(globalWorldDataCache)
  }

  // Return existing promise if fetch is in progress
  if (globalFetchPromise) {
    return globalFetchPromise
  }

  // Start new fetch
  globalFetchPromise = (async () => {
    try {
      const response = await fetch(WORLD_DATA_URL)
      if (!response.ok) {
        throw new Error(`Failed to fetch world data: HTTP ${response.status}`)
      }
      const topology = (await response.json()) as WorldTopology
      const objectKey = Object.keys(topology.objects)[0]
      if (!objectKey) {
        throw new Error('No objects found in topology')
      }
      const geoObject = topology.objects[objectKey]
      if (!geoObject) {
        throw new Error('Object not found in topology')
      }
      const geojson = feature(topology, geoObject) as unknown as FeatureCollection<Geometry, CountryProperties>
      globalWorldDataCache = geojson
      return geojson
    } catch (error) {
      console.error('Failed to fetch world data:', error)
      return null
    } finally {
      globalFetchPromise = null
    }
  })()

  return globalFetchPromise
}

// Standalone hook for components that don't have the provider
export function useWorldDataStandalone() {
  const [worldData, setWorldData] = useState<FeatureCollection<Geometry, CountryProperties> | null>(
    globalWorldDataCache
  )
  const [isLoading, setIsLoading] = useState(!globalWorldDataCache)

  useEffect(() => {
    if (globalWorldDataCache) {
      setWorldData(globalWorldDataCache)
      setIsLoading(false)
      return
    }

    let cancelled = false
    fetchWorldData().then((data) => {
      if (!cancelled) {
        setWorldData(data)
        setIsLoading(false)
      }
    })
    return () => {
      cancelled = true
    }
  }, [])

  return { worldData, isLoading }
}
