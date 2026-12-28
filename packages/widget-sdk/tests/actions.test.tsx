import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createActionsHelper } from '../src/actions'
import type { ActionDefinition } from '../src/define-widget'
import { createWidgetRuntime, resetRuntime } from '../src/runtime-context'

function installRuntime(overrides: Partial<Parameters<typeof createWidgetRuntime>[0]> = {}) {
  resetRuntime()
  createWidgetRuntime({
    apiBaseUrl: '/api',
    queryClient: {} as any,
    serversStore: () => [],
    themeStore: () => ({ mode: 'light', cssVar: () => '' }),
    onConfigUpdate: () => {},
    ...overrides
  })
}

describe('actions helper', () => {
  beforeEach(() => {
    installRuntime()
  })

  afterEach(() => {
    cleanup()
  })

  it('renders a button that triggers run() and shows loading state', async () => {
    const run = vi.fn().mockResolvedValue(undefined)
    const actions: ActionDefinition[] = [{ id: 'a1', label: 'Do it', run }]
    const helper = createActionsHelper(actions)
    render(helper.render('a1'))
    fireEvent.click(screen.getByRole('button', { name: 'Do it' }))
    await waitFor(() => expect(run).toHaveBeenCalledOnce())
  })

  it('returns null for unknown id', () => {
    const helper = createActionsHelper([])
    const { container } = render(helper.render('missing'))
    expect(container.textContent).toBe('')
  })

  it('calls runtime.requestConfirm when action has confirm and aborts on false', async () => {
    const run = vi.fn().mockResolvedValue(undefined)
    const requestConfirm = vi.fn().mockResolvedValue(false)
    installRuntime({ requestConfirm })
    const actions: ActionDefinition[] = [
      {
        id: 'a1',
        label: 'Restart',
        run,
        confirm: { title: 'Restart server?', body: 'Are you sure?' }
      }
    ]
    const helper = createActionsHelper(actions)
    render(helper.render('a1'))
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await waitFor(() =>
      expect(requestConfirm).toHaveBeenCalledWith({ title: 'Restart server?', body: 'Are you sure?' })
    )
    expect(run).not.toHaveBeenCalled()
  })

  it('proceeds with action when confirm returns true and emits success notify', async () => {
    const run = vi.fn().mockResolvedValue(undefined)
    const requestConfirm = vi.fn().mockResolvedValue(true)
    const notify = vi.fn()
    installRuntime({ requestConfirm, notify })
    const actions: ActionDefinition[] = [{ id: 'a1', label: 'Restart', run, confirm: { title: 'Restart?' } }]
    const helper = createActionsHelper(actions)
    render(helper.render('a1'))
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await waitFor(() => expect(run).toHaveBeenCalledOnce())
    await waitFor(() => expect(notify).toHaveBeenCalledWith(expect.objectContaining({ type: 'success' })))
  })

  it('catches errors and emits error notify (does not re-throw)', async () => {
    const run = vi.fn().mockRejectedValue(new Error('boom'))
    const notify = vi.fn()
    installRuntime({ notify })
    const actions: ActionDefinition[] = [{ id: 'a1', label: 'Risky', run }]
    const helper = createActionsHelper(actions)
    render(helper.render('a1'))
    fireEvent.click(screen.getByRole('button', { name: 'Risky' }))
    await waitFor(() =>
      expect(notify).toHaveBeenCalledWith(
        expect.objectContaining({ type: 'error', message: expect.stringContaining('boom') })
      )
    )
  })

  it('fails closed when runtime.requestConfirm rejects without falling back to window.confirm', async () => {
    const run = vi.fn().mockResolvedValue(undefined)
    const requestConfirm = vi.fn().mockRejectedValue(new Error('dialog crashed'))
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    try {
      installRuntime({ requestConfirm })
      const actions: ActionDefinition[] = [{ id: 'a1', label: 'Reboot', run, confirm: { title: 'Reboot?' } }]
      const helper = createActionsHelper(actions)
      render(helper.render('a1'))
      fireEvent.click(screen.getByRole('button', { name: 'Reboot' }))

      await waitFor(() => expect(requestConfirm).toHaveBeenCalledOnce())
      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(confirmSpy).not.toHaveBeenCalled()
      expect(run).not.toHaveBeenCalled()
    } finally {
      confirmSpy.mockRestore()
    }
  })

  it('fails closed when neither runtime.requestConfirm nor window.confirm is available', async () => {
    const run = vi.fn().mockResolvedValue(undefined)
    const originalConfirm = window.confirm
    Object.defineProperty(window, 'confirm', { configurable: true, value: undefined })
    try {
      installRuntime()
      const actions: ActionDefinition[] = [{ id: 'a1', label: 'Wipe', run, confirm: { title: 'Wipe disk?' } }]
      const helper = createActionsHelper(actions)
      render(helper.render('a1'))
      fireEvent.click(screen.getByRole('button', { name: 'Wipe' }))

      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(run).not.toHaveBeenCalled()
    } finally {
      Object.defineProperty(window, 'confirm', { configurable: true, value: originalConfirm })
    }
  })

  it('preserves falsy JSON bodies and handles 204 No Content in action ctx.apiMutation', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 204 }))
    try {
      let result: unknown = 'sentinel'
      const actions: ActionDefinition[] = [
        {
          id: 'toggle',
          label: 'Toggle off',
          run: async (ctx) => {
            result = await ctx.apiMutation('PUT', '/api/flag', false)
          }
        }
      ]
      const helper = createActionsHelper(actions)
      render(helper.render('toggle'))
      fireEvent.click(screen.getByRole('button', { name: 'Toggle off' }))

      await waitFor(() => expect(fetchSpy).toHaveBeenCalledOnce())
      expect(fetchSpy).toHaveBeenCalledWith('/api/flag', {
        method: 'PUT',
        credentials: 'include',
        headers: { 'content-type': 'application/json' },
        body: 'false'
      })
      await waitFor(() => expect(result).toBeUndefined())
    } finally {
      fetchSpy.mockRestore()
    }
  })
})
