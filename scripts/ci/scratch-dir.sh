#!/usr/bin/env bash
# Allocate a writable scratch directory on `/mnt` when sufficient space is available
# (handling `/mnt`'s root:root ownership on Azure GitHub Actions VMs), falling back to
# `${RUNNER_TEMP:-/tmp}` on smaller VM SKUs or local machines.
#
# Usage:
#   SCRATCH_DIR="$(./scripts/ci/scratch-dir.sh sidecar-target)"
#
# Prints ONLY the resolved writable directory path on stdout.
set -euo pipefail

NAME="${1:-}"
if [ -z "$NAME" ]; then
  echo "ERROR: Usage: $0 <subdir-name>" >&2
  exit 2
fi

case "$NAME" in
  /*|*..*|*/*)
    echo "ERROR: <subdir-name> must be a single safe directory name (got '$NAME')." >&2
    exit 2
    ;;
esac

MIN_MNT_GB="${SCRATCH_MIN_MNT_GB:-15}"
AVAIL_GB="$(df --output=avail -BG /mnt 2>/dev/null | tail -n 1 | tr -dc '0-9' || true)"

if [ -d /mnt ] && [ -n "$AVAIL_GB" ] && [ "$AVAIL_GB" -ge "$MIN_MNT_GB" ]; then
  DIR="/mnt/${NAME}"
  if [ -w /mnt ]; then
    mkdir -p "$DIR"
  else
    sudo mkdir -p "$DIR"
    sudo chown "$(id -u):$(id -g)" "$DIR"
  fi
else
  BASE="${RUNNER_TEMP:-/tmp}"
  DIR="${BASE%/}/${NAME}"
  mkdir -p "$DIR"
fi

echo "$DIR"
