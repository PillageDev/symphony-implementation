import { ChevronRight, FolderOpen, Terminal } from "lucide-react"
import { safeLink, useResource } from "@/api"
import type { IssueDetails, SessionFailure, Snapshot } from "@/api"
import { age, eventLabel, number, retryDelay, time } from "@/format"
import { ActivityList, Notice, StatusBadge, TrackerLink } from "./operations"
import { SessionOutput } from "./session-output"
import { Disclosure } from "./ui/collapsible"
import { ScrollArea } from "./ui/scroll-area"
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "./ui/sheet"
import { Skeleton } from "./ui/skeleton"

export interface IssueSelection {
  identifier: string
  title?: string
  url?: string | null
  failureId?: string
  outputId?: string
}

export function IssuePanel({ selection, now, snapshot, onClose, restoreFocus }: {
  selection: IssueSelection | null
  now: number
  snapshot: Snapshot | null
  onClose: () => void
  restoreFocus: () => void
}) {
  const outputId = selection?.outputId
  const resource = useResource<IssueDetails>(selection && !selection.failureId && !outputId ? encodeURIComponent(selection.identifier) : null)
  const details = resource.data
  const failureId = outputId ? undefined : selection?.failureId ?? details?.latest_failure_id
  const failure = useResource<SessionFailure>(failureId ? `session-failures/${encodeURIComponent(failureId)}` : null)
  const url = safeLink(details?.issue_url || selection?.url || details?.running?.issue_url || details?.retry?.issue_url)
  const headline = outputId ? "Codex output" : selection?.failureId ? "Session failure log" : details?.issue_title || selection?.title || details?.running?.issue_title || details?.retry?.issue_title || "Issue details"
  const running = details?.running
  const retry = details?.retry
  const trackerState = details?.tracked?.state ?? running?.state
  const outputRun = outputId ? snapshot?.running.find((run) => run.output_id === outputId) : undefined
  const outputTokens = outputRun?.tokens ?? (outputId ? snapshot?.completed_sessions?.find((run) => run.output_id === outputId)?.tokens : undefined)

  return (
    <Sheet open={selection !== null} onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent className={outputId ? "detail-sheet codex-output-sheet" : "detail-sheet"} onCloseAutoFocus={(event) => {
        event.preventDefault()
        restoreFocus()
      }}>
        <SheetHeader className="detail-header">
          <div className="detail-id">{selection?.identifier}</div>
          <SheetTitle>{headline}</SheetTitle>
          <SheetDescription>{outputId ? "Messages and tool output from this run." : selection?.failureId ? "Diagnostics for the failed attempt." : "Session and workspace activity for this issue."}</SheetDescription>
        </SheetHeader>
        {outputId ? <SessionOutput key={outputId} outputId={outputId} live={Boolean(outputRun)} tokens={outputTokens} />
          : <ScrollArea className="detail-scroll" viewportProps={{ tabIndex: 0, role: "region", "aria-label": "Issue details" }}>
          <div className="detail-content">
            {url && <TrackerLink url={url} />}
            {(selection?.failureId ? failure.status === "loading" : resource.status === "loading") && (
              <div className="loading-list" role="status" aria-label="Loading issue details">
                <Skeleton className="h-10 w-full" /><Skeleton className="h-10 w-full" /><Skeleton className="h-10 w-full" />
              </div>
            )}
            {resource.error && <Notice>{resource.error.message}</Notice>}
            {failure.error && <Notice>{failure.error.message}</Notice>}
            {failure.data && <FailureDetails log={failure.data} previous={!selection?.failureId} />}
            {failureId && failure.status === "loading" && !selection?.failureId
              && <Skeleton className="h-20 w-full" aria-label="Loading the latest session failure log" />}
            {details && (
              <>
                <section aria-labelledby="issue-session" className="detail-section">
                  <div className="detail-heading">
                    <h3 id="issue-session">Session</h3>
                    <StatusBadge tone={running ? "success" : retry ? "warning" : "muted"}>{eventLabel(details.status)}</StatusBadge>
                  </div>
                  <dl className="detail-properties">
                    {details.issue_id && <div><dt>Tracker issue ID</dt><dd>{details.issue_id}</dd></div>}
                    {details.repository && <div><dt>Repository</dt><dd>
                      <a className="underline underline-offset-2" href={`https://github.com/${details.repository.split("/").map(encodeURIComponent).join("/")}`} target="_blank" rel="noreferrer">{details.repository}</a>
                    </dd></div>}
                    {trackerState && <div><dt>Tracker state</dt><dd>{trackerState}</dd></div>}
                    {running && <>
                      <div><dt>Session ID</dt><dd>{running.session_id || "Starting"}</dd></div>
                      <div><dt>Turns</dt><dd>{number(running.turn_count)}</dd></div>
                      <div><dt>Elapsed</dt><dd>{age(running.started_at, now)}</dd></div>
                      <div><dt>Last event</dt><dd>{eventLabel(running.last_event)}</dd></div>
                      <div><dt>Last update</dt><dd>{time(running.last_event_at)}</dd></div>
                      {running.last_message && <div><dt>Agent message</dt><dd>{running.last_message}</dd></div>}
                      <div><dt>Tokens</dt><dd>{number(running.tokens.total_tokens)} ({number(running.tokens.input_tokens)} in, {number(running.tokens.output_tokens)} out)</dd></div>
                    </>}
                    {retry && <>
                      <div><dt>Attempt</dt><dd>{number(retry.attempt)}</dd></div>
                      <div><dt>Next retry</dt><dd>{retry.held ? "On hold · issue run limit reached" : retry.expedited ? "Queued" : `${retryDelay(retry.due_at, now)} (${time(retry.due_at)})`}</dd></div>
                      {retry.delivery
                        ? <div><dt>Delivery status</dt><dd>{retry.error || "Pull request delivery queued"}</dd></div>
                        : retry.error && !failure.data && <div><dt>Retry reason</dt><dd>{retry.error}</dd></div>}
                    </>}
                    {details.attempts?.restart_count != null && <div><dt>Restarts</dt><dd>{number(details.attempts.restart_count)}</dd></div>}
                  </dl>
                </section>
                {details.last_error && !retry?.error && !failure.data && <Notice>{details.last_error}</Notice>}
                {details.workspace?.path && <section className="detail-section">
                  <h3><FolderOpen size={16} aria-hidden="true" /> Workspace</h3>
                  <code className="path-value">{details.workspace.path}</code>
                </section>}
                <section className="detail-section">
                  {failure.data ? <Disclosure trigger={
                    <button type="button" className="flex min-h-9 items-center gap-2 text-sm font-medium">
                      <ChevronRight className="disclosure-caret" size={15} aria-hidden="true" /> Recent events
                    </button>
                  }>
                    {details.recent_events?.length ? <ActivityList events={details.recent_events} />
                      : <p className="usage-empty">No recent events for this issue.</p>}
                  </Disclosure> : <>
                    <h3>Recent events</h3>
                    {details.recent_events?.length ? <ActivityList events={details.recent_events} />
                      : <p className="usage-empty">No recent events for this issue.</p>}
                  </>}
                </section>
              </>
            )}
          </div>
        </ScrollArea>}
      </SheetContent>
    </Sheet>
  )
}

function FailureDetails({ log, previous }: { log: SessionFailure; previous: boolean }) {
  return (
    <section className="detail-section failure-details" aria-label={previous ? "Latest failure log" : "Failure log"}>
      <h3><Terminal size={16} aria-hidden="true" />{previous ? "Latest failure log" : "Failed attempt"} {number(log.attempt)}</h3>
      <p className="mt-2 text-sm font-medium text-destructive">{log.reason}</p>
      <dl className="detail-properties mt-3">
        <div><dt>Stage</dt><dd>{log.stage}</dd></div>
        <div><dt>Started</dt><dd><time dateTime={log.started_at}>{new Date(log.started_at).toLocaleString()}</time></dd></div>
        <div><dt>Ended</dt><dd><time dateTime={log.ended_at}>{new Date(log.ended_at).toLocaleString()}</time></dd></div>
        <div><dt>Session ID</dt><dd>{log.session_id ?? "No session ID was assigned"}</dd></div>
      </dl>
      {log.entries.length > 0 && <ol className="failure-entries mono mt-3 rounded-md border bg-background px-3 py-2 text-xs" aria-label="Diagnostic events">
        {log.entries.map((entry, index) => <li key={index} className="flex items-start gap-3 py-1">
          <time className="shrink-0 text-muted-foreground" dateTime={entry.at}>{time(entry.at)}</time>
          <span className="min-w-0 break-words">{entry.message}</span>
        </li>)}
      </ol>}
    </section>
  )
}
