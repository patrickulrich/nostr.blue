#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export ANDROID_FLAVOR="${ANDROID_FLAVOR:-playstore}"
export ANDROID_APP_ID="${ANDROID_APP_ID:-com.nostr.blue}"
export ANDROID_GRADLE_VARIANT="${ANDROID_GRADLE_VARIANT:-${ANDROID_BUILD_MODE:-release}}"
export ANDROID_RUST_PROFILE="${ANDROID_RUST_PROFILE:-release}"
export ANDROID_PACKAGE_FORMAT=aab
export ANDROID_FEATURES="${ANDROID_FEATURES:-playstore}"
if [ "$ANDROID_GRADLE_VARIANT" = "debug" ]; then
    export ANDROID_ARTIFACT_NAME="${ANDROID_ARTIFACT_NAME:-nostrblue-android-play-store-debug}"
else
    export ANDROID_ARTIFACT_NAME="${ANDROID_ARTIFACT_NAME:-nostrblue-android-play-store-release}"
fi

exec "$SCRIPT_DIR/android-build-common.sh"
