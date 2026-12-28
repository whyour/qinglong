#!/usr/bin/env bash
# This runs only after GitHub's rolling pointer matches the rehearsed index.
set -euo pipefail
case "$GITHUB_REF_NAME" in develop|master) ;; *) exit 1 ;; esac
ref="upgrade-rust-$GITHUB_REF_NAME"
test "$GITHUB_REPOSITORY" = whyour/qinglong
test "$GITHUB_EVENT_NAME" = push
test "$(wc -c <mirror/latest.sig)" -eq 64
test "$GITHUB_SHA" = "$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/$GITHUB_REF_NAME" --jq .object.sha)"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
gh release download "$ref" -p latest.json -D "$dir"
cmp "$dir/latest.json" mirror/latest.json
git init -q -b "$ref" mirror
git -C mirror add -f .
git -C mirror -c user.name=github-actions -c user.email=github-actions@users.noreply.github.com commit -qm "Upgrade snapshot $GITHUB_SHA"
# Scope the static repository credential to this push. Never embed it in a URL.
url=https://github.com/whyour/qinglong-static.git
previous=$(git ls-remote "$url" "refs/heads/$ref" | cut -f1)
auth=$(printf 'x-access-token:%s' "$STATIC_TOKEN" | base64 -w0)
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.https://github.com/.extraheader GIT_CONFIG_VALUE_0="Authorization: Basic $auth"
git -C mirror push -q --force-with-lease="refs/heads/$ref:$previous" "$url" "HEAD:refs/heads/$ref"
