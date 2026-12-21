import { GitBranch, ListOrdered } from "lucide-react"
import { useState } from "react"

import type { Snapshot } from "@/api"
import { number, retryDelay } from "@/format"
import { Empty, UtilizationBar, type SelectIssue } from "./operations"
import { Alert, AlertDescription } from "./ui/alert"
import { Button } from "./ui/button"
import { Skeleton } from "./ui/skeleton"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table"

const priorities: Record<number, string> = { 1: "Urgent", 2: "High", 3: "Medium", 4: "Low" }
type QueueFilter = { kind: "all" | "urgent" } | { kind: "repository"; repository: string }

export function QueueSummary({ snapshot, reachable, now }: {
  snapshot: Snapshot | null
  reachable: boolean
  now: number
}) {
  const queue = snapshot?.dispatch_queue
  const running = snapshot?.counts.running
  const capacity = snapshot?.limits?.max_concurrent_agents
  const nextRetry = snapshot?.retrying.find((issue) => !issue.held)
  const held = snapshot?.retrying.filter((issue) => issue.held).length ?? 0
  const retrying = snapshot?.counts.retrying
  const paused = snapshot?.dispatch_paused
  const stale = queue?.stale || !reachable
  return (
    <dl className="queue-summary" aria-label="Dispatch summary">
      <div className="panel queue-metric">
        <dt>Active slots</dt>
        <dd><strong>{number(running)}</strong>{capacity != null && <span>/ {number(capacity)}</span>}</dd>
        <dd>{running != null && capacity != null
          ? <UtilizationBar label="Active slots" used={running} limit={capacity} />
          : <span className="metric-caption">Awaiting scheduler data</span>}</dd>
      </div>
      <div className="panel queue-metric">
        <dt>Up next</dt>
        <dd><strong>{number(queue?.count)}</strong><span>eligible issues</span></dd>
        <dd className="metric-caption">{!queue ? "Awaiting tracker sync" : stale ? "Last known queue"
          : queue.urgent_count != null ? `${number(queue.urgent_count)} urgent · ${number(queue.count - queue.urgent_count)} standard`
          : "Ranked by priority and age"}</dd>
      </div>
      <div className="panel queue-metric">
        <dt>Retry queue</dt>
        <dd><strong>{number(retrying)}</strong>
          {nextRetry && !paused && <span className="next-retry">{retryDelay(nextRetry.due_at, now).replace(/^In /, "next in ")}</span>}
        </dd>
        <dd className="metric-caption">{paused ? "Dispatch paused" : nextRetry
          ? nextRetry.expedited ? "Queued to retry" : nextRetry.error ? "Auto-resuming on backoff" : "Waiting to continue"
          : held > 0 ? `${number(held)} on hold` : retrying === 0 ? "No retries scheduled" : "Awaiting scheduler data"}</dd>
      </div>
    </dl>
  )
}

export function DispatchQueue({ snapshot, loading, reachable, pending, onSelect, onDispatch }: {
  snapshot: Snapshot | null
  loading: boolean
  reachable: boolean
  pending: boolean
  onSelect: SelectIssue
  onDispatch: (identifier: string) => void
}) {
  const [filter, setFilter] = useState<QueueFilter>({ kind: "all" })
  const queue = snapshot?.dispatch_queue
  const stale = Boolean(queue && (queue.stale || !reachable))
  const blocked = queue?.repository_blocked ?? 0
  const repositories = new Map<string, string>()
  for (const [label, repository] of Object.entries(snapshot?.repository_routes ?? {})) {
    if (!repositories.has(repository)) repositories.set(repository, label)
  }
  for (const issue of queue?.issues ?? []) {
    if (issue.repository && !repositories.has(issue.repository)) {
      repositories.set(issue.repository, issue.repository.split("/").at(-1) ?? issue.repository)
    }
  }
  const active = filter.kind === "repository" && !repositories.has(filter.repository) ? { kind: "all" } as const : filter
  const visible = queue?.issues.filter((issue) => {
    if (active.kind === "urgent") return issue.priority === 1
    if (active.kind === "repository") return issue.repository === active.repository
    return true
  }) ?? []
  const full = Boolean(snapshot?.limits && snapshot.counts.running >= snapshot.limits.max_concurrent_agents)
  const disabledReason = !reachable || stale ? "Refresh the queue first" : snapshot?.dispatch_paused
    ? "Dispatch is paused" : full ? "All agent slots are in use" : undefined

  return (
    <section className="panel dispatch-board" aria-labelledby="dispatch-title">
      <header className="panel-heading dispatch-board-header">
        <h2 id="dispatch-title">Up next</h2>
        <div className="segmented queue-filters" aria-label="Queue filters" role="group">
          <button type="button" aria-pressed={active.kind === "all"} onClick={() => setFilter({ kind: "all" })}>All</button>
          <button type="button" aria-pressed={active.kind === "urgent"} onClick={() => setFilter({ kind: "urgent" })}>Urgent</button>
          {[...repositories].map(([repository, label]) =>
            <button key={repository} type="button" title={repository}
              aria-pressed={active.kind === "repository" && active.repository === repository}
              onClick={() => setFilter({ kind: "repository", repository })}>{label}</button>)}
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
                    <button type="button" aria-haspopup="dialog" aria-label={`View ${issue.issue_identifier}`}
                      onClick={(event) => onSelect(issue.issue_identifier, event.currentTarget, issue.issue_title, issue.issue_url)}>
                      <span className="mono">{issue.issue_identifier}</span><span>{issue.issue_title}</span>
                    </button>
                    {issue.repository && <small className="mono queue-repository-inline">{issue.repository}</small>}
                  </TableCell>
                  <TableCell className="mono text-muted-foreground queue-repository-column">{issue.repository ?? "—"}</TableCell>
                  <TableCell>{priority ? <span className="queue-priority" data-priority={priority.toLowerCase()}>{priority}</span> : "—"}</TableCell>
                  <TableCell className="text-right">
                    <Button type="button" variant="secondary" size="sm" aria-label={`Dispatch ${issue.issue_identifier}`}
                      title={disabledReason} disabled={pending || Boolean(disabledReason)}
                      onClick={() => onDispatch(issue.issue_identifier)}>Dispatch</Button>
                  </TableCell>
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      ) : <Empty icon={ListOrdered} title={!queue ? "Queue unavailable" : queue.issues.length ? "No matching issues" : "No issues ready to dispatch"}
        detail={!queue ? "The queue appears after the next tracker sync." : queue.issues.length ? "Change the current filters to see more issues." : "Eligible Linear issues will appear here."} />}
      {queue && queue.count > queue.issues.length && <footer className="queue-footnote">
        Showing matches from the first {number(queue.issues.length)} of {number(queue.count)} eligible issues
      </footer>}
    </section>
  )
}
