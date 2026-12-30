#!/usr/bin/env bash
# Publish content first. Never advertise a GitLab index until every archive
# can be downloaded anonymously and matches the rehearsed SHA-256.
set -euo pipefail
case "$GITHUB_REF_NAME" in develop|master) ;; *) exit 1 ;; esac
ref="upgrade-rust-$GITHUB_REF_NAME"
test "$GITHUB_REPOSITORY" = whyour/qinglong
test "$GITHUB_EVENT_NAME" = push
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
repo=git@gitlab.com:whyour/qinglong.git
previous=$(git ls-remote "$repo" "refs/heads/$ref" | cut -f1)
current="repos/$GITHUB_REPOSITORY/git/ref/heads/$GITHUB_REF_NAME"
test "$GITHUB_SHA" = "$(gh api "$current" --jq .object.sha)"
gh release download "$ref" -p latest.json -D "$dir"
cmp "$dir/latest.json" mirror/latest.json

bash scripts/stage-gitlab-upgrades.sh

# Keep binary archives out of both Git repositories. Only latest.json is tracked.
git init -q -b "$ref" "$dir"
git -C "$dir" add -- latest.json
git -C "$dir" -c user.name=github-actions -c user.email=github-actions@users.noreply.github.com commit -qm "Upgrade index $GITHUB_SHA"
test "$GITHUB_SHA" = "$(gh api "$current" --jq .object.sha)"
gh release download "$ref" -p latest.json -O - | cmp - mirror/latest.json
git -C "$dir" push -q --force-with-lease="refs/heads/$ref:$previous" "$repo" "HEAD:refs/heads/$ref"
curl -fsSL --proto '=https' --retry 3 --max-time 30 "https://gitlab.com/whyour/qinglong/-/raw/$ref/latest.json?sha=$GITHUB_SHA" | cmp - mirror/latest.json
