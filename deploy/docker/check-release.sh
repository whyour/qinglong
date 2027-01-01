#!/usr/bin/env bash
# Read-only release rehearsal. Never write registry tags or release pointers.
set -euo pipefail
root=${1:?expected the CI artifact directory}
[[ $GITHUB_SHA =~ ^[a-f0-9]{40}$ ]]
jq -e '(.include | length) == 11 and ([.include[].name] | unique | length) == 11' deploy/docker/targets.json >/dev/null
roles=(rust)
if [[ ${GITHUB_REF:-} == refs/heads/master ]]; then roles+=(python311); fi
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
while read -r name platform; do
  for role in "${roles[@]}"; do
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
  if [[ ${#roles[@]} == 2 ]]; then
    jq -e --slurpfile image "$dir/image.json" '.binarySha256==$image[0].binarySha256' \
      "$root/python311-$name-$GITHUB_SHA/image.json" >/dev/null
  fi
  jq -e --slurpfile image "$dir/image.json" \
    --arg sha "$(sha256sum "$archive" | cut -d' ' -f1)" \
    '.sha256==$sha and $image[0].bundleSha256==$sha and .rustUpgrade.backendSha256==$image[0].binarySha256' \
    "$archive.json" >/dev/null
done < <(jq -r '.include[] | [.name, .platform] | @tsv' deploy/docker/targets.json)
jq -se --argjson count "$((11 * ${#roles[@]}))" 'select(length==$count)' "$tmp" >release-inventory.json
