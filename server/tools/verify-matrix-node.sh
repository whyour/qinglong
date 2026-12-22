#!/usr/bin/env bash
# Check the archived modules with a matching, independently verified runtime.
set -euo pipefail
[[ "$PWD" == /tmp/ql-native.???????? && "$PWD" == "$QL_DEV_FIXTURE" ]]
[[ $# == 2 && -d $2/node_modules && -f $2/pnpm-lock.yaml ]]
key=$1
source=$(realpath "$2")
probe=$(realpath "$(dirname "$0")/probe-matrix.cjs")
case "$key" in
  linux-x64-glibc|linux-x64-musl) cpu= ;;
  linux-arm64-*) cpu=aarch64 ;;
  linux-armv6-musl|linux-armv7-musl) cpu=arm ;;
  linux-ppc64-*) cpu=ppc64le ;;
  linux-s390x-*) cpu=s390x ;;
  linux-ia32-musl) cpu= ;;
  *) exit 2 ;;
esac
args=()
opts=()
if [[ "$key" == linux-x64-* ]]; then
  image=$QL_BUNDLE_BASE_IMAGE
  if [[ "$key" == linux-x64-musl ]]; then image=$QL_MATRIX_ALPINE_IMAGE; fi
  entry=node
else
  image=$QL_BUNDLE_BASE_IMAGE
  rt="$QL_MATRIX_RUNTIMES/$key"
  [[ -x $rt/node && -d $rt/lib ]]
  opts+=(-v "$rt:/runtime:ro" -e QL_NODE_FILE=/runtime/node)
  if [[ -n "$cpu" ]]; then
    opts+=(-v "$(command -v "qemu-$cpu-static"):/qemu:ro")
    entry=/qemu
    args=(-L /runtime -E LD_LIBRARY_PATH=/runtime/lib:/runtime/usr/lib)
    if [[ "$key" == linux-armv6-musl ]]; then args+=(-cpu arm1176); fi
    if [[ "$key" == linux-armv7-musl ]]; then args+=(-cpu cortex-a7); fi
  else
    entry=/runtime/lib/ld-musl-i386.so.1
    args=(--library-path /runtime/lib:/runtime/usr/lib)
  fi
  args+=(/runtime/node)
fi
if [[ "$key" == linux-armv6-musl ]]; then
  args+=(--no-opt --no-sparkplug --no-maglev)
fi
name="ql-abi-${PWD##*.}-$key"
idfile=$(mktemp -d "$PWD/abi-run.XXXXXXXX")
trap 'if [[ -s "$idfile/cid" ]]; then docker rm -fv "$(cat "$idfile/cid")" >/dev/null 2>&1 || true; fi
      rm -f -- "$idfile/cid"; rmdir "$idfile"' EXIT
timeout -k 10 600 docker run --rm --cidfile "$idfile/cid" --name "${name,,}" --network none --read-only --cpus 1 --memory 1g --memory-swap 1g \
  --no-healthcheck --cap-drop ALL --security-opt=no-new-privileges --tmpfs /tmp:nosuid,nodev,size=64m \
  -e QL_MATRIX_KEY="$key" -e NODE_OPTIONS='' -e NODE_PATH='' -w /source \
  -v "$source:/source:ro" -v "$probe:/probe.cjs:ro" "${opts[@]}" --entrypoint "$entry" \
  "$image" "${args[@]}" /probe.cjs
