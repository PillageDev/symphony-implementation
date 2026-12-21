import { Activity, ChevronRight, CircleAlert, History, Hourglass, Terminal } from "lucide-react"
import { useState, type ReactNode } from "react"

import type { IssueSummary, Snapshot } from "@/api"
import { age, duration, eventLabel, number, retryDelay, time } from "@/format"
import { ActivityList, Empty, Notice, StatusBadge, type SelectIssue } from "./operations"
import { Button } from "./ui/button"
import { Skeleton } from "./ui/skeleton"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "./ui/tabs"

function SessionIssue({ issue, onSelect }: { issue: IssueSummary; onSelect: SelectIssue }) {
  return <button type="button" className="session-issue-button" aria-haspopup="dialog"
    onClick={(event) => onSelect(issue.issue_identifier, event.currentTarget, issue.issue_title, issue.issue_url)}>
    <span className="mono">{issue.issue_identifier}</span> {issue.issue_title}
  </button>
}

export function AgentSessions({ snapshot, loading, now, onSelect, onOutput, heading, canRunOnce, onRunOnce }: {
  snapshot: Snapshot | null
  loading: boolean
  now: number
  onSelect: SelectIssue
  onOutput: (identifier: string, outputId: string, source: HTMLElement) => void
  heading: (action?: ReactNode) => ReactNode
  canRunOnce: boolean
  onRunOnce: (identifier: string) => void
}) {
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const running = snapshot?.running ?? []
  const retrying = snapshot?.retrying ?? []
  const completed = snapshot?.completed_sessions ?? []
  const failed = snapshot?.failed_sessions ?? []
  const outputIds = new Set(snapshot?.output_ids ?? [])
  const active = running.find((issue) => issue.issue_id === selectedId) ?? running[0]
  const events = active
    ? (snapshot?.recent_events ?? []).filter((event) => event.issue_identifier === active.issue_identifier && Date.parse(event.at) >= Date.parse(active.started_at))
    : []
  const latest = active?.last_event_at && active.last_event && !events.some((event) => event.at === active.last_event_at && event.event === active.last_event)
    ? { at: active.last_event_at, event: active.last_event, message: active.last_message }
    : undefined

  if (loading) return <>{heading()}<div className="panel loading-list" role="status" aria-label="Loading agent sessions"><Skeleton className="h-32" /></div></>
  if (!snapshot) return <>{heading()}<div className="panel"><Empty icon={Terminal} title="Sessions unavailable" detail="Sessions will appear when the service reconnects." /></div></>

  return (
    <Tabs defaultValue="running" className="agent-tabs">
      {heading(<TabsList aria-label="Session state">
        <TabsTrigger value="running">Running <span className="tone-mint">{number(running.length)}</span></TabsTrigger>
        <TabsTrigger value="retrying">Retry <span className="tone-amber">{number(retrying.length)}</span></TabsTrigger>
        <TabsTrigger value="failed">Failed <span className="text-destructive">{number(failed.length)}</span></TabsTrigger>
        <TabsTrigger value="completed">Completed <span>{number(snapshot.completed_sessions?.length)}</span></TabsTrigger>
      </TabsList>)}
      <TabsContent value="running">
        {active ? <div className="sessions-grid">
          <div className="panel session-list" role="group" aria-label="Running sessions">
            {running.map((issue) => (
              <button key={issue.issue_id} type="button" aria-pressed={active.issue_id === issue.issue_id}
                onClick={() => setSelectedId(issue.issue_id)}>
                <span className="session-list-top"><strong className="mono">{issue.issue_identifier}</strong>
                  <span className="mono tone-mint">{age(issue.started_at, now)}</span></span>
                <span>{issue.issue_title || issue.issue_identifier}</span>
                {issue.repository && <small className="mono">{issue.repository}</small>}
              </button>
            ))}
          </div>
          <section className="panel session-detail" aria-labelledby="active-session-title">
            <header className="panel-heading">
              <div>
                <h2 id="active-session-title">{active.issue_identifier} <span className="mono">{active.repository}</span></h2>
                <p>{active.issue_title}</p>
              </div>
              <div className="flex flex-wrap gap-2">
                {active.output_id && <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                  onClick={(event) => onOutput(active.issue_identifier, active.output_id!, event.currentTarget)}>
                  <Terminal aria-hidden="true" /> Live output
                </Button>}
                <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                  onClick={(event) => onSelect(active.issue_identifier, event.currentTarget, active.issue_title, active.issue_url)}>
                  Issue details <ChevronRight aria-hidden="true" />
                </Button>
              </div>
            </header>
            <div className="selection-reveal" key={active.issue_id}>
              <div className="session-facts">
                <StatusBadge tone={active.stopping ? "warning" : active.session_id ? "success" : "muted"}>
                  {active.stopping ? "Stopping" : active.session_id ? "Running" : "Starting"}
                </StatusBadge>
                <span><strong className="mono">{number(active.tokens.total_tokens)}</strong> tokens</span>
                <span><strong className="mono">{number(active.turn_count)}</strong> turns</span>
                {active.model && <span className="mono">{active.model}</span>}
              </div>
              <div className="session-events">
                {events.length || latest ? <ActivityList events={latest ? [latest, ...events] : events} />
                  : <Empty icon={Activity} title={eventLabel(active.last_event)} detail="Updates for this session will appear here." />}
              </div>
            </div>
          </section>
        </div> : <div className="panel"><Empty icon={Terminal} title="No agents running" detail="Sessions appear when Symphony dispatches an issue." /></div>}
      </TabsContent>
      <TabsContent value="retrying" className="panel">
        {retrying.length > 0 ? <Table aria-label="Retry queue" className="ops-table">
          <TableHeader><TableRow>
            <TableHead scope="col">Issue</TableHead><TableHead scope="col">Next retry</TableHead>
            <TableHead scope="col">Attempt</TableHead><TableHead scope="col">Reason</TableHead>
            <TableHead scope="col" className="text-right">Action</TableHead>
          </TableRow></TableHeader>
          <TableBody>{retrying.map((issue) => {
            const failure = issue.error && !issue.delivery ? failed.find((log) => log.issue_identifier === issue.issue_identifier) : undefined
            return <TableRow key={issue.issue_id}>
              <TableCell><SessionIssue issue={issue} onSelect={onSelect} /></TableCell>
              <TableCell className="mono tone-amber">{issue.held ? "On hold" : issue.expedited ? "Queued" : retryDelay(issue.due_at, now)}</TableCell>
              <TableCell className="mono">{number(issue.attempt)}</TableCell>
              <TableCell className="reason">{issue.held ? "Issue run limit reached" : issue.error || (issue.delivery ? "Pull request delivery queued" : "Continuation")}</TableCell>
              <TableCell className="text-right"><div className="flex flex-wrap justify-end gap-2">{issue.held && <Button type="button" variant="secondary" size="sm" disabled={!canRunOnce}
                aria-label={`Run ${issue.issue_identifier} once`} onClick={() => onRunOnce(issue.issue_identifier)}>Run once</Button>}
                {failure && <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                aria-label={`View latest failure log for ${issue.issue_identifier}`}
                onClick={(event) => onSelect(issue.issue_identifier, event.currentTarget, issue.issue_title, issue.issue_url, failure.id)}>
                View log <ChevronRight aria-hidden="true" />
              </Button>}</div></TableCell>
            </TableRow>
          })}</TableBody>
        </Table> : <Empty icon={Hourglass} title="The retry queue is clear" detail="Sessions waiting to resume will appear here." />}
      </TabsContent>
      <TabsContent value="failed" className="panel">
        {snapshot.failure_log_storage_error && <div className="p-4"><Notice>{snapshot.failure_log_storage_error}</Notice></div>}
        {failed.length > 0 ? <Table aria-label="Failed sessions" className="ops-table">
          <TableHeader><TableRow>
            <TableHead scope="col">Issue</TableHead><TableHead scope="col">Attempt</TableHead>
            <TableHead scope="col">Failure</TableHead><TableHead scope="col">Ended</TableHead>
            <TableHead scope="col" className="text-right">Action</TableHead>
          </TableRow></TableHeader>
          <TableBody>{failed.map((failure) => <TableRow key={failure.id}>
            <TableCell className="mono">{failure.issue_identifier}</TableCell>
            <TableCell className="mono">{number(failure.attempt)}</TableCell>
            <TableCell className="reason">
              <span className="block">{failure.reason}</span>
              <span className="block text-xs text-muted-foreground">{failure.stage}</span>
            </TableCell>
            <TableCell className="mono"><time dateTime={failure.ended_at} title={new Date(failure.ended_at).toLocaleString()}>{time(failure.ended_at)}</time></TableCell>
            <TableCell className="text-right">
              <div className="flex flex-wrap justify-end gap-2">
                {failure.output_id && outputIds.has(failure.output_id) && <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                  aria-label={`View output for ${failure.issue_identifier}, attempt ${failure.attempt}`}
                  onClick={(event) => onOutput(failure.issue_identifier, failure.output_id!, event.currentTarget)}>
                  Output
                </Button>}
                <Button type="button" variant="secondary" size="sm" aria-haspopup="dialog"
                  aria-label={`View failure log for ${failure.issue_identifier}, attempt ${failure.attempt}`}
                  onClick={(event) => onSelect(failure.issue_identifier, event.currentTarget, undefined, undefined, failure.id)}>
                  View log <ChevronRight aria-hidden="true" />
                </Button>
              </div>
            </TableCell>
          </TableRow>)}</TableBody>
        </Table> : <Empty icon={CircleAlert} title="No failed attempts recorded" detail="Failed starts and ended sessions with errors will appear here." />}
      </TabsContent>
      <TabsContent value="completed" className="panel">
        {completed.length > 0 ? <Table aria-label="Completed sessions" className="ops-table">
          <TableHeader><TableRow>
            <TableHead scope="col">Issue</TableHead><TableHead scope="col">Outcome</TableHead><TableHead scope="col">Ended</TableHead>
            <TableHead scope="col">Duration</TableHead><TableHead scope="col" className="text-right">Tokens</TableHead>
            <TableHead scope="col" className="text-right">Action</TableHead>
          </TableRow></TableHeader>
          <TableBody>{completed.map((issue) => <TableRow key={`${issue.issue_id}-${issue.session_id}-${issue.ended_at}`}>
            <TableCell><SessionIssue issue={issue} onSelect={onSelect} /></TableCell>
            <TableCell>{issue.outcome}</TableCell>
            <TableCell className="mono"><time dateTime={issue.ended_at} title={new Date(issue.ended_at).toLocaleString()}>{time(issue.ended_at)}</time></TableCell>
            <TableCell className="mono">{duration(issue.seconds_running)}</TableCell>
            <TableCell className="mono text-right">{number(issue.tokens.total_tokens)}</TableCell>
            <TableCell className="text-right">{issue.output_id && outputIds.has(issue.output_id) && <Button
              type="button" variant="secondary" size="sm" aria-haspopup="dialog" aria-label={`View output for ${issue.issue_identifier}`}
              onClick={(event) => onOutput(issue.issue_identifier, issue.output_id!, event.currentTarget)}>
              Output
            </Button>}</TableCell>
          </TableRow>)}</TableBody>
        </Table> : <Empty icon={History} title="No completed sessions" detail="Sessions that end during this service run will appear here." />}
      </TabsContent>
    </Tabs>
  )
}
