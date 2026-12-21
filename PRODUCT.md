# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

Engineering leads and team operators supervising autonomous coding across a shared backlog. When they open the dashboard, their first job is to understand queue throughput and see which work is likely to run next. They also need enough context to investigate a stalled run, understand a retry, or check remaining capacity and token spend.

## Product Purpose

Symphony turns a shared Linear backlog into bounded Codex work. It dispatches eligible issues, runs each issue in an isolated workspace, and reconciles active sessions with the tracker. The dashboard gives operators a shared view of execution so they can understand work in flight and spot bottlenecks.

## Positioning

Symphony is a self-hosted orchestration service. A repository-owned workflow connects Linear issue eligibility, per-issue workspaces, and Codex execution. Operators can change dispatch policy in the workflow and observe its effects through the same dashboard.

## Operating Context

- Teams route work through Linear projects, issue states, and labels. Priority, issue age, and available slots influence dispatch order.
- Operators use the web dashboard to inspect running sessions, upcoming retries, tracker health, recent activity, and Codex usage. Refreshing the tracker requests an immediate poll and reconciliation.
- The deployment target is Docker. The shipped workflow defaults to 16 concurrent agents and a shared daily budget of 1 million tokens. Operators can configure capacity and budgets for their deployment.
- Workflow configuration lives in `WORKFLOW.md`. Operational access can require a dashboard token, and issue execution takes place in isolated workspaces.

## Capabilities and Constraints

- Current visibility includes running and retrying issues, retry timing and reasons, agent capacity, token usage, and rate limits when Codex supplies them.
- Queue throughput and next-up visibility are product priorities. The current dashboard shows running work and scheduled retries. A ranked view of fresh Linear candidates and historical throughput reporting are open product decisions.
- Issue detail can show the workspace, session metadata, recent activity, and errors. Linear remains the source of truth for issue status.
- Operator chat answers questions using current dispatch data and live Linear projects, issues, and labels. It can propose creating or editing an issue or posting a comment. Each proposal shows the target and changes and requires dashboard approval.
- Prefer evidence from the scheduler and tracker when describing state, ordering, or usage. Display missing usage or provider data explicitly.

## Configure operator chat

Chat uses the service's `CODEX_API_KEY` or `OPENAI_API_KEY` and optional `OPENAI_BASE_URL`. The endpoint must support the Responses API with function calling. Set `SYMPHONY_CHAT_MODEL` to a model available at that endpoint. The default is `gpt-5.4-mini`.

Live Linear reads use `LINEAR_API_KEY` and respect `LINEAR_PROJECT_SLUG` for issue and project access. Give the key issue write or comment permissions for the actions operators should be able to approve. Chat sends the question and relevant Symphony and Linear data to the configured model. Conversation history stays in the current dashboard tab.

## Brand Commitments

Use the name Symphony. Use direct operational language. Keep distinctions between issues, queued retries, agent sessions, capacity, and token usage clear.

## Evidence on Hand

- The shipped workflow is available in `deploy/WORKFLOW.md`. The dashboard and its API contract are in `dashboard/src` and `src/http.rs`.
- The running localhost preview demonstrates dashboard layout and empty states with Linear disconnected and agent execution disabled. It supplies no evidence of live throughput or production agent activity.

## Product Principles

1. Make queue movement legible first. Help operators understand work in flight, work waiting, and what can advance next.
2. Make blocked work actionable. Surface the issue, retry reason, next retry, and relevant session activity together.
3. Keep concurrency and spending visible. Show running slots and token use alongside the limits that affect dispatch.
4. Make the source and freshness of state clear. Operators should be able to distinguish tracker health, scheduling state, and reported provider usage.
