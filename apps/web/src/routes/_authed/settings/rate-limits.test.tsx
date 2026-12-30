import { cleanup, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { components } from '@/lib/api-types'

type RateLimitListResponse = components['schemas']['RateLimitListResponse']

const queryState = vi.hoisted<{ data: RateLimitListResponse | undefined }>(() => ({
  data: {
    auth_window_seconds: 1200,
    entries: [
      {
        blocked: true,
        count: 10,
        ip: '203.0.113.7',
        max: 10,
        scope: 'login',
        seconds_remaining: 180,
        window_seconds: 1200,
        window_start: '2026-04-14T00:00:00Z'
      },
      {
        blocked: false,
        count: 5,
        ip: '198.51.100.4',
        max: 60,
        scope: 'public',
        seconds_remaining: 45,
        window_seconds: 60,
        window_start: '2026-04-14T00:00:00Z'
      }
    ],
    login_max: 10,
    public_max: 60,
    public_window_seconds: 60,
    register_max: 5
  }
}))

vi.mock('@tanstack/react-router', () => ({
  createFileRoute: () => (config: Record<string, unknown>) => config
}))

vi.mock('@tanstack/react-query', () => ({
  useMutation: () => ({
    isPending: false,
    mutate: vi.fn()
  }),
  useQuery: () => ({
    data: queryState.data,
    isFetching: false,
    isLoading: false,
    refetch: vi.fn().mockResolvedValue(undefined)
  }),
  useQueryClient: () => ({
    invalidateQueries: vi.fn().mockResolvedValue(undefined)
  })
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, params?: Record<string, unknown>) => {
      if (key === 'rate_limit.description') {
        return `Each window resets after ${String(params?.minutes ?? '')} minutes.`
      }
      if (key === 'rate_limit.limits') {
        return `Limit: ${String(params?.login ?? '')} login / ${String(params?.register ?? '')} register per ${String(params?.minutes ?? '')} min`
      }
      return key
    }
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn()
  }
}))

vi.mock('@/components/ui/alert-dialog', () => ({
  AlertDialog: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  AlertDialogAction: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  ),
  AlertDialogCancel: ({ children }: { children?: ReactNode }) => <button type="button">{children}</button>,
  AlertDialogContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  AlertDialogDescription: ({ children }: { children?: ReactNode }) => <p>{children}</p>,
  AlertDialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  AlertDialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  AlertDialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>,
  AlertDialogTrigger: ({ render }: { render?: ReactNode }) => <div>{render}</div>
}))

vi.mock('@/components/ui/badge', () => ({
  Badge: ({ children }: { children?: ReactNode }) => <span>{children}</span>
}))

vi.mock('@/components/ui/button', () => ({
  Button: ({ children, ...props }: { children?: ReactNode } & Record<string, unknown>) => (
    <button type="button" {...props}>
      {children}
    </button>
  )
}))

vi.mock('@/components/ui/skeleton', () => ({
  Skeleton: () => <div />
}))

vi.mock('@/components/ui/table', () => ({
  Table: ({ children }: { children?: ReactNode }) => <table>{children}</table>,
  TableBody: ({ children }: { children?: ReactNode }) => <tbody>{children}</tbody>,
  TableCell: ({ children }: { children?: ReactNode }) => <td>{children}</td>,
  TableHead: ({ children }: { children?: ReactNode }) => <th>{children}</th>,
  TableHeader: ({ children }: { children?: ReactNode }) => <thead>{children}</thead>,
  TableRow: ({ children }: { children?: ReactNode }) => <tr>{children}</tr>
}))

vi.mock('@/lib/api-client', () => ({
  api: {
    get: vi.fn(),
    post: vi.fn()
  }
}))

const { RateLimitsPage } = await import('./rate-limits-page')

describe('RateLimitsPage', () => {
  afterEach(() => {
    cleanup()
  })

  it('derives the auth window duration in minutes from auth_window_seconds', () => {
    render(<RateLimitsPage />)

    expect(screen.getByText('Each window resets after 20 minutes.')).toBeInTheDocument()
    expect(screen.getByText('Limit: 10 login / 5 register per 20 min')).toBeInTheDocument()
    expect(screen.getByText('Public')).toBeInTheDocument()
  })
})
