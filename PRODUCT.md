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

Live Linear reads use `LINEAR_API_KEY` and respect `LINEAR_PROJECT_SLUG` for issue and project access. Give the key issue write or comment permissions for the actions operators should be able to approve. Chat sends the question and relevant Symphony and Linear data to the configured model. Threads, replies, and their text attachments are saved in Symphony’s state volume and shared across authenticated dashboard sessions. Saved proposals keep their previews and outcomes. Applying a proposal after reloading requires a fresh approval.

## Run coding sessions

Set `SYMPHONY_CODEX_MODEL` to the model ID used by new coding sessions. An empty value uses the Codex configuration on the machine running the session. `SYMPHONY_CHAT_MODEL` selects the dashboard chat model independently.

### Run coding sessions on another machine

The Dokploy service keeps Linear polling, scheduling, and the dashboard. When a remote worker is configured, it opens an SSH connection for the job. The worker runs Git, workflow hooks, Codex, and development commands on the VPS. Failed worker connections surface as failed attempts and follow the existing retry policy.

1. On the VPS, install Git, Bash, the Codex CLI, and the Symphony binary built from the same revision as the controller. Build Symphony with `cargo build --locked --release` and install `target/release/symphony` at `/usr/local/bin/symphony`, or set the executable path below. [Codex CLI installation](https://learn.chatgpt.com/docs/quickstart#codex-cli)
2. Use a dedicated unprivileged worker account. Create a private workspace directory owned by that account and configure its Git credentials for any private repositories. Use a separate SSH key for the controller. Its SSH client runs noninteractively, so use a key that can be loaded without a passphrase. Add the public key to the worker account's `authorized_keys`.

   ```text
   restrict,command="/usr/local/bin/symphony worker-stdio" ssh-ed25519 <public-key>
   ```

3. Add these values in Dokploy's **Symphony → Environment** and redeploy. Use the verified host key from the VPS. Put the SSH private key and known-hosts entry in single quotes to preserve literal values and multiline keys in the Compose environment file.

   ```dotenv
   SYMPHONY_CODEX_MODEL=gpt-5.4-mini
   SYMPHONY_REMOTE_SSH=symphony@dev.example.com
   SYMPHONY_REMOTE_SSH_PORT=22
   SYMPHONY_REMOTE_WORKSPACE_ROOT=/home/symphony/workspaces
   SYMPHONY_REMOTE_EXECUTABLE=/usr/local/bin/symphony
   SYMPHONY_REMOTE_SSH_KEY='<private key, including its header and footer>'
   SYMPHONY_REMOTE_SSH_KNOWN_HOSTS='dev.example.com ssh-ed25519 <verified host public key>'
   ```

   The port and executable default to `22` and `/usr/local/bin/symphony`. For a custom port, use `[host]:port` in the known-hosts entry. The VPS needs network access to the configured model endpoint. Symphony passes its configured Codex key to the remote app server over SSH for model authentication. The SSH key, Linear key, and dashboard token stay on the controller.

Remote mode uses the dashboard's GitHub repository routes, with a GitHub `SYMPHONY_REPOSITORY` as the fallback for single-project setups. Each issue gets a detached Git worktree backed by a private bare clone. Retries reuse that worktree. When Linear moves the issue to a terminal state, Symphony removes the worktree and its backing clone. Push or otherwise preserve the changes you need before moving an issue to a terminal state.

When an agent signals that its file changes and checks are ready, Symphony stages and commits the issue checkout with Git, then opens a pull request using GitHub CLI on the machine hosting the checkout. The worker needs GitHub credentials for pushing branches, creating pull requests, and merging them. Symphony waits for passing GitHub checks and marks the issue in Linear only after GitHub confirms the merge. The configured `tracker.done_state` defaults to `Done` and must match a completed state on the issue's team. Set it to `null` to disable automatic delivery for that workflow.

Use **Repositories → Clean finished worktrees** to remove leftover checkouts for terminal Linear issues. The cleanup checks the current tracker state and reports issues it skipped or could not clean.

For Dokploy hosts with SSH access to the worker, install the worker updater with `sudo bash deploy/sync-worker.sh install CONTAINER_ID SSH_IDENTITY_FILE`. It installs a systemd timer on the Dokploy host and starts the first sync. The timer uses the deployed Compose service's healthy container and pinned host key, and verifies the binary before replacing the worker executable. Run `sudo systemctl start symphony-worker-sync.service` for an immediate sync.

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
