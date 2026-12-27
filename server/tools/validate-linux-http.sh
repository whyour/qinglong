#!/usr/bin/env bash
# Execute the verified ELF against a throwaway volume on the Linux dev host.
set -euo pipefail
[[ $# -gt 0 && "$PWD" == /tmp/ql-native.???????? && "$PWD" == "${QL_DEV_FIXTURE:?}" ]]
profile=${QL_MATRIX_PROFILE:-debug}
[[ $profile == debug || $profile == release ]]
driver=$(realpath "$(dirname "$0")/target-http.py")
source_root=$(dirname "$(dirname "$(dirname "$driver")")")
export QL_MATRIX_DISPOSABLE=1
failures=0
for target in "$@"; do
  [[ "$target" =~ ^[a-z0-9_]+-unknown-linux-[a-z0-9]+$ ]]
  folder="$QL_MATRIX_WORK/$target"
  record="$folder/result.json"
  runner=$(python3 - "$record" "$target" "${QL_RUST_SOURCE_COMMIT:?}" "$profile" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
if not (data.get('profile', 'debug') == sys.argv[4] and data['ran'] and data['target'] == sys.argv[2] and data['commit'] == sys.argv[3]):
    raise ValueError("unverified target")
print((data['runner'] or [''])[0])
PY
)
  opts=()
  binary="$CARGO_TARGET_DIR/$target/$profile/qinglong-server"
  if [[ -n ${QL_MATRIX_PAYLOAD:-} ]]; then
    [[ $profile == release ]]
    binary="$QL_MATRIX_PAYLOAD/static/build/qinglong-runtime-shadow"
    [[ -x $binary && -s "$QL_MATRIX_PAYLOAD/static/dist/index.html" ]]
    opts+=(-v "$QL_MATRIX_PAYLOAD:/payload:ro")
    source_root="$QL_MATRIX_PAYLOAD/source"
  fi
  if [[ -n "$runner" ]]; then
    [[ "$runner" =~ ^qemu-[a-z0-9]+-static$ ]]
    opts+=(-v "$(command -v "$runner"):/qemu:ro")
  fi
  name="ql-mx-${PWD##*.}-$target"
  name=${name,,}
  # Clear any old success before a retry. A timeout also removes its own
  # container, even when the attached Docker client stops first.
  : >"$folder/http.json"
  idfile=$(mktemp -d "$folder/run.XXXXXXXX")
  if timeout -k 10 1400 docker run --rm --name "$name" --cidfile "$idfile/cid" \
    --network none --cpus 1 --memory 1g --memory-swap 1g --read-only --no-healthcheck \
    --tmpfs /tmp:rw,nosuid,nodev,size=64m -w /tmp --cap-drop=ALL --security-opt=no-new-privileges \
    -v "$record:/target.json:ro" -v "$binary:/native:ro" \
    -v "$source_root:/sources:ro" -v "$QL_SYSROOTS:/sysroots:ro" \
    -v "$driver:/target-http.py:ro" "${opts[@]}" -e QL_MATRIX_DISPOSABLE \
    --entrypoint python3 "${QL_BUNDLE_BASE_IMAGE:?}" -I /target-http.py >"$folder/http.log" 2>&1; then
    tail -1 "$folder/http.log" >"$folder/http.json"
    echo "$target HTTP OK"
  else
    if [[ -s "$idfile/cid" ]]; then
      docker rm -fv "$(cat "$idfile/cid")" >/dev/null 2>&1 || true
    fi
    echo "$target HTTP FAIL"
    tail -8 "$folder/http.log"
    failures=1
  fi
  rm -f -- "$idfile/cid"
  rmdir "$idfile"
done
exit "$failures"
