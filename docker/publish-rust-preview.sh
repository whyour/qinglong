#!/usr/bin/env bash
# Copy the complete rehearsed indexes, including ARM variants, without
# publishing intermediate build tags, static branches or upgrade indexes.
set -euo pipefail
[[ $GITHUB_REPOSITORY == whyour/qinglong && $GITHUB_ACTOR == whyour ]]
[[ $GITHUB_EVENT_NAME == workflow_dispatch && $GITHUB_REF == refs/heads/codex/rust-develop-promotion ]]
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
auth="$work/auth.json"
printf '%s' "$HUB_PASSWORD" | skopeo login --authfile "$auth" --username "$HUB_USER" --password-stdin docker.io
printf '%s' "$GH_TOKEN" | skopeo login --authfile "$auth" --username "$GITHUB_ACTOR" --password-stdin ghcr.io
unset HUB_PASSWORD
for pair in develop:rust develop-311:rust-311 debian-dev:debian-rust debian-dev-311:debian-rust-311; do
  source="docker://127.0.0.1:5000/test/hub:${pair%:*}"
  skopeo inspect --raw --tls-verify=false "$source" >"$work/expected"
  for registry in docker.io ghcr.io; do
    target="docker://$registry/whyour/qinglong:${pair#*:}"
    [[ $(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/$GITHUB_REF_NAME" --jq .object.sha) == "$GITHUB_SHA" ]]
    skopeo copy --authfile "$auth" --src-tls-verify=false --all --preserve-digests "$source" "$target"
    skopeo inspect --authfile "$auth" --raw "$target" >"$work/published"
    cmp "$work/expected" "$work/published"
    echo "Verified $target $(sha256sum "$work/published" | cut -d' ' -f1)"
  done
done
