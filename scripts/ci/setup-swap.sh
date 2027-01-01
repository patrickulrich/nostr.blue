#!/usr/bin/env bash
# Configure swap headroom on GitHub Actions Ubuntu runners (16 GiB RAM) so Fat LTO,
# test-profile rustc (~15–18.5 GiB RSS), and split Web builds never trip `systemd-oomd`.
#
# Prefers `/mnt/swapfile` (16 GiB) when `/mnt` has >= 20 GiB free so swap does not compete
# with `target/` on the ~14 GiB root volume; falls back to `/swapfile` (8 GiB) otherwise.
# Idempotent: swaps off any existing `/swapfile` or `/mnt/swapfile` before recreating so
# writing an active swapfile never fails with ETXTBSY.
set -euo pipefail

SWAP_MIN_MNT_GB="${SWAP_MIN_MNT_GB:-20}"
SWAP_SIZE_MNT="${SWAP_SIZE_MNT:-16G}"
SWAP_COUNT_MNT="${SWAP_COUNT_MNT:-16384}"
SWAP_SIZE_FALLBACK="${SWAP_SIZE_FALLBACK:-8G}"
SWAP_COUNT_FALLBACK="${SWAP_COUNT_FALLBACK:-8192}"

echo "== swap before =="
swapon --show || true
free -h

# Disable active swapfiles first — writing an active swapfile fails ETXTBSY on Ubuntu 24.04.
sudo swapoff /swapfile 2>/dev/null || true
sudo swapoff /mnt/swapfile 2>/dev/null || true
sudo rm -f /swapfile /mnt/swapfile

SWAP_FILE="/mnt/swapfile"
SWAP_SIZE="$SWAP_SIZE_MNT"
SWAP_COUNT="$SWAP_COUNT_MNT"

AVAIL_GB="$(df --output=avail -BG /mnt 2>/dev/null | tail -n 1 | tr -dc '0-9' || true)"
if [ ! -d /mnt ] || [ -z "$AVAIL_GB" ] || [ "$AVAIL_GB" -lt "$SWAP_MIN_MNT_GB" ]; then
  SWAP_FILE="/swapfile"
  SWAP_SIZE="$SWAP_SIZE_FALLBACK"
  SWAP_COUNT="$SWAP_COUNT_FALLBACK"
fi

echo "==> Creating ${SWAP_SIZE} swapfile at ${SWAP_FILE}..."
sudo fallocate -l "$SWAP_SIZE" "$SWAP_FILE" || sudo dd if=/dev/zero of="$SWAP_FILE" bs=1M count="$SWAP_COUNT" status=none
sudo chmod 600 "$SWAP_FILE"
sudo mkswap "$SWAP_FILE"
sudo swapon "$SWAP_FILE"

echo "== swap after =="
swapon --show
free -h
