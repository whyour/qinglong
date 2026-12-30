#!/usr/bin/env bash
# Publish content first. Never advertise a GitLab index until every archive
# can be downloaded anonymously and matches the rehearsed SHA-256.
set -euo pipefail
case "$GITHUB_REF_NAME" in develop|master) ;; *) exit 1 ;; esac
ref="upgrade-rust-$GITHUB_REF_NAME"
test "$GITHUB_REPOSITORY" = whyour/qinglong
test "$GITHUB_EVENT_NAME" = push
: "${GITLAB_TOKEN:?Missing GitLab package write token}"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
repo=git@gitlab.com:whyour/qinglong.git
registry=https://gitlab.com/api/v4/projects/39895802/packages/generic/qinglong-upgrades
previous=$(git ls-remote "$repo" "refs/heads/$ref" | cut -f1)
current="repos/$GITHUB_REPOSITORY/git/ref/heads/$GITHUB_REF_NAME"
test "$GITHUB_SHA" = "$(gh api "$current" --jq .object.sha)"
gh release download "$ref" -p latest.json -D "$dir"
cmp "$dir/latest.json" mirror/latest.json

files=(mirror/*.tar.gz)
test "${#files[@]}" -eq 11
for path in "${files[@]}"; do
  digest=$(basename "$path" .tar.gz)
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]]
  echo "$digest  $path" | sha256sum --check --status
  url="$registry/$digest/bundle.tar.gz"
  # Never forward a write token on redirects or blindly retry a PUT.
  code=$(curl -sS -L --proto '=https' --retry 3 --max-time 90 -w '%{http_code}' -o "$dir/check" "$url")
  if [[ "$code" == 404 ]]; then
    status=$(curl -sS --proto '=https' --max-time 120 -o /dev/null -w '%{http_code}' \
      --header "PRIVATE-TOKEN: $GITLAB_TOKEN" --upload-file "$path" "$url")
    [[ "$status" == 201 ]] || { echo "::error::GitLab package upload HTTP $status"; exit 1; }
    curl -fsSL --proto '=https' --retry 3 --max-time 90 -o "$dir/check" "$url"
  elif [[ "$code" != 200 ]]; then
    echo "::error::GitLab package lookup HTTP $code"; exit 1
  fi
  echo "$digest  $dir/check" | sha256sum --check --status
done
unset GITLAB_TOKEN

# Keep binary archives out of both Git repositories. Only latest.json is tracked.
git init -q -b "$ref" "$dir"
git -C "$dir" add -- latest.json
git -C "$dir" -c user.name=github-actions -c user.email=github-actions@users.noreply.github.com commit -qm "Upgrade index $GITHUB_SHA"
test "$GITHUB_SHA" = "$(gh api "$current" --jq .object.sha)"
gh release download "$ref" -p latest.json -O - | cmp - mirror/latest.json
git -C "$dir" push -q --force-with-lease="refs/heads/$ref:$previous" "$repo" "HEAD:refs/heads/$ref"
curl -fsSL --proto '=https' --retry 3 --max-time 30 "https://gitlab.com/whyour/qinglong/-/raw/$ref/latest.json?sha=$GITHUB_SHA" | cmp - mirror/latest.json
