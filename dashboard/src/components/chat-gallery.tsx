import { ArrowLeft } from "lucide-react"
import { ChatBlockView, ChatInline, type ChatBlock } from "./chat-blocks"
import { Button } from "./ui/button"

const first = { id: "ENG-1", label: "Fix retry backoff", detail: "Retry", tone: "warning" } as const
const second = { id: "ENG-2", label: "Update session checkpoints", detail: "In progress", tone: "success" } as const
const examples: [string, ChatBlock][] = [
  ["Issue status card", { kind: "issue", issue: first }],
  ["Metric summary strip", { kind: "metrics", items: [{ label: "Active slots", value: "4 / 16", tone: "success" }, { label: "Next retry", value: "42s", tone: "warning" }] }],
  ["Grouped issue list", { kind: "issue_list", issues: [first, second] }],
  ["Comparison table", { kind: "table", columns: ["Issue", "Stage", "Tokens"], rows: [["[[issue:ENG-1]]", "Retry", "19,240"], ["[[issue:ENG-2]]", "In progress", "28,410"]] }],
  ["Usage breakdown bars", { kind: "bars", items: [{ label: "Input", value: 68 }, { label: "Output", value: 32 }] }],
  ["Time series chart", { kind: "chart", label: "Tokens per minute", points: [{ label: "08:00", value: 1300 }, { label: "08:05", value: 2600 }, { label: "08:10", value: 2100 }, { label: "08:15", value: 4100 }, { label: "08:20", value: 3500 }] }],
  ["Activity timeline", { kind: "timeline", items: [{ label: "[[issue:ENG-1]] was queued for retry", time: "08:11", tone: "warning" }, { label: "[[issue:ENG-1]] was dispatched", time: "08:02", tone: "info" }] }],
  ["Dependency graph", { kind: "graph", chains: [["ENG-1", "ENG-2", "ENG-3"]] }],
  ["Pull request card", { kind: "pull_request", id: "#56", title: "Add bounded retries", branch: "fix/retry-backoff", checks: "14/14 checks", added: 142, removed: 28 }],
  ["Error group", { kind: "error", label: "429 Too Many Requests", count: 3, time: "2m ago", detail: "at sendRequest (src/client.ts:84)" }],
  ["Progress tracker", { kind: "progress", label: "Integration checks", completed: 3, total: 4 }],
  ["File tree", { kind: "files", items: [{ path: "src/retry.ts", added: 42, removed: 8 }, { path: "tests/retry.test.ts", added: 18, removed: 4 }] }],
  ["Execution steps", { kind: "steps", items: [{ label: "Prepare workspace", state: "complete", detail: "1.2s" }, { label: "Integration checks", state: "running" }, { label: "Open pull request", state: "pending" }] }],
  ["Log & diff block", { kind: "code", mode: "diff", text: "- const retries = 0\n+ const retries = 3" }],
]

export function ChatGallery({ onBack }: { onBack: () => void }) {
  return <div className="chat-gallery">
    <header><div><h1>AI thread components</h1><p>Examples of how Symphony presents replies.</p></div>
      <Button variant="secondary" onClick={onBack}><ArrowLeft aria-hidden="true" /> Back to threads</Button></header>
    <div className="chat-gallery-grid">
      <section><h2>Inline reference chips</h2><p><ChatInline text="[[issue:ENG-1]] [[pr:#56]] [[commit:a3f9c12]] [[agent:worker-07]] [[file:retry.ts]]" /></p></section>
      {examples.map(([title, block]) => <section key={title}><h2>{title}</h2><ChatBlockView block={block} /></section>)}
      <section><h2>Action confirmation card</h2><div className="chat-block chat-approval">
        <div className="chat-block-row"><span className="chat-dot" data-tone="warning" /><span>Update ENG-1 in Linear</span></div>
        <p>State → In Progress</p>
        <div className="chat-approval-actions"><Button size="sm" variant="ghost" disabled>Dismiss</Button><Button size="sm" disabled>Apply in Linear</Button></div>
      </div></section>
    </div>
  </div>
}
