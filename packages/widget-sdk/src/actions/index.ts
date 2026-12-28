import { createElement, type ReactNode } from 'react'
import type { ActionContext, ActionDefinition, ActionsHelper } from '../define-widget'
import { ActionButton } from './action-button'

async function apiMutation<Req = unknown, Res = unknown>(method: string, path: string, body?: Req): Promise<Res> {
  const hasBody = body !== undefined
  const res = await fetch(path, {
    method,
    credentials: 'include',
    headers: hasBody ? { 'content-type': 'application/json' } : undefined,
    body: hasBody ? JSON.stringify(body) : undefined
  })
  if (!res.ok) {
    throw new Error(`${method} ${path}: ${res.status}`)
  }
  if (res.status === 204 || res.status === 205) {
    return undefined as Res
  }
  const text = await res.text()
  if (text.trim().length === 0) {
    return undefined as Res
  }
  const json: unknown = JSON.parse(text)
  if (json && typeof json === 'object' && 'data' in json) {
    return (json as { data: Res }).data
  }
  return json as Res
}

export function createActionsHelper(actions: ActionDefinition[]): ActionsHelper {
  const ctx: ActionContext = { apiMutation }
  return {
    render(id: string): ReactNode {
      const action = actions.find((a) => a.id === id)
      if (!action) {
        return null
      }
      return createElement(ActionButton, { key: id, action, onRun: () => action.run(ctx) })
    }
  }
}

export type { ActionContext, ActionDefinition, ActionsHelper } from '../define-widget'
