import { createFileRoute } from '@tanstack/react-router'
import { ServerTailscalePage } from './index-page'

export const Route = createFileRoute('/_authed/servers/$serverId/tailscale/')({
  component: ServerTailscalePage
})
