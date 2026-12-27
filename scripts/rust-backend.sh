#!/usr/bin/env bash
# A source checkout must never acquire the production panel's data directory.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd -P)
builder=rust:1.90.0-slim-bookworm
runtime=ghcr.io/whyour/qinglong@sha256:f21a5ec0d8a6236b5640998b17fe9d62d40d9daa40c3dbbb0bb79a10f5d4ad75
mode=${1:?expected build, dev, front, smoke or benchmark}
shift
# Umi loads .env over process.env. Resolve the port once per launcher before
# that happens, with the same shell > .env.local > .env precedence for both.
if [[ $mode == dev || $mode == front ]]; then
  port=$(node --env-file-if-exists=.env --env-file-if-exists=.env.local -p 'process.env.BACK_PORT || 5700')
  [[ $port =~ ^[1-9][0-9]{0,4}$ && $port -le 65535 ]] || { echo 'Invalid BACK_PORT' >&2; exit 2; }
  if [[ $mode == front ]]; then
    export QL_DEV_BACK_PORT=$port
    exec max dev
  fi
fi
kind=${QL_RUST_BUILD:-auto}
# The qinglong-back static deployment consumes static/build from the legacy
# compiler. Never publish the native executable as a public static asset.
if [[ $mode == build && $kind == auto && ${VERCEL:-} == 1 ]]; then
  exec pnpm run build:back:legacy
fi
if [[ $kind == auto ]]; then
  if [[ $(uname -s) == Linux ]] && command -v cargo >/dev/null; then
    kind=native
  else
    kind=docker
  fi
fi
# Dev runs inside the supported Linux userspace even on macOS. Compile for
# that same userspace to avoid host libc or architecture mismatches.
if [[ $mode == dev ]]; then kind=docker; fi
case "$kind" in
  native) target=${CARGO_TARGET_DIR:-"$root/server/target"} ;;
  docker)
    command -v docker >/dev/null || { echo 'A local Linux Docker engine is required for this command.' >&2; exit 1; }
    cache="$root/.tmp/rust-dev"
    target="$cache/target"
    mkdir -p "$target" "$cache/cargo"
    ;;
  *) echo 'QL_RUST_BUILD must be auto, native or docker' >&2; exit 2 ;;
esac
export QL_RUST_SOURCE_COMMIT=${QL_RUST_SOURCE_COMMIT:-$(git rev-parse HEAD)}
profile=release
if [[ $mode == dev ]]; then profile=debug; fi
binary="$target/$profile/qinglong-server"

build_backend() {
  local flags=(build --locked --manifest-path server/Cargo.toml)
  if [[ $profile == release ]]; then flags+=(--release); fi
  if [[ $kind == native ]]; then
    cargo "${flags[@]}"
  else
    docker run --rm --user "$(id -u):$(id -g)" \
      --mount "type=bind,src=$root/server,dst=/src/server,readonly" \
      --mount "type=bind,src=$cache,dst=/cache" \
      -w /src -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target \
      -e QL_RUST_SOURCE_COMMIT -e CARGO_BUILD_JOBS -e CARGO_NET_OFFLINE \
      "$builder" cargo "${flags[@]}"
  fi
  test -x "$binary"
}

dev_backend() {
  local key name
  key=$(node -p 'require("node:crypto").createHash("sha256").update(process.cwd()).digest("hex").slice(0,16)')
  name="ql-dev-$key"
  build_backend
  echo "Rust development panel on 127.0.0.1:$port, data volume $name-data"
  exec docker run --rm --name "$name" --stop-timeout 30 \
    --publish "127.0.0.1:$port:5700" -e BIND_HOST=0.0.0.0 -e QL_SCHEDULER=node \
    -e QlBaseUrl -e TZ --mount "type=volume,src=$name-data,dst=/ql/data" \
    --mount "type=bind,src=$binary,dst=/ql/bin/qinglong-server,readonly" "$runtime"
}

case "$mode" in
  build) build_backend ;;
  dev) dev_backend ;;
  smoke|benchmark)
    build_backend
    script=test/runtime/panel.py
    output=
    args=()
    if [[ $mode == benchmark ]]; then
      script=scripts/benchmark-server.py
      for opt in "$@"; do
        case "$opt" in
          --output=*) output=${opt#--output=} ;;
          --) ;;
          *) args+=("$opt") ;;
        esac
      done
    fi
    if [[ $kind == docker ]]; then
      runner=(docker run --rm --network none --user "$(id -u):$(id -g)"
        -e QL_RUST_SOURCE_COMMIT --entrypoint python3
        --mount "type=bind,src=$binary,dst=/tmp/qinglong-server,readonly"
        --mount "type=bind,src=$root/$script,dst=/tmp/check.py,readonly"
        "$runtime" -I /tmp/check.py /tmp/qinglong-server)
    else
      runner=(python3 -I "$script" "$binary")
    fi
    if [[ -n $output ]]; then
      report=$("${runner[@]}" ${args[@]+"${args[@]}"})
      printf '%s\n' "$report" > "$output"
    else
      exec "${runner[@]}" ${args[@]+"${args[@]}"}
    fi
    ;;
  *) echo 'Unknown backend command' >&2; exit 2 ;;
esac
