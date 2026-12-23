#!/usr/bin/env bash
# Read-only release rehearsal. Never write registry tags or release pointers.
set -euo pipefail
root=${1:?expected the CI artifact directory}
[[ $GITHUB_SHA =~ ^[a-f0-9]{40}$ ]]
jq -e '(.include | length) == 11 and ([.include[].name] | unique | length) == 11' docker/targets.json >/dev/null
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
while read -r name platform; do
  for role in rust python311; do
    dir="$root/$role-$name-$GITHUB_SHA"
    (cd "$dir" && sha256sum -c SHA256SUMS)
    py=3.12
    if [[ $role == python311 ]]; then py=3.11; fi
    jq -e --arg sha "$GITHUB_SHA" --arg name "linux-$name" --arg platform "$platform" --arg py "$py" \
      'select(.role=="rust" and .revision==$sha and .probe.sourceCommit==$sha and .probe.target==$name and .platform==$platform and .python==$py)' \
      "$dir/image.json" >>"$tmp"
  done
  dir="$root/rust-$name-$GITHUB_SHA"
  archive="$dir/upgrade/qinglong-$GITHUB_SHA-linux-$name.tar.gz"
  jq -e --slurpfile image "$dir/image.json" --slurpfile compat "$root/python311-$name-$GITHUB_SHA/image.json" \
    --arg sha "$(sha256sum "$archive" | cut -d' ' -f1)" \
    '.sha256==$sha and $image[0].bundleSha256==$sha and .rustUpgrade.backendSha256==$image[0].binarySha256 and $compat[0].binarySha256==$image[0].binarySha256' \
    "$archive.json" >/dev/null
done < <(jq -r '.include[] | [.name, .platform] | @tsv' docker/targets.json)
jq -se 'select(length==22)' "$tmp" >release-inventory.json
