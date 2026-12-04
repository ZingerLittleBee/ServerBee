import { Link, useMatchRoute, useNavigate } from '@tanstack/react-router'
import {
  Activity,
  AlertTriangle,
  BarChart3,
  Bell,
  ChevronsUpDown,
  ClipboardList,
  Gauge,
  Globe,
  HeartPulse,
  Key,
  LayoutDashboard,
  List,
  LogOut,
  Monitor,
  Moon,
  Palette,
  Puzzle,
  Radar,
  Settings,
  Share2,
  Shield,
  ShieldAlert,
  ShieldBan,
  Smartphone,
  Sun,
  SunMoon,
  Terminal,
  Users,
  Wifi
} from 'lucide-react'
import type * as React from 'react'
import { useTranslation } from 'react-i18next'
import { useTheme } from '@/components/theme-provider'
import { Avatar, AvatarFallback } from '@/components/ui/avatar'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger
} from '@/components/ui/dropdown-menu'
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar
} from '@/components/ui/sidebar'
import { useAuth } from '@/hooks/use-auth'
import { useTailscaleDiscoveryStore } from '@/stores/tailscale-discovery-store'

const monitorItems = [
  { to: '/', labelKey: 'nav_dashboard', icon: LayoutDashboard },
  { to: '/servers', labelKey: 'nav_servers', icon: List },
  { to: '/network', labelKey: 'nav_network', icon: Wifi },
  { to: '/traffic', labelKey: 'nav_traffic', icon: BarChart3 },
  { to: '/security', labelKey: 'nav_security_events', icon: ShieldAlert }
] as const

const settingsItems = [
  { to: '/settings/users', labelKey: 'nav_users', icon: Users, adminOnly: true },
  { to: '/settings/notifications', labelKey: 'nav_notifications', icon: Bell, adminOnly: true },
  { to: '/settings/alerts', labelKey: 'nav_alerts', icon: AlertTriangle, adminOnly: true },
  { to: '/settings/ping-tasks', labelKey: 'nav_ping_tasks', icon: Activity, adminOnly: true },
  { to: '/settings/service-monitors', labelKey: 'nav_service_monitors', icon: HeartPulse, adminOnly: true },
  { to: '/settings/status-pages', labelKey: 'nav_status_pages', icon: Monitor, adminOnly: true },
  { to: '/settings/network-probes', labelKey: 'nav_network_probes', icon: Globe, adminOnly: true },
  { to: '/settings/tasks', labelKey: 'nav_commands', icon: Terminal, adminOnly: true },
  { to: '/settings/capabilities', labelKey: 'nav_capabilities', icon: Shield, adminOnly: true },
  { to: '/settings/firewall', labelKey: 'nav_firewall', icon: ShieldBan, adminOnly: true },
  { to: '/settings/tailscale', labelKey: 'nav_tailscale', icon: Share2 },
  { to: '/settings/mobile-devices', labelKey: 'nav_mobile_devices', icon: Smartphone },
  { to: '/settings/api-keys', labelKey: 'nav_api_keys', icon: Key },
  { to: '/settings/security', labelKey: 'nav_security', icon: Shield },
  { to: '/settings/appearance', labelKey: 'nav_appearance', icon: Palette, adminOnly: true },
  { to: '/settings/widgets', labelKey: 'nav_widgets', icon: Puzzle, adminOnly: true },
  { to: '/settings/audit-logs', labelKey: 'nav_audit_logs', icon: ClipboardList, adminOnly: true },
  { to: '/settings/rate-limits', labelKey: 'nav_rate_limits', icon: Gauge, adminOnly: true },
  { to: '/settings', labelKey: 'nav_settings', icon: Settings, adminOnly: true }
] as const

export function AppSidebar({ ...props }: React.ComponentProps<typeof Sidebar>) {
  const { t, i18n } = useTranslation()
  const { user, logout } = useAuth()
  const { theme, setTheme } = useTheme()
  const matchRoute = useMatchRoute()
  const navigate = useNavigate()
  const { isMobile } = useSidebar()
  const isAdmin = user?.role === 'admin'
  const pendingDiscoveriesCount = useTailscaleDiscoveryStore((s) => s.pendingCount)
  const roleLabel = user?.role ? t(isAdmin ? 'users.role_admin' : 'users.role_member', { ns: 'settings' }) : ''
  const currentLang = (i18n.resolvedLanguage ?? i18n.language).startsWith('zh') ? 'zh' : 'en'

  const handleLogout = async () => {
    await logout()
    navigate({ to: '/login' })
  }

  return (
    <Sidebar variant="inset" {...props}>
      {/* pb-0 + first group pt-1: avoid stacking default p-2 on header and group
          (16px) which leaves a large gap under the logo. */}
      <SidebarHeader className="pb-0">
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton render={<Link to="/" />} size="lg">
              <Radar className="size-5 text-primary" />
              <span className="font-semibold text-sm">ServerBee</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup className="pt-1">
          <SidebarMenu>
            {monitorItems.map((item) => {
              const isActive = matchRoute({ to: item.to, fuzzy: item.to === '/servers' })
              const showPendingBadge = isAdmin && item.to === '/servers' && pendingDiscoveriesCount > 0
              return (
                <SidebarMenuItem key={item.to}>
                  <SidebarMenuButton isActive={!!isActive} render={<Link to={item.to} />} tooltip={t(item.labelKey)}>
                    <item.icon />
                    <span>{t(item.labelKey)}</span>
                    {showPendingBadge && (
                      <span className="ml-auto inline-flex h-4 min-w-4 items-center justify-center rounded-full border border-amber-500/40 bg-amber-500/15 px-1 font-semibold text-[10px] text-amber-700 tabular-nums dark:text-amber-300">
                        {pendingDiscoveriesCount}
                      </span>
                    )}
                  </SidebarMenuButton>
                </SidebarMenuItem>
              )
            })}
          </SidebarMenu>
        </SidebarGroup>
        <SidebarGroup>
          <SidebarGroupLabel>{t('nav_settings')}</SidebarGroupLabel>
          <SidebarMenu>
            {settingsItems.map((item) => {
              if ('adminOnly' in item && item.adminOnly && !isAdmin) {
                return null
              }
              const isActive = matchRoute({ to: item.to })
              return (
                <SidebarMenuItem key={item.to}>
                  <SidebarMenuButton isActive={!!isActive} render={<Link to={item.to} />} tooltip={t(item.labelKey)}>
                    <item.icon />
                    <span>{t(item.labelKey)}</span>
                  </SidebarMenuButton>
                </SidebarMenuItem>
              )
            })}
          </SidebarMenu>
        </SidebarGroup>
      </SidebarContent>
      <SidebarFooter>
        <SidebarMenu>
          <SidebarMenuItem>
            <DropdownMenu>
              <DropdownMenuTrigger render={<SidebarMenuButton className="aria-expanded:bg-muted" size="lg" />}>
                <Avatar>
                  <AvatarFallback>{user?.username?.charAt(0).toUpperCase() ?? 'U'}</AvatarFallback>
                </Avatar>
                <div className="grid flex-1 text-left text-sm leading-tight">
                  <span className="truncate font-medium">{user?.username ?? 'User'}</span>
                  <span className="truncate text-xs">{roleLabel}</span>
                </div>
                <ChevronsUpDown className="ml-auto size-4" />
              </DropdownMenuTrigger>
              <DropdownMenuContent
                align="end"
                className="min-w-56 rounded-lg"
                side={isMobile ? 'bottom' : 'right'}
                sideOffset={4}
              >
                <DropdownMenuGroup>
                  <DropdownMenuLabel className="p-0 font-normal">
                    <div className="flex items-center gap-2 px-1 py-1.5 text-left text-sm">
                      <Avatar>
                        <AvatarFallback>{user?.username?.charAt(0).toUpperCase() ?? 'U'}</AvatarFallback>
                      </Avatar>
                      <div className="grid flex-1 text-left text-sm leading-tight">
                        <span className="truncate font-medium">{user?.username ?? 'User'}</span>
                        <span className="truncate text-xs">{roleLabel}</span>
                      </div>
                    </div>
                  </DropdownMenuLabel>
                </DropdownMenuGroup>
                <DropdownMenuSeparator />
                <DropdownMenuGroup>
                  <DropdownMenuSub>
                    <DropdownMenuSubTrigger>
                      <SunMoon />
                      {t('theme')}
                    </DropdownMenuSubTrigger>
                    <DropdownMenuSubContent>
                      <DropdownMenuRadioGroup
                        onValueChange={(value) => setTheme(value as 'dark' | 'light' | 'system')}
                        value={theme}
                      >
                        <DropdownMenuRadioItem value="light">
                          <Sun />
                          {t('theme_light')}
                        </DropdownMenuRadioItem>
                        <DropdownMenuRadioItem value="dark">
                          <Moon />
                          {t('theme_dark')}
                        </DropdownMenuRadioItem>
                        <DropdownMenuRadioItem value="system">
                          <Monitor />
                          {t('theme_system')}
                        </DropdownMenuRadioItem>
                      </DropdownMenuRadioGroup>
                    </DropdownMenuSubContent>
                  </DropdownMenuSub>
                  <DropdownMenuSub>
                    <DropdownMenuSubTrigger>
                      <Globe />
                      {t('language')}
                    </DropdownMenuSubTrigger>
                    <DropdownMenuSubContent>
                      <DropdownMenuRadioGroup
                        onValueChange={(value) => i18n.changeLanguage(value as string)}
                        value={currentLang}
                      >
                        <DropdownMenuRadioItem value="zh">中文</DropdownMenuRadioItem>
                        <DropdownMenuRadioItem value="en">English</DropdownMenuRadioItem>
                      </DropdownMenuRadioGroup>
                    </DropdownMenuSubContent>
                  </DropdownMenuSub>
                </DropdownMenuGroup>
                <DropdownMenuSeparator />
                <DropdownMenuGroup>
                  <DropdownMenuItem onClick={handleLogout}>
                    <LogOut />
                    {t('log_out')}
                  </DropdownMenuItem>
                </DropdownMenuGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
    </Sidebar>
  )
}
