#!/usr/bin/env bash
# Reclaim ~10–20 GiB on GitHub Actions Ubuntu runners by removing unused preinstalled
# toolchains from `/` (~14 GiB default free space).
#
# Usage:
#   ./scripts/ci/free-disk-space.sh [--keep-android]
#
# Safety: never removes Node.js (`/opt/hostedtoolcache/node`), JDK (`/usr/lib/jvm`),
# Google Chrome (`/usr/bin/google-chrome`), or ChromeDriver (`$CHROMEWEBDRIVER`).
set -euo pipefail

KEEP_ANDROID=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --keep-android)
      KEEP_ANDROID=1
      ;;
    -h|--help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument '$1'. Usage: $0 [--keep-android]" >&2
      exit 2
      ;;
  esac
  shift
done

echo "== disk before =="
df -h / /mnt 2>/dev/null || df -h /

REMOVE_PATHS=(
  /usr/share/dotnet
  /opt/ghc
  /usr/local/.ghcup
  /opt/hostedtoolcache/CodeQL
  /usr/share/swift
  /usr/local/share/powershell
)

if [ "$KEEP_ANDROID" -eq 0 ]; then
  REMOVE_PATHS+=(/usr/local/lib/android)
fi

for p in "${REMOVE_PATHS[@]}"; do
  if [ -e "$p" ]; then
    sudo rm -rf "$p"
  fi
done

# Julia installs under versioned `/usr/local/julia*` paths.
sudo rm -rf /usr/local/julia*

echo "== disk after =="
df -h / /mnt 2>/dev/null || df -h /
