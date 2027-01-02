#!/usr/bin/env bash
# Validate Android Digital Asset Links statement file (`/.well-known/assetlinks.json`)
# for both Android flavors (`com.nostr.blue` Play Store AAB and `com.nostr.blue.foss` FOSS APK).
#
# Modes:
#   ./scripts/verify-assetlinks.sh [path]           # Schema + format validation (warns on placeholders)
#   ./scripts/verify-assetlinks.sh --strict [path]  # Release/main gate: fails on any placeholder fingerprint
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

STRICT=0
TARGET_PATH="public/.well-known/assetlinks.json"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --strict)
            STRICT=1
            shift
            ;;
        *)
            TARGET_PATH="$1"
            shift
            ;;
    esac
done

if [ ! -f "$TARGET_PATH" ]; then
    echo "FAIL: Digital Asset Links file missing: $TARGET_PATH" >&2
    exit 1
fi

python3 - "$TARGET_PATH" "$STRICT" <<'PY'
import json
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
strict = sys.argv[2] == "1"

try:
    data = json.loads(path.read_text(encoding="utf-8"))
except Exception as exc:
    raise SystemExit(f"FAIL: {path} is not valid JSON: {exc}")

if not isinstance(data, list) or not data:
    raise SystemExit(f"FAIL: {path} must be a non-empty JSON array")

sha256_re = re.compile(r"^([0-9A-F]{2}:){31}[0-9A-F]{2}$")
required_packages = {"com.nostr.blue.foss"}
optional_packages = {"com.nostr.blue"}
seen_packages = set()
placeholders = []

for idx, entry in enumerate(data):
    if not isinstance(entry, dict):
        raise SystemExit(f"FAIL: entry {idx} in {path} must be an object")
    relations = entry.get("relation")
    if not isinstance(relations, list) or "delegate_permission/common.handle_all_urls" not in relations:
        raise SystemExit(
            f"FAIL: entry {idx} in {path} must declare delegate_permission/common.handle_all_urls"
        )
    target = entry.get("target")
    if not isinstance(target, dict):
        raise SystemExit(f"FAIL: entry {idx} in {path} missing target object")
    if target.get("namespace") != "android_app":
        raise SystemExit(f"FAIL: entry {idx} in {path} target.namespace must be android_app")
    pkg = target.get("package_name")
    if not isinstance(pkg, str) or not pkg:
        raise SystemExit(f"FAIL: entry {idx} in {path} missing target.package_name")
    seen_packages.add(pkg)

    fps = target.get("sha256_cert_fingerprints")
    if not isinstance(fps, list) or not fps:
        raise SystemExit(f"FAIL: entry {idx} ({pkg}) in {path} must provide at least one fingerprint")
    for fp in fps:
        if not isinstance(fp, str) or not fp.strip():
            raise SystemExit(f"FAIL: entry {idx} ({pkg}) in {path} has blank fingerprint")
        if fp.startswith("REPLACE_WITH_"):
            placeholders.append((pkg, fp))
        elif not sha256_re.match(fp):
            raise SystemExit(
                f"FAIL: entry {idx} ({pkg}) fingerprint {fp!r} is not uppercase colon-separated 32-byte SHA-256"
            )

missing_required = sorted(required_packages - seen_packages)
if missing_required:
    raise SystemExit(
        f"FAIL: {path} missing required Android package entries: {', '.join(missing_required)}"
    )

missing_optional = sorted(optional_packages - seen_packages)
if missing_optional:
    print(f"INFO: {path} omits optional Android package entries ({', '.join(missing_optional)}); add real Play App Signing SHA-256 when enabling Play Store App Links.")

if placeholders:
    msg = ", ".join(f"{pkg}={fp}" for pkg, fp in placeholders)
    if strict:
        raise SystemExit(
            f"FAIL: {path} still contains placeholder SHA-256 fingerprints ({msg}). "
            "Remove placeholder entries or populate real release signing SHA-256 fingerprints before releasing."
        )
    print(f"WARN: {path} contains placeholder SHA-256 fingerprints ({msg}) — strict release gate will block main/release merges until populated.")
else:
    pkgs = ", ".join(sorted(seen_packages))
    print(f"PASS: {path} verified with valid SHA-256 fingerprints ({pkgs}).")
PY
