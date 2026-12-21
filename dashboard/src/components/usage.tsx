import { ArrowUpRight, ChartNoAxesCombined, Terminal } from "lucide-react"
import { useState, type ReactNode } from "react"

import type { Snapshot, UsageHistory } from "@/api"
import { number } from "@/format"
import { Empty, LimitBar, RateLimits, type SelectIssue } from "./operations"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table"

const chartClock = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" })
const ranges = [1, 6, 24] as const
type Hours = typeof ranges[number]

function TokenChart({ history, generatedAt, hours }: {
  history: UsageHistory
  generatedAt: string
  hours: Hours
}) {
  const step = history.bucket_seconds
  const newest = Math.floor(Date.parse(generatedAt) / 1000 / step) * step
  const earliest = newest - hours * 3600 + step
  const availableSince = Math.floor(Date.parse(history.started_at) / 1000 / step) * step
  const reported = new Map(history.points.map((point) => [point.start, point.tokens]))
  const points = Array.from({ length: hours * 3600 / step }, (_, index) => {
    const start = earliest + index * step
    return { start, input: reported.get(start)?.input_tokens ?? 0, output: reported.get(start)?.output_tokens ?? 0 }
  })
  const shown = points.filter((point) => point.start >= availableSince)
  if (!shown.some((point) => point.input > 0 || point.output > 0)) {
    return <Empty icon={ChartNoAxesCombined} title="No token activity in this range" detail="The chart updates when Codex reports input and output tokens." />
  }
  const max = Math.max(...shown.map((point) => Math.max(point.input, point.output)))
  const magnitude = 10 ** Math.floor(Math.log10(max / 4))
  const interval = Math.max(1, Math.ceil(max / 4 / magnitude) * magnitude)
  const ceiling = interval * 4
  const ticks = [0, 0.25, 0.5, 0.75, 1]
  const x = (start: number) => (start - earliest + step / 2) / (hours * 3600) * 1000
  const line = (key: "input" | "output") => shown.map((point) =>
    `${x(point.start)},${150 - point[key] / ceiling * 146}`).join(" ")
  const input = line("input")
  const output = line("output")
  const base = `${x(shown[shown.length - 1].start)},150 ${x(shown[0].start)},150`
  const inputTotal = shown.reduce((sum, point) => sum + point.input, 0)
  const outputTotal = shown.reduce((sum, point) => sum + point.output, 0)

  return <div className="chart" role="img" aria-label={`Last ${hours} ${hours === 1 ? "hour" : "hours"}, ${number(inputTotal)} input tokens and ${number(outputTotal)} output tokens, in ${step / 60}-minute buckets`}>
    <div className="chart-y mono" aria-hidden="true">
      {[...ticks].reverse().map((tick) => <span key={tick}>{number(ceiling * tick, true)}</span>)}
    </div>
    <div className="chart-plot" aria-hidden="true">
      <svg viewBox="0 0 1000 150" preserveAspectRatio="none">
        <defs>
          <linearGradient id="input-fill" x2="0" y2="1"><stop stopColor="var(--mint)" stopOpacity=".27" /><stop offset="1" stopColor="var(--mint)" stopOpacity="0" /></linearGradient>
          <linearGradient id="output-fill" x2="0" y2="1"><stop stopColor="var(--blue)" stopOpacity=".24" /><stop offset="1" stopColor="var(--blue)" stopOpacity="0" /></linearGradient>
        </defs>
        {ticks.map((tick) => <line key={tick} x1="0" x2="1000" y1={150 - tick * 146} y2={150 - tick * 146} stroke="var(--border)" vectorEffect="non-scaling-stroke" />)}
        <polygon points={`${input} ${base}`} fill="url(#input-fill)" />
        <polygon points={`${output} ${base}`} fill="url(#output-fill)" />
        <polyline points={input} fill="none" stroke="var(--mint)" strokeWidth="2" vectorEffect="non-scaling-stroke" />
        <polyline points={output} fill="none" stroke="var(--blue)" strokeWidth="2" vectorEffect="non-scaling-stroke" />
        {shown.length === 1 && (["input", "output"] as const).map((key) =>
          <line key={key} x1={x(shown[0].start) - 4} x2={x(shown[0].start) + 4}
            y1={150 - shown[0][key] / ceiling * 146} y2={150 - shown[0][key] / ceiling * 146}
            stroke={key === "input" ? "var(--mint)" : "var(--blue)"} strokeWidth="4" strokeLinecap="round" vectorEffect="non-scaling-stroke" />)}
      </svg>
      <div className="chart-x mono">{ticks.map((tick) => <span key={tick}>{chartClock.format((earliest + tick * (newest - earliest)) * 1000)}</span>)}</div>
    </div>
  </div>
}

export function Usage({ snapshot, onSelect, heading }: {
  snapshot: Snapshot | null
  onSelect: SelectIssue
  heading: (action: ReactNode) => ReactNode
}) {
  const [hours, setHours] = useState<Hours>(24)
  const limits = snapshot?.limits
  return <>
    {heading(<div className="segmented" role="group" aria-label="Token history range">
      {ranges.map((range) => <button key={range} type="button" aria-pressed={hours === range} onClick={() => setHours(range)}>{range}h</button>)}
    </div>)}
    <div className="usage-stack">
      <section className="panel usage-history" aria-labelledby="usage-history-title">
        <header className="panel-heading">
          <div>
            <h2 id="usage-history-title">Token usage</h2>
            <p className="usage-total"><strong>{number(limits?.daily_tokens)}</strong>
              <span>{limits?.max_daily_tokens != null && ` / ${number(limits.max_daily_tokens)}`} tokens today (UTC)</span>
            </p>
          </div>
          <div className="chart-legend"><span className="tone-mint">Input</span><span className="tone-blue">Output</span></div>
        </header>
        {snapshot?.usage_history ? <>
          <TokenChart key={hours} history={snapshot.usage_history} generatedAt={snapshot.generated_at} hours={hours} />
          <p className="chart-caption">Collected since service startup · {snapshot.usage_history.bucket_seconds / 60}-minute buckets</p>
        </> : <Empty icon={ChartNoAxesCombined} title="Token history unavailable" detail="Token activity appears here when the service provides history." />}
      </section>
      <div className="usage-budgets">
        <section className="panel usage-card" aria-labelledby="token-budgets">
          <div className="usage-budget-heading">
            <h2 id="token-budgets">Token budgets</h2>
            {snapshot?.run_settings && <a href="#settings"
              className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
              Edit limits <ArrowUpRight size={13} aria-hidden="true" />
            </a>}
          </div>
          <dl>
            <LimitBar label="Daily UTC cap" value={limits?.daily_tokens} limit={limits?.max_daily_tokens} />
            <LimitBar label="Service total" value={snapshot?.codex_totals.total_tokens} limit={limits?.max_total_tokens} />
            <div className="limit-row"><div><dt>Per-issue run cap</dt><dd>{limits && limits.max_tokens_per_run == null ? "No cap configured" : number(limits?.max_tokens_per_run)}</dd></div></div>
          </dl>
        </section>
        <section className="panel usage-card" aria-labelledby="provider-limits">
          <h2 id="provider-limits">Codex rate limits</h2>
          <RateLimits payload={snapshot?.rate_limits} />
        </section>
      </div>
      <section className="panel" aria-labelledby="session-usage-title">
        <header className="panel-heading flex-wrap justify-between">
          <h2 id="session-usage-title">Per-session usage</h2>
          <span className="text-xs text-muted-foreground">Active runs</span>
        </header>
        {snapshot?.running.length ? <Table className="ops-table session-usage-table" aria-label="Token usage for active sessions">
          <TableHeader><TableRow><TableHead scope="col">Session</TableHead><TableHead scope="col">Model</TableHead>
            <TableHead scope="col" className="text-right">Input</TableHead><TableHead scope="col" className="text-right">Output</TableHead>
            <TableHead scope="col" className="text-right">Total</TableHead></TableRow></TableHeader>
          <TableBody>{snapshot.running.map((issue) => <TableRow key={issue.issue_id}>
            <TableCell><button type="button" className="session-issue-button" aria-haspopup="dialog"
              onClick={(event) => onSelect(issue.issue_identifier, event.currentTarget, issue.issue_title, issue.issue_url)}>
              <span className="mono">{issue.issue_identifier}</span> {issue.issue_title}
            </button></TableCell>
            <TableCell className="mono text-muted-foreground">{issue.model ?? "Codex default"}</TableCell>
            <TableCell className="mono tone-mint text-right">{number(issue.tokens.input_tokens)}</TableCell>
            <TableCell className="mono tone-blue text-right">{number(issue.tokens.output_tokens)}</TableCell>
            <TableCell className="mono text-right">{number(issue.tokens.total_tokens)}</TableCell>
          </TableRow>)}</TableBody>
        </Table> : <Empty icon={Terminal} title={snapshot ? "No active sessions" : "Session usage unavailable"} detail="Token counts appear here for running agents." />}
      </section>
    </div>
  </>
}
