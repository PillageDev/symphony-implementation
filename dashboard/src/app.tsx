import { ArrowRight, Eye, EyeOff, GitBranch, KeyRound, RefreshCw } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import type { CSSProperties, FormEvent, ReactNode } from "react"
import { ApiError, request, useResource } from "./api"
import type { Snapshot } from "./api"
import { ActivityPanel, Brand, Notice, OperationsSide } from "./components/operations"
import { DispatchQueue, QueueSummary } from "./components/dispatch-queue"
import { IssuePanel } from "./components/issue-panel"
import type { IssueSelection } from "./components/issue-panel"
import { RepositorySettingsPanel } from "./components/repository-settings"
import { OperatorChat } from "./components/operator-chat"
import { Alert, AlertDescription, AlertTitle } from "./components/ui/alert"
import { Button } from "./components/ui/button"
import { Input } from "./components/ui/input"
import { Field, FieldError, FieldLabel } from "./components/ui/field"
import { SidebarInset, SidebarProvider, SidebarTrigger } from "./components/ui/sidebar"
import { Spinner } from "./components/ui/spinner"
import { AgentSessions } from "./components/agent-sessions"
import { Usage } from "./components/usage"
import { WorkspaceSidebar } from "./components/workspace-sidebar"

function AuthForm({ onSuccess }: { onSuccess: () => void }) {
  const [token, setToken] = useState("")
  const [showToken, setShowToken] = useState(false)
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
    <main className="auth-page" id="dashboard-content" tabIndex={-1}>
      <section className="auth-panel" aria-labelledby="auth-title">
        <h1 id="auth-title">Unlock dashboard</h1>
        <p>Enter your dashboard token.</p>
        <form onSubmit={signIn}>
          <Field>
            <FieldLabel htmlFor="token">Dashboard token</FieldLabel>
            <div className="auth-input">
              <KeyRound size={17} aria-hidden="true" />
              <Input id="token" type={showToken ? "text" : "password"} name="token" autoComplete="current-password" required
                aria-describedby={message ? "sign-in-error" : undefined} aria-invalid={Boolean(message)}
                value={token} onChange={(event) => setToken(event.target.value)} />
              <Button variant="ghost" size="icon" type="button" onClick={() => setShowToken((visible) => !visible)}
                aria-label={showToken ? "Hide token" : "Show token"}>
                {showToken ? <EyeOff aria-hidden="true" /> : <Eye aria-hidden="true" />}
              </Button>
            </div>
            {message && <FieldError id="sign-in-error">{message}</FieldError>}
          </Field>
          <Button type="submit" className="surface-action auth-submit" disabled={!token || pending}>
            {pending ? "Signing in…" : "Continue to dashboard"}
            {pending ? <Spinner aria-hidden="true" /> : <ArrowRight size={16} aria-hidden="true" />}
          </Button>
        </form>
      </section>
    </main>
  )
}

const viewTitles = {
  "#overview": "Dispatch",
  "#sessions": "Agent sessions",
  "#usage": "Usage & limits",
  "#repositories": "Repositories",
  "#chat": "Operator chat",
}

function currentView() {
  const hash = window.location.hash
  return Object.hasOwn(viewTitles, hash) ? hash as keyof typeof viewTitles : "#overview"
}

function PageHeading({ title, subtitle, children }: { title: string; subtitle?: ReactNode; children?: ReactNode }) {
  return <header className="page-heading">
    <div>
      <div className="page-title-line">
        <SidebarTrigger className="workspace-trigger" aria-label="Toggle navigation" />
        <h1>{title}</h1>
      </div>
      {subtitle && <p>{subtitle}</p>}
    </div>
    {children}
  </header>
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
  const [hash, setHash] = useState(currentView)
  const [now, setNow] = useState(Date.now)
  const resource = useResource<Snapshot>(locked ? null : "state", revision)
  const snapshot = resource.data
  const needsAuth = locked || resource.status === "unauthorized"
  const showRepositories = hash === "#repositories"
  const showChat = hash === "#chat"
  const showDispatch = hash === "#overview"

  useEffect(() => {
    const interval = setInterval(() => {
      if (!document.hidden) setNow(Date.now())
    }, 1000)
    const updateHash = () => setHash(currentView())
    window.addEventListener("hashchange", updateHash)
    return () => {
      clearInterval(interval)
      window.removeEventListener("hashchange", updateHash)
    }
  }, [])

  useEffect(() => {
    main.current?.scrollIntoView({ block: "start" })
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
        <a href="#dashboard-content" className="skip-link">Skip to content</a>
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
    <SidebarProvider className="workspace-shell" style={{ "--sidebar-width": "13.75rem", "--sidebar-width-icon": "3.5rem" } as CSSProperties}>
      <a href="#dashboard-content" className="skip-link" onClick={(event) => {
        event.preventDefault()
        main.current?.focus()
      }}>Skip to content</a>
      <WorkspaceSidebar hash={hash} running={snapshot?.counts.running}
        routes={snapshot?.repository_routes && Object.keys(snapshot.repository_routes).length}
        connectionLabel={connectionLabel} connectionTone={connectionTone}
        canSignOut={Boolean(snapshot?.auth_required)} pending={pending} onSignOut={signOut} />
      <SidebarInset ref={main} className="dashboard" id="dashboard-content" tabIndex={-1}>
        {(showDispatch || showChat) && <PageHeading title={viewTitles[hash]}
          subtitle={showChat ? "Ask about project progress, agent activity, or Linear issues." : undefined}>
          {showDispatch && <div className="refresh-controls">
            <Button type="button" className="surface-action refresh-button" disabled={pending} onClick={refreshTracker}>
              {pending ? <Spinner aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
              {pending ? "Queuing…" : "Refresh"}
            </Button>
            <span className="refresh-message" role="status">{refreshMessage}</span>
          </div>}
        </PageHeading>}
        {resource.error && <Notice>{resource.error.message}</Notice>}
        {actionError && <Notice>{actionError}</Notice>}
        <section hidden={!showRepositories} aria-label="Repository settings">
          <RepositorySettingsPanel snapshot={snapshot} connected={connected}
            heading={(action) => <PageHeading title="Repositories">{action}</PageHeading>}
            onReload={() => setRevision((value) => value + 1)}
            onUnauthorized={() => { setLocked(true); setSelection(null) }} />
        </section>
        <section hidden={!showChat} aria-label="Operator chat">
          <OperatorChat available={snapshot?.chat_available === true} connected={connected}
            onUnauthorized={() => { setLocked(true); setSelection(null) }} />
        </section>
        {showDispatch && <div className="dispatch-stack">
          {snapshot?.repository_settings?.awaiting_routes && <Alert>
            <GitBranch aria-hidden="true" />
            <AlertTitle>Dispatch is waiting for a repository route</AlertTitle>
            <AlertDescription>
              <a className="font-medium text-primary underline underline-offset-3" href="#repositories">Configure repositories</a>
            </AlertDescription>
          </Alert>}
          <QueueSummary snapshot={snapshot} reachable={connected} now={now} />
          <DispatchQueue snapshot={snapshot} loading={resource.status === "loading" && !snapshot}
            reachable={connected} onSelect={selectIssue} />
          <aside className="dispatch-side" aria-label="Operations status">
            <OperationsSide snapshot={snapshot} />
            <ActivityPanel snapshot={snapshot} onSelect={selectIssue} />
          </aside>
        </div>}
        {hash === "#sessions" && <AgentSessions snapshot={snapshot} loading={resource.status === "loading" && !snapshot} now={now} onSelect={selectIssue}
          heading={(action) => <PageHeading title="Agent sessions">{action}</PageHeading>} />}
        {hash === "#usage" && <Usage snapshot={snapshot} onSelect={selectIssue}
          heading={(action) => <PageHeading title="Usage & limits">{action}</PageHeading>} />}
        <IssuePanel selection={selection} now={now} onClose={() => setSelection(null)} restoreFocus={() => {
          if (issueTrigger.current?.isConnected && issueTrigger.current.getClientRects().length) issueTrigger.current.focus()
          else main.current?.focus()
        }} />
      </SidebarInset>
    </SidebarProvider>
  )
}
