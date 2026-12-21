import { ChevronRight, GitBranch, ListOrdered } from "lucide-react"
import { useState } from "react"

import type { Snapshot } from "@/api"
import { number, retryDelay, time } from "@/format"
import { Empty, StatusBadge, UtilizationBar, type SelectIssue } from "./operations"
import { Alert, AlertDescription } from "./ui/alert"
import { Button } from "./ui/button"
import { Skeleton } from "./ui/skeleton"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table"

const priorities: Record<number, string> = { 1: "Urgent", 2: "High", 3: "Normal", 4: "Low" }

export function QueueSummary({ snapshot, reachable, now }: {
  snapshot: Snapshot | null
  reachable: boolean
  now: number
}) {
  const queue = snapshot?.dispatch_queue
  const running = snapshot?.counts.running
  const capacity = snapshot?.limits?.max_concurrent_agents
  const nextRetry = snapshot?.retrying[0]
  const flow = snapshot?.run_flow
  return (
    <dl className="queue-summary" aria-label="Dispatch summary">
      <div className="panel queue-metric">
        <dt>Active slots</dt>
        <dd><strong>{number(running)}</strong>{capacity != null && <span> / {number(capacity)}</span>}</dd>
        {running != null && capacity != null
          ? <dd><UtilizationBar label="Active slots" used={running} limit={capacity} /></dd>
          : <dd className="metric-caption">Awaiting scheduler data</dd>}
      </div>
      <div className="panel queue-metric">
        <dt>Up next</dt>
        <dd><strong>{number(queue?.count)}</strong><span> eligible issues</span></dd>
        <dd className="metric-caption">{queue ? queue.stale || !reachable ? "Last known queue" : "Ranked by priority and age" : "Awaiting tracker sync"}</dd>
      </div>
      <div className="panel queue-metric">
        <dt>Retry queue</dt>
        <dd><strong>{number(snapshot?.counts.retrying)}</strong>{nextRetry && <span className="next-retry">{retryDelay(nextRetry.due_at, now)}</span>}</dd>
        <dd className="metric-caption">{flow ? `${number(flow.started)} started · ${number(flow.ended)} ended · ${flow.window_seconds >= 3600 ? "past hour" : "since startup"}` : "Runs waiting to resume"}</dd>
      </div>
    </dl>
  )
}

export function DispatchQueue({ snapshot, loading, reachable, onSelect }: {
  snapshot: Snapshot | null
  loading: boolean
  reachable: boolean
  onSelect: SelectIssue
}) {
  const [repository, setRepository] = useState("")
  const [urgentOnly, setUrgentOnly] = useState(false)
  const queue = snapshot?.dispatch_queue
  const stale = Boolean(queue && (queue.stale || !reachable))
  const blocked = queue?.repository_blocked ?? 0
  const repositories = [...new Set([
    ...Object.values(snapshot?.repository_routes ?? {}),
    ...(queue?.issues.flatMap((issue) => issue.repository ? [issue.repository] : []) ?? []),
  ])].sort()
  const selection = repositories.includes(repository) ? repository : ""
  const visible = queue?.issues.filter((issue) => (!urgentOnly || issue.priority === 1)
    && (!selection || issue.repository === selection)) ?? []

  return (
    <section className="panel dispatch-board" aria-labelledby="dispatch-title">
      <header className="panel-heading dispatch-board-header">
        <h2 id="dispatch-title">Up next</h2>
        <div className="queue-filters">
          <div className="segmented" aria-label="Priority filter" role="group">
            <button type="button" aria-pressed={!urgentOnly} onClick={() => setUrgentOnly(false)}>All</button>
            <button type="button" aria-pressed={urgentOnly} onClick={() => setUrgentOnly(true)}>Urgent</button>
          </div>
          {repositories.length > 0 && <select className="dashboard-select" aria-label="Filter by repository" value={selection}
            onChange={(event) => setRepository(event.target.value)}>
            <option value="">All repositories</option>
            {repositories.map((name) => <option key={name} value={name}>{name}</option>)}
          </select>}
        </div>
      </header>
      {blocked > 0 && (
        <Alert className="mx-4 mb-3 w-auto">
          <GitBranch aria-hidden="true" />
          <AlertDescription>{number(blocked)} {blocked === 1 ? "issue needs" : "issues need"} labels that resolve to one configured repository.</AlertDescription>
        </Alert>
      )}
      {loading ? <div className="loading-list" role="status" aria-label="Loading dispatch queue">
        <Skeleton className="h-9" /><Skeleton className="h-9" /><Skeleton className="h-9" />
      </div> : visible.length > 0 ? (
        <Table aria-label="Dispatch candidates" className="ops-table queue-table">
          <TableHeader><TableRow>
            <TableHead scope="col">Issue</TableHead><TableHead scope="col" className="queue-repository-column">Repository</TableHead>
            <TableHead scope="col">Priority</TableHead><TableHead scope="col" className="text-right">Action</TableHead>
          </TableRow></TableHeader>
          <TableBody>
            {visible.map((issue) => {
              const priority = issue.priority == null ? undefined : priorities[issue.priority]
              return (
                <TableRow key={issue.issue_id}>
                  <TableCell className="queue-issue">
                    <span className="mono text-muted-foreground">{issue.issue_identifier}</span>
                    <span>{issue.issue_title}</span>
                    {issue.repository && <small className="mono queue-repository-inline">{issue.repository}</small>}
                  </TableCell>
                  <TableCell className="mono text-muted-foreground queue-repository-column">{issue.repository ?? "—"}</TableCell>
                  <TableCell>{priority ? <span className="queue-priority" data-priority={priority.toLowerCase()}>{priority}</span> : "—"}</TableCell>
                  <TableCell className="text-right">
                    <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                      aria-label={`View ${issue.issue_identifier}`}
                      onClick={(event) => onSelect(issue.issue_identifier, event.currentTarget, issue.issue_title, issue.issue_url)}>
                      View <ChevronRight aria-hidden="true" />
                    </Button>
                  </TableCell>
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      ) : <Empty icon={ListOrdered} title={!queue ? "Queue unavailable" : queue.issues.length ? "No matching issues" : "No issues ready to dispatch"}
        detail={!queue ? "The queue appears after the next tracker sync." : queue.issues.length ? "Change the current filters to see more issues." : "Eligible Linear issues will appear here."} />}
      {queue && <footer className="queue-footnote">
        <span>{number(visible.length)} shown · {number(queue.count)} eligible</span>
        <StatusBadge tone={stale ? "warning" : "muted"}>
          {stale ? "Last known queue" : <time dateTime={queue.captured_at}>Synced {time(queue.captured_at)}</time>}
        </StatusBadge>
      </footer>}
    </section>
  )
}
