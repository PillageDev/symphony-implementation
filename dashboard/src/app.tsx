import { ArrowRight, Eye, EyeOff, GitBranch, KeyRound, RefreshCw, RotateCcw } from "lucide-react"
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react"
import type { CSSProperties, FormEvent, ReactNode } from "react"
import { ApiError, request, useResource } from "./api"
import type { Snapshot } from "./api"
import { Brand, Notice } from "./components/operations"
import { DispatchQueue, QueueSummary } from "./components/dispatch-queue"
import { IssuePanel } from "./components/issue-panel"
import type { IssueSelection } from "./components/issue-panel"
import { RepositorySettingsPanel } from "./components/repository-settings"
import { RunSettingsPanel } from "./components/run-settings"
import { Alert, AlertDescription, AlertTitle } from "./components/ui/alert"
import { Button } from "./components/ui/button"
import { Input } from "./components/ui/input"
import { Field, FieldError, FieldLabel } from "./components/ui/field"
import { SidebarInset, SidebarProvider, SidebarTrigger } from "./components/ui/sidebar"
import { Spinner } from "./components/ui/spinner"
import { AgentSessions } from "./components/agent-sessions"
import { Usage } from "./components/usage"
import { WorkspaceSidebar } from "./components/workspace-sidebar"

const OperatorChat = lazy(() => import("./components/operator-chat").then(({ OperatorChat }) => ({ default: OperatorChat })))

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
  "#chat": "Threads",
  "#settings": "Settings",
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
  const [threadCount, setThreadCount] = useState(0)
  const [selection, setSelection] = useState<IssueSelection | null>(null)
  const issueTrigger = useRef<HTMLElement | null>(null)
  const main = useRef<HTMLElement | null>(null)
  const [locked, setLocked] = useState(false)
  const [pending, setPending] = useState(false)
  const [actionMessage, setActionMessage] = useState("")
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
    if (!actionMessage) return
    const timer = setTimeout(() => setActionMessage(""), 7000)
    return () => clearTimeout(timer)
  }, [actionMessage])

  async function dispatchAction(action: "refresh" | "pause" | "resume" | "retry" | { identifier: string; runOnce?: boolean }) {
    if (pending) return
    setPending(true)
    setActionMessage("")
    setActionError("")
    try {
      if (action === "refresh") {
        const response = await request<{ coalesced: boolean }>("refresh", { method: "POST" })
        setActionMessage(response.coalesced ? "A tracker sync is already queued." : "Tracker sync queued.")
      } else if (action === "retry") {
        const { count } = await request<{ count: number }>("retries/now", { method: "POST" })
        setActionMessage(count === 0 ? "No failed runs to queue." : `${count} ${count === 1 ? "retry" : "retries"} queued.${paused ? " Resume dispatch to start them." : ""}`)
      } else if (typeof action === "object") {
        const { identifier, runOnce } = action
        if (runOnce) {
          await request<void>(`retries/${encodeURIComponent(identifier)}/run-once`, { method: "POST" })
          setActionMessage(`One run queued for ${identifier}.${paused ? " Resume dispatch to start it." : ""}`)
        } else {
          await request<void>(`dispatch/${encodeURIComponent(identifier)}`, {
            method: "POST", headers: { "Content-Type": "application/json" }, body: "null",
          })
          setActionMessage(`${identifier} dispatched.`)
        }
      } else {
        const paused = action === "pause"
        await request<void>("dispatch/pause", {
          method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ paused }),
        })
        setActionMessage(paused ? "New runs paused." : "Dispatch resumed.")
      }
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        setLocked(true)
        setSelection(null)
      } else {
        setActionError(cause instanceof ApiError ? cause.message : "Couldn’t confirm the action. Check the queue and try again.")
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
      setActionMessage("")
      setLocked(true)
    } catch (cause) {
      setActionError(cause instanceof ApiError ? cause.message : "Couldn’t sign out. Try again.")
    } finally {
      setPending(false)
    }
  }

  function selectIssue(identifier: string, source: HTMLElement, title?: string, url?: string | null, failureId?: string) {
    issueTrigger.current = source
    setSelection({ identifier, title, url, failureId })
  }

  function selectOutput(identifier: string, outputId: string, source: HTMLElement) {
    issueTrigger.current = source
    setSelection({ identifier, outputId })
  }

  const connected = resource.status === "ready"
  const lockDashboard = useCallback(() => {
    setLocked(true)
    setSelection(null)
  }, [])
  const paused = snapshot?.dispatch_paused === true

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
    <SidebarProvider className="workspace-shell" style={{ "--sidebar-width": "15rem", "--sidebar-width-icon": "3.5rem" } as CSSProperties}>
      <a href="#dashboard-content" className="skip-link" onClick={(event) => {
        event.preventDefault()
        main.current?.focus()
      }}>Skip to content</a>
      <WorkspaceSidebar hash={hash} running={snapshot?.counts.running} threads={threadCount}
        routes={snapshot?.repository_routes && Object.keys(snapshot.repository_routes).length}
        canSignOut={Boolean(snapshot?.auth_required)} pending={pending} onSignOut={signOut} />
      <SidebarInset ref={main} className={showDispatch ? "dashboard dispatch-page" : showChat ? "dashboard chat-dashboard" : "dashboard"} id="dashboard-content" tabIndex={-1}>
        {showDispatch && <PageHeading title={viewTitles[hash]}>
          {showDispatch && <div className="refresh-controls">
            <Button type="button" variant="secondary" disabled={!connected || pending}
              onClick={() => void dispatchAction(paused ? "resume" : "pause")}>
              {paused ? "Resume" : "Pause"}
            </Button>
            <Button type="button" className="surface-action refresh-button" disabled={pending}
              onClick={() => void dispatchAction("refresh")}>
              <RefreshCw size={16} aria-hidden="true" /> Refresh
            </Button>
            <span className="refresh-message" role="status">{actionMessage}</span>
          </div>}
        </PageHeading>}
        {resource.error && <Notice>{resource.error.message}</Notice>}
        {actionError && <Notice>{actionError}</Notice>}
        {showDispatch && snapshot?.health?.last_error && <Notice>{snapshot.health.last_error}</Notice>}
        <section className="dashboard-view repositories-view" hidden={!showRepositories} aria-label="Repository settings">
          <RepositorySettingsPanel snapshot={snapshot} connected={connected}
            heading={(action) => <PageHeading title="Repositories">{action}</PageHeading>}
            onReload={() => setRevision((value) => value + 1)}
            onUnauthorized={() => { setLocked(true); setSelection(null) }} />
        </section>
        <section className="dashboard-view" hidden={hash !== "#settings"} aria-label="Run settings">
          <RunSettingsPanel configuration={snapshot?.run_settings} connected={connected}
            heading={(action) => <PageHeading title="Settings">{action}</PageHeading>}
            onReload={() => setRevision((value) => value + 1)}
            onUnauthorized={lockDashboard} />
        </section>
        <section className="dashboard-view" hidden={!showChat} aria-label="Operator chat">
          <Suspense fallback={<p className="m-6 flex items-center gap-2 text-sm text-muted-foreground" role="status">
            <Spinner aria-hidden="true" /> Loading threads…
          </p>}>
            <OperatorChat active={showChat} available={snapshot?.chat_available === true} connected={connected} snapshot={snapshot} now={now}
              onThreadCount={setThreadCount} onIssue={selectIssue}
              onUnauthorized={lockDashboard} />
          </Suspense>
        </section>
        {showDispatch && <div className="dispatch-stack dashboard-view">
          {snapshot?.repository_settings?.awaiting_routes && <Alert>
            <GitBranch aria-hidden="true" />
            <AlertTitle>Dispatch is waiting for a repository route</AlertTitle>
            <AlertDescription>
              <a className="font-medium text-primary underline underline-offset-3" href="#repositories">Configure repositories</a>
            </AlertDescription>
          </Alert>}
          <QueueSummary snapshot={snapshot} reachable={connected} now={now} />
          <DispatchQueue snapshot={snapshot} loading={resource.status === "loading" && !snapshot}
            reachable={connected} pending={pending} onSelect={selectIssue}
            onDispatch={(identifier) => void dispatchAction({ identifier })} />
        </div>}
        {hash === "#sessions" && <div className="dashboard-view">
          <AgentSessions snapshot={snapshot} loading={resource.status === "loading" && !snapshot} now={now} onSelect={selectIssue}
            onOutput={selectOutput}
            canRunOnce={connected && !pending} onRunOnce={(identifier) => void dispatchAction({ identifier, runOnce: true })}
            heading={(tabs) => <PageHeading title="Agent sessions">
              {tabs && <div className="flex flex-wrap items-center gap-2">
                {tabs}
                <div className="refresh-controls">
                  <Button type="button" variant="secondary" size="sm"
                    disabled={!connected || pending || !snapshot?.retrying.some((issue) => issue.error && !issue.expedited && !issue.held)}
                    onClick={() => void dispatchAction("retry")}>
                    <RotateCcw aria-hidden="true" /> Retry all now
                  </Button>
                  <span className="refresh-message" role="status">{actionMessage}</span>
                </div>
              </div>}
            </PageHeading>} />
        </div>}
        {hash === "#usage" && <div className="dashboard-view">
          <Usage snapshot={snapshot} onSelect={selectIssue}
            heading={(action) => <PageHeading title="Usage & limits">{action}</PageHeading>} />
        </div>}
        <IssuePanel selection={selection} now={now} snapshot={snapshot} onClose={() => setSelection(null)} restoreFocus={() => {
          if (issueTrigger.current?.isConnected && issueTrigger.current.getClientRects().length) issueTrigger.current.focus()
          else main.current?.focus()
        }} />
      </SidebarInset>
    </SidebarProvider>
  )
}
