import {
  Activity, AlertTriangle, ChevronDown, CircleDot,
  ExternalLink, GitBranch, Layers3, Radio,
} from "lucide-react"
import type { LucideIcon } from "lucide-react"
import type { ReactNode } from "react"
import type { ActivityEvent, Snapshot } from "@/api"
import { duration, eventLabel, number, time } from "@/format"
import { Alert, AlertDescription } from "./ui/alert"
import { Badge } from "./ui/badge"
import { Button } from "./ui/button"
import { Card, CardContent, CardHeader } from "./ui/card"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./ui/collapsible"
import { Empty as EmptyRoot, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "./ui/empty"
import { Item, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "./ui/item"
import { Progress } from "./ui/progress"
import { ScrollArea } from "./ui/scroll-area"
import { Separator } from "./ui/separator"

export function Brand({ onNavigate }: { onNavigate?: () => void }) {
  return (
    <a className="brand" href="#overview" onClick={onNavigate} aria-label="Symphony dispatch">
      <span className="brand-mark" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" width="20" height="20">
          <path d="M12 3 20 7.5v9L12 21l-8-4.5v-9L12 3Z" stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round" />
          <circle cx="12" cy="12" r="2" fill="currentColor" />
        </svg>
      </span>
      <span className="brand-name">Symphony</span>
    </a>
  )
}

export function Notice({ children }: { children: ReactNode }) {
  return (
    <Alert variant="destructive" className="notice">
      <AlertTriangle aria-hidden="true" />
      <AlertDescription>{children}</AlertDescription>
    </Alert>
  )
}

export function StatusBadge({ tone, children }: {
  tone: "success" | "warning" | "muted" | "error"
  children: ReactNode
}) {
  return <Badge variant="outline" className={`status-badge status-${tone}`}><span aria-hidden="true" />{children}</Badge>
}

export function OperationsSide({ snapshot }: { snapshot: Snapshot | null }) {
  const health = snapshot?.health
  const tracker = health?.tracker === "linear" ? "Linear" : health?.tracker
  const trackerStatus = health?.status === "healthy" ? "Operational" : health?.status === "degraded" ? "Degraded" : "Waiting for sync"
  const trackerTone = health?.status === "healthy" ? "success" : health?.status === "degraded" ? "warning" : "muted"
  const limit = snapshot?.limits?.max_concurrent_agents
  const running = snapshot?.counts.running
  const available = limit != null && running != null ? Math.max(0, limit - running) : null
  const routes = Object.entries(snapshot?.repository_routes ?? {})
  const repositoryCount = new Set(routes.map(([, repository]) => repository)).size

  return (
    <Card className="panel operations-panel" role="region" aria-labelledby="operations-title">
      <CardHeader className="panel-heading">
        <h2 id="operations-title">Service status</h2>
        <StatusBadge tone={trackerTone}>{trackerStatus}</StatusBadge>
      </CardHeader>
      <CardContent className="operations-content">
        <div className="operations-section">
          <div className="operations-label"><Layers3 size={16} aria-hidden="true" /><h3>Agent capacity</h3></div>
          <p className="capacity-count"><strong>{number(running)}</strong> of {number(limit)} in use</p>
          {limit != null && limit > 0 && running != null && (
            <UtilizationBar label="Agent capacity in use" used={running} limit={limit} />
          )}
          {available != null && <p className="operations-caption">{number(available)} available</p>}
        </div>
        <Separator />
        <div className="operations-section">
          <div className="operations-label"><Radio size={16} aria-hidden="true" /><h3>{tracker || "Issue tracker"}</h3></div>
          <dl className="tracker-details">
            <div><dt>Last sync</dt><dd>{time(health?.last_poll_at)}</dd></div>
            <div><dt>Poll interval</dt><dd>{duration(health?.poll_interval_ms == null ? null : health.poll_interval_ms / 1000)}</dd></div>
            {health?.tracker_scope && <div><dt>Scope</dt><dd>{health.tracker_scope === "workspace" ? "Entire workspace" : "Single project"}</dd></div>}
          </dl>
          {health?.last_error && (
            <Alert className="tracker-notice">
              <AlertTriangle aria-hidden="true" />
              <AlertDescription>{health.last_error}</AlertDescription>
            </Alert>
          )}
        </div>
        {routes.length > 0 && <>
          <Separator />
          <Collapsible className="operations-section">
            <CollapsibleTrigger asChild>
              <Button type="button" variant="ghost" className="group w-full justify-start px-0">
                <GitBranch aria-hidden="true" />
                {number(repositoryCount)} {repositoryCount === 1 ? "repository" : "repositories"}
                <ChevronDown className="ml-auto group-data-[state=open]:rotate-180" aria-hidden="true" />
              </Button>
            </CollapsibleTrigger>
            <CollapsibleContent>
              <dl className="mt-2 grid gap-2 break-all text-xs">
                {routes.map(([label, repository]) => (
                  <div key={label}>
                    <dt className="text-muted-foreground">{label}</dt>
                    <dd className="font-medium">{repository}</dd>
                  </div>
                ))}
              </dl>
            </CollapsibleContent>
          </Collapsible>
        </>}
      </CardContent>
    </Card>
  )
}

export function Empty({ icon: Icon, title, detail }: { icon: LucideIcon; title: string; detail: string }) {
  return (
    <EmptyRoot className="empty-state">
      <EmptyHeader>
        <EmptyMedia variant="icon"><Icon className="size-5" strokeWidth={1.6} aria-hidden="true" /></EmptyMedia>
        <EmptyTitle>{title}</EmptyTitle>
        <EmptyDescription>{detail}</EmptyDescription>
      </EmptyHeader>
    </EmptyRoot>
  )
}

export type SelectIssue = (identifier: string, source: HTMLElement, title?: string, url?: string | null) => void

export function ActivityList({ events, onSelect }: { events: ActivityEvent[]; onSelect?: SelectIssue }) {
  const ordered = [...events].sort((a, b) => Date.parse(b.at) - Date.parse(a.at))
  return (
    <ol className="activity-list">
      {ordered.map((event, index) => (
        <Item asChild size="sm" key={`${event.at}-${event.event}-${index}`}>
          <li>
            <ItemMedia><CircleDot size={15} className="activity-dot" aria-hidden="true" /></ItemMedia>
            <ItemContent className="activity-copy">
              <ItemTitle className="activity-heading">
                <span>{eventLabel(event.event)}</span>
                <time dateTime={event.at}>{time(event.at)}</time>
              </ItemTitle>
              {event.issue_identifier && onSelect && (
                <Button type="button" variant="ghost" size="sm" className="activity-button" aria-haspopup="dialog"
                  onClick={(click) => onSelect(event.issue_identifier!, click.currentTarget)}
                >{event.issue_identifier}</Button>
              )}
              {event.message && <ItemDescription>{event.message}</ItemDescription>}
            </ItemContent>
          </li>
        </Item>
      ))}
    </ol>
  )
}

export function ActivityPanel({ snapshot, onSelect }: { snapshot: Snapshot | null; onSelect: SelectIssue }) {
  const events = snapshot?.recent_events
  return (
    <Card role="region" className="panel activity-panel" aria-labelledby="activity-title">
      <header className="panel-heading"><span className="metric-icon"><Activity size={18} /></span><h2 id="activity-title">Recent activity</h2></header>
      {events?.length ? (
        <ScrollArea className="activity-scroll" viewportProps={{ tabIndex: 0, role: "region", "aria-label": "Recent activity events" }}>
          <ActivityList events={events} onSelect={onSelect} />
        </ScrollArea>
      ) : (
        <Empty icon={Activity} title="No recent events" detail="Agent updates appear here as they arrive." />
      )}
    </Card>
  )
}

export function UtilizationBar({ label, used, limit, valueText }: { label: string; used: number; limit: number; valueText?: string }) {
  const percent = limit > 0 ? used / limit * 100 : used > 0 ? 100 : 0
  return (
    <Progress
      className="utilization-bar"
      data-near-limit={percent >= 85}
      value={Math.max(0, Math.min(percent, 100))}
      aria-label={label}
      getValueLabel={() => valueText ?? `${number(used)} of ${number(limit)}`}
    />
  )
}

export function LimitBar({ label, value, limit }: { label: string; value?: number | null; limit?: number | null }) {
  return (
    <div className="limit-row">
      <div><dt>{label}</dt><dd>{number(value)} {limit != null && <span>/ {number(limit)}</span>}</dd></div>
      {limit != null && value != null
        ? <UtilizationBar label={label} used={value} limit={limit} />
        : <p className="limit-caption">{value == null ? "Awaiting data" : "No cap configured"}</p>}
    </div>
  )
}

export function RateLimits({ payload }: { payload: unknown }) {
  if (payload == null) return <p className="usage-empty">Rate limit data appears after Codex reports usage.</p>

  const raw = JSON.stringify(payload, null, 2)
  const object = payload && typeof payload === "object" ? payload as Record<string, unknown> : null
  const byWindow = [object?.primary, object?.secondary].flatMap((entry, index) => {
    if (!entry || typeof entry !== "object") return []
    const window = entry as Record<string, unknown>
    const percent = window.usedPercent ?? window.used_percent
    const resets = window.resetsAt ?? window.resets_at
    const minutes = window.windowDurationMins ?? window.window_minutes
    if (typeof percent !== "number" || !Number.isFinite(percent)) return []
    return [{
      label: typeof minutes === "number" ? `${duration(minutes * 60)} window` : index === 0 ? "Primary window" : "Secondary window",
      percent,
      reset: typeof resets === "number" && Number.isFinite(resets) && Math.abs(resets) < 8.64e12
        ? new Date(resets * 1000).toISOString() : null,
    }]
  })
  return (
    <>
      <dl>
        {byWindow.map((window, index) => (
          <div className="limit-row" key={index}>
            <div><dt>{window.label}</dt><dd>{number(window.percent)}%</dd></div>
            <UtilizationBar label={window.label} used={window.percent} limit={100} valueText={`${number(window.percent)}% used`} />
            {window.reset && <p className="limit-caption">Resets <time dateTime={window.reset}>{time(window.reset)}</time></p>}
          </div>
        ))}
      </dl>
      <Collapsible className="provider-payload">
        <CollapsibleTrigger asChild>
          <Button type="button" variant="ghost" size="sm">
            Provider response <ChevronDown aria-hidden="true" />
          </Button>
        </CollapsibleTrigger>
        <CollapsibleContent><pre>{raw}</pre></CollapsibleContent>
      </Collapsible>
    </>
  )
}

export function TrackerLink({ url }: { url: string }) {
  return <Button asChild variant="outline"><a href={url} target="_blank" rel="noreferrer">Open in tracker <ExternalLink size={15} aria-hidden="true" /></a></Button>
}
