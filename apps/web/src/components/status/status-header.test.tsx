import { render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { StatusHeader } from './status-header'

const mockState = vi.hoisted(() => ({
  pathname: '/status'
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({
    children,
    to,
    ...props
  }: {
    children?: ReactNode
    to: string
  } & Record<string, unknown>) => (
    <a href={to} {...props}>
      {children}
    </a>
  ),
  useLocation: () => ({ pathname: mockState.pathname })
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    i18n: { changeLanguage: vi.fn(), language: 'en', resolvedLanguage: 'en' },
    t: (key: string) => key
  })
}))

vi.mock('@/components/layout/theme-toggle', () => ({
  ThemeToggle: () => <button type="button">theme</button>
}))

vi.mock('@/hooks/use-public-status', () => ({
  usePublicStatusConfig: () => ({
    data: {
      show_ip_quality: true,
      show_network: true,
      title: 'Public Status'
    }
  })
}))

describe('StatusHeader navigation active state', () => {
  beforeEach(() => {
    mockState.pathname = '/status'
  })

  it('marks only Servers active on /status', () => {
    mockState.pathname = '/status'
    render(<StatusHeader />)

    expect(screen.getByText('nav_servers')).toHaveAttribute('aria-current', 'page')
    expect(screen.getByText('nav_network')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_ip_quality')).not.toHaveAttribute('aria-current')
  })

  it('keeps Servers active on /status/server/:id detail routes', () => {
    mockState.pathname = '/status/server/srv-1'
    render(<StatusHeader />)

    expect(screen.getByText('nav_servers')).toHaveAttribute('aria-current', 'page')
    expect(screen.getByText('nav_network')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_ip_quality')).not.toHaveAttribute('aria-current')
  })

  it('does not mark Servers active on /status/network or /status/network/:id', () => {
    mockState.pathname = '/status/network'
    const { rerender } = render(<StatusHeader />)

    expect(screen.getByText('nav_servers')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_servers').className).not.toContain('underline')
    expect(screen.getByText('nav_network')).toHaveAttribute('aria-current', 'page')
    expect(screen.getByText('nav_ip_quality')).not.toHaveAttribute('aria-current')

    mockState.pathname = '/status/network/srv-1'
    rerender(<StatusHeader />)

    expect(screen.getByText('nav_servers')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_network')).toHaveAttribute('aria-current', 'page')
  })

  it('does not mark Servers active on /status/ip-quality', () => {
    mockState.pathname = '/status/ip-quality'
    render(<StatusHeader />)

    expect(screen.getByText('nav_servers')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_servers').className).not.toContain('underline')
    expect(screen.getByText('nav_network')).not.toHaveAttribute('aria-current')
    expect(screen.getByText('nav_ip_quality')).toHaveAttribute('aria-current', 'page')
  })
})
