import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ALL_AGENT_CAPABILITY_KEYS } from '@/components/server/agent-capability-picker'
import type { TailnetDeviceItem } from '@/lib/api-schema'

const mockPost = vi.fn()
const mockGet = vi.fn()
const mockQueryClient = {
  invalidateQueries: vi.fn().mockResolvedValue(undefined)
}

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: { defaultValue?: string }) => options?.defaultValue ?? key
  })
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => <a {...props}>{children}</a>
}))

vi.mock('@tanstack/react-query', () => ({
  useMutation: ({
    mutationFn,
    onSuccess,
    onError
  }: {
    mutationFn: (...args: unknown[]) => Promise<unknown>
    onError?: (err: unknown) => void
    onSuccess?: (data: unknown) => void
  }) => ({
    error: null,
    isPending: false,
    mutate: async (vars: unknown) => {
      try {
        const result = await mutationFn(vars)
        onSuccess?.(result)
      } catch (err) {
        onError?.(err)
      }
    }
  }),
  useQuery: () => ({ data: [], isLoading: false }),
  useQueryClient: () => mockQueryClient
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    info: vi.fn(),
    success: vi.fn()
  }
}))

vi.mock('@/hooks/use-servers-ws', () => ({
  subscribeBrowserMessage: () => () => undefined
}))

vi.mock('@/lib/api-client', () => ({
  ApiError: class ApiError extends Error {
    code?: string
    status: number
    constructor(message: string, status: number, code?: string) {
      super(message)
      this.status = status
      this.code = code
    }
  },
  api: {
    get: (path: string, opts?: unknown) => mockGet(path, opts),
    post: (path: string, body: unknown) => mockPost(path, body)
  }
}))

vi.mock('@/lib/server-catalog', () => ({
  refreshServerCatalog: vi.fn().mockResolvedValue(undefined)
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({
    children,
    nativeButton: _nativeButton,
    type,
    ...props
  }: { children?: ReactNode; nativeButton?: boolean; type?: 'button' | 'submit' | 'reset' } & Record<
    string,
    unknown
  >) => (
    <button type={type ?? 'button'} {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: ({
    checked,
    id,
    onCheckedChange
  }: {
    checked?: boolean
    id?: string
    onCheckedChange?: (checked: boolean) => void
  }) => <input checked={checked} id={id} onChange={(e) => onCheckedChange?.(e.target.checked)} type="checkbox" />
}))

vi.mock('@/components/ui/collapsible-root', () => ({
  Collapsible: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/collapsible-trigger', () => ({
  CollapsibleTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/collapsible-content', () => ({
  CollapsibleContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({ children, open }: { children?: ReactNode; open?: boolean }) => (open ? <div>{children}</div> : null),
  DialogBody: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>
}))

vi.mock('@/components/ui/input', () => ({
  Input: (props: Record<string, unknown>) => <input {...props} />
}))

vi.mock('@/components/ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children?: ReactNode }) => <div>{children}</div>
}))

vi.mock('@/components/ui/select', () => ({
  Select: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectItem: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectTrigger: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  SelectValue: () => <span />
}))

const { TailscaleSshDeployDialog } = await import('./tailscale-ssh-deploy-dialog')

const sampleDevice: TailnetDeviceItem = {
  addresses: ['100.64.0.10'],
  authorized: true,
  hostname: 'edge-node',
  id: 'dev-1',
  key_expiry_disabled: false,
  last_seen: null,
  name: 'edge-node.tail.ts.net',
  online: true,
  os: 'linux',
  ssh_host_keys_count: 2,
  ssh_ready: true,
  stable_id: 'stable-dev-1',
  tags: []
}

describe('TailscaleSshDeployDialog capability selection payload', () => {
  beforeEach(() => {
    mockPost.mockReset()
    mockGet.mockReset()
    mockPost.mockResolvedValue({
      job_id: 'job-1',
      server_id: 'srv-1',
      ssh_user: 'root',
      status: 'succeeded',
      target_hostname: 'edge-node',
      target_ip: '100.64.0.10'
    })
  })

  it('sends capabilities: [] when Select None is chosen instead of omitting capabilities', async () => {
    render(<TailscaleSshDeployDialog device={sampleDevice} onClose={vi.fn()} open />)

    fireEvent.click(screen.getByRole('button', { name: 'add_server.caps_select_none' }))
    fireEvent.click(screen.getByRole('button', { name: 'sshDeploy.startDeploy' }))

    await waitFor(() => expect(mockPost).toHaveBeenCalledOnce())
    const [path, payload] = mockPost.mock.calls[0] as [string, Record<string, unknown>]
    expect(path).toBe('/api/tailscale/ssh-deploy')
    expect(payload.capabilities).toEqual([])
  })

  it('omits capabilities when default capabilities remain selected', async () => {
    render(<TailscaleSshDeployDialog device={sampleDevice} onClose={vi.fn()} open />)

    fireEvent.click(screen.getByRole('button', { name: 'sshDeploy.startDeploy' }))

    await waitFor(() => expect(mockPost).toHaveBeenCalledOnce())
    const [, payload] = mockPost.mock.calls[0] as [string, Record<string, unknown>]
    expect(payload.capabilities).toBeUndefined()
  })

  it('sends all capability keys when Select All is chosen', async () => {
    render(<TailscaleSshDeployDialog device={sampleDevice} onClose={vi.fn()} open />)

    fireEvent.click(screen.getByRole('button', { name: 'add_server.caps_select_all' }))
    fireEvent.click(screen.getByRole('button', { name: 'sshDeploy.startDeploy' }))

    await waitFor(() => expect(mockPost).toHaveBeenCalledOnce())
    const [, payload] = mockPost.mock.calls[0] as [string, Record<string, unknown>]
    expect(payload.capabilities).toEqual(ALL_AGENT_CAPABILITY_KEYS)
  })
})
