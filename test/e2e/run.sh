#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
: "${QL_UI_IMAGE:?Set QL_UI_IMAGE to the local Qinglong image to test}"
export QL_UI_IMAGE
results=${QL_UI_OUTPUT:-$(mktemp -d "${TMPDIR:-/tmp}/ql-ui-results.XXXXXXXX")}
mkdir -p "$results"
results=$(cd "$results" && pwd)
printf 'UI E2E results: %s\n' "$results"

pages_status=0
QL_UI_OUTPUT="$results/pages" node "$here/pages/run.mjs" || pages_status=$?
export PANEL_IMAGE="$QL_UI_IMAGE"
export E2E_OUTPUT_DIR="$results/settings"
export E2E_CPUS="${QL_UI_CPUS:-1}"
export E2E_MEMORY="${QL_UI_MEMORY:-512m}"
if [[ -n "${QL_PLAYWRIGHT:-}" ]]; then export PLAYWRIGHT_MODULE="$QL_PLAYWRIGHT"; fi
if [[ -n "${QL_BROWSER:-}" ]]; then export BROWSER_EXECUTABLE="$QL_BROWSER"; fi
settings_status=0
bash "$here/settings/run.sh" || settings_status=$?
printf '{"pagesExit":%d,"settingsExit":%d}\n' "$pages_status" "$settings_status" | tee "$results/status.json"
[[ "$pages_status" -eq 0 && "$settings_status" -eq 0 ]]
