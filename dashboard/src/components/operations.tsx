import { AlertTriangle, ChevronDown, CircleDot, ExternalLink } from "lucide-react"
import type { LucideIcon } from "lucide-react"
import type { ReactNode } from "react"
import type { ActivityEvent } from "@/api"
import { duration, eventLabel, number, time } from "@/format"
import { Alert, AlertDescription } from "./ui/alert"
import { Badge } from "./ui/badge"
import { Button } from "./ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./ui/collapsible"
import { Empty as EmptyRoot, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "./ui/empty"
import { Item, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "./ui/item"
import { Progress } from "./ui/progress"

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
