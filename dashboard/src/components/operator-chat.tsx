import { ArrowUp, ExternalLink, MessageSquare } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import type { FormEvent } from "react"

import { ApiError, request } from "../api"
import { Button } from "./ui/button"
import { Card } from "./ui/card"
import { Spinner } from "./ui/spinner"

type Link = { label: string; url: string }
type Proposal = {
  id: string
  operation: string
  target: string
  url: string | null
  changes: { field: string; value: string }[]
}
type Reply = { answer: string; sources: Link[]; proposal: Proposal | null }
type Decision = { text: string; url?: string | null }
type Turn = { question: string; reply: Reply; decision?: Decision }
type WriteResult = { message: string; url: string | null }

const suggestions = [
  "How is the project progressing?",
  "What work is blocked or actively running?",
  "List the available Linear labels.",
]

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function historyText(text: string) {
  return decoder.decode(encoder.encode(text).subarray(0, 3900))
}

export function OperatorChat({ available, connected, onUnauthorized }: {
  available: boolean
  connected: boolean
  onUnauthorized: () => void
}) {
  const [turns, setTurns] = useState<Turn[]>([])
  const [draft, setDraft] = useState("")
  const [question, setQuestion] = useState("")
  const [workingOn, setWorkingOn] = useState<string | null>(null)
  const [error, setError] = useState("")
  const end = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const busy = Boolean(question || workingOn)
  const disabled = busy || !available || !connected

  useEffect(() => {
    if (end.current?.getClientRects().length) end.current.scrollIntoView({ block: "nearest" })
  }, [turns, question, error])

  async function send(message: string) {
    const next = message.trim()
    if (disabled || !next) return
    setQuestion(next)
    setDraft(next)
    setError("")
    try {
      const messages = turns.slice(-6).flatMap((turn) => [
        { role: "user", content: turn.question },
        { role: "assistant", content: historyText([turn.reply.answer, turn.decision?.text].filter(Boolean).join("\n\n")) },
      ])
      messages.push({ role: "user", content: next })
      const reply = await request<Reply>("chat", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ messages }),
      }, 95_000)
      setTurns((previous) => [...previous, { question: next, reply }])
      setDraft("")
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) onUnauthorized()
      else setError(cause instanceof ApiError ? cause.message : "Couldn’t complete the chat request. Try again.")
    } finally {
      setQuestion("")
    }
  }

  async function decide(proposal: Proposal, approve: boolean) {
    if (busy) return
    setWorkingOn(proposal.id)
    setError("")
    let decision: Decision
    try {
      const result = await request<WriteResult | undefined>("chat/decision", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ proposal_id: proposal.id, approve }),
      }, 40_000)
      decision = result ? { text: result.message, url: result.url } : { text: "Proposal dismissed." }
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        onUnauthorized()
        return
      }
      decision = {
        text: cause instanceof ApiError ? cause.message : "Couldn’t confirm the decision. Check Linear before requesting the change again.",
      }
    } finally {
      setWorkingOn(null)
    }
    setTurns((previous) => previous.map((turn) => turn.reply.proposal?.id === proposal.id ? { ...turn, decision } : turn))
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    void send(draft)
  }

  return (
    <Card className="panel w-full max-w-4xl overflow-hidden" aria-label="Project conversation">
      <div className="flex items-center justify-between gap-3 border-b px-5 py-3">
        <span className="flex items-center gap-2 text-sm font-medium">
          <MessageSquare size={16} aria-hidden="true" /> Project conversation
        </span>
        {turns.length > 0 && <Button variant="ghost" size="sm" type="button" disabled={busy}
          onClick={() => { setTurns([]); setError(""); setDraft(""); input.current?.focus() }}>New chat</Button>}
      </div>
      <div className="max-h-[55vh] min-h-52 space-y-4 overflow-y-auto px-5 py-5" role="log"
        aria-label="Chat messages" aria-relevant="additions text">
        {!turns.length && !question && <div className="space-y-3">
          <p className="text-sm text-muted-foreground">
            {available ? "Linear changes appear here for your review before they’re applied."
              : connected ? "Set CODEX_API_KEY or OPENAI_API_KEY to enable project chat."
              : "Waiting for Symphony to connect."}
          </p>
          {available && <div className="flex flex-wrap gap-2">
            {suggestions.map((suggestion) => <Button key={suggestion} type="button" size="sm" variant="outline"
              className="h-auto min-h-8 whitespace-normal text-left" disabled={disabled}
              onClick={() => void send(suggestion)}>{suggestion}</Button>)}
          </div>}
        </div>}
        {turns.map((turn, index) => (
          <div className="space-y-3" key={index}>
            <Message speaker="You" body={turn.question} />
            <Message speaker="Symphony" body={turn.reply.answer} />
            {turn.reply.sources.length > 0 && <ul className="flex flex-wrap gap-x-4 gap-y-2 px-3 text-xs" aria-label="Linear sources">
              {turn.reply.sources.map((source) => <li key={source.url}><SourceLink {...source} /></li>)}
            </ul>}
            {turn.reply.proposal && <div className="rounded-md border bg-background p-4">
              <p className="text-sm font-semibold">{turn.reply.proposal.operation}</p>
              <p className="mt-1 text-sm break-words">{turn.reply.proposal.url
                ? <SourceLink label={turn.reply.proposal.target} url={turn.reply.proposal.url} />
                : turn.reply.proposal.target}</p>
              <dl className="my-3 space-y-2 text-sm">
                {turn.reply.proposal.changes.map(({ field, value }) => <div key={field}>
                  <dt className="font-medium text-muted-foreground">{field}</dt>
                  <dd className="whitespace-pre-wrap break-words">{value}</dd>
                </div>)}
              </dl>
              {turn.decision ? <div className="flex flex-wrap items-center gap-2 text-sm" role="status">
                <span>{turn.decision.text}</span>
                {turn.decision.url && <SourceLink label="Open in Linear" url={turn.decision.url} />}
              </div> : <div className="flex flex-wrap gap-2">
                <Button type="button" size="sm" disabled={busy} onClick={() => void decide(turn.reply.proposal!, true)}>
                  {workingOn === turn.reply.proposal.id ? "Submitting…" : "Apply in Linear"}
                </Button>
                <Button type="button" size="sm" variant="outline" disabled={busy}
                  onClick={() => void decide(turn.reply.proposal!, false)}>Dismiss</Button>
              </div>}
            </div>}
          </div>
        ))}
        {question && <>
          <Message speaker="You" body={question} />
          <p className="flex items-center gap-2 px-3 text-sm text-muted-foreground">
            <Spinner aria-hidden="true" /> Checking project activity…
          </p>
        </>}
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
        <div ref={end} />
      </div>
      <form className="space-y-2 border-t px-5 py-4" onSubmit={submit}>
        <label htmlFor="operator-question" className="block text-sm font-medium">Message Symphony</label>
        <div className="flex items-end gap-2">
          <textarea ref={input} id="operator-question" rows={2} maxLength={1200} value={draft}
            onChange={(event) => setDraft(event.target.value)} disabled={disabled}
            className="w-full resize-y rounded-md border bg-background px-3 py-2 text-sm focus-visible:ring-2 focus-visible:ring-ring"
            placeholder="Ask a question or request a Linear change" />
          <Button type="submit" disabled={disabled || !draft.trim()} aria-label="Send message">
            <ArrowUp aria-hidden="true" /> Send
          </Button>
        </div>
      </form>
    </Card>
  )
}

function Message({ speaker, body }: { speaker: "You" | "Symphony"; body: string }) {
  return (
    <div className={speaker === "You" ? "ml-auto w-fit max-w-[88%] rounded-lg bg-secondary px-3 py-2.5" : "px-3 py-2.5"}>
      <div className="mb-1 text-xs font-semibold text-muted-foreground">{speaker}</div>
      <p className="whitespace-pre-wrap break-words text-sm leading-relaxed">{body}</p>
    </div>
  )
}

function SourceLink({ label, url }: Link) {
  if (!url.startsWith("https://")) return <span>{label}</span>
  return <a href={url} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-primary underline underline-offset-3">
    {label} <ExternalLink size={12} aria-hidden="true" />
  </a>
}
