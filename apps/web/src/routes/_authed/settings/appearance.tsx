import { createFileRoute } from '@tanstack/react-router'
import { AppearancePage } from './appearance-page'

export const Route = createFileRoute('/_authed/settings/appearance')({
  component: AppearancePage
})
