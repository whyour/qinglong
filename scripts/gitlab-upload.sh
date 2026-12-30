#!/bin/sh
# Executed only by the official GitLab project. No token goes to GitHub.
set -eu
test "$CI_PROJECT_ID" = 39895802
: "${CI_JOB_TOKEN:?GitLab CI job required}"
registry=https://gitlab.com/api/v4/projects/39895802/packages/generic/qinglong-upgrades
test "$(wc -l < packages.tsv)" -eq 11
while read -r digest size source; do
  case "$digest" in *[!0-9a-f]*) exit 1 ;; esac
  test "${#digest}" -eq 64
  case "$size" in ''|*[!0-9]*) exit 1 ;; esac
  case "$source" in
    https://github.com/whyour/qinglong/releases/download/upgrade-rust-*/qinglong-*.tar.gz) ;;
    *) exit 1 ;;
  esac
  url="$registry/$digest/bundle.tar.gz"
  # Existing objects are immutable. Never upload again after a timeout or
  # overwrite an object whose public bytes do not match the release.
  code=$(curl -sSL --proto '=https' --max-time 90 --retry 2 --max-filesize "$size" -o public -w '%{http_code}' "$url")
  case "$code" in
    200) ;;
    404)
      curl -fsSL --proto '=https' --max-time 90 --retry 2 --max-filesize "$size" -o bundle "$source"
      test "$(wc -c < bundle)" -eq "$size"
      echo "$digest  bundle" | sha256sum -c -
      # No redirects or automatic retries on a credentialed PUT.
      uploaded=$(curl -sS --proto '=https' --max-time 90 -o /dev/null -w '%{http_code}' \
        --header "JOB-TOKEN: $CI_JOB_TOKEN" --upload-file bundle "$url")
      test "$uploaded" = 201 || { echo "GitLab upload HTTP $uploaded" >&2; exit 1; }
      curl -fsSL --proto '=https' --max-time 90 --retry 2 --max-filesize "$size" -o public "$url"
      ;;
    *) echo "GitLab lookup HTTP $code" >&2; exit 1 ;;
  esac
  test "$(wc -c < public)" -eq "$size"
  echo "$digest  public" | sha256sum -c -
done < packages.tsv
