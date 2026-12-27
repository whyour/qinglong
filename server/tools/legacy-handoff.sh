#!/usr/bin/env bash
# One cold handback, using an existing named volume. Run on its Docker host.
# No Docker socket is mounted in either image. Never start or stop the source.
set -euo pipefail
if (( $# != 5 )); then
  echo "usage: $0 RUST_IMAGE_ID NODE_IMAGE_ID EXISTING_VOLUME ENV_FILE NAME" >&2
  exit 2
fi
rust=$1 node=$2 volume=$3 environment=$4 name=$5
gate="$(cd "$(dirname "$0")" && pwd -P)/legacy-node-entry.py"
[[ $rust =~ ^sha256:[a-f0-9]{64}$ && $node =~ ^sha256:[a-f0-9]{64}$ && $rust != "$node" ]]
[[ $volume =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]+$ && $name =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]+$ ]]
[[ -r $environment && -f $gate ]]
[[ $(docker volume inspect -f '{{.Name}}' "$volume") == "$volume" ]]
[[ $(docker image inspect -f '{{.Id}}' "$rust") == "$rust" ]]
[[ $(docker image inspect -f '{{.Id}}' "$node") == "$node" ]]
names=$(docker ps -a --format '{{.Names}}')
if grep -Fxq "$name" <<<"$names"; then
  echo "Choose an unused container name" >&2
  exit 1
fi
users=$(docker ps -q --filter "volume=$volume")
[[ -z $users ]] || { echo "Stop the source and disable automatic restarts first" >&2; exit 1; }

resources=(--pull=never --restart=no --network "${QL_HANDOFF_NETWORK:-bridge}")
if [[ -n ${QL_HANDOFF_CPUS:-} ]]; then resources+=(--cpus "$QL_HANDOFF_CPUS"); fi
if [[ -n ${QL_HANDOFF_MEMORY:-} ]]; then resources+=(--memory "$QL_HANDOFF_MEMORY" --memory-swap "$QL_HANDOFF_MEMORY"); fi
shared=(--env-file "$environment" --mount "type=volume,src=$volume,dst=/ql/data,volume-nocopy")
spool=${QL_HANDOFF_CRONTABS:-}
adapter="$(dirname "$gate")/legacy-crontab.py"
readonly_data="type=volume,src=$volume,dst=/ql/data,readonly,volume-nocopy"
protected=()
if [[ -n $spool ]]; then
  [[ $spool =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]+$ && $spool != "$volume" && -x $adapter ]]
  [[ $(docker volume inspect -f '{{.Name}}' "$spool") == "$spool" ]]
  [[ -z $(docker ps -q --filter "volume=$spool") ]] || { echo "Stop the original crond first" >&2; exit 1; }
  protected=(--mount "type=bind,src=$adapter,dst=/usr/local/bin/crontab,readonly")
  # Verify the real entrypoint's crontab resolution and both original volumes
  # before draining any queued command. Do not create an empty replacement.
  docker run --rm "${resources[@]}" --env-file "$environment" --mount "$readonly_data" \
    --mount "type=volume,src=$spool,dst=/etc/crontabs,readonly,volume-nocopy" "${protected[@]}" \
    --entrypoint /usr/local/bin/crontab "$node" --check
  shared+=(--mount "type=volume,src=$spool,dst=/etc/crontabs,volume-nocopy")
else
  docker run --rm "${resources[@]}" --mount "$readonly_data" \
    --mount "type=bind,src=$adapter,dst=/opt/ql-crontab.py,readonly" \
    --entrypoint python3 "$rust" -I /opt/ql-crontab.py --stock
fi
# A previous Rust image would ignore the drain switch and start a full panel.
# Verify the new CLI against this database before starting the one-shot process.
docker run --rm "${resources[@]}" --entrypoint /ql/bin/qinglong-runtime-shadow \
  --mount "type=volume,src=$volume,dst=/ql/data,readonly,volume-nocopy" \
  "$rust" --interrupted /ql/data/db/database.sqlite >/dev/null
docker run --rm "${resources[@]}" "${shared[@]}" \
  -e QL_RUST_NODE_TAKEOVER=offline -e QL_RUST_LEGACY_DRAIN=1 "$rust" >&2
unresolved=$(docker run --rm "${resources[@]}" --entrypoint /ql/bin/qinglong-runtime-shadow \
  --mount "type=volume,src=$volume,dst=/ql/data,readonly,volume-nocopy" \
  "$rust" --interrupted /ql/data/db/database.sqlite)
if [[ $unresolved != '[]' ]]; then
  printf 'Interrupted executions for review (not replayed) %s\n' "$unresolved" >&2
fi
users=$(docker ps -q --filter "volume=$volume")
[[ -z $users ]] || { echo "Volume claimed during handback" >&2; exit 1; }

if [[ -n $spool ]]; then
  [[ -z $(docker ps -q --filter "volume=$spool") ]] || { echo "Spool claimed during handback" >&2; exit 1; }
fi
# The old image must verify the final state itself. A zero exit alone is
# insufficient, for example after a container was stopped during recovery.
ports=()
if [[ -n ${QL_HANDOFF_PUBLISH:-} ]]; then ports=(-p "$QL_HANDOFF_PUBLISH"); fi
cid=$(docker run -d --name "$name" "${resources[@]}" "${shared[@]}" "${ports[@]}" "${protected[@]}" \
  --mount "type=bind,src=$gate,dst=/opt/ql-legacy-gate.py,readonly" \
  --entrypoint python3 "$node" -I /opt/ql-legacy-gate.py)
echo "$cid"
# Keep the resulting container and its logs available even on failure.
for ((attempt=0; attempt<90; attempt++)); do
  status=$(docker inspect --type=container -f '{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{end}}' "$cid")
  case "$status" in
    'true healthy')
      if [[ -n $spool ]]; then docker exec "$cid" /usr/local/bin/crontab --published; fi
      exit 0 ;;
    'true starting') sleep 1 ;;
    *) break ;;
  esac
done
echo "Legacy panel readiness not confirmed. Inspect $cid before attempting another switch." >&2
exit 1
