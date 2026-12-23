#!/usr/bin/env bash
# Never publish per-platform staging tags, static branches or upgrade indexes.
set -euo pipefail
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
auth="$work/auth.json"
case ${1:-publish} in
  rehearse)
    destinations=(127.0.0.1:5001/test/preview)
    printf '%s\n' '{"auths":{}}' >"$auth"
    ;;
  publish)
    [[ $GITHUB_REPOSITORY == whyour/qinglong && $GITHUB_ACTOR == whyour ]]
    [[ $GITHUB_EVENT_NAME == workflow_dispatch && $GITHUB_REF == refs/heads/codex/rust-develop-promotion ]]
    destinations=(docker.io/whyour/qinglong ghcr.io/whyour/qinglong)
    printf '%s' "$HUB_PASSWORD" | skopeo login --authfile "$auth" --username "$HUB_USER" --password-stdin docker.io
    printf '%s' "$GH_TOKEN" | skopeo login --authfile "$auth" --username "$GITHUB_ACTOR" --password-stdin ghcr.io
    unset HUB_PASSWORD
    ;;
  *) exit 2 ;;
esac
for pair in develop:rust develop-311:rust-311 debian-dev:debian-rust debian-dev-311:debian-rust-311; do
  source="docker://127.0.0.1:5000/test/hub:${pair%:*}"
  skopeo inspect --raw --tls-verify=false "$source" >"$work/expected"
  for dest in "${destinations[@]}"; do
    target="docker://$dest:${pair#*:}"
    tls=true
    if [[ $dest == 127.0.0.1:5001/test/preview ]]; then
      tls=false
    else
      [[ $(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/$GITHUB_REF_NAME" --jq .object.sha) == "$GITHUB_SHA" ]]
    fi
    # Skopeo 1.4 on the build runner supports --all. Require the read-back
    # index to retain every byte, including each child digest and ARM variant.
    skopeo copy --authfile "$auth" --src-tls-verify=false --dest-tls-verify="$tls" --all "$source" "$target"
    skopeo inspect --authfile "$auth" --tls-verify="$tls" --raw "$target" >"$work/published"
    cmp "$work/expected" "$work/published"
    echo "Verified $target $(sha256sum "$work/published" | cut -d' ' -f1)"
  done
done
