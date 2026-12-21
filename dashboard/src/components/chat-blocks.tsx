import {
  ArrowRight, CheckCircle2, ChevronRight, Circle, Code, FileText, GitCommitHorizontal,
  GitPullRequest, LoaderCircle, Monitor, Terminal, XCircle,
} from "lucide-react"
import { createContext, useContext, useId } from "react"

import { safeLink } from "@/api"
import { number } from "@/format"
import type { SelectIssue } from "./operations"
import { Disclosure } from "./ui/collapsible"

export type Source = { label: string; url: string }
type Tone = "success" | "warning" | "error" | "info" | "muted"
type Issue = { id: string; label: string; detail?: string | null; tone?: Tone | null }
type LineCount = { added?: number | null; removed?: number | null }
type StepState = "complete" | "running" | "pending" | "failed"

export type ChatBlock =
  | { kind: "issue"; issue: Issue }
  | { kind: "issue_list"; title?: string | null; issues: Issue[] }
  | { kind: "metrics"; items: { label: string; value: string; tone?: Tone | null }[] }
  | { kind: "table"; columns: string[]; rows: string[][] }
  | { kind: "bars"; items: { label: string; value: number; detail?: string | null }[] }
  | { kind: "chart"; label: string; points: { label: string; value: number }[] }
  | { kind: "timeline"; items: { label: string; time: string; tone?: Tone | null }[] }
  | { kind: "graph"; chains: string[][] }
  | ({ kind: "pull_request"; id: string; title: string; branch?: string | null; checks?: string | null } & LineCount)
  | { kind: "error"; label: string; count?: number | null; time?: string | null; detail?: string | null }
  | { kind: "progress"; label: string; completed: number; total: number }
  | { kind: "files"; items: ({ path: string } & LineCount)[] }
  | { kind: "steps"; items: { label: string; state: StepState; detail?: string | null }[] }
  | { kind: "code"; mode: "log" | "diff" | "code"; text: string }

export const ChatReferences = createContext<{
  sources: Source[]
  issues?: ReadonlySet<string>
  onIssue?: SelectIssue
}>({ sources: [] })

const icons = { issue: Circle, pr: GitPullRequest, commit: GitCommitHorizontal, agent: Monitor, file: FileText }
type ReferenceKind = keyof typeof icons

function Reference({ kind, value, tone }: { kind: ReferenceKind; value: string; tone?: Tone | null }) {
  const { sources, issues, onIssue } = useContext(ChatReferences)
  const Icon = icons[kind]
  const url = safeLink(sources.find((source) => source.label === value)?.url)
  const className = "chat-reference mono"
  const color = tone ?? (kind === "pr" ? "success" : kind === "agent" ? "info" : "muted")
  const content = <><Icon size={12} aria-hidden="true" />{value}</>

  if (url) return <a className={className} data-tone={color} href={url} target="_blank" rel="noreferrer">{content}</a>
  if (kind === "issue" && issues?.has(value) && onIssue) return <button type="button" className={className} data-tone={color}
    aria-haspopup="dialog" onClick={(event) => onIssue(value, event.currentTarget)}>{content}</button>
  return <span className={className} data-tone={color}>{content}</span>
}

export function ChatInline({ text }: { text: string }) {
  const chunks = text.split(/(\[\[(?:issue|pr|commit|agent|file):[^\]\r\n]{1,160}\]\])/g)
  return <>{chunks.map((chunk, index) => {
    const ref = /^\[\[(issue|pr|commit|agent|file):(.+)\]\]$/.exec(chunk)
    return ref ? <Reference key={index} kind={ref[1] as ReferenceKind} value={ref[2]} /> : chunk
  })}</>
}

function IssueRow({ issue }: { issue: Issue }) {
  return <div className="chat-block-row chat-issue-row">
    <Reference kind="issue" value={issue.id} tone={issue.tone} />
    <span><ChatInline text={issue.label} /></span>
    {issue.detail && <span className="chat-detail mono" data-tone={issue.tone}>{issue.detail}</span>}
  </div>
}

function LineChanges({ added, removed }: LineCount) {
  if (added == null && removed == null) return null
  return <span className="chat-line-count mono">
    {added != null && <span data-tone="success" aria-label={`${added} lines added`}>+{number(added)}</span>}
    {removed != null && <span data-tone="error" aria-label={`${removed} lines removed`}>−{number(removed)}</span>}
  </span>
}

function MiniChart({ label, points }: Extract<ChatBlock, { kind: "chart" }>) {
  const gradient = useId()
  const min = Math.min(0, ...points.map(({ value }) => value))
  const max = Math.max(...points.map(({ value }) => value))
  const span = max - min || 1
  const xy = points.map(({ value }, index) => [index * 400 / (points.length - 1), 90 - (value - min) / span * 82])
  const coordinates = xy.map(([x, y]) => `${x},${y}`).join(" ")
  const labels = new Set([0, Math.floor((points.length - 1) / 2), points.length - 1])
  return <div className="chat-block chat-chart">
    <div className="chat-block-row"><strong>{label}</strong><span className="mono" data-tone="success">Peak {number(max)}</span></div>
    <svg viewBox="0 0 400 90" role="img" aria-label={`${label}, ${points.length} measurements; peak ${number(max)}`} preserveAspectRatio="none">
      <defs><linearGradient id={gradient} x2="0" y2="1">
        <stop stopColor="var(--mint)" stopOpacity=".28" /><stop offset="1" stopColor="var(--mint)" stopOpacity="0" />
      </linearGradient></defs>
      <polygon points={`0,90 ${coordinates} 400,90`} fill={`url(#${gradient})`} />
      <polyline points={coordinates} stroke="var(--mint)" strokeWidth="2" vectorEffect="non-scaling-stroke" fill="none" />
    </svg>
    <div className="chat-chart-axis mono" aria-hidden="true">
      {points.filter((_, index) => labels.has(index)).map(({ label: tick }, index) => <span key={index}>{tick}</span>)}
    </div>
    <Disclosure className="chat-chart-data" trigger={
      <button type="button" className="chat-chart-toggle">
        <ChevronRight className="disclosure-caret" size={13} aria-hidden="true" /> Chart data
      </button>
    }>
      <table><tbody>{points.map(({ label: point, value }, index) =>
        <tr key={index}><th scope="row">{point}</th><td className="mono">{number(value)}</td></tr>)}</tbody></table>
    </Disclosure>
  </div>
}

const stepIcons = { complete: CheckCircle2, running: LoaderCircle, pending: Circle, failed: XCircle }
const stepTones: Record<StepState, Tone> = { complete: "success", running: "info", pending: "muted", failed: "error" }

export function ChatBlockView({ block }: { block: ChatBlock }) {
  switch (block.kind) {
    case "issue":
      return <div className="chat-block"><IssueRow issue={block.issue} /></div>
    case "issue_list":
      return <div className="chat-block">
        {block.title && <h3 className="chat-block-title">{block.title}</h3>}
        {block.issues.map((issue, index) => <IssueRow key={index} issue={issue} />)}
      </div>
    case "metrics":
      return <dl className="chat-metrics">
        {block.items.map(({ label, value, tone }, index) => <div className="chat-block chat-metric" key={index}>
          <dt>{label}</dt><dd data-tone={tone}>{value}</dd>
        </div>)}
      </dl>
    case "table":
      return <div className="chat-block chat-block-table" tabIndex={0} role="region" aria-label="Comparison table">
        <table>
          <thead><tr>{block.columns.map((label, index) => <th key={index} scope="col">{label}</th>)}</tr></thead>
          <tbody>{block.rows.map((row, index) => <tr key={index}>
            {row.map((cell, column) => column === 0
              ? <th key={column} scope="row"><ChatInline text={cell} /></th>
              : <td key={column}><ChatInline text={cell} /></td>)}
          </tr>)}</tbody>
        </table>
      </div>
    case "bars":
      return <div className="chat-block chat-bars">
        {block.items.map(({ label, value, detail }, index) => <div key={index}>
          <div className="chat-block-row"><span>{label}</span><span className="mono">{detail ?? `${number(value)}%`}</span></div>
          <progress max={100} value={value} aria-label={label} />
        </div>)}
      </div>
    case "chart":
      return <MiniChart {...block} />
    case "timeline":
      return <ol className="chat-block chat-timeline">
        {block.items.map(({ label, time, tone }, index) => <li key={index} className="chat-block-row">
          <span className="chat-dot" data-tone={tone} />
          <span><ChatInline text={label} /></span><span className="chat-detail mono">{time}</span>
        </li>)}
      </ol>
    case "graph":
      return <div className="chat-block chat-graph" aria-label="Dependency paths">
        {block.chains.map((chain, index) => <ol key={index} className="chat-chain" aria-label={chain.join(" blocks ")}>
          {chain.map((node, order) => <li key={order}>
            {order > 0 && <ArrowRight size={15} aria-hidden="true" />}
            <Reference kind="issue" value={node} />
          </li>)}
        </ol>)}
      </div>
    case "pull_request":
      return <div className="chat-block chat-pr">
        <div className="chat-block-row"><Reference kind="pr" value={block.id} /><span>{block.title}</span>
          {block.checks && <span className="chat-detail mono" data-tone="success">{block.checks}</span>}
        </div>
        {(block.branch || block.added != null || block.removed != null) && <div className="chat-block-row">
          <span className="chat-detail mono">{block.branch}</span><LineChanges {...block} />
        </div>}
      </div>
    case "error":
      return <div className="chat-block chat-error-block">
        <div className="chat-block-row"><span className="chat-dot" data-tone="error" /><span>{block.label}</span>
          <span className="chat-detail mono" data-tone="error">{[block.count && `${block.count}×`, block.time].filter(Boolean).join(" · ")}</span>
        </div>
        {block.detail && <pre>{block.detail}</pre>}
      </div>
    case "progress":
      return <div className="chat-block chat-progress">
        <div className="chat-block-row"><span>{block.label}</span>
          <span className="mono" data-tone="success">{block.completed} / {block.total} · {Math.round(block.completed / block.total * 100)}%</span>
        </div>
        {block.total <= 12
          ? <div className="chat-segments" role="progressbar" aria-label={block.label} aria-valuenow={block.completed} aria-valuemax={block.total}>
            {Array.from({ length: block.total }, (_, index) => <span key={index} data-completed={index < block.completed} />)}
          </div>
          : <progress max={block.total} value={block.completed} aria-label={block.label} />}
      </div>
    case "files":
      return <ul className="chat-block chat-files">
        {block.items.map((item, index) => <li key={index} className="chat-block-row">
          <FileText size={14} aria-hidden="true" /><span className="mono">{item.path}</span><LineChanges {...item} />
        </li>)}
      </ul>
    case "steps":
      return <ol className="chat-block chat-steps">
        {block.items.map(({ label, state, detail }, index) => {
          const Icon = stepIcons[state]
          return <li className="chat-block-row" key={index}>
            <Icon size={14} data-tone={stepTones[state]} aria-label={state} />
            <span>{label}</span><span className="chat-detail mono" data-tone={stepTones[state]}>{detail ?? state}</span>
          </li>
        })}
      </ol>
    case "code":
      return <div className="chat-block chat-code">
        <div className="chat-block-row chat-detail">{block.mode === "diff" ? <Code size={14} /> : <Terminal size={14} />}{block.mode === "diff" ? "Diff" : block.mode === "log" ? "Log" : "Code"}</div>
        <pre tabIndex={0}><code>{block.text.split("\n").map((line, index) =>
          <span key={index} data-tone={block.mode === "diff" ? line.startsWith("+") ? "success" : line.startsWith("-") ? "error" : null : null}>
            {line}{"\n"}
          </span>)}</code></pre>
      </div>
  }
}
