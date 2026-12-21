import { ChartNoAxesCombined, LogOut, MessagesSquare, PanelLeftClose, PanelLeftOpen, Settings, SquareTerminal, Workflow, Zap } from "lucide-react"

import { number } from "@/format"
import { Button } from "./ui/button"
import { Brand } from "./operations"
import {
  Sidebar, SidebarContent, SidebarFooter, SidebarGroup, SidebarHeader,
  SidebarMenu, SidebarMenuButton, SidebarMenuItem, useSidebar,
} from "./ui/sidebar"

const navigation = [
  { href: "#overview", label: "Dispatch", icon: Zap },
  { href: "#sessions", label: "Agent sessions", icon: SquareTerminal },
  { href: "#usage", label: "Usage & limits", icon: ChartNoAxesCombined },
  { href: "#repositories", label: "Repositories", icon: Workflow },
  { href: "#chat", label: "Threads", icon: MessagesSquare },
  { href: "#settings", label: "Settings", icon: Settings },
]

export function WorkspaceSidebar({ hash, running, routes, threads, canSignOut, pending, onSignOut }: {
  hash: string
  running?: number
  routes?: number
  threads: number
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
        {!isMobile && <Button type="button" variant="ghost" size="icon" className="workspace-toggle"
          data-sign-out={canSignOut} aria-label={open ? "Collapse navigation" : "Expand navigation"}
          title={open ? "Collapse navigation" : "Expand navigation"} onClick={toggleSidebar}>
          {open ? <PanelLeftClose aria-hidden="true" /> : <PanelLeftOpen aria-hidden="true" />}
        </Button>}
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
                      {href === "#chat" && threads > 0 && <small className="nav-count mono">{number(threads)}</small>}
                    </a>
                  </SidebarMenuButton>
                </SidebarMenuItem>
              ))}
            </SidebarMenu>
          </nav>
        </SidebarGroup>
      </SidebarContent>
      {canSignOut && <SidebarFooter className="workspace-sidebar-footer">
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton className="workspace-nav-link" type="button" aria-label="Log out" tooltip="Log out" disabled={pending} onClick={onSignOut}>
              <LogOut aria-hidden="true" />
              <span>Log out</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>}
    </Sidebar>
  )
}
