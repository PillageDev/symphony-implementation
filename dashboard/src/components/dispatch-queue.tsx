import { ArrowUpRight, GitBranch, ListOrdered, Radio } from "lucide-react"

import { safeLink, type DispatchQueueSnapshot, type Snapshot } from "@/api"
import { number, time } from "@/format"
import { Alert, AlertDescription } from "./ui/alert"
import { Badge } from "./ui/badge"
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "./ui/empty"
import { Card, CardHeader } from "./ui/card"
import { Skeleton } from "./ui/skeleton"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table"

const priorities: Record<number, string> = { 1: "Urgent", 2: "High", 3: "Normal", 4: "Low" }

function queueIsStale(queue: DispatchQueueSnapshot | null | undefined, reachable: boolean) {
  return Boolean(queue && (queue.stale || !reachable))
}

export function QueueSummary({ snapshot, reachable }: { snapshot: Snapshot | null; reachable: boolean }) {
  const queue = snapshot?.dispatch_queue
  const flow = snapshot?.run_flow
  const window = flow && (flow.window_seconds >= 3600 ? "Past hour" : "Since startup")
  return (
    <Card className="panel queue-summary-panel" role="region" aria-label="Queue summary">
      <dl className="queue-summary">
        <div>
          <dt>Dispatch candidates</dt>
          <dd>{number(queue?.count)}</dd>
          <dd>{queue ? queueIsStale(queue, reachable) ? "Last known queue" : "Eligible at last sync" : "Awaiting tracker sync"}</dd>
        </div>
        <div>
          <dt>Running</dt>
          <dd>{number(snapshot?.counts.running)}</dd>
          <dd>{snapshot?.limits ? `of ${number(snapshot.limits.max_concurrent_agents)} slots` : "Agent sessions"}</dd>
        </div>
        <div>
          <dt>Retry queue</dt>
          <dd>{number(snapshot?.counts.retrying)}</dd>
          <dd>Waiting to resume</dd>
        </div>
        <div>
          <dt>Runs started</dt>
          <dd>{number(flow?.started)}</dd>
          <dd>{flow ? `${window} · ${number(flow.ended)} ended` : "Awaiting scheduler data"}</dd>
        </div>
      </dl>
    </Card>
  )
}

export function DispatchQueue({ snapshot, loading, reachable }: {
  snapshot: Snapshot | null
  loading: boolean
  reachable: boolean
}) {
  const queue = snapshot?.dispatch_queue
  const stale = queueIsStale(queue, reachable)
  const waitingForRepository = queue?.repository_blocked ?? 0
  return (
    <Card className="panel dispatch-board" role="region" aria-labelledby="dispatch-title">
      <CardHeader className="panel-heading dispatch-board-header">
        <div>
          <h2 id="dispatch-title">Up next</h2>
          <p>Ranked by priority, then oldest issue first.</p>
        </div>
        {queue && <Badge variant="outline" className="queue-freshness" data-stale={stale}>
          <span aria-hidden="true" />
          {stale ? "Last known" : <time dateTime={queue.captured_at}>As of {time(queue.captured_at)}</time>}
        </Badge>}
      </CardHeader>
      {waitingForRepository > 0 && (
        <Alert className="mx-4 mb-3 w-auto">
          <GitBranch aria-hidden="true" />
          <AlertDescription>
            {number(waitingForRepository)} {waitingForRepository === 1 ? "issue needs" : "issues need"} labels that resolve to one configured repository.
          </AlertDescription>
        </Alert>
      )}
      <Table aria-label="Dispatch candidates" className="queue-table">
        <colgroup>
          <col className="queue-rank-column" />
          <col />
          <col className="queue-priority-column" />
          <col className="queue-state-column" />
        </colgroup>
        <TableHeader>
          <TableRow>
            <TableHead scope="col">Rank</TableHead>
            <TableHead scope="col">Issue</TableHead>
            <TableHead scope="col">Priority</TableHead>
            <TableHead scope="col">State</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {queue?.issues.map((issue, rank) => {
            const url = safeLink(issue.issue_url)
            const priority = issue.priority == null ? undefined : priorities[issue.priority]
            return (
              <TableRow key={issue.issue_id}>
                <TableCell className="queue-rank">{rank + 1}</TableCell>
                <TableCell className="queue-issue">
                  {url ? <a href={url} target="_blank" rel="noreferrer" className="queue-issue-link">
                    {issue.issue_identifier}<ArrowUpRight size={13} aria-hidden="true" />
                  </a> : <span className="queue-issue-id">{issue.issue_identifier}</span>}
                  {issue.issue_title && <div>{issue.issue_title}</div>}
                  {issue.repository && <small className="block text-xs text-muted-foreground">{issue.repository}</small>}
                </TableCell>
                <TableCell className="queue-priority">{priority ? (
                  <Badge variant="outline" data-priority={priority.toLowerCase()}>{priority}</Badge>
                ) : "—"}</TableCell>
                <TableCell className="queue-issue-state">{issue.state}</TableCell>
              </TableRow>
            )
          })}
          {!queue?.issues.length && (
            <TableRow className="queue-empty-row">
              <TableCell colSpan={4}>
                {loading ? <div className="queue-loading" role="status" aria-label="Loading dispatch queue">
                  <Skeleton className="h-7 w-full" /><Skeleton className="h-7 w-full" />
                </div> : <Empty className="empty-state queue-empty">
                  <EmptyHeader>
                    <EmptyMedia variant="icon">
                      {queue ? <ListOrdered className="size-5" aria-hidden="true" /> : <Radio className="size-5" aria-hidden="true" />}
                    </EmptyMedia>
                    <EmptyTitle>{queue ? stale ? "No candidates in the last sync" : "No eligible issues" : "Dispatch queue unavailable"}</EmptyTitle>
                    <EmptyDescription>{queue && !stale ? "Issues appear here when they match your workflow." : "Refresh the tracker to see which issues are eligible."}</EmptyDescription>
                  </EmptyHeader>
                  {!queue && snapshot?.health?.last_error && (
                    <EmptyContent className="queue-empty-status">{snapshot.health.last_error}</EmptyContent>
                  )}
                </Empty>}
              </TableCell>
            </TableRow>
          )}
        </TableBody>
      </Table>
      {queue && <div className="queue-footnote">
        <span>Retries have their own schedule. Dispatch also depends on available slots.</span>
        {queue.count > queue.issues.length && <span>Showing {number(queue.issues.length)} of {number(queue.count)}</span>}
      </div>}
    </Card>
  )
}
