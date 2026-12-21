---
tracker:
  kind: linear
  provider:
    project_slug: $LINEAR_PROJECT_SLUG
  required_labels: [symphony]
  active_states: [Todo, In Progress]
  terminal_states: [Done, Closed, Canceled, Cancelled, Duplicate]
  done_state: Done
polling:
  interval_ms: 30000
workspace:
  root: $SYMPHONY_WORKSPACE_ROOT
  repositories: $SYMPHONY_REPOSITORIES
hooks:
  timeout_ms: 120000
  after_create: |
    set -eu
    if [ "${SYMPHONY_MANAGED_REPOSITORY:-}" = 1 ]; then exit 0; fi
    : "${SYMPHONY_REPOSITORY:?Set SYMPHONY_REPOSITORY or configure SYMPHONY_REPOSITORIES}"
    git -c protocol.file.allow=never -c protocol.ext.allow=never clone -- "$SYMPHONY_REPOSITORY" .
    printf '%s\n' '/.symphony-tmp/' >> .git/info/exclude
agent:
  max_concurrent_agents: $SYMPHONY_MAX_CONCURRENT_AGENTS
  max_turns: 4
  max_runs_per_issue: 3
  max_tokens_per_run: 250000
  max_daily_tokens: 1000000
codex:
  command: codex app-server
  turn_timeout_ms: 1800000
  stall_timeout_ms: 300000
server:
  host: 0.0.0.0
  port: 8080
---
Work on {{ issue.identifier }} in the current repository.

{{ issue.title }}

{{ issue.description }}

{% if attempt %}
Resume from the work already present in this isolated checkout.
{% endif %}

Read the repository instructions, implement the requested change, and perform the checks required by the repository. Keep changes scoped to the issue. Leave a clear handoff summarizing the result and any blockers for the operator.
