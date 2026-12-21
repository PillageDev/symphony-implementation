import { ArrowDown, FileDiff, MessageSquare, Terminal, Wrench } from "lucide-react"
import { useEffect, useRef, useState } from "react"

import { useResource, type SessionTranscript, type Tokens } from "@/api"
import { number, time } from "@/format"
import { Empty, Notice } from "./operations"
import { Button } from "./ui/button"
import { Skeleton } from "./ui/skeleton"

const kinds = {
  message: { name: "Codex", icon: MessageSquare },
  command: { name: "Command", icon: Terminal },
  change: { name: "File change", icon: FileDiff },
  tool: { name: "Tool", icon: Wrench },
}

export function SessionOutput({ outputId, live, tokens }: {
  outputId: string
  live: boolean
  tokens?: Tokens
}) {
  const resource = useResource<SessionTranscript>(`session-output/${encodeURIComponent(outputId)}`, 0, live ? 1_000 : null)
  const transcript = resource.data
  const viewport = useRef<HTMLDivElement>(null)
  const [following, setFollowing] = useState(true)

  useEffect(() => {
    if (following && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight
  }, [following, transcript?.revision])

  return <div className="codex-output">
    <div className="codex-output-toolbar">
      <div className="codex-output-usage">
        <span className={live ? "tone-mint" : "text-muted-foreground"}>{live ? "Live" : "Run ended"}</span>
        {tokens && <span className="mono">{number(tokens.input_tokens)} input · {number(tokens.output_tokens)} output tokens</span>}
      </div>
      {!following && <Button size="sm" variant="secondary" onClick={() => setFollowing(true)}>
        <ArrowDown aria-hidden="true" /> Jump to latest
      </Button>}
    </div>
    {transcript?.truncated && <p className="codex-output-notice">Some output was shortened because it exceeded the buffer.</p>}
    <div ref={viewport} className="codex-output-scroll" tabIndex={0} role="region" aria-label="Codex output transcript"
      onScroll={(event) => {
        const target = event.currentTarget
        setFollowing(target.scrollHeight - target.scrollTop - target.clientHeight < 32)
      }}>
      {resource.error && <Notice>{resource.error.message}</Notice>}
      {resource.status === "loading" && <Skeleton className="h-16 w-full" role="status" aria-label="Loading Codex output" />}
      {transcript?.entries.length === 0 && <Empty icon={Terminal} title="No Codex output captured"
        detail={live ? "Messages and command output will appear as Codex sends them." : "This run ended before Codex sent output."} />}
      {transcript?.entries.map((entry) => {
        const { name, icon: Icon } = kinds[entry.kind]
        return <section key={entry.sequence} className="codex-output-item" aria-label={name}>
          <header className="codex-output-item-heading">
            <span><Icon aria-hidden="true" size={14} /> {name}</span>
            <div>
              {entry.exit_code != null && <span className={entry.exit_code === 0 ? "tone-mint" : "text-destructive"}>Exit {entry.exit_code}</span>}
              {!entry.complete && <span className="tone-mint">In progress</span>}
              <time dateTime={entry.at} className="mono">{time(entry.at)}</time>
            </div>
          </header>
          {entry.label && <pre className="codex-output-label">{entry.label}</pre>}
          {entry.text && <pre className="codex-output-text">{entry.text}</pre>}
        </section>
      })}
    </div>
  </div>
}
