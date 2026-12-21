import { FolderOpen, Terminal } from "lucide-react"
import { safeLink, useResource } from "@/api"
import type { IssueDetails } from "@/api"
import { age, eventLabel, number, retryDelay, time } from "@/format"
import { ActivityList, Notice, StatusBadge, TrackerLink } from "./operations"
import { ScrollArea } from "./ui/scroll-area"
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "./ui/sheet"
import { Skeleton } from "./ui/skeleton"

export interface IssueSelection {
  identifier: string
  title?: string
  url?: string | null
}

export function IssuePanel({ selection, now, onClose, restoreFocus }: {
  selection: IssueSelection | null
  now: number
  onClose: () => void
  restoreFocus: () => void
}) {
  const resource = useResource<IssueDetails>(selection ? encodeURIComponent(selection.identifier) : null)
  const details = resource.data
  const url = safeLink(details?.issue_url || selection?.url || details?.running?.issue_url || details?.retry?.issue_url)
  const headline = details?.issue_title || selection?.title || details?.running?.issue_title || details?.retry?.issue_title || "Issue details"
  const running = details?.running
  const retry = details?.retry
  const trackerState = details?.tracked?.state ?? running?.state

  return (
    <Sheet open={selection !== null} onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent className="detail-sheet" onCloseAutoFocus={(event) => {
        event.preventDefault()
        restoreFocus()
      }}>
        <SheetHeader className="detail-header">
          <div className="detail-id">{selection?.identifier}</div>
          <SheetTitle>{headline}</SheetTitle>
          <SheetDescription>Session and workspace activity for this issue.</SheetDescription>
        </SheetHeader>
        <ScrollArea className="detail-scroll" viewportProps={{ tabIndex: 0, role: "region", "aria-label": "Issue details" }}>
          <div className="detail-content">
            {url && <TrackerLink url={url} />}
            {resource.status === "loading" && (
              <div className="loading-list" role="status" aria-label="Loading issue details">
                <Skeleton className="h-10 w-full" /><Skeleton className="h-10 w-full" /><Skeleton className="h-10 w-full" />
              </div>
            )}
            {resource.error && <Notice>{resource.error.message}</Notice>}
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
                      <div><dt>Next retry</dt><dd>{retryDelay(retry.due_at, now)} ({time(retry.due_at)})</dd></div>
                      {retry.error && <div><dt>Retry reason</dt><dd>{retry.error}</dd></div>}
                    </>}
                    {details.attempts?.restart_count != null && <div><dt>Restarts</dt><dd>{number(details.attempts.restart_count)}</dd></div>}
                  </dl>
                </section>
                {details.last_error && <Notice>{details.last_error}</Notice>}
                {details.workspace?.path && <section className="detail-section">
                  <h3><FolderOpen size={16} aria-hidden="true" /> Workspace</h3>
                  <code className="path-value">{details.workspace.path}</code>
                </section>}
                {!!details.logs?.codex_session_logs?.length && <section className="detail-section">
                  <h3><Terminal size={16} aria-hidden="true" /> Session logs</h3>
                  <ul className="session-logs">
                    {details.logs.codex_session_logs.map((log, index) => {
                      const logUrl = safeLink(log.url)
                      return <li key={`${log.label}-${index}`}>{logUrl
                        ? <a href={logUrl} target="_blank" rel="noreferrer">{log.label}</a>
                        : <code>{log.path || log.label}</code>}</li>
                    })}
                  </ul>
                </section>}
                <section className="detail-section">
                  <h3>Recent events</h3>
                  {details.recent_events?.length ? <ActivityList events={details.recent_events} /> : <p className="usage-empty">No recent events for this issue.</p>}
                </section>
              </>
            )}
          </div>
        </ScrollArea>
      </SheetContent>
    </Sheet>
  )
}
