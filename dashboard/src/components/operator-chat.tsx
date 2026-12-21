import {
  ArrowUp, ChevronLeft, ChevronRight, Copy, ExternalLink, FileText, GitFork,
  PanelLeftClose, PanelLeftOpen, Paperclip, Pencil,
  RotateCcw, Search, SquarePen, X,
} from "lucide-react"
import { Fragment, useEffect, useRef, useState } from "react"
import type { ChangeEvent, FormEvent } from "react"

import { ApiError, request, safeLink, type IssueSummary, type Snapshot } from "@/api"
import { age, number } from "@/format"
import { ChatBlockView, ChatInline, ChatReferences, type ChatBlock, type Source } from "./chat-blocks"
import { type SelectIssue } from "./operations"
import { Button } from "./ui/button"
import { Disclosure } from "./ui/collapsible"
import { SidebarTrigger } from "./ui/sidebar"
import { ThreadActionDialog, ThreadActions, type ThreadAction } from "./thread-actions"
import { Spinner } from "./ui/spinner"
import "./operator-chat.css"

type Proposal = {
  id?: string
  operation: string
  target: string
  url: string | null
  changes: { field: string; value: string }[]
}
type Reply = {
  answer: string
  sources: Source[]
  blocks?: ChatBlock[]
  lookups?: { tool: string; ok: boolean }[]
  proposal: Proposal | null
}
type Decision = { text: string; url?: string | null }
type Variant = { reply: Reply; decision?: Decision }
type Attachment = { name: string; text: string }
type Turn = { id: string; question: string; files: Attachment[]; variants: Variant[]; selected: number }
type Thread = { id: string; title: string; updatedAt: number; turns: Turn[]; revision?: number }
type Pending = { question: string; files: Attachment[] }
type WriteResult = { message: string; url: string | null }

const suggestions = ["How is the project progressing?", "What work is blocked or actively running?", "List the available Linear labels."]
const maxFiles = 3
const maxAttachmentBytes = 12 * 1024
const encoder = new TextEncoder()
const decoder = new TextDecoder()

function historyText(text: string) {
  return decoder.decode(encoder.encode(text).subarray(0, 2800))
}

function threadTitle(message: string) {
  return message.replace(/\s+/g, " ").trim().slice(0, 72)
}

function assistantHistory(variant: Variant) {
  const blocks = variant.reply.blocks?.length ? JSON.stringify(variant.reply.blocks) : ""
  return historyText([variant.reply.answer, variant.decision?.text, blocks].filter(Boolean).join("\n"))
}

function attachmentContext(turns: Turn[], files: Attachment[]) {
  const selected: Attachment[] = []
  let bytes = 0
  for (const file of [...files, ...turns.slice().reverse().flatMap((turn) => turn.files)]) {
    if (selected.length === maxFiles) break
    if (selected.some((entry) => entry.name === file.name && entry.text === file.text)) continue
    const size = encoder.encode(file.text).length
    if (bytes + size > maxAttachmentBytes) continue
    bytes += size
    selected.push(file)
  }
  return selected
}

function detachedTurns(turns: Turn[]) {
  return turns.map((turn) => ({
    ...turn,
    variants: turn.variants.map((variant) => ({
      ...variant,
      reply: { ...variant.reply, proposal: null },
    })),
  }))
}

function SourceLink({ label, url }: { label: string; url: string }) {
  const href = safeLink(url)
  if (!href || !href.startsWith("https://")) return <span>{label}</span>
  return <a className="chat-source-link" href={href} target="_blank" rel="noreferrer">
    {label} <ExternalLink size={12} aria-hidden="true" />
  </a>
}

function FileChip({ file, onRemove }: { file: Attachment; onRemove?: () => void }) {
  const bytes = encoder.encode(file.text).length
  return <span className="chat-attachment mono">
    <FileText size={14} aria-hidden="true" /><span>{file.name}</span>
    <small>{bytes >= 1024 ? `${(bytes / 1024).toFixed(1)} KB` : `${bytes} B`}</small>
    {onRemove && <button type="button" aria-label={`Remove ${file.name}`} onClick={onRemove}><X size={14} /></button>}
  </span>
}

function ApprovalCard({ proposal, decision, busy, available, onDecide }: {
  proposal: Proposal
  decision?: Decision
  busy: boolean
  available: boolean
  onDecide: (approve: boolean) => void
}) {
  return <div className="chat-block chat-approval">
    <div className="chat-block-row">
      <span className="chat-dot" data-tone={decision ? "muted" : "warning"} />
      <strong>{proposal.operation}</strong>
      <span>{proposal.url ? <SourceLink label={proposal.target} url={proposal.url} /> : proposal.target}</span>
    </div>
    <dl>{proposal.changes.map(({ field, value }, index) =>
      <div key={index}><dt>{field}</dt><dd>{value}</dd></div>)}</dl>
    {decision ? <div className="chat-approval-result" role="status">
      {decision.text} {decision.url && <SourceLink label="Open in Linear" url={decision.url} />}
    </div> : available ? <div className="chat-approval-actions">
      <Button type="button" variant="secondary" size="sm" disabled={busy} onClick={() => onDecide(false)}>Dismiss</Button>
      <Button type="button" className="surface-action" size="sm" disabled={busy} onClick={() => onDecide(true)}>Apply in Linear</Button>
    </div> : <p className="chat-detail">{proposal.id ? "Approval is available on the latest reply." : "Request a fresh approval to apply this change."}</p>}
  </div>
}

export function OperatorChat({ active, available, connected, snapshot, now, onUnauthorized, onThreadCount, onIssue }: {
  active: boolean
  available: boolean
  connected: boolean
  snapshot: Snapshot | null
  now: number
  onUnauthorized: () => void
  onThreadCount: (count: number) => void
  onIssue: SelectIssue
}) {
  const [threads, setThreads] = useState<Thread[]>([])
  const [historyLoaded, setHistoryLoaded] = useState(false)
  const [historyError, setHistoryError] = useState("")
  const [historyAttempt, setHistoryAttempt] = useState(0)
  const [saving, setSaving] = useState(false)
  const [unsaved, setUnsaved] = useState<Thread | null>(null)
  const [saveError, setSaveError] = useState<{ text: string; conflict: boolean } | null>(null)
  const [threadId, setThreadId] = useState<string | null>(null)
  const [search, setSearch] = useState("")
  const [drawer, setDrawer] = useState<boolean | null>(null)
  const [compact, setCompact] = useState(() => window.matchMedia("(max-width: 950px)").matches)
  const [dialog, setDialog] = useState<{ action: "rename" | "delete"; thread: Thread; open: boolean } | null>(null)
  const [dialogName, setDialogName] = useState("")
  const [dialogError, setDialogError] = useState("")
  const [draft, setDraft] = useState("")
  const [files, setFiles] = useState<Attachment[]>([])
  const [pending, setPending] = useState<Pending | null>(null)
  const [workingOn, setWorkingOn] = useState<string | null>(null)
  const [edit, setEdit] = useState<number | null>(null)
  const [mention, setMention] = useState(false)
  const [message, setMessage] = useState("")
  const [error, setError] = useState("")
  const end = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const upload = useRef<HTMLInputElement>(null)
  const thread = threads.find((item) => item.id === threadId)
  const turns = thread?.turns ?? []
  const busy = Boolean(pending || workingOn || saving)
  const canChangeThreads = historyLoaded && connected && !busy && !unsaved
  const drawerOpen = drawer ?? !compact
  const disabled = !canChangeThreads || !available || !connected
  const issues = new Map<string, IssueSummary>()
  for (const issue of [...(snapshot?.running ?? []), ...(snapshot?.retrying ?? []), ...(snapshot?.dispatch_queue?.issues ?? [])]) {
    issues.set(issue.issue_identifier, issue)
  }
  const mentionText = /@([\w-]*)$/.exec(draft)?.[1] ?? ""
  const matches = [...issues.values()].filter((issue) => issue.issue_identifier.toLowerCase().includes(mentionText.toLowerCase())).slice(0, 6)
  const visibleThreads = [...threads].sort((a, b) => b.updatedAt - a.updatedAt)
    .filter((item) => item.title.toLowerCase().includes(search.trim().toLowerCase()))

  useEffect(() => {
    if (!connected || historyLoaded) return
    const controller = new AbortController()
    const load = async () => {
      setHistoryError("")
      try {
        const saved = await request<Thread[]>("chat/threads", { signal: controller.signal })
        if (controller.signal.aborted) return
        setThreads(saved)
        setThreadId([...saved].sort((a, b) => b.updatedAt - a.updatedAt)[0]?.id ?? null)
        setHistoryLoaded(true)
      } catch (cause) {
        if (controller.signal.aborted) return
        if (cause instanceof ApiError && cause.status === 401) onUnauthorized()
        else setHistoryError(cause instanceof ApiError ? cause.message : "Couldn’t load saved threads.")
      }
    }
    void load()
    return () => controller.abort()
  }, [connected, historyAttempt, historyLoaded, onUnauthorized])

  useEffect(() => onThreadCount(threads.length), [threads.length, onThreadCount])

  useEffect(() => {
    if (!active) setDialog((current) => current?.open ? { ...current, open: false } : current)
  }, [active])

  useEffect(() => {
    const query = window.matchMedia("(max-width: 950px)")
    const update = () => setCompact(query.matches)
    query.addEventListener("change", update)
    return () => query.removeEventListener("change", update)
  }, [])

  useEffect(() => {
    if (!message) return
    const timer = setTimeout(() => setMessage(""), 2500)
    return () => clearTimeout(timer)
  }, [message])

  useEffect(() => {
    if (end.current?.getClientRects().length) end.current.scrollIntoView({ block: "nearest" })
  }, [threadId, thread?.turns, pending, error])

  function chooseThread(id: string | null) {
    setThreadId(id)
    setDraft("")
    setFiles([])
    setEdit(null)
    setMention(false)
    setMessage("")
    setError("")
    if (id && compact) setDrawer(false)
  }

  function putLocalThread(updated: Thread) {
    setThreads((past) => past.some((item) => item.id === updated.id)
      ? past.map((item) => item.id === updated.id ? updated : item)
      : [...past, updated])
  }

  async function persistThread(updated: Thread) {
    putLocalThread(updated)
    setUnsaved(updated)
    setSaving(true)
    setSaveError(null)
    try {
      const { revision, ...record } = updated
      const saved = await request<{ revision: number }>(`chat/threads/${encodeURIComponent(updated.id)}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ revision: revision ?? null, thread: record }),
      })
      putLocalThread({ ...updated, revision: saved.revision })
      setUnsaved(null)
      return true
    } catch (cause) {
      setSaveError({
        text: cause instanceof ApiError ? cause.message : "Couldn’t save this thread.",
        conflict: cause instanceof ApiError && cause.status === 409,
      })
      return false
    } finally {
      setSaving(false)
    }
  }

  async function saveConflictAsNew() {
    if (!unsaved || busy) return
    const original = unsaved.id
    const copy = {
      id: crypto.randomUUID(), title: `${unsaved.title} (copy)`, updatedAt: Date.now(),
      turns: detachedTurns(unsaved.turns),
    }
    setThreadId(copy.id)
    if (await persistThread(copy)) {
      try {
        const saved = await request<Thread[]>("chat/threads")
        const prior = saved.find((item) => item.id === original)
        if (prior) putLocalThread(prior)
      } catch {
        // Both copies are already saved. The next history load will refresh the original.
      }
    }
  }

  async function forkThread(source: Thread) {
    if (!canChangeThreads) return
    const id = crypto.randomUUID()
    chooseThread(id)
    await persistThread({ id, title: `${Array.from(source.title).slice(0, 85).join("")} (fork)`, updatedAt: Date.now(), turns: detachedTurns(source.turns) })
    input.current?.focus()
  }

  function openThreadAction(action: ThreadAction, item: Thread) {
    if (!canChangeThreads) return
    if (action === "fork") {
      void forkThread(item)
      return
    }
    setDialogName(item.title)
    setDialogError("")
    setDialog({ action, thread: item, open: true })
  }

  function closeThreadDialog() {
    setDialog((current) => current && { ...current, open: false })
  }

  async function confirmThreadAction() {
    if (!dialog?.open || !canChangeThreads) return
    const item = dialog.thread
    if (dialog.action === "rename") {
      const title = dialogName.trim()
      if (!title) return
      closeThreadDialog()
      if (title !== item.title) await persistThread({ ...item, title, updatedAt: Date.now() })
      return
    }
    if (item.revision == null) return
    setWorkingOn(item.id)
    setDialogError("")
    try {
      await request<void>(`chat/threads/${encodeURIComponent(item.id)}?revision=${item.revision}`, { method: "DELETE" })
      const remaining = threads.filter((entry) => entry.id !== item.id)
      setThreads(remaining)
      if (threadId === item.id) {
        const next = [...remaining].sort((a, b) => b.updatedAt - a.updatedAt)[0]
        chooseThread(next?.id ?? null)
      }
      closeThreadDialog()
      setMessage("Thread deleted.")
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        onUnauthorized()
      } else {
        setDialogError(cause instanceof ApiError ? cause.message : "Couldn’t delete the thread. Try again.")
      }
      if (cause instanceof ApiError && cause.status === 409) {
        try {
          const latest = await request<Thread[]>("chat/threads")
          setThreads(latest)
          closeThreadDialog()
          setError(cause.message)
        } catch {
          // Keep the dialog open and leave the original revision guarded by the server.
        }
      }
    } finally {
      setWorkingOn(null)
    }
  }

  async function updateTurn(id: string, update: (turn: Turn) => Turn) {
    if (!thread) return
    await persistThread({
      ...thread, updatedAt: Date.now(),
      turns: thread.turns.map((turn) => turn.id === id ? update(turn) : turn),
    })
  }

  async function replyTo(question: string, context: Turn[], attachments: Attachment[]) {
    const messages = context.slice(-4).flatMap((turn) => [
      { role: "user", content: historyText(turn.question) },
      { role: "assistant", content: assistantHistory(turn.variants[turn.selected]) },
    ])
    messages.push({ role: "user", content: question })
    return request<Reply>("chat", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages, attachments: attachmentContext(context, attachments) }),
    }, 95_000)
  }

  function handleError(cause: unknown, fallback: string) {
    if (cause instanceof ApiError && cause.status === 401) onUnauthorized()
    else setError(cause instanceof ApiError ? cause.message : fallback)
  }

  async function send(messageText: string) {
    const question = messageText.trim()
    if (disabled || !question) return
    if (encoder.encode(question).length > 4000) {
      setError("The message exceeds 4 KB. Shorten it and try again.")
      return
    }
    const existing = edit === null ? thread : undefined
    const context = edit === null ? turns : detachedTurns(turns.slice(0, edit))
    const id = existing?.id ?? crypto.randomUUID()
    setDraft(question)
    setPending({ question, files })
    setError("")
    setMessage("")
    setMention(false)
    try {
      const reply = await replyTo(question, context, files)
      const next: Turn = { id: crypto.randomUUID(), question, files, variants: [{ reply }], selected: 0 }
      const updated = { id, revision: existing?.revision, title: existing?.title ?? threadTitle(question),
        updatedAt: Date.now(), turns: [...context, next] }
      setThreadId(id)
      setDraft("")
      setFiles([])
      setEdit(null)
      await persistThread(updated)
    } catch (cause) {
      handleError(cause, "Couldn’t complete the chat request. Try again.")
    } finally {
      setPending(null)
    }
  }

  async function regenerate(turn: Turn, index: number) {
    if (disabled) return
    setWorkingOn(turn.id)
    setError("")
    setMessage("")
    try {
      const reply = await replyTo(turn.question, turns.slice(0, index), turn.files)
      await updateTurn(turn.id, (current) => ({
        ...current, variants: [...current.variants, { reply }], selected: current.variants.length,
      }))
    } catch (cause) {
      handleError(cause, "Couldn’t regenerate the reply. Try again.")
    } finally {
      setWorkingOn(null)
    }
  }

  async function decide(turn: Turn, proposal: Proposal, approve: boolean) {
    if (!canChangeThreads || !proposal.id) return
    setWorkingOn(proposal.id)
    setError("")
    try {
      const result = await request<WriteResult | undefined>("chat/decision", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ proposal_id: proposal.id, approve }),
      }, 40_000)
      const decision = result ? { text: result.message, url: result.url } : { text: "Proposal dismissed." }
      await updateTurn(turn.id, (current) => ({
        ...current, variants: current.variants.map((variant) => variant.reply.proposal?.id === proposal.id
          ? { ...variant, decision } : variant),
      }))
    } catch (cause) {
      handleError(cause, "Couldn’t confirm the decision. Check Linear before trying again.")
    } finally {
      setWorkingOn(null)
    }
  }

  async function attach(event: ChangeEvent<HTMLInputElement>) {
    const uploads = Array.from(event.target.files ?? [])
    event.target.value = ""
    if (!uploads.length) return
    if (uploads.length + files.length > maxFiles || uploads.reduce((sum, file) => sum + file.size, 0)
      + files.reduce((sum, file) => sum + encoder.encode(file.text).length, 0) > maxAttachmentBytes) {
      setError("Attach up to three text files totaling at most 12 KiB.")
      return
    }
    setError("")
    setWorkingOn("attachments")
    try {
      const strictDecoder = new TextDecoder("utf-8", { fatal: true })
      const next = await Promise.all(uploads.map(async (file) => {
        const text = strictDecoder.decode(await file.arrayBuffer())
        if (text.includes("\0") || encoder.encode(file.name).length > 180) throw new Error()
        return { name: file.name, text }
      }))
      setFiles((previous) => [...previous, ...next])
    } catch {
      setError("Choose UTF-8 text files with short filenames.")
    } finally {
      setWorkingOn(null)
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text)
      setMessage("Copied to clipboard.")
    } catch {
      setError("Couldn’t copy to the clipboard.")
    }
  }

  function editMessage(turn: Turn, index: number) {
    setEdit(index)
    setDraft(turn.question)
    setFiles(turn.files)
    setError("")
    input.current?.focus()
  }

  function addMention(issue: IssueSummary) {
    setDraft((text) => /@[\w-]*$/.test(text) ? text.replace(/@[\w-]*$/, `@${issue.issue_identifier} `)
      : `${text}${text && !text.endsWith(" ") ? " " : ""}@${issue.issue_identifier} `)
    setMention(false)
    input.current?.focus()
  }

  function toggleThreadDrawer() {
    setDrawer((visible) => !(visible ?? !compact))
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    void send(draft)
  }

  return (
    <div className="threads-page" data-drawer={drawerOpen ? "open" : "closed"}>
      <aside className="threads-drawer" id="threads-drawer" aria-labelledby="threads-heading" inert={!drawerOpen}>
        <div className="threads-drawer-clip">
          <div className="threads-drawer-content">
            <header><h1 id="threads-heading">Threads</h1>
              <Button type="button" variant="ghost" size="icon" aria-label="New thread" title="New thread" disabled={!canChangeThreads}
                onClick={() => { chooseThread(null); setSearch(""); input.current?.focus() }}><SquarePen aria-hidden="true" /></Button>
            </header>
            <label className="threads-search"><Search size={15} aria-hidden="true" />
              <span className="sr-only">Search threads</span>
              <input type="search" placeholder="Search…" value={search} onChange={(event) => setSearch(event.target.value)} />
            </label>
            <div className="threads-list">
              {!thread && !search && <button type="button" className="thread-list-button" aria-current="true" disabled={!canChangeThreads} onClick={() => input.current?.focus()}>New thread</button>}
              {visibleThreads.map((item) => <ThreadActions key={item.id} title={item.title} disabled={!canChangeThreads}
                onAction={(action) => openThreadAction(action, item)}>
                <button type="button" className="thread-list-button" disabled={!canChangeThreads}
                  aria-current={item.id === threadId ? "true" : undefined} onClick={() => chooseThread(item.id)}>
                  <span title={item.title}>{item.title}</span>
                  <time className="mono" dateTime={new Date(item.updatedAt).toISOString()}>{age(new Date(item.updatedAt).toISOString(), now)}</time>
                </button>
              </ThreadActions>)}
              {search && !visibleThreads.length && <p>No matching threads.</p>}
            </div>
          </div>
        </div>
      </aside>
      <div className="thread-canvas">
        <header className="thread-header">
          <div>
            <SidebarTrigger className="threads-mobile-toggle" aria-label="Toggle navigation" />
            <Button type="button" variant="ghost" size="icon" aria-label="Toggle threads"
              title="Toggle threads" aria-controls="threads-drawer" aria-expanded={drawerOpen} onClick={toggleThreadDrawer}>
              <PanelLeftClose className="drawer-close-icon" aria-hidden="true" />
              <PanelLeftOpen className="drawer-open-icon" aria-hidden="true" />
            </Button>
            <h2 title={thread?.title}>{thread?.title ?? "New thread"}</h2>
          </div>
          <div className="thread-header-actions">
            {thread && <Button type="button" variant="ghost" size="sm" aria-label="Fork thread" disabled={!canChangeThreads} onClick={() => void forkThread(thread)}>
              <GitFork aria-hidden="true" /><span>Fork</span>
            </Button>}
          </div>
        </header>
        <div className="thread-transcript" role="log" aria-label="Chat messages" aria-relevant="additions text">
          <div className="thread-content" key={threadId}>
            {!turns.length && !pending && <div className="thread-empty">
              <h3>Ask Symphony about your project</h3>
              <p>{!connected ? "Waiting for Symphony to connect."
                : !historyLoaded ? historyError || "Loading saved threads…"
                : available ? "Check progress, compare sessions, or prepare a Linear change for review."
                : "Set CODEX_API_KEY or OPENAI_API_KEY to enable chat."}</p>
              {historyError && <Button type="button" variant="secondary" onClick={() => setHistoryAttempt((attempt) => attempt + 1)}>Retry loading threads</Button>}
              {available && <div>{suggestions.map((suggestion) => <Button key={suggestion} type="button" variant="secondary"
                disabled={disabled} onClick={() => void send(suggestion)}>{suggestion}</Button>)}</div>}
            </div>}
            {turns.map((turn, index) => {
              const { reply, decision } = turn.variants[turn.selected]
              const proposal = reply.proposal
              const latest = index === turns.length - 1
              return <Fragment key={turn.id}>
                <div className="thread-user">
                  {turn.files.length > 0 && <div className="chat-attachments">{turn.files.map((file, fileIndex) => <FileChip key={fileIndex} file={file} />)}</div>}
                  <div className="thread-user-message"><span className="sr-only">You: </span><ChatInline text={turn.question.replace(/@([A-Z][\w]*-\d+)\b/g, "[[issue:$1]]")} /></div>
                  <div className="thread-tools">
                    <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={() => editMessage(turn, index)}><Pencil aria-hidden="true" /> Edit</Button>
                    <Button type="button" variant="ghost" size="sm" onClick={() => void copy(turn.question)}><Copy aria-hidden="true" /> Copy<span className="sr-only"> message</span></Button>
                  </div>
                </div>
                <ChatReferences.Provider value={{ sources: reply.sources, issues: new Set(issues.keys()), onIssue }}>
                  <article className="thread-assistant" aria-label="Symphony reply">
                    <span className="thread-avatar" aria-hidden="true"><span /></span>
                    <div>
                      <div className="thread-reply-body selection-reveal" key={turn.selected}>
                        {reply.lookups && reply.lookups.length > 0 && <Disclosure className="thread-lookups" trigger={
                          <button type="button" className="thread-lookups-toggle">
                            <span className="chat-dot" data-tone="success" />
                            {number(reply.lookups.length)} {reply.lookups.length === 1 ? "tool call" : "tool calls"}
                            <ChevronRight className="disclosure-caret" size={13} aria-hidden="true" />
                          </button>
                        }>
                          <ul>{reply.lookups.map(({ tool, ok }, lookupIndex) => <li key={lookupIndex}>{tool} · {ok ? "Complete" : "Unavailable"}</li>)}</ul>
                        </Disclosure>}
                        {reply.answer && <p className="thread-answer"><ChatInline text={reply.answer} /></p>}
                        {reply.blocks?.map((block, part) => <ChatBlockView key={part} block={block} />)}
                        {reply.sources.length > 0 && <div className="thread-sources" aria-label="Sources">
                          {reply.sources.map((source) => <SourceLink key={source.url} {...source} />)}
                        </div>}
                        {proposal && <ApprovalCard proposal={proposal} decision={decision} busy={!canChangeThreads || !connected}
                          available={Boolean(proposal.id) && turn.selected === turn.variants.length - 1} onDecide={(approve) => void decide(turn, proposal, approve)} />}
                      </div>
                      <div className="thread-reply-actions">
                        <div className="thread-tools">
                          {latest && <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={() => void regenerate(turn, index)}>
                            <RotateCcw aria-hidden="true" /> {workingOn === turn.id ? "Regenerating…" : "Regenerate"}
                          </Button>}
                          <Button type="button" variant="ghost" size="sm" onClick={() => void copy(reply.answer)}>
                            <Copy aria-hidden="true" /> Copy<span className="sr-only"> reply</span>
                          </Button>
                        </div>
                        {turn.variants.length > 1 && <div className="thread-variants">
                          <Button type="button" size="icon" variant="ghost" aria-label="Previous reply" disabled={!canChangeThreads || turn.selected === 0}
                            onClick={() => void updateTurn(turn.id, (current) => ({ ...current, selected: current.selected - 1 }))}><ChevronLeft /></Button>
                          <span className="mono">{turn.selected + 1} / {turn.variants.length}</span>
                          <Button type="button" size="icon" variant="ghost" aria-label="Next reply" disabled={!canChangeThreads || turn.selected === turn.variants.length - 1}
                            onClick={() => void updateTurn(turn.id, (current) => ({ ...current, selected: current.selected + 1 }))}><ChevronRight /></Button>
                        </div>}
                      </div>
                    </div>
                  </article>
                </ChatReferences.Provider>
              </Fragment>
            })}
            {pending && <>
              <div className="thread-user">
                {pending.files.length > 0 && <div className="chat-attachments">{pending.files.map((file, index) => <FileChip key={index} file={file} />)}</div>}
                <div className="thread-user-message">{pending.question}</div>
              </div>
              <p className="thread-pending"><Spinner aria-hidden="true" /> Checking project activity…</p>
            </>}
            <div ref={end} />
          </div>
        </div>
        <form className="thread-composer" onSubmit={submit}>
          {error && <p role="alert" className="thread-error">{error}</p>}
          {saveError && <div className="thread-save-notice" role="alert">
            <span>{saveError.text} Your changes are still open here.</span>
            {unsaved && (saveError.conflict
              ? <Button type="button" size="sm" variant="secondary" disabled={busy || !connected} onClick={() => void saveConflictAsNew()}>Save as new thread</Button>
              : <Button type="button" size="sm" variant="secondary" disabled={busy || !connected} onClick={() => void persistThread(unsaved)}>Retry save</Button>)}
          </div>}
          {saving && <p className="thread-copy-status" role="status">Saving thread…</p>}
          <p className="thread-copy-status" role="status">{message}</p>
          {mention && <div className="thread-mentions" role="group" aria-label="Mention an issue">
            {matches.length ? matches.map((issue) => <button key={issue.issue_identifier} type="button" onClick={() => addMention(issue)}>
              <span className="chat-dot" data-tone="info" /><strong className="mono">{issue.issue_identifier}</strong><span>{issue.issue_title}</span>
            </button>) : <p>No matching issues in the dashboard.</p>}
          </div>}
          <div className="thread-compose-box">
            {edit !== null && <div className="thread-edit-state"><span>Editing in a new thread</span>
              <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => { setEdit(null); setDraft(""); setFiles([]) }}>Cancel</Button>
            </div>}
            {files.length > 0 && <div className="chat-attachments">{files.map((file, index) => <FileChip key={index} file={file}
              onRemove={busy ? undefined : () => setFiles((past) => past.filter((_, entry) => entry !== index))} />)}</div>}
            <label className="sr-only" htmlFor="operator-question">Message Symphony</label>
            <textarea ref={input} id="operator-question" rows={2} maxLength={1200} value={draft}
              onChange={(event) => { setDraft(event.target.value); setMention(/@[\w-]*$/.test(event.target.value)) }} disabled={disabled}
              onKeyDown={(event) => {
                if (event.key === "Escape") setMention(false)
                if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                  event.preventDefault()
                  if (mention && matches.length > 0) addMention(matches[0])
                  else void send(draft)
                }
              }}
              placeholder="Message Symphony…" />
            <div className="thread-compose-actions">
              <input ref={upload} type="file" hidden multiple accept="text/*,.log,.diff,.patch,.json,.yaml,.yml,.ts,.tsx,.rs,.md"
                onChange={(event) => void attach(event)} />
              <Button type="button" variant="ghost" size="sm" disabled={disabled || files.length >= maxFiles}
                title="Attach text files to send with your message" onClick={() => upload.current?.click()}><Paperclip aria-hidden="true" /> Upload</Button>
              <Button type="button" variant="secondary" size="sm" disabled={disabled} aria-expanded={mention}
                onClick={() => setMention((open) => !open)}><span aria-hidden="true">@</span> Issue</Button>
              <Button type="submit" size="icon" className="thread-send surface-action" disabled={disabled || !draft.trim()} aria-label="Send message">
                <ArrowUp aria-hidden="true" />
              </Button>
            </div>
          </div>
        </form>
      </div>
      {dialog && <ThreadActionDialog action={dialog.action} title={dialog.thread.title} open={active && dialog.open}
        name={dialogName} busy={busy} error={dialogError} onNameChange={setDialogName} onDismiss={closeThreadDialog}
        onConfirm={() => void confirmThreadAction()} onRestoreFocus={() => {
          if (!active) return
          const selected = drawerOpen
            ? document.querySelector<HTMLButtonElement>(".threads-list .thread-list-button[aria-current=true]")
            : null
          if (selected && !selected.disabled) selected.focus()
          else input.current?.focus()
        }} />}
    </div>
  )
}
