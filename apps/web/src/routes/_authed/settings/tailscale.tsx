import { createFileRoute } from '@tanstack/react-router'
import { TailscaleSettingsPage } from './tailscale-page'

export const Route = createFileRoute('/_authed/settings/tailscale')({
  component: TailscaleSettingsPage
})
