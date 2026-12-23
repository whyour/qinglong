#!/usr/bin/env bash
# Never select artifacts from a fork, a PR run, a failed run or the current SHA.
set -euo pipefail
api="repos/$GITHUB_REPOSITORY/actions"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
# Only the two trusted branches can supply a production baseline. A non-release
# push may also reuse a successful candidate from its own branch.
branches=(develop master)
if [[ $GITHUB_EVENT_NAME == push && $GITHUB_REF_NAME != develop && $GITHUB_REF_NAME != master ]]; then
  branches=("$GITHUB_REF_NAME" develop master)
elif [[ $GITHUB_REF_NAME == master ]]; then
  branches=(master develop)
fi
for branch in "${branches[@]}"; do
  workflow=build-docker-image.yml
  if [[ $branch != master && $branch != develop ]]; then workflow=rust-candidate.yml; fi
  gh api -X GET "$api/runs" -f branch="$branch" -f event=push -f status=success -F per_page=60 >"$scratch/list"
  jq -r --arg path ".github/workflows/$workflow" --arg branch "$branch" '
    .workflow_runs[] | select(.path == $path and .head_branch == $branch) | .id
  ' "$scratch/list" >>"$scratch/ids"
done
# Initial cutover before either production branch has ever built Rust.
# A reviewed, pinned run can also be supplied after a very long release gap.
echo "${QL_BASELINE_RUN:-51280562593}" >>"$scratch/ids"
while read -r id; do
  [[ $id =~ ^[0-9]+$ && $id -lt $GITHUB_RUN_ID ]] || continue
  gh api "$api/runs/$id" >"$scratch/run"
  if ! jq -e --arg repo "$GITHUB_REPOSITORY" --arg sha "$GITHUB_SHA" '
    .head_repository.full_name==$repo and .repository.full_name==$repo and
    .event=="push" and .conclusion=="success" and .head_sha!=$sha and
    (.head_sha|test("^[0-9a-f]{40}$")) and
    (.path==".github/workflows/build-docker-image.yml" or .path==".github/workflows/rust-candidate.yml")
  ' "$scratch/run" >/dev/null; then continue; fi
  sha=$(jq -er .head_sha "$scratch/run")
  attempt=$(jq -er .run_attempt "$scratch/run")
  gh api "$api/runs/$id/artifacts?per_page=100" >"$scratch/assets"
  for prefix in baseline rust; do
    if jq -e --arg sha "$sha" --arg prefix "$prefix" --argjson targets "$TARGETS" '
      [$targets.include[] | $prefix+"-"+.name+"-"+$sha] as $required |
      [.artifacts[] | select(.expired==false and .size_in_bytes>0 and .workflow_run.head_sha==$sha) | .name] as $live |
      ($required | length)==11 and ($required - $live | length)==0 and
      ($live | index("release-inventory-"+$sha)!=null)
    ' "$scratch/assets" >/dev/null; then
      printf 'run=%s\nsha=%s\nbuild=%s-%s\nprefix=%s\n' "$id" "$sha" "$id" "$attempt" "$prefix" >> "$GITHUB_OUTPUT"
      echo "Selected $sha from $id ($prefix)"
      exit 0
    fi
  done
done <"$scratch/ids"
echo '::error::No complete, successful Rust baseline. Pin an independently verified QL_BASELINE_RUN.'
exit 1
