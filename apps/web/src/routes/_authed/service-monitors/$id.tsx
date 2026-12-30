import { createFileRoute } from '@tanstack/react-router'
import { ServiceMonitorDetailPage } from './$id-page'

export const Route = createFileRoute('/_authed/service-monitors/$id')({
  component: ServiceMonitorDetailPage
})
