#!/usr/bin/env bash
# The short-lived branch contains only the transport manifest and CI scripts.
# Only GitLab runners have a write token. GitHub verifies anonymous access.
set -euo pipefail
[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ && "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]
test "$GITHUB_REPOSITORY" = whyour/qinglong
api=https://gitlab.com/api/v4/projects/39895802
repo=git@gitlab.com:whyour/qinglong.git
branch=ql-bundles-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT
ref=refs/heads/$branch
dir=$(mktemp -d)
commit=
cleanup() {
  if [[ -n "${commit:-}" ]]; then
    git -C "$dir" push -q --force-with-lease="$ref:$commit" "$repo" ":$ref" ||
      { echo "::error::Check GitLab $ref at $commit"; rm -rf "$dir"; return 1; }
  fi
  rm -rf "$dir"
}
trap cleanup EXIT
curl -fsS --retry 3 --max-time 25 "$api" | jq -e '.path_with_namespace=="whyour/qinglong" and .visibility=="public"'
git init -q -b "$branch" "$dir"
cp scripts/gitlab-upgrades.yml "$dir/.gitlab-ci.yml"
cp scripts/gitlab-upload.sh "$dir/upload.sh"
jq -er '.packages | if length==11 then .[] | [.sha256, .size, .url] | @tsv else error("incomplete channel") end' mirror/latest.json > "$dir/packages.tsv"
git -C "$dir" add -- .gitlab-ci.yml upload.sh packages.tsv
git -C "$dir" -c user.name=github-actions -c user.email=github-actions@users.noreply.github.com commit -qm "Verify native packages $branch"
git -C "$dir" push -q --force-with-lease="$ref:" "$repo" "HEAD:$ref"
commit=$(git -C "$dir" rev-parse HEAD)
echo "Waiting for $ref at $commit"
for i in {1..75}; do
  curl -fsS --retry 2 --max-time 20 "$api/pipelines?ref=$branch&sha=$commit" > "$dir/status"
  state=$(jq -r --arg ref "$branch" --arg sha "$commit" '[.[] | select(.ref==$ref and .sha==$sha)][0].status // "waiting"' "$dir/status")
  case "$state" in
    success) break ;;
    waiting|created|preparing|pending|running|waiting_for_resource) sleep 10 ;;
    *) echo "::error::GitLab pipeline $state"; exit 1 ;;
  esac
done
test "$state" = success || { echo "::error::GitLab pipeline timeout"; exit 1; }
while read -r digest size source; do
  [[ "$digest" =~ ^[a-f0-9]{64}$ ]]
  curl -fsSL --proto '=https' --retry 3 --max-time 90 --max-filesize "$size" \
    "$api/packages/generic/qinglong-upgrades/$digest/bundle.tar.gz" -o "$dir/check"
  echo "$digest  $dir/check" | sha256sum --check --status
done < "$dir/packages.tsv"
