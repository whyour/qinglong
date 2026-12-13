#!/usr/bin/env bash
set -eu
identity="$1"
steps="$2"
printf 'START %s %s\n' "$identity" "${EPOCHREALTIME/.}"
checksum=0
for ((index = 0; index < steps; index++)); do
  checksum=$(( (checksum * 33 + index) % 104729 ))
done
for ((line = 0; line < 32; line++)); do
  printf 'LINE %s %s %s\n' "$identity" "$line" "$checksum"
done
printf 'DONE %s\n' "$identity"
