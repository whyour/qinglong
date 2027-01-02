#!/usr/bin/env bash
# Promote only the exact Docker archives that passed CI. The check path has no
# registry or Docker access, and resolves tags for the selected channel.
set -euo pipefail
mode=${1:?check, rehearse or publish}
root=${2:?verified artifact directory}
branch=${3:?develop, master or rc}
[[ $mode == check || $mode == rehearse || $mode == publish ]]
[[ $branch == develop || $branch == master || $branch == rc ]]
[[ $GITHUB_SHA =~ ^[a-f0-9]{40}$ ]]
version=$(jq -er '.version' package.json)
[[ $version == "$(awk '$1=="version:" {print $2; exit}' version.yaml)" ]]
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.-]+)?$ ]]
source_branch=$branch
if [[ $branch == rc ]]; then
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-rc\.(0|[1-9][0-9]*)$ ]]
  source_branch="codex/rust-$version"
fi
if [[ $mode == publish ]]; then
  if [[ $branch == rc ]]; then
    [[ $GITHUB_EVENT_NAME == workflow_dispatch ]]
  fi
  [[ $GITHUB_REPOSITORY == whyour/qinglong && $GITHUB_REF == refs/heads/"$source_branch" ]]
  [[ $GITHUB_EVENT_NAME == push || $GITHUB_EVENT_NAME == workflow_dispatch ]]
  [[ $branch == rc || $version != *-* ]]
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
roles=(rust)
if [[ $branch == master ]]; then roles+=(python311); fi
for role in "${roles[@]}"; do
  suffix=''
  tag=ql-rust-check
  if [[ $role == python311 ]]; then suffix=-311; tag=ql-rust-py311; fi
  for libc in musl glibc; do
    group=$role-$libc
    if [[ $branch == rc ]]; then
      tags=(rc)
      if [[ $libc == glibc ]]; then tags=(debian-rc); fi
    elif [[ $branch == develop ]]; then
      tags=(develop)
      if [[ $libc == glibc ]]; then tags=(debian-dev); fi
    else
      tags=("$version" latest)
      if [[ $libc == glibc ]]; then tags=("$version-debian" debian); fi
    fi
    for alias in "${tags[@]}"; do echo "$alias$suffix" >>"$work/$group.tags"; done
    jq -r --arg libc "$libc" '.include[]|select(.libc==$libc)|[.name,.platform]|@tsv' deploy/docker/targets.json >"$work/$group.targets"
    while read -r target platform; do
      path="$root/$role-$target-$GITHUB_SHA"
      ref="$tag:$target-$GITHUB_SHA"
      image=$(jq -er --arg ref "$ref" --arg platform "$platform" --arg sha "$GITHUB_SHA" '
        select(.tag==$ref and .platform==$platform and .revision==$sha and .ui==$sha)
        | .image | select(test("^sha256:[a-f0-9]{64}$"))' "$path/image.json")
      test -s "$path/image.tar.gz"
      printf '%s\t%s\t%s\t%s\t%s\n' "$target" "$platform" "$image" "$ref" "$path/image.tar.gz" >>"$work/$group.plan"
    done <"$work/$group.targets"
    cmp "$work/$group.targets" <(cut -f1,2 "$work/$group.plan")
    echo "$group $(wc -l < "$work/$group.plan") platforms -> $(xargs < "$work/$group.tags")"
  done
done
[[ $(cat "$work"/*.plan | wc -l) -eq $((11 * ${#roles[@]})) ]]
[[ $mode != check ]] || exit 0

# Stage by revision in both registries before moving any rolling tag.
if [[ $mode == rehearse ]]; then
  # The same two-destination path, confined to this runner. No registry
  # secrets or externally configurable destinations enter this job.
  repos=(127.0.0.1:5000/test/hub 127.0.0.1:5001/test/ghcr)
else
  repos=(docker.io/whyour/qinglong ghcr.io/whyour/qinglong)
fi
for plan in "$work"/*.plan; do
  group=$(basename "$plan" .plan)
  while read -r target platform image ref archive; do
    docker image load --input "$archive"
    actual=$(docker image inspect "$ref" | jq -er '.[0].Id')
    if [[ "$actual" != "$image" ]]; then
      echo "::error::Image ID mismatch for $ref: expected $image, loaded $actual" >&2
      exit 1
    fi
    for repo in "${repos[@]}"; do
      stage="$repo:build-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT-$group-$target"
      docker tag "$ref" "$stage"
      # Each archive contains one platform. The remote config digest must
      # still match the tested image before any rolling tag is updated.
      docker push "$stage" | tee "$work/push"
      digest=$(awk '/digest: sha256:/ {for(i=1;i<=NF;i++) if ($i=="digest:") print $(i+1)}' "$work/push")
      [[ $digest =~ ^sha256:[0-9a-f]{64}$ ]]
      docker buildx imagetools inspect --raw "$repo@$digest" >"$work/manifest"
      jq -e --arg image "$image" '.config.digest==$image' "$work/manifest" >/dev/null
      # Preserve ARM variants even when the engine normalizes image metadata.
      jq -n --arg digest "$digest" --arg platform "$platform" --argjson size "$(wc -c < "$work/manifest")" \
        --arg type "$(jq -er .mediaType "$work/manifest")" '
        ($platform|split("/")) as $p |
        {digest:$digest,size:$size,mediaType:$type,platform:({os:$p[0],architecture:$p[1]}+
          (if $p[2] then {variant:$p[2]} else {} end))}' >"$work/${repo%%/*}-$group-$target.json"
    done
    docker image rm --no-prune "$ref" "${repos[0]}:${stage##*:}" "${repos[1]}:${stage##*:}"
  done <"$plan"
done
for plan in "$work"/*.plan; do
  group=$(basename "$plan" .plan)
  for repo in "${repos[@]}"; do
    descriptors=("$work/${repo%%/*}-$group-"*.json)
    args=()
    for file in "${descriptors[@]}"; do args+=(--file "$file"); done
    jq -s 'map({digest,platform})|sort_by(.digest)' "${descriptors[@]}" >"$work/expected"
    while read -r alias; do
      if [[ $mode == publish ]]; then
        [[ $(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/$source_branch" --jq .object.sha) == "$GITHUB_SHA" ]]
      fi
      docker buildx imagetools create "${args[@]}" --tag "$repo:$alias"
      docker buildx imagetools inspect --raw "$repo:$alias" |
        jq -e --slurpfile expected "$work/expected" '(.manifests|map({digest,platform})|sort_by(.digest))==$expected[0]'
    done <"$work/$group.tags"
  done
done
