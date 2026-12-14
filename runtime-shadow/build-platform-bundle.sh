#!/usr/bin/env bash
# Build only on a Linux host matching the target image. Accept trusted CI inputs.
set -euo pipefail
[[ $# == 4 && $(uname -s) == Linux ]] || {
  echo "usage: QL_BUNDLE_BASE_IMAGE=... $0 source.tar static production-root output" >&2
  exit 2
}
archive=$(realpath "$1")
assets=$(realpath "$2")
prod=$(realpath "$3")
out=$(realpath -m "$4")
tool=$(realpath "$(dirname "$0")/package-platform.cjs")
image=$(docker image inspect --format '{{.Id}}' "${QL_BUNDLE_BASE_IMAGE:?set the local target image}")
commit=$(git get-tar-commit-id < "$archive")
[[ $commit =~ ^[0-9a-f]{40}$ && -d $prod/node_modules && -f $assets/build-info.json ]]
[[ ! -e $out ]] || { echo 'Output already exists' >&2; exit 1; }
mkdir -p "$(dirname "$out")"
work=$(mktemp -d "$(dirname "$out")/.ql-native.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir "$work"/{root,output}
root="$work/root"
tar -xf "$archive" --no-same-owner -C "$root"
cmp "$root/package.json" "$prod/package.json"
cmp "$root/pnpm-lock.yaml" "$prod/pnpm-lock.yaml"
diff -qr "$root/patches" "$prod/patches"
[[ ! -e $root/static && ! -e $root/node_modules ]]
cp -a "$assets" "$root/static"
mkdir "$root/node_modules"
target=${CARGO_TARGET_DIR:-$work/target}
# Alpine 32-bit targets use musl 1.2 time64. Match the ABI of the C runtime
# for libc's calendar and file timestamps, including dates past 2038.
host=$(rustc -vV | sed -n 's/^host: //p')
case "$host" in
  arm-*-linux-musleabihf|armv7-*-linux-musleabihf)
    # Use the same pinned SQLite alignment fix as the ARM matrix.
    cc_var="CC_${host//-/_}"
    export QL_ARM_REAL_CC="${!cc_var:-${TARGET_CC:-${CC:-cc}}}"
    export "$cc_var=$root/runtime-shadow/sqlite-arm-cc.py"
    ;;
esac
case "$host" in
  arm-*-linux-musleabihf|armv7-*-linux-musleabihf|i686-*-linux-musl)
    export RUSTFLAGS="${RUSTFLAGS:-} --cfg libc_unstable_musl_v1_2"
    ;;
esac
QL_RUST_SOURCE_COMMIT=$commit cargo build --release --locked --target-dir "$target" \
  --manifest-path "$root/runtime-shadow/Cargo.toml"
# Verify the binary in the actual target environment before creating a record.
docker run --rm --network none --name "bundle-${work##*.}" \
  --user "$(id -u):$(id -g)" --entrypoint node -w /package \
  -e QL_RUST_SOURCE_COMMIT="$commit" -e QL_BUNDLE_BASE_IMAGE="$image" \
  -v "$root:/package" -v "$prod/node_modules:/package/node_modules:ro" \
  -v "$target/release/qinglong-runtime-shadow:/native:ro" \
  -v "$tool:/package-platform.cjs:ro" -v "$work/output:/out" \
  "$image" /package-platform.cjs
# Publish only after the standard archive round trip and SQLite probe pass.
mv -T "$work/output" "$out"
