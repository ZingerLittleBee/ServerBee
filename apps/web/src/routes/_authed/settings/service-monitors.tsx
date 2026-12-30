import { createFileRoute } from '@tanstack/react-router'
import { ServiceMonitorsPage } from './service-monitors-page'

export const Route = createFileRoute('/_authed/settings/service-monitors')({
  component: ServiceMonitorsPage
})
