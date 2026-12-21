import { Gauge, GitBranch, LayoutDashboard, LogOut, MessageSquare, PanelLeft, Server, Terminal } from "lucide-react"

import { number } from "@/format"
import { Brand, StatusBadge } from "./operations"
import {
  Sidebar, SidebarContent, SidebarFooter, SidebarGroup, SidebarHeader,
  SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarSeparator, useSidebar,
} from "./ui/sidebar"

const navigation = [
  { href: "#overview", label: "Dispatch", icon: LayoutDashboard },
  { href: "#sessions", label: "Agent sessions", icon: Terminal },
  { href: "#usage", label: "Usage & limits", icon: Gauge },
  { href: "#repositories", label: "Repositories", icon: GitBranch },
  { href: "#chat", label: "Operator chat", icon: MessageSquare },
]

export function WorkspaceSidebar({ hash, running, routes, connectionLabel, connectionTone, canSignOut, pending, onSignOut }: {
  hash: string
  running?: number
  routes?: number
  connectionLabel: string
  connectionTone: "success" | "warning" | "muted"
  canSignOut: boolean
  pending: boolean
  onSignOut: () => void
}) {
  const { isMobile, open, setOpenMobile, toggleSidebar } = useSidebar()

  function closeNavigation() {
    if (isMobile) setOpenMobile(false)
  }

  return (
    <Sidebar collapsible="icon">
      <SidebarHeader className="workspace-sidebar-header">
        <Brand onNavigate={closeNavigation} />
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <nav aria-label="Dashboard">
            <SidebarMenu>
              {navigation.map(({ href, label, icon: Icon }) => (
                <SidebarMenuItem key={href}>
                  <SidebarMenuButton asChild isActive={hash === href} tooltip={label} className="workspace-nav-link">
                    <a href={href} aria-label={label} aria-current={hash === href ? "location" : undefined} onClick={closeNavigation}>
                      <Icon aria-hidden="true" />
                      <span>{label}</span>
                      {href === "#sessions" && running != null && <small className="nav-count mono">{number(running)}</small>}
                      {href === "#repositories" && routes != null && <small className="nav-count mono">{number(routes)}</small>}
                    </a>
                  </SidebarMenuButton>
                </SidebarMenuItem>
              ))}
            </SidebarMenu>
          </nav>
        </SidebarGroup>
      </SidebarContent>
      <SidebarSeparator className="workspace-sidebar-divider" />
      <SidebarFooter>
        <div className="workspace-connection">
          <Server size={15} aria-hidden="true" />
          <StatusBadge tone={connectionTone}>{connectionLabel}</StatusBadge>
        </div>
        <SidebarMenu>
          {!isMobile && <SidebarMenuItem>
            <SidebarMenuButton type="button" aria-label={open ? "Collapse navigation" : "Expand navigation"}
              tooltip={open ? "Collapse navigation" : "Expand navigation"} onClick={toggleSidebar}>
              <PanelLeft aria-hidden="true" />
              <span>Collapse navigation</span>
            </SidebarMenuButton>
          </SidebarMenuItem>}
          {canSignOut && <SidebarMenuItem>
            <SidebarMenuButton type="button" aria-label="Sign out" tooltip="Sign out" disabled={pending} onClick={onSignOut}>
              <LogOut aria-hidden="true" />
              <span>Sign out</span>
            </SidebarMenuButton>
          </SidebarMenuItem>}
        </SidebarMenu>
      </SidebarFooter>
    </Sidebar>
  )
}
