// @vitest-environment node
import type { InfiniteData } from '@tanstack/react-query'
import { QueryClient } from '@tanstack/react-query'
import { describe, expect, it } from 'vitest'
import type { SecurityEventDto, SecurityEventList } from '@/lib/api-schema'
import { useUpgradeJobsStore } from '@/stores/upgrade-jobs-store'
import { handleWsMessage, subscribeBrowserMessage, subscribeServerBrowserMessage } from './use-servers-ws'

describe('handleWsMessage upgrade messages', () => {
  it('hydrates upgrade jobs from full_sync', () => {
    useUpgradeJobsStore.setState({ jobs: new Map() })
    const queryClient = new QueryClient()

    handleWsMessage(
      {
        type: 'full_sync',
        servers: [],
        upgrades: [
          {
            server_id: 'server-1',
            job_id: 'job-1',
            target_version: '1.2.3',
            stage: 'downloading',
            status: 'running',
            error: null,
            backup_path: null,
            started_at: '2024-01-01T00:00:00Z',
            finished_at: null
          }
        ]
      },
      queryClient
    )

    expect(useUpgradeJobsStore.getState().jobs.get('server-1')?.job_id).toBe('job-1')
  })

  it('updates existing upgrade stage from upgrade_progress', () => {
    useUpgradeJobsStore.setState({
      jobs: new Map([
        [
          'server-1',
          {
            server_id: 'server-1',
            job_id: 'job-1',
            target_version: '1.2.3',
            stage: 'downloading',
            status: 'running',
            error: null,
            backup_path: null,
            started_at: '2024-01-01T00:00:00Z',
            finished_at: null
          }
        ]
      ])
    })
    const queryClient = new QueryClient()

    handleWsMessage(
      {
        type: 'upgrade_progress',
        server_id: 'server-1',
        job_id: 'job-1',
        target_version: '1.2.3',
        stage: 'installing'
      },
      queryClient
    )

    expect(useUpgradeJobsStore.getState().jobs.get('server-1')?.stage).toBe('installing')
  })

  it('stores terminal upgrade result from upgrade_result', () => {
    useUpgradeJobsStore.setState({ jobs: new Map() })
    const queryClient = new QueryClient()

    handleWsMessage(
      {
        type: 'upgrade_result',
        server_id: 'server-1',
        job_id: 'job-1',
        target_version: '1.2.3',
        status: 'failed',
        stage: 'installing',
        error: 'install failed',
        backup_path: '/tmp/backup'
      },
      queryClient
    )

    const job = useUpgradeJobsStore.getState().jobs.get('server-1')
    expect(job?.status).toBe('failed')
    expect(job?.error).toBe('install failed')
    expect(job?.backup_path).toBe('/tmp/backup')
    expect(job?.finished_at).not.toBeNull()
  })
})

describe('handleWsMessage network probe updates', () => {
  it('dispatches validated network_probe_update frames to subscribers', () => {
    const queryClient = new QueryClient()
    const received: Record<string, unknown>[] = []
    const unsubscribe = subscribeBrowserMessage('network_probe_update', (msg) => received.push(msg))

    handleWsMessage(
      {
        type: 'network_probe_update',
        server_id: 's1',
        results: [{ latency_ms: 12, target_id: 't1' }]
      },
      queryClient
    )

    unsubscribe()
    expect(received).toHaveLength(1)
    expect(received[0].server_id).toBe('s1')
  })

  it('drops malformed network_probe_update frames before dispatch', () => {
    const queryClient = new QueryClient()
    const received: Record<string, unknown>[] = []
    const unsubscribe = subscribeBrowserMessage('network_probe_update', (msg) => received.push(msg))

    handleWsMessage({ results: [null], server_id: 's1', type: 'network_probe_update' }, queryClient)
    handleWsMessage({ results: [{}], type: 'network_probe_update' }, queryClient)

    unsubscribe()
    expect(received).toHaveLength(0)
  })

  it('dispatches server-scoped subscribers only for matching server_id', () => {
    const queryClient = new QueryClient()
    const s1Received: Record<string, unknown>[] = []
    const s2Received: Record<string, unknown>[] = []
    const unsub1 = subscribeServerBrowserMessage('network_probe_update', 's1', (msg) => s1Received.push(msg))
    const unsub2 = subscribeServerBrowserMessage('network_probe_update', 's2', (msg) => s2Received.push(msg))

    handleWsMessage(
      {
        type: 'network_probe_update',
        server_id: 's1',
        results: [{ latency_ms: 12, target_id: 't1' }]
      },
      queryClient
    )

    unsub1()
    unsub2()
    expect(s1Received).toHaveLength(1)
    expect(s2Received).toHaveLength(0)
  })

  it('keeps newer server-scoped subscribers intact when an earlier cleanup is invoked twice', () => {
    const queryClient = new QueryClient()
    const secondReceived: Record<string, unknown>[] = []
    const unsubFirst = subscribeServerBrowserMessage('network_probe_update', 's1', () => undefined)
    unsubFirst()

    const unsubSecond = subscribeServerBrowserMessage('network_probe_update', 's1', (msg) => secondReceived.push(msg))
    // Re-calling the first unsubscribe must be a no-op
    unsubFirst()

    handleWsMessage(
      {
        type: 'network_probe_update',
        server_id: 's1',
        results: [{ latency_ms: 15, target_id: 't1' }]
      },
      queryClient
    )

    unsubSecond()
    expect(secondReceived).toHaveLength(1)
  })
})

describe('handleWsMessage Agent Authority updates', () => {
  it('projects a canonical Agent Authority change into the live catalog', () => {
    const queryClient = new QueryClient()
    handleWsMessage(
      {
        type: 'full_sync',
        servers: [{ id: 'server-1', name: 'edge-1', online: true }]
      },
      queryClient
    )

    handleWsMessage(
      {
        type: 'agent_authority_changed',
        server_id: 'server-1',
        agent_authority: { outstanding_offer: null, status: 'unclaimed' }
      },
      queryClient
    )

    const servers = queryClient.getQueryData<
      Array<{ agent_authority?: { outstanding_offer: unknown; status: string }; has_token?: boolean; online: boolean }>
    >(['server-catalog', 'live'])
    expect(servers?.[0]).toMatchObject({
      agent_authority: { outstanding_offer: null, status: 'unclaimed' },
      has_token: false,
      online: false
    })
  })
})

describe('handleWsMessage security_event updates', () => {
  const emptyInfinite = (): InfiniteData<SecurityEventList> => ({
    pageParams: [''],
    pages: [{ items: [], next_cursor: null }]
  })

  const makeSecurityEvent = (overrides: Partial<SecurityEventDto> = {}): SecurityEventDto => ({
    created_at: '2026-12-27T02:00:00.000Z',
    detector_source: 'sshd',
    ended_at: '2026-12-27T02:00:00.000Z',
    event_type: 'ssh_brute_force',
    evidence: {},
    first_seen: true,
    id: 'evt-1',
    server_id: 'srv-1',
    severity: 'medium',
    source_ip: '203.0.113.10',
    source_port: 2222,
    started_at: '2026-12-27T01:59:00.000Z',
    username: 'root',
    ...overrides
  })

  it('prepends live security_event only to queries whose active filters match the event', () => {
    const queryClient = new QueryClient()
    const event = makeSecurityEvent()

    const matchingKeys = [
      ['security', 'events', {}],
      ['security', 'events', { server_id: 'srv-1', limit: 50 }],
      ['security', 'events', { server_id: 'srv-1', severity: 'medium', event_type: 'ssh_brute_force' }],
      ['security', 'events', { source_ip: '203.0.113.10' }],
      ['security', 'events', { since: '2026-12-27T01:00:00.000Z', until: '2026-12-27T03:00:00.000Z' }]
    ] as const

    const nonMatchingKeys = [
      ['security', 'events', { server_id: 'srv-2', limit: 50 }],
      ['security', 'events', { severity: 'critical' }],
      ['security', 'events', { event_type: 'port_scan' }],
      ['security', 'events', { source_ip: '198.51.100.5' }],
      ['security', 'events', { since: '2026-12-27T02:30:00.000Z' }],
      ['security', 'events', { until: '2026-12-27T01:30:00.000Z' }]
    ] as const

    for (const key of [...matchingKeys, ...nonMatchingKeys]) {
      queryClient.setQueryData(key, emptyInfinite())
    }

    handleWsMessage(
      {
        type: 'security_event',
        server_id: event.server_id,
        event_id: event.id,
        event
      },
      queryClient
    )

    for (const key of matchingKeys) {
      const data = queryClient.getQueryData<InfiniteData<SecurityEventList>>(key)
      expect(data?.pages[0]?.items.map((item) => item.id)).toEqual(['evt-1'])
    }

    for (const key of nonMatchingKeys) {
      const data = queryClient.getQueryData<InfiniteData<SecurityEventList>>(key)
      expect(data?.pages[0]?.items).toEqual([])
    }
  })
})
