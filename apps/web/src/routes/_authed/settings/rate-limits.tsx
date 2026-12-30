import { createFileRoute } from '@tanstack/react-router'
import { RateLimitsPage } from './rate-limits-page'

export const Route = createFileRoute('/_authed/settings/rate-limits')({
  component: RateLimitsPage
})
