import zhCommon from '@/locales/zh/common.json'
import zhDashboard from '@/locales/zh/dashboard.json'
import zhDocker from '@/locales/zh/docker.json'
import zhFile from '@/locales/zh/file.json'
import zhFirewall from '@/locales/zh/firewall.json'
import zhIpQuality from '@/locales/zh/ip-quality.json'
import zhLogin from '@/locales/zh/login.json'
import zhNetwork from '@/locales/zh/network.json'
import zhOnboarding from '@/locales/zh/onboarding.json'
import zhSecurity from '@/locales/zh/security.json'
import zhServers from '@/locales/zh/servers.json'
import zhServiceMonitors from '@/locales/zh/service-monitors.json'
import zhSettings from '@/locales/zh/settings.json'
import zhStatus from '@/locales/zh/status.json'
import zhTailscale from '@/locales/zh/tailscale.json'
import zhTerminal from '@/locales/zh/terminal.json'

export const zhResources = {
  common: zhCommon,
  dashboard: zhDashboard,
  docker: zhDocker,
  file: zhFile,
  firewall: zhFirewall,
  'ip-quality': zhIpQuality,
  login: zhLogin,
  network: zhNetwork,
  onboarding: zhOnboarding,
  security: zhSecurity,
  servers: zhServers,
  'service-monitors': zhServiceMonitors,
  settings: zhSettings,
  status: zhStatus,
  tailscale: zhTailscale,
  terminal: zhTerminal
} as const
