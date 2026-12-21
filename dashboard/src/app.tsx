import { ArrowRight, GitBranch, LockKeyhole, RefreshCw } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import type { CSSProperties, FormEvent } from "react"
import { ApiError, request, useResource } from "./api"
import type { Snapshot } from "./api"
import { time } from "./format"
import { ActivityPanel, Brand, IssueSessions, Notice, OperationsSide, StatusBadge, UsagePanel } from "./components/operations"
import { DispatchQueue, QueueSummary } from "./components/dispatch-queue"
import { IssuePanel } from "./components/issue-panel"
import type { IssueSelection } from "./components/issue-panel"
import { RepositorySettingsPanel } from "./components/repository-settings"
import { OperatorChat } from "./components/operator-chat"
import { Alert, AlertDescription, AlertTitle } from "./components/ui/alert"
import { Button } from "./components/ui/button"
import { Card } from "./components/ui/card"
import { Input } from "./components/ui/input"
import { Field, FieldError, FieldLabel } from "./components/ui/field"
import { Separator } from "./components/ui/separator"
import { SidebarInset, SidebarProvider, SidebarTrigger } from "./components/ui/sidebar"
import { Spinner } from "./components/ui/spinner"
import { WorkspaceSidebar } from "./components/workspace-sidebar"

function AuthForm({ onSuccess }: { onSuccess: () => void }) {
  const [token, setToken] = useState("")
  const [pending, setPending] = useState(false)
  const [message, setMessage] = useState("")

  async function signIn(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!token || pending) return
    setPending(true)
    setMessage("")
    try {
      await request<void>("auth", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ token }),
      })
      setToken("")
      onSuccess()
    } catch (cause) {
      setMessage(cause instanceof ApiError && cause.status === 401
        ? "The dashboard token was rejected. Check the token and try again."
        : cause instanceof ApiError ? cause.message : "Couldn’t reach Symphony. Try again.")
    } finally {
      setPending(false)
    }
  }

  return (
    <main className="shell auth-page" id="overview" tabIndex={-1}>
      <Card className="panel auth-panel" aria-labelledby="auth-title">
        <span className="metric-icon auth-icon"><LockKeyhole size={23} /></span>
        <h1 id="auth-title">Sign in to Symphony</h1>
        <p>Enter your dashboard token to view agent operations.</p>
        <form onSubmit={signIn}>
          <Field>
            <FieldLabel htmlFor="token">Dashboard token</FieldLabel>
            <Input id="token" type="password" name="token" autoComplete="current-password" required
              aria-describedby={message ? "sign-in-error" : undefined}
              value={token} onChange={(event) => setToken(event.target.value)} />
            {message && <FieldError id="sign-in-error">{message}</FieldError>}
          </Field>
          <Button type="submit" disabled={!token || pending}>
            {pending ? "Signing in…" : "Sign in"}
            {pending ? <Spinner aria-hidden="true" /> : <ArrowRight size={15} aria-hidden="true" />}
          </Button>
        </form>
      </Card>
    </main>
  )
}

export function App() {
  const [revision, setRevision] = useState(0)
  const [selection, setSelection] = useState<IssueSelection | null>(null)
  const issueTrigger = useRef<HTMLElement | null>(null)
  const main = useRef<HTMLElement | null>(null)
  const [locked, setLocked] = useState(false)
  const [pending, setPending] = useState(false)
  const [refreshMessage, setRefreshMessage] = useState("")
  const [actionError, setActionError] = useState("")
  const [hash, setHash] = useState(() => window.location.hash || "#overview")
  const [now, setNow] = useState(Date.now)
  const resource = useResource<Snapshot>(locked ? null : "state", revision)
  const snapshot = resource.data
  const needsAuth = locked || resource.status === "unauthorized"
  const showRepositories = hash === "#repositories"
  const showChat = hash === "#chat"
  const showDispatch = !showRepositories && !showChat

  useEffect(() => {
    const interval = setInterval(() => {
      if (!document.hidden) setNow(Date.now())
    }, 1000)
    const updateHash = () => setHash(window.location.hash || "#overview")
    window.addEventListener("hashchange", updateHash)
    return () => {
      clearInterval(interval)
      window.removeEventListener("hashchange", updateHash)
    }
  }, [])

  useEffect(() => {
    if (hash === "#repositories" || hash === "#chat") {
      main.current?.scrollIntoView({ block: "start" })
    } else if (hash === "#sessions" || hash === "#usage") {
      document.getElementById(hash.slice(1))?.scrollIntoView({ block: "start" })
    }
  }, [hash])

  useEffect(() => {
    if (!refreshMessage) return
    const timer = setTimeout(() => setRefreshMessage(""), 7000)
    return () => clearTimeout(timer)
  }, [refreshMessage])

  async function refreshTracker() {
    if (pending) return
    setPending(true)
    setRefreshMessage("")
    setActionError("")
    try {
      const response = await request<{ coalesced: boolean }>("refresh", { method: "POST" })
      setRefreshMessage(response.coalesced ? "A tracker sync is already queued." : "Tracker sync queued.")
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        setLocked(true)
        setSelection(null)
      } else {
        setActionError(cause instanceof ApiError ? cause.message : "Couldn’t queue a tracker sync. Try again.")
      }
    } finally {
      setPending(false)
      setRevision((value) => value + 1)
    }
  }

  async function signOut() {
    if (pending) return
    setPending(true)
    setActionError("")
    try {
      await request<void>("auth", { method: "DELETE" })
      setSelection(null)
      setRefreshMessage("")
      setLocked(true)
    } catch (cause) {
      setActionError(cause instanceof ApiError ? cause.message : "Couldn’t sign out. Try again.")
    } finally {
      setPending(false)
    }
  }

  function selectIssue(identifier: string, source: HTMLElement, title?: string, url?: string | null) {
    issueTrigger.current = source
    setSelection({ identifier, title, url })
  }

  const connected = resource.status === "ready"
  const connectionLabel = connected ? "Service connected" : resource.status === "error" ? "Service reconnecting" : "Service connecting"
  const connectionTone = connected ? "success" : resource.status === "error" ? "warning" : "muted"

  if (needsAuth) {
    return (
      <div className="auth-shell">
        <a href="#overview" className="skip-link">Skip to content</a>
        <header className="auth-brand"><Brand /></header>
        <AuthForm onSuccess={() => {
          setSelection(null)
          setLocked(false)
          setActionError("")
          setRevision((value) => value + 1)
        }} />
      </div>
    )
  }

  return (
    <SidebarProvider className="workspace-shell" style={{ "--sidebar-width": "12.25rem", "--sidebar-width-icon": "3.5rem" } as CSSProperties}>
      <a href={showChat ? "#chat" : showRepositories ? "#repositories" : "#overview"} className="skip-link">Skip to content</a>
      <WorkspaceSidebar
        hash={hash}
        connectionLabel={connectionLabel}
        connectionTone={connectionTone}
        canSignOut={Boolean(snapshot?.auth_required)}
        pending={pending}
        onSignOut={signOut}
      />
      <SidebarInset ref={main} className="dashboard" id="overview" tabIndex={-1}>
        <header className="page-heading">
          <div className="page-title-area">
            <div className="page-title-line">
              <SidebarTrigger className="workspace-trigger" aria-label="Toggle navigation" />
              <Separator orientation="vertical" className="heading-separator" />
              <h1>{showChat ? "Operator chat" : showRepositories ? "Repositories" : "Dispatch"}</h1>
              <div className="mobile-connection"><StatusBadge tone={connectionTone}>{connectionLabel}</StatusBadge></div>
            </div>
            <p>{showChat ? "Ask about project progress, agent activity, or Linear issues." : showRepositories
              ? snapshot?.health?.tracker_scope === "workspace" ? "Entire Linear workspace" : "Configure the repositories Symphony works in."
              : snapshot ? <>Snapshot at <time dateTime={snapshot.generated_at}>{time(snapshot.generated_at)}</time></> : "Waiting for the first service snapshot"}</p>
          </div>
          {showDispatch && <div className="refresh-controls">
            <Button type="button" className="refresh-button" disabled={pending} onClick={refreshTracker}>
              {pending ? <Spinner aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
              {pending ? "Queuing…" : "Refresh tracker"}
            </Button>
            <span className="refresh-message" role="status">{refreshMessage}</span>
          </div>}
        </header>
        {resource.error && <Notice>{resource.error.message}</Notice>}
        <section id="repositories" tabIndex={-1} className={showRepositories ? "scroll-mt-4" : "hidden"} aria-label="Repository settings">
          <RepositorySettingsPanel snapshot={snapshot} connected={connected}
            onReload={() => setRevision((value) => value + 1)}
            onUnauthorized={() => { setLocked(true); setSelection(null) }} />
        </section>
        <section id="chat" tabIndex={-1} hidden={!showChat} aria-label="Operator chat">
          <OperatorChat available={snapshot?.chat_available === true} connected={connected}
            onUnauthorized={() => { setLocked(true); setSelection(null) }} />
        </section>
        <div className={showDispatch ? "contents" : "hidden"}>
          {actionError && <Notice>{actionError}</Notice>}
          {snapshot?.repository_settings?.awaiting_routes && <Alert className="mb-4">
            <GitBranch aria-hidden="true" />
            <AlertTitle>Dispatch is waiting for a repository route</AlertTitle>
            <AlertDescription>
              <a className="font-medium text-primary underline underline-offset-3" href="#repositories">Configure repositories</a>
            </AlertDescription>
          </Alert>}
          <QueueSummary snapshot={snapshot} reachable={connected} />
          <div className="dispatch-layout">
            <div className="dispatch-main">
              <DispatchQueue
                snapshot={snapshot}
                loading={resource.status === "loading" && !snapshot}
                reachable={connected}
              />
              <IssueSessions snapshot={snapshot} loading={resource.status === "loading"} now={now} onSelect={selectIssue} />
            </div>
            <aside className="dispatch-side" aria-label="Operations status">
              <OperationsSide snapshot={snapshot} />
              <ActivityPanel snapshot={snapshot} onSelect={selectIssue} />
            </aside>
          </div>
          <UsagePanel snapshot={snapshot} />
          <IssuePanel selection={selection} now={now} onClose={() => setSelection(null)} restoreFocus={() => {
            if (issueTrigger.current?.isConnected) issueTrigger.current.focus()
            else main.current?.focus()
          }} />
        </div>
      </SidebarInset>
    </SidebarProvider>
  )
}
