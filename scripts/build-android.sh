#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export ANDROID_FLAVOR="${ANDROID_FLAVOR:-mobile}"
export ANDROID_APP_ID="${ANDROID_APP_ID:-com.nostr.blue.foss}"
export ANDROID_GRADLE_VARIANT="${ANDROID_GRADLE_VARIANT:-${ANDROID_BUILD_MODE:-debug}}"
export ANDROID_RUST_PROFILE="${ANDROID_RUST_PROFILE:-release}"
export ANDROID_PACKAGE_FORMAT=apk
export ANDROID_FEATURES="${ANDROID_FEATURES:-mobile}"

exec "$SCRIPT_DIR/android-build-common.sh"
