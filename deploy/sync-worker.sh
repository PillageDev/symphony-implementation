#!/bin/bash
set -euo pipefail

config_file=/etc/symphony-worker-sync.conf
runner=/usr/local/libexec/symphony-worker-sync
unit=symphony-worker-sync
binary=/usr/local/bin/symphony

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

runtime_settings() {
  docker exec "$1" sh -c '
    printf "%s\n" "$SYMPHONY_REMOTE_SSH" "${SYMPHONY_REMOTE_SSH_PORT:-22}" "${SYMPHONY_REMOTE_EXECUTABLE:-/usr/local/bin/symphony}"
  '
}

validate_runtime() {
  [[ $destination =~ ^[a-zA-Z0-9_.][a-zA-Z0-9_.-]*@[a-zA-Z0-9_:][a-zA-Z0-9_.:-]*$ ]] ||
    die "The production controller has no valid remote SSH destination."
  if [[ ! $port =~ ^[0-9]{1,5}$ ]] || (( 10#$port == 0 || 10#$port > 65535 )); then
    die "The production controller has no valid remote SSH port."
  fi
  [[ $worker =~ ^/[a-zA-Z0-9_./-]+$ && $worker != */ && $worker != */../* && $worker != */.. ]] ||
    die "The production controller has no valid remote worker executable."
}

production_containers() {
  docker ps -q --no-trunc \
    --filter "label=com.docker.compose.project=$project" \
    --filter "label=com.docker.compose.service=symphony" \
    --filter "health=healthy"
}

sync_worker() (
  local containers container current digest remote_digest staging remote_install
  containers=$(production_containers)
  if [[ -z $containers ]]; then
    printf '%s\n' "Waiting for a healthy production Symphony container."
    return
  fi
  [[ $containers != *$'\n'* ]] || die "Found multiple healthy controllers. Waiting for the rollout to finish."
  container=$containers
  current=$(runtime_settings "$container")
  [[ $current == "$destination"$'\n'"$port"$'\n'"$worker" ]] ||
    die "The production SSH destination or executable changed. Reinstall the updater from the current container."

  digest=$(docker exec "$container" sha256sum "$binary")
  digest=${digest%% *}
  [[ $digest =~ ^[0-9a-f]{64}$ ]] || die "Could not read the production worker checksum."
  staging=$(mktemp -d)
  trap 'if [[ -e $staging/known_hosts ]]; then unlink "$staging/known_hosts"; fi
    if [[ -e $staging/worker ]]; then unlink "$staging/worker"; fi
    rmdir "$staging"' EXIT
  docker exec "$container" printenv SYMPHONY_REMOTE_SSH_KNOWN_HOSTS >"$staging/known_hosts"
  [[ -s $staging/known_hosts ]] || die "No pinned SSH host key is configured."
  local -a ssh_args=(
    -F /dev/null -T -p "$port" -i "$identity"
    -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none
    -o StrictHostKeyChecking=yes -o GlobalKnownHostsFile=/dev/null
    -o "UserKnownHostsFile=$staging/known_hosts"
    -o ClearAllForwardings=yes -o ConnectTimeout=8 -o ServerAliveInterval=10 -o ServerAliveCountMax=3
  )
  remote_digest=$(ssh "${ssh_args[@]}" -- "$destination" \
    "if test -f '$worker'; then sha256sum -- '$worker'; fi")
  if [[ ${remote_digest%% *} == "$digest" ]]; then
    return
  fi

  docker exec "$container" cat "$binary" >"$staging/worker"
  current=$(sha256sum "$staging/worker")
  [[ ${current%% *} == "$digest" ]] || die "Production binary changed while it was being copied."
  [[ $(production_containers) == "$container" ]] || die "The controller changed during the sync. Retrying on the next timer run."
  remote_install=$(cat <<'REMOTE'
set -eu
parent=${worker%/*}
test -d "$parent"
tmp=$(mktemp "$parent/.symphony.XXXXXX")
trap 'if [ -e "$tmp" ]; then unlink "$tmp"; fi' EXIT
cat >"$tmp"
actual=$(sha256sum -- "$tmp")
test "${actual%% *}" = "$expected"
chmod 0755 "$tmp"
"$tmp" --version
mv -fT -- "$tmp" "$worker"
REMOTE
)
  ssh "${ssh_args[@]}" -- "$destination" \
    "worker='$worker'; expected='$digest'; $remote_install" <"$staging/worker" ||
    die "The worker could not verify or install the new binary."
  printf '%s\n' "Worker updated from the running production build."
)

install_timer() {
  local container=$1 labels current
  local -a runtime
  [[ $container =~ ^[0-9a-f]{12,64}$ ]] || die "Supply the running production container ID."
  identity=$(realpath -e -- "$2")
  [[ -f $identity ]] || die "The SSH identity file does not exist."
  labels=$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project"}} {{index .Config.Labels "com.docker.compose.service"}}' "$container")
  read -r project service <<<"$labels"
  [[ $project =~ ^[a-zA-Z0-9_-]+$ && $service == symphony ]] ||
    die "The container is not the Symphony Compose service."
  current=$(runtime_settings "$container")
  mapfile -t runtime <<<"$current"
  destination=${runtime[0]:-}
  port=${runtime[1]:-}
  worker=${runtime[2]:-}
  validate_runtime

  install -d -m 0755 -- /usr/local/libexec
  install -m 0755 -- "${BASH_SOURCE[0]}" "$runner"
  local staging
  staging=$(mktemp "${config_file}.XXXXXX")
  printf 'project=%q\nidentity=%q\ndestination=%q\nport=%q\nworker=%q\n' \
    "$project" "$identity" "$destination" "$port" "$worker" >"$staging"
  mv -fT -- "$staging" "$config_file"
  cat >"/etc/systemd/system/$unit.service" <<EOF
[Unit]
Description=Sync the Symphony SSH worker with production
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=$runner sync
TimeoutStartSec=180
UMask=0077
EOF
  cat >"/etc/systemd/system/$unit.timer" <<EOF
[Unit]
Description=Check for a new production Symphony worker every minute

[Timer]
OnCalendar=minutely
AccuracySec=10s
Persistent=true

[Install]
WantedBy=timers.target
EOF
  systemctl daemon-reload
  systemctl enable --now "$unit.timer"
  systemctl start "$unit.service"
}

main() {
  [[ $EUID == 0 ]] || die "Run this updater as root on the Dokploy host."
  case ${1:-} in
    install)
      [[ $# == 3 ]] || die "Usage: $0 install PRODUCTION_CONTAINER_ID SSH_IDENTITY_FILE"
      install_timer "$2" "$3"
      ;;
    sync)
      [[ $# == 1 && -f $config_file ]] || die "Install the worker updater first."
      # This root-owned file is generated by install_timer.
      # shellcheck disable=SC1090
      source "$config_file"
      validate_runtime
      sync_worker
      ;;
    *) die "Usage: $0 install PRODUCTION_CONTAINER_ID SSH_IDENTITY_FILE or $0 sync" ;;
  esac
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
  main "$@"
fi
