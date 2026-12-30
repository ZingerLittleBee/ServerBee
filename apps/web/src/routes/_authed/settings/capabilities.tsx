import { createFileRoute } from '@tanstack/react-router'
import { CapabilitiesPage } from './capabilities-page'

export const Route = createFileRoute('/_authed/settings/capabilities')({
  validateSearch: (search: Record<string, unknown>) => ({
    q: (search.q as string) || ''
  }),
  component: CapabilitiesPage
})
