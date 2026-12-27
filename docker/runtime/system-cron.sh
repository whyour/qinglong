#!/usr/bin/env bash
# Stale dispatches must not bypass Rust's transaction and single-instance gate.
echo 'Unclaimed system dispatch' >&2
exit 1
