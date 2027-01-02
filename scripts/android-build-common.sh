#!/bin/bash
set -euo pipefail

if ! command -v python3 >/dev/null 2>&1; then
    echo "ERROR: python3 is required but not found; please install Python 3" >&2
    exit 1
fi

# Keep this fallback in sync with ANDROID_NDK_HOME/ANDROID_SDK_ROOT auto-discovery
# and any documented NDK_VERSION setup in project docs.
NDK_FALLBACK_VERSION="${NDK_FALLBACK_VERSION:-27.0.12077973}"

require_file() {
    local path="$1"
    local message="$2"
    if [ ! -f "$path" ]; then
        echo "ERROR: $message: $path" >&2
        exit 1
    fi
}

require_files() {
    local missing=()
    if [ $(( $# % 2 )) -ne 0 ]; then
        echo "ERROR: require_files expects path/label argument pairs" >&2
        exit 1
    fi

    while [ "$#" -gt 1 ]; do
        local path="$1"
        local label="$2"
        shift 2
        if [ ! -f "$path" ]; then
            missing+=("$label: $path")
        fi
    done

    if [ "${#missing[@]}" -gt 0 ]; then
        echo "ERROR: Missing required Android launcher assets:" >&2
        for entry in "${missing[@]}"; do
            echo "  - $entry" >&2
        done
        exit 1
    fi
}

sync_overlay_dir() {
    local src_dir="$1"
    local dest_dir="$2"
    shift 2

    mkdir -p "$dest_dir"

    if command -v rsync >/dev/null 2>&1; then
        local rsync_args=(--archive --delete)
        local preserve
        for preserve in "$@"; do
            rsync_args+=(--filter="P $preserve")
        done
        rsync "${rsync_args[@]}" "$src_dir"/ "$dest_dir"/
        return
    fi

    local path rel preserve skip
    while IFS= read -r -d '' path; do
        rel="${path#"$dest_dir"/}"
        skip=0
        for preserve in "$@"; do
            if [ "$rel" = "$preserve" ] || [[ "$preserve" == "$rel/"* ]]; then
                skip=1
                break
            fi
        done
        if [ "$skip" -eq 1 ]; then
            continue
        fi
        if [ ! -e "$src_dir/$rel" ]; then
            rm -rf "$path"
        fi
    done < <(find "$dest_dir" -mindepth 1 -depth -print0 2>/dev/null)

    while IFS= read -r -d '' path; do
        rel="${path#"$src_dir"/}"
        if [ -d "$path" ]; then
            mkdir -p "$dest_dir/$rel"
        else
            mkdir -p "$dest_dir/$(dirname "$rel")"
            cp "$path" "$dest_dir/$rel"
        fi
    done < <(find "$src_dir" -mindepth 1 -print0)
}

copy_overlay_dir() {
    local src_dir="$1"
    local dest_dir="$2"

    mkdir -p "$dest_dir"

    if command -v rsync >/dev/null 2>&1; then
        rsync --archive "$src_dir"/ "$dest_dir"/
        return
    fi

    local path rel
    while IFS= read -r -d '' path; do
        rel="${path#"$src_dir"/}"
        if [ -d "$path" ]; then
            mkdir -p "$dest_dir/$rel"
        else
            mkdir -p "$dest_dir/$(dirname "$rel")"
            cp "$path" "$dest_dir/$rel"
        fi
    done < <(find "$src_dir" -mindepth 1 -print0)
}

patch_kotlin_app_id_imports() {
    local kotlin_dir="$1"
    local app_id="$2"
    python3 - "$kotlin_dir" "$app_id" <<'PY'
from pathlib import Path
import re
import sys

kotlin_dir = Path(sys.argv[1])
app_id = sys.argv[2]
for kt_file in sorted(kotlin_dir.rglob("*.kt")):
    content = kt_file.read_text(encoding="utf-8")
    updated = re.sub(
        r'^import com\.nostr\.blue(?:\.foss)?\.R$',
        f'import {app_id}.R',
        content,
        flags=re.MULTILINE,
    )
    updated = re.sub(
        r'^typealias BuildConfig = com\.nostr\.blue(?:\.foss)?\.BuildConfig$',
        f'typealias BuildConfig = {app_id}.BuildConfig',
        updated,
        flags=re.MULTILINE,
    )
    if updated != content:
        kt_file.write_text(updated, encoding="utf-8")
PY
}

version_field() {
    local field="$1"
    awk -v field="$field" '
        /^\[package\]$/ { in_package = 1; next }
        /^\[/ && in_package { exit }
        in_package && $0 ~ ("^" field " = \"") {
            sub("^" field " = \"", "")
            sub("\"$", "")
            print
            exit
        }
    ' "$PROJECT_ROOT/Cargo.toml"
}

dioxus_config_field() {
    local section="$1"
    local field="$2"
    awk -v section="$section" -v field="$field" '
        $0 == "[" section "]" { in_section = 1; next }
        /^\[/ && in_section { exit }
        in_section && $0 ~ ("^" field " = ") {
            value = $0
            sub("^" field " = ", "", value)
            gsub(/^"|"$/, "", value)
            print value
            exit
        }
    ' "$DIOXUS_CONFIG"
}

version_code_from_semver() {
    local version="$1"
    version="${version%%+*}"
    version="${version%%-*}"
    IFS=. read -r major minor patch <<EOF
$version
EOF
    if [ -z "$major" ] || [ -z "$minor" ] || [ -z "$patch" ]; then
        echo "ERROR: Unsupported Cargo.toml version format: $version" >&2
        exit 1
    fi

    if ! [[ "$major" =~ ^[0-9]+$ && "$minor" =~ ^[0-9]+$ && "$patch" =~ ^[0-9]+$ ]]; then
        echo "ERROR: version_code_from_semver requires numeric major.minor.patch segments, got: $version" >&2
        exit 1
    fi

    if [ "$minor" -ge 100 ] || [ "$patch" -ge 100 ]; then
        echo "ERROR: version_code_from_semver requires minor and patch to be less than 100, got: $version" >&2
        exit 1
    fi

    local version_code=$((major * 10000 + minor * 100 + patch))
    if [ "$version_code" -gt 2147483647 ]; then
        echo "ERROR: version_code_from_semver exceeds Android versionCode max (2147483647): $version -> $version_code" >&2
        exit 1
    fi

    echo "$version_code"
}

verify_gradle_value() {
    local label="$1"
    local expected="$2"
    local pattern="$3"
    local actual
    actual=$(sed -n "s/$pattern/\\1/p" "$GRADLE_APP" | head -n1)
    if [ "$actual" != "$expected" ]; then
        echo "ERROR: $label mismatch in generated Gradle config. Expected '$expected', found '$actual'" >&2
        exit 1
    fi
}

write_android_local_properties() {
    local local_properties="$DX_ANDROID/local.properties"
    local sdk_root="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME}/Android/Sdk}}"
    local ndk_dir=""

    if [ -n "${ANDROID_NDK_HOME:-}" ]; then
        ndk_dir="$ANDROID_NDK_HOME"
    elif [ -d "$sdk_root/ndk" ]; then
        ndk_dir="$sdk_root/ndk"
    fi

    mkdir -p "$DX_ANDROID"
    {
        printf 'sdk.dir=%s\n' "$(printf '%s' "$sdk_root" | sed 's/\\/\\\\/g')"
        printf 'ndk.dir=%s\n' "$(printf '%s' "$ndk_dir" | sed 's/\\/\\\\/g')"
    } >"$local_properties"
    echo "Wrote Android SDK config: $local_properties"
}

normalize_gradle_properties() {
    local gradle_properties="$DX_ANDROID/gradle.properties"
    [ -f "$gradle_properties" ] || return
    python3 - "$gradle_properties" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
lines = path.read_text().splitlines()
filtered = [
    line for line in lines
    if line.strip() != "android.defaults.buildfeatures.buildconfig=true"
]

for line in ["android.javaCompile.suppressSourceTargetDeprecationWarning=true"]:
    if line not in filtered:
        filtered.append(line)

path.write_text("\n".join(filtered) + "\n")
PY
    echo "Normalized Gradle properties"
}

require_env() {
    local name="$1"
    if [ -z "${!name:-}" ]; then
        echo "ERROR: Required environment variable is missing: $name" >&2
        exit 1
    fi
}

cleanup() {
    if [ -n "${DIOXUS_CONFIG_BACKUP:-}" ] && [ -f "${DIOXUS_CONFIG_BACKUP}" ]; then
        mv "${DIOXUS_CONFIG_BACKUP}" "$DIOXUS_CONFIG"
    fi
}

backup_dioxus_config() {
    if [ -z "${DIOXUS_CONFIG_BACKUP:-}" ]; then
        local candidate="${DIOXUS_CONFIG}.bak"
        if [ -e "$candidate" ]; then
            echo "ERROR: Existing backup found at $candidate (likely from an interrupted previous build)." >&2
            echo "  Refusing to overwrite it with a potentially mutated $DIOXUS_CONFIG." >&2
            echo "  Inspect 'git diff Dioxus.toml', then restore the backup with:" >&2
            echo "    mv \"$candidate\" \"$DIOXUS_CONFIG\"" >&2
            echo "  or remove \"$candidate\" once you have verified $DIOXUS_CONFIG is clean." >&2
            exit 1
        fi
        DIOXUS_CONFIG_BACKUP="$candidate"
        cp -p "$DIOXUS_CONFIG" "$DIOXUS_CONFIG_BACKUP"
    fi
}

stage_android_flavor() {
    local flavor_dir="$PROJECT_ROOT/android/flavors/$ANDROID_FLAVOR"
    if [ ! -d "$flavor_dir" ]; then
        echo "ERROR: Android flavor directory not found: $flavor_dir" >&2
        exit 1
    fi
    local gradle_deps_file="$flavor_dir/gradle-deps.txt"
    require_file "$gradle_deps_file" "Flavor Gradle dependencies file not found"

    FLAVOR_STAGE_DIR="$PROJECT_ROOT/target/android-flavor-stage/$ANDROID_FLAVOR"
    mkdir -p "$FLAVOR_STAGE_DIR"
    STAGED_MANIFEST="$FLAVOR_STAGE_DIR/AndroidManifest.xml"
    STAGED_MAIN_ACTIVITY="$FLAVOR_STAGE_DIR/MainActivity.kt"

    python3 - "$PROJECT_ROOT/android/AndroidManifest.xml" "$flavor_dir" "$STAGED_MANIFEST" "$ANDROID_FLAVOR" <<'PY'
from pathlib import Path
import os
import re
import sys
import xml.etree.ElementTree as ET

base_path = Path(sys.argv[1])
flavor_dir = Path(sys.argv[2])
out_path = Path(sys.argv[3])
flavor = sys.argv[4]

WEB_CLIENT_ID = "665414552910-b0b9mu4guac4bk9hdoc751uqqmd6irum.apps.googleusercontent.com"
ANDROID_CLIENT_ID_RE = re.compile(r"^([0-9]+-[A-Za-z0-9_-]+)\.apps\.googleusercontent\.com$")

text = base_path.read_text(encoding="utf-8")
replacements = {
    "<!-- FLAVOR_QUERIES -->": flavor_dir / "manifest-queries.xml",
    "<!-- FLAVOR_ACTIVITY_INTENT_FILTERS -->": flavor_dir / "manifest-activity-filters.xml",
    "<!-- FLAVOR_APPLICATION_METADATA -->": flavor_dir / "manifest-app-metadata.xml",
}
for marker, snippet_path in replacements.items():
    if marker not in text:
        raise SystemExit(f"missing manifest merge marker {marker} in {base_path}")
    snippet = snippet_path.read_text(encoding="utf-8").rstrip("\n") if snippet_path.is_file() else ""
    text = text.replace(marker, snippet)

oauth_marker = "<!-- FLAVOR_OAUTH_REDIRECT_FILTER -->"
if oauth_marker not in text:
    raise SystemExit(f"missing manifest merge marker {oauth_marker} in {base_path}")

oauth_filter = ""
if flavor == "mobile":
    env_client_id = os.environ.get("ANDROID_GOOGLE_OAUTH_CLIENT_ID", "").strip()
    file_client_id = ""
    oauth_xml_path = flavor_dir / "res" / "values" / "oauth.xml"
    if oauth_xml_path.is_file():
        root = ET.fromstring(oauth_xml_path.read_text(encoding="utf-8"))
        for el in root.findall("string"):
            if el.attrib.get("name") == "google_android_oauth_client_id":
                file_client_id = (el.text or "").strip()
                break

    client_id = env_client_id or file_client_id
    if client_id:
        if client_id.lower() == WEB_CLIENT_ID.lower():
            raise SystemExit(
                "Refusing to inject Google Web Client ID into FOSS mobile AndroidManifest.xml; "
                "provide a dedicated Android OAuth 2.0 client ID instead."
            )
        if "YOUR_SUFFIX" in client_id.upper():
            if env_client_id:
                raise SystemExit(f"ANDROID_GOOGLE_OAUTH_CLIENT_ID contains placeholder value: {client_id!r}")
            client_id = ""
        else:
            m = ANDROID_CLIENT_ID_RE.match(client_id)
            if not m:
                raise SystemExit(
                    f"Invalid FOSS Android Google OAuth client ID {client_id!r}; "
                    "expected '<project>-<suffix>.apps.googleusercontent.com'."
                )
            scheme = f"com.googleusercontent.apps.{m.group(1)}"
            oauth_filter = (
                "            <!-- FOSS-flavor Google Android OAuth 2.0 custom URI scheme redirect (single-slash URI, no host/path) -->\n"
                "            <intent-filter>\n"
                '                <action android:name="android.intent.action.VIEW" />\n'
                '                <category android:name="android.intent.category.DEFAULT" />\n'
                '                <category android:name="android.intent.category.BROWSABLE" />\n'
                f'                <data android:scheme="{scheme}" />\n'
                "            </intent-filter>"
            )
            print(f"Injected FOSS Google OAuth redirect filter for scheme '{scheme}'")
    else:
        print("INFO: FOSS Google Android OAuth client ID not configured; omitting OAuth redirect intent-filter")

text = text.replace(oauth_marker, oauth_filter)
out_path.write_text(text, encoding="utf-8")
PY

    python3 - "$PROJECT_ROOT/android/MainActivity.kt" "$APP_ID" "$STAGED_MAIN_ACTIVITY" <<'PY'
from pathlib import Path
import re
import sys

src_path = Path(sys.argv[1])
app_id = sys.argv[2]
out_path = Path(sys.argv[3])

content = src_path.read_text(encoding="utf-8")
content, r_count = re.subn(
    r'^import [A-Za-z0-9_.]+\.R$',
    f'import {app_id}.R',
    content,
    count=1,
    flags=re.MULTILINE,
)
if r_count != 1:
    raise SystemExit(f"failed to patch R import in {src_path}")
content, bc_count = re.subn(
    r'^typealias BuildConfig = [A-Za-z0-9_.]+\.BuildConfig$',
    f'typealias BuildConfig = {app_id}.BuildConfig',
    content,
    count=1,
    flags=re.MULTILINE,
)
if bc_count != 1:
    raise SystemExit(f"failed to patch BuildConfig alias in {src_path}")
out_path.write_text(content, encoding="utf-8")
PY

    backup_dioxus_config
    python3 - "$DIOXUS_CONFIG" "$APP_ID" "target/android-flavor-stage/$ANDROID_FLAVOR/AndroidManifest.xml" "target/android-flavor-stage/$ANDROID_FLAVOR/MainActivity.kt" "$gradle_deps_file" <<'PY'
from pathlib import Path
import json
import re
import sys

config_path = Path(sys.argv[1])
app_id = sys.argv[2]
manifest_rel = sys.argv[3]
activity_rel = sys.argv[4]
deps_path = Path(sys.argv[5])

deps = [
    line.strip()
    for line in deps_path.read_text(encoding="utf-8").splitlines()
    if line.strip() and not line.strip().startswith("#")
]

text = config_path.read_text(encoding="utf-8")

def replace_in_section(toml_text: str, section: str, key: str, value_expr: str) -> str:
    pattern = re.compile(rf'(^\[{re.escape(section)}\]\n)(.*?)(?=^\[|\Z)', re.MULTILINE | re.DOTALL)
    m = pattern.search(toml_text)
    if not m:
        raise SystemExit(f"missing [{section}] section in {config_path}")
    body = m.group(2)
    key_re = re.compile(rf'^{re.escape(key)}\s*=\s*(?:\[.*?\]|[^\n]*)', re.MULTILINE | re.DOTALL)
    new_body, count = key_re.subn(f'{key} = {value_expr}', body, count=1)
    if count != 1:
        raise SystemExit(f"missing {key} in [{section}] of {config_path}")
    return toml_text[:m.start(2)] + new_body + toml_text[m.end(2):]

deps_toml = "[\n" + "".join(f"    {json.dumps(d)},\n" for d in deps) + "]"
text = replace_in_section(text, "application", "android_manifest", json.dumps(manifest_rel))
text = replace_in_section(text, "application", "android_main_activity", json.dumps(activity_rel))
text = replace_in_section(text, "bundle", "identifier", json.dumps(app_id))
text = replace_in_section(text, "android", "identifier", json.dumps(app_id))
text = replace_in_section(text, "android", "gradle_dependencies", deps_toml)

config_path.write_text(text, encoding="utf-8")
PY
    echo "Staged Android flavor '$ANDROID_FLAVOR' (appId=$APP_ID, deps=$(grep -cvE '^\s*(#|$)' "$gradle_deps_file"))"
}

configure_release_signing() {
    require_env ANDROID_KEYSTORE_FILE
    if [ ! -f "$ANDROID_KEYSTORE_FILE" ] || [ ! -r "$ANDROID_KEYSTORE_FILE" ]; then
        echo "ERROR: ANDROID_KEYSTORE_FILE is not a readable regular file: $ANDROID_KEYSTORE_FILE" >&2
        exit 1
    fi
    require_env ANDROID_KEYSTORE_PASSWORD
    require_env ANDROID_KEY_ALIAS
    require_env ANDROID_KEY_PASSWORD

    backup_dioxus_config

    (
        umask 077
        chmod 600 "$DIOXUS_CONFIG"
        python3 - "$DIOXUS_CONFIG" "$DX_ANDROID" <<'PY'
from pathlib import Path
import json
import os
import sys

path = Path(sys.argv[1])
dx_android = Path(sys.argv[2])
# dx's Android template (`build.gradle.kts.hbs`) prepends `../../../../../../../`
# to `jks_file` relative to `$DX_ANDROID/app`. Compute a relative path from that
# resolved base so both absolute and relative `ANDROID_KEYSTORE_FILE` paths work.
dx_jks_base = (dx_android / "app" / "../../../../../../..").resolve()
jks_abs = Path(os.environ["ANDROID_KEYSTORE_FILE"]).resolve()
jks_file = os.path.relpath(jks_abs, dx_jks_base)
jks_password = os.environ["ANDROID_KEYSTORE_PASSWORD"]
key_alias = os.environ["ANDROID_KEY_ALIAS"]
key_password = os.environ["ANDROID_KEY_PASSWORD"]

required_keys = {
    "jks_file": jks_file,
    "jks_password": jks_password,
    "key_alias": key_alias,
    "key_password": key_password,
}

text = path.read_text(encoding="utf-8")
lines = text.splitlines()
section_start = None
section_end = len(lines)
existing_keys = set()
in_bundle_android = False

for index, line in enumerate(lines):
    stripped = line.strip()
    if stripped == "[bundle.android]":
        section_start = index
        section_end = len(lines)
        in_bundle_android = True
        continue
    if in_bundle_android and stripped.startswith("[") and stripped.endswith("]"):
        section_end = index
        break
    if in_bundle_android:
        key, sep, _ = stripped.partition("=")
        if sep:
            existing_keys.add(key.strip())

missing_keys = [key for key in required_keys if key not in existing_keys]
if section_start is not None and not missing_keys:
    print("INFO: Dioxus.toml already defines complete [bundle.android] signing config")
    raise SystemExit(0)

new_lines = list(lines)
if section_start is None:
    if new_lines and new_lines[-1].strip():
        new_lines.append("")
    new_lines.append("[bundle.android]")
    section_end = len(new_lines)
else:
    insertion_index = section_end
    for key in missing_keys:
        new_lines.insert(insertion_index, f"{key} = {json.dumps(required_keys[key])}")
        insertion_index += 1
    path.write_text("\n".join(new_lines) + "\n", encoding="utf-8")
    raise SystemExit(0)

for key, value in required_keys.items():
    new_lines.append(f"{key} = {json.dumps(value)}")

path.write_text("\n".join(new_lines) + "\n", encoding="utf-8")
PY
    )
}

configure_outputs() {
    case "$ANDROID_PACKAGE_FORMAT" in
        apk)
            case "$ANDROID_GRADLE_VARIANT" in
                debug)
                    FINAL_GRADLE_TASK="assembleDebug"
                    ARTIFACT_SRC_REL="app/build/outputs/apk/debug/app-debug.apk"
                    ARTIFACT_DST="$PROJECT_ROOT/nostrblue-debug.apk"
                    ARTIFACT_LABEL="APK"
                    ;;
                release)
                    FINAL_GRADLE_TASK="assembleRelease"
                    ARTIFACT_SRC_REL="app/build/outputs/apk/release/app-release.apk"
                    ARTIFACT_DST="$PROJECT_ROOT/nostrblue-release.apk"
                    ARTIFACT_LABEL="APK"
                    ;;
                *)
                    echo "ERROR: Unsupported ANDROID_GRADLE_VARIANT: $ANDROID_GRADLE_VARIANT (expected debug or release)" >&2
                    exit 1
                    ;;
            esac
            ;;
        aab)
            case "$ANDROID_GRADLE_VARIANT" in
                debug)
                    ANDROID_ARTIFACT_NAME="${ANDROID_ARTIFACT_NAME:-nostrblue-debug}"
                    FINAL_GRADLE_TASK="bundleDebug"
                    ARTIFACT_SRC_REL="app/build/outputs/bundle/debug/app-debug.aab"
                    ARTIFACT_DST="$PROJECT_ROOT/${ANDROID_ARTIFACT_NAME}.aab"
                    ARTIFACT_LABEL="AAB"
                    ;;
                release)
                    ANDROID_ARTIFACT_NAME="${ANDROID_ARTIFACT_NAME:-nostrblue-release}"
                    FINAL_GRADLE_TASK="bundleRelease"
                    ARTIFACT_SRC_REL="app/build/outputs/bundle/release/app-release.aab"
                    ARTIFACT_DST="$PROJECT_ROOT/${ANDROID_ARTIFACT_NAME}.aab"
                    ARTIFACT_LABEL="AAB"
                    ;;
                *)
                    echo "ERROR: Unsupported ANDROID_GRADLE_VARIANT: $ANDROID_GRADLE_VARIANT (expected debug or release)" >&2
                    exit 1
                    ;;
            esac
            ;;
        *)
            echo "ERROR: Unsupported ANDROID_PACKAGE_FORMAT: $ANDROID_PACKAGE_FORMAT (expected apk or aab)" >&2
            exit 1
            ;;
    esac
}

build_dx_android() {
    ANDROID_FEATURES="${ANDROID_FEATURES:-mobile}"
    # Install the repo-vendored 16 KB OpenSSL BEFORE building.
    # cargo/openssl-sys links against the dx prebuilt dir (OPENSSL_LIB_DIR
    # / OPENSSL_INCLUDE_DIR), and the lib linked at build time must be the
    # exact lib packaged into jniLibs or dlopen fails (DT_VERNEED
    # verification). On a fresh CI runner the dx prebuilt dir does not
    # exist yet — create the full structure (libs + headers) so dx skips
    # its own 4 KB extraction entirely. See android/prebuilt/openssl/README.md.
    local openssl_search
    if [ -n "${DX_HOME:-}" ]; then
        openssl_search="${DX_HOME}/prebuilt"
    elif [ -n "${XDG_DATA_HOME:-}" ]; then
        openssl_search="${XDG_DATA_HOME}/.dx/prebuilt"
    elif [ "$(uname -s)" = "Darwin" ]; then
        openssl_search="$HOME/.dx/prebuilt"
    else
        openssl_search="$HOME/.local/share/.dx/prebuilt"
    fi
    local repo_ssl="$PROJECT_ROOT/android/prebuilt/openssl/arm64-v8a"
    local repo_inc="$PROJECT_ROOT/android/prebuilt/openssl/include"
    local version_dir="$openssl_search/openssl-1.1.1q-beta-1"
    if [ -f "$repo_ssl/libssl.so" ] && [ -f "$repo_ssl/libcrypto.so" ]; then
        if [ ! -d "$version_dir" ]; then
            mkdir -p "$version_dir/ssl/libs/android.arm64-v8a" "$version_dir/ssl/include"
            cp -r "$repo_inc/." "$version_dir/ssl/include/"
            echo "Created 16 KB OpenSSL prebuilt dir at $version_dir (dx 4 KB extraction skipped)"
        fi
        cp "$repo_ssl/libssl.so" "$version_dir/ssl/libs/android.arm64-v8a/libssl.so"
        cp "$repo_ssl/libcrypto.so" "$version_dir/ssl/libs/android.arm64-v8a/libcrypto.so"
        echo "Pre-installed repo-vendored 16 KB OpenSSL for cargo linking"
    else
        echo "WARNING: repo-vendored OpenSSL prebuilt missing ($repo_ssl);" >&2
        echo "  dx 4 KB prebuilts will be used and the alignment gate will fail." >&2
    fi

    # Force 16 KB ELF alignment for the Rust cdylib regardless of the NDK's
    # lld default: NDK r27 and lower link arm64 at 4 KB unless BOTH of these
    # flags are passed (NDK r28+ defaults to 16 KB — the local/CI divergence
    # this eliminates). Google Play requires 16 KB support for targetSdk 35+.
    # dx merges CARGO_TARGET_<triple>_RUSTFLAGS into its own flag set
    # (dioxus-cli request.rs), so the export is safe alongside dx's flags.
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384"
    echo "16 KB alignment link flags exported for aarch64-linux-android"

    local dx_args=(
        build
        --platform android
        --target aarch64-linux-android
        --no-default-features
        --features "$ANDROID_FEATURES"
    )

    if [ "$DX_BUILD_PROFILE" = "release" ]; then
        dx_args+=(--release)
    fi

    echo ""
    echo "--- Step 2: dx build (ARM64) ---"
    cd "$PROJECT_ROOT"
    dx "${dx_args[@]}"
    write_android_local_properties
}

# Android SDK/NDK paths
if [ -z "${ANDROID_SDK_ROOT:-}" ]; then
    ANDROID_SDK_ROOT="${ANDROID_HOME:-${HOME}/Android/Sdk}"
fi
if [ -z "${ANDROID_HOME:-}" ]; then
    ANDROID_HOME="$ANDROID_SDK_ROOT"
fi
if [ -z "${ANDROID_NDK_HOME:-}" ]; then
    if [ -d "$ANDROID_SDK_ROOT/ndk" ]; then
        NDK_VERSION=$(
            find "$ANDROID_SDK_ROOT/ndk" -mindepth 1 -maxdepth 1 -type d -exec basename {} \; 2>/dev/null \
                | (
                    sort -V 2>/dev/null || python3 -c '
import sys
versions = [line.strip() for line in sys.stdin if line.strip()]
def key(v):
    return tuple(int(part) if part.isdigit() else part for part in v.replace("-", ".").split("."))
if versions:
    print(max(versions, key=key))
'
                ) | tail -n1
        )
        if [ -n "$NDK_VERSION" ]; then
            ANDROID_NDK_HOME="$ANDROID_SDK_ROOT/ndk/$NDK_VERSION"
        else
            ANDROID_NDK_HOME="$ANDROID_SDK_ROOT/ndk/$NDK_FALLBACK_VERSION"
        fi
    else
        ANDROID_NDK_HOME="$ANDROID_SDK_ROOT/ndk/$NDK_FALLBACK_VERSION"
    fi
fi
if [ ! -d "$ANDROID_NDK_HOME" ]; then
    echo "ERROR: ANDROID_NDK_HOME does not exist: $ANDROID_NDK_HOME" >&2
    echo "  Install NDK via: sdkmanager --install 'ndk;$NDK_FALLBACK_VERSION'" >&2
    exit 1
fi
export ANDROID_HOME ANDROID_NDK_HOME ANDROID_SDK_ROOT

# Project paths
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
ANDROID_BUILD_MODE="${ANDROID_BUILD_MODE:-debug}"
ANDROID_GRADLE_VARIANT="${ANDROID_GRADLE_VARIANT:-$ANDROID_BUILD_MODE}"
ANDROID_PACKAGE_FORMAT="${ANDROID_PACKAGE_FORMAT:-apk}"
ANDROID_RUST_PROFILE="${ANDROID_RUST_PROFILE:-debug}"
case "$ANDROID_RUST_PROFILE" in
    debug|release)
        DX_BUILD_PROFILE="$ANDROID_RUST_PROFILE"
        ;;
    *)
        echo "WARNING: Unsupported ANDROID_RUST_PROFILE '$ANDROID_RUST_PROFILE'; defaulting DX build profile to debug" >&2
        DX_BUILD_PROFILE="debug"
        ;;
esac
case "${DX_RELEASE:-}" in
    1|true)
        DX_BUILD_PROFILE="release"
        ;;
esac
DX_ANDROID="$PROJECT_ROOT/target/dx/nostrblue/$DX_BUILD_PROFILE/android/app"
ANDROID_RES_SRC="$PROJECT_ROOT/android/res"
ANDROID_KOTLIN_SRC="$PROJECT_ROOT/android/kotlin"
if [ -z "${ANDROID_FLAVOR:-}" ]; then
    if [ "$ANDROID_PACKAGE_FORMAT" = "aab" ] || [[ "${ANDROID_FEATURES:-}" == *"playstore"* ]]; then
        ANDROID_FLAVOR="playstore"
    else
        ANDROID_FLAVOR="mobile"
    fi
fi
case "$ANDROID_FLAVOR" in
    mobile|playstore) ;;
    *)
        echo "ERROR: Unsupported ANDROID_FLAVOR: $ANDROID_FLAVOR (expected mobile or playstore)" >&2
        exit 1
        ;;
esac
ANDROID_FLAVOR_DIR="$PROJECT_ROOT/android/flavors/$ANDROID_FLAVOR"
ANDROID_FLAVOR_RES_SRC="$ANDROID_FLAVOR_DIR/res"
ANDROID_FLAVOR_KOTLIN_SRC="$ANDROID_FLAVOR_DIR/kotlin"
DIOXUS_CONFIG="$PROJECT_ROOT/Dioxus.toml"
if [ -n "${ANDROID_APP_ID:-}" ]; then
    APP_ID="$ANDROID_APP_ID"
elif [ "$ANDROID_FLAVOR" = "playstore" ]; then
    APP_ID="com.nostr.blue"
else
    APP_ID="com.nostr.blue.foss"
fi
CARGO_VERSION="$(version_field version)"
ANDROID_VERSION_CODE="$(version_code_from_semver "$CARGO_VERSION")"
ANDROID_MIN_SDK="$(dioxus_config_field android min_sdk)"
if [ -z "$ANDROID_MIN_SDK" ]; then
    ANDROID_MIN_SDK="$(dioxus_config_field application android_min_sdk_version)"
fi
ANDROID_TARGET_SDK="$(dioxus_config_field android target_sdk)"
ANDROID_COMPILE_SDK="$(dioxus_config_field android compile_sdk)"
if ! [[ "$ANDROID_MIN_SDK" =~ ^[0-9]+$ ]]; then
    echo "ERROR: Could not determine numeric Android min SDK from $DIOXUS_CONFIG" >&2
    exit 1
fi
if ! [[ "$ANDROID_TARGET_SDK" =~ ^[0-9]+$ ]]; then
    echo "ERROR: Could not determine numeric Android target SDK from $DIOXUS_CONFIG" >&2
    exit 1
fi
if ! [[ "$ANDROID_COMPILE_SDK" =~ ^[0-9]+$ ]]; then
    echo "ERROR: Could not determine numeric Android compile SDK from $DIOXUS_CONFIG" >&2
    exit 1
fi
GRADLE_APP="$DX_ANDROID/app/build.gradle.kts"
GENERATED_MAIN_ACTIVITY="$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/MainActivity.kt"
GRADLE_USER_HOME="${GRADLE_USER_HOME:-$PROJECT_ROOT/.gradle-home}"

configure_outputs

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$GRADLE_USER_HOME/init.d"
export GRADLE_USER_HOME

# Force AGP >= 8.9.1 via a Gradle init script. The dx CLI's embedded
# Android template pins AGP 8.7.0 with no config override, regenerates
# the Gradle root build.gradle.kts on every `dx build` (clobbering any
# in-place edit), AND invokes Gradle itself before this script regains
# control — so patching generated files cannot work. compileSdk 36
# dependencies (androidx.health.connect:connect-client 1.1.0) enforce
# AGP >= 8.9.1 via AAR metadata (checkDebugAarMetadata). The init script
# applies to every Gradle invocation under this project-local
# GRADLE_USER_HOME (dx's internal run and this script's packaging run)
# and overrides whatever version the template pins.
# TODO: remove once the dx template ships AGP >= 8.9.1 natively (dx 0.8+).
AGP_INIT_SCRIPT="$GRADLE_USER_HOME/init.d/99-force-agp.init.gradle.kts"
cat >"$AGP_INIT_SCRIPT" <<'KTS'
// Force-resolve the Android Gradle plugin to 8.9.1 regardless of the
// version pinned by the dx-generated root build.gradle.kts. See
// scripts/android-build-common.sh for the rationale.
beforeProject {
    buildscript {
        configurations.all {
            resolutionStrategy.force(
                "com.android.tools.build:gradle:8.9.1",
                "org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.20",
            )
        }
    }
}
afterProject {
    tasks.configureEach {
        if (name.startsWith("compile") && name.endsWith("Kotlin")) {
            try {
                val compilerOptions = this.javaClass.getMethod("getCompilerOptions").invoke(this)
                val freeArgs = compilerOptions.javaClass.getMethod("getFreeCompilerArgs").invoke(compilerOptions)
                freeArgs.javaClass.getMethod("add", Any::class.java).invoke(freeArgs, "-Xskip-metadata-version-check")
            } catch (_: Exception) {}
        }
    }
}
KTS
echo "Wrote AGP force init script: $AGP_INIT_SCRIPT"

require_files \
    "$ANDROID_RES_SRC/mipmap-anydpi-v26/ic_launcher.xml" "adaptive launcher XML" \
    "$ANDROID_RES_SRC/mipmap-xxxhdpi/ic_launcher.webp" "launcher icon asset" \
    "$ANDROID_RES_SRC/mipmap-hdpi/ic_launcher_foreground.png" "launcher foreground asset (hdpi)" \
    "$ANDROID_RES_SRC/mipmap-mdpi/ic_launcher_foreground.png" "launcher foreground asset (mdpi)" \
    "$ANDROID_RES_SRC/mipmap-xhdpi/ic_launcher_foreground.png" "launcher foreground asset (xhdpi)" \
    "$ANDROID_RES_SRC/mipmap-xxhdpi/ic_launcher_foreground.png" "launcher foreground asset (xxhdpi)" \
    "$ANDROID_RES_SRC/mipmap-xxxhdpi/ic_launcher_foreground.png" "launcher foreground asset (xxxhdpi)" \
    "$ANDROID_RES_SRC/drawable/ic_launcher_background.xml" "launcher background asset"
require_file "$ANDROID_KOTLIN_SRC/dev/dioxus/main/MediaPlaybackService.kt" "Native playback service source not found"
require_file "$ANDROID_KOTLIN_SRC/dev/dioxus/main/NativeAudioBridge.kt" "Native audio bridge source not found"

echo "=== nostr.blue Android Build ==="
echo "Project: $PROJECT_ROOT"
echo "Flavor: $ANDROID_FLAVOR (appId=$APP_ID)"
echo "Package format: $ANDROID_PACKAGE_FORMAT"
echo "NDK: $ANDROID_NDK_HOME"
echo "Version: $CARGO_VERSION ($ANDROID_VERSION_CODE)"
echo "Android SDKs: min=$ANDROID_MIN_SDK target=$ANDROID_TARGET_SDK compile=$ANDROID_COMPILE_SDK"
echo "Gradle variant: $ANDROID_GRADLE_VARIANT"
echo "Rust profile: $DX_BUILD_PROFILE"
echo "Cargo features: ${ANDROID_FEATURES:-mobile}"
echo "Gradle home: $GRADLE_USER_HOME"
echo "Android resources: $ANDROID_RES_SRC"

stage_android_flavor

if [ "$ANDROID_GRADLE_VARIANT" = "release" ]; then
    configure_release_signing
fi

echo ""
echo "--- Step 1: Clean stale jniLibs ---"
if [ -d "$DX_ANDROID/app/src/main/jniLibs" ]; then
    rm -rf "$DX_ANDROID/app/src/main/jniLibs"
    echo "Cleaned stale jniLibs"
else
    echo "No stale jniLibs to clean"
fi

echo "Cleaning stale generated launcher overrides"
find "$DX_ANDROID" \
    \( -path '*/mipmap-*/ic_launcher.png' \
    -o -path '*/mipmap-*/ic_launcher_round.png' \
    -o -path '*/mipmap-*/ic_launcher_round.webp' \
    -o -path '*/mipmap-*/ic_launcher_foreground.png' \
    -o -path '*/mipmap-anydpi-v26/ic_launcher.xml' \
    -o -path '*/mipmap-anydpi-v26/ic_launcher_round.xml' \) \
    -delete 2>/dev/null || true

echo ""

echo "--- Step 1a: Pre-copy Android resources ---"
mkdir -p "$DX_ANDROID/app/src/main/res/xml"
mkdir -p "$DX_ANDROID/app/src/main/res/values"
if cp "$PROJECT_ROOT/android/res/xml/file_paths.xml" "$DX_ANDROID/app/src/main/res/xml/"; then
    echo "Pre-copied file_paths.xml"
else
    echo "ERROR: Failed to pre-copy file_paths.xml into $DX_ANDROID/app/src/main/res/xml/" >&2
    exit 1
fi
apply_flavor_oauth_res_override() {
    local oauth_xml="$DX_ANDROID/app/src/main/res/values/oauth.xml"
    if [ "$ANDROID_FLAVOR" != "mobile" ]; then
        rm -f "$oauth_xml"
        return
    fi
    if [ -n "${ANDROID_GOOGLE_OAUTH_CLIENT_ID:-}" ]; then
        mkdir -p "$(dirname "$oauth_xml")"
        python3 - "$oauth_xml" "$ANDROID_GOOGLE_OAUTH_CLIENT_ID" <<'PY'
from pathlib import Path
from xml.sax.saxutils import escape
import sys

out = Path(sys.argv[1])
client_id = sys.argv[2].strip()
out.write_text(
    '<?xml version="1.0" encoding="utf-8"?>\n'
    '<resources>\n'
    f'    <string name="google_android_oauth_client_id" translatable="false">{escape(client_id)}</string>\n'
    '</resources>\n',
    encoding="utf-8",
)
PY
        echo "Applied ANDROID_GOOGLE_OAUTH_CLIENT_ID override to $oauth_xml"
    fi
}

# Clean stale flavor-only XML resources before copying active flavor resources
# so switching between playstore <-> mobile never leaves Android Auto metadata
# or FOSS OAuth resources behind.
rm -f "$DX_ANDROID/app/src/main/res/xml/automotive_app_desc.xml"
rm -f "$DX_ANDROID/app/src/main/res/values/oauth.xml"
if [ -d "$ANDROID_FLAVOR_RES_SRC" ]; then
    copy_overlay_dir "$ANDROID_FLAVOR_RES_SRC" "$DX_ANDROID/app/src/main/res"
    echo "Pre-copied flavor resources from $ANDROID_FLAVOR_RES_SRC"
fi
apply_flavor_oauth_res_override
if [ -f "$PROJECT_ROOT/android/res/xml/data_extraction_rules.xml" ]; then
    cp "$PROJECT_ROOT/android/res/xml/data_extraction_rules.xml" "$DX_ANDROID/app/src/main/res/xml/"
    echo "Pre-copied data_extraction_rules.xml"
fi
if [ -f "$PROJECT_ROOT/android/res/xml/backup_rules.xml" ]; then
    cp "$PROJECT_ROOT/android/res/xml/backup_rules.xml" "$DX_ANDROID/app/src/main/res/xml/"
    echo "Pre-copied backup_rules.xml"
fi
if [ -f "$PROJECT_ROOT/android/res/values/strings.xml" ]; then
    cp "$PROJECT_ROOT/android/res/values/strings.xml" "$DX_ANDROID/app/src/main/res/values/strings.xml"
    echo "Pre-copied strings.xml"
fi
mkdir -p "$DX_ANDROID/app/src/main/res/drawable"
for drawable in "$PROJECT_ROOT/android/res/drawable/"*.xml; do
    [ -f "$drawable" ] || continue
    base=$(basename "$drawable")
    if cp "$drawable" "$DX_ANDROID/app/src/main/res/drawable/$base"; then
        echo "Pre-copied drawable/$base"
    fi
done
for drawable in "$PROJECT_ROOT/android/res/drawable/"*.png; do
    [ -f "$drawable" ] || continue
    base=$(basename "$drawable")
    if cp "$drawable" "$DX_ANDROID/app/src/main/res/drawable/$base"; then
        echo "Pre-copied drawable/$base"
    fi
done
write_android_local_properties

echo "Pre-copying Kotlin sources (base + flavor '$ANDROID_FLAVOR')"
kotlin_out="$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main"
mkdir -p "$kotlin_out"
# Clean stale flavor-owned Kotlin files before overlaying the active flavor.
rm -f \
    "$kotlin_out/CloudAuthBridge.kt" \
    "$kotlin_out/AutoMediaBridge.kt" \
    "$kotlin_out/BrowseCache.kt" \
    "$kotlin_out/MediaBrowseTree.kt" \
    "$kotlin_out/WavlakeClient.kt" \
    "$kotlin_out/UnifiedPushBridge.kt" \
    "$kotlin_out/FcmPushBridge.kt"
for stale_flavor_kt in "$PROJECT_ROOT"/android/flavors/*/kotlin/dev/dioxus/main/*.kt; do
    [ -f "$stale_flavor_kt" ] || continue
    rm -f "$kotlin_out/$(basename "$stale_flavor_kt")"
done
copy_overlay_dir \
    "$ANDROID_KOTLIN_SRC/dev/dioxus/main" \
    "$kotlin_out"
if [ -d "$ANDROID_FLAVOR_KOTLIN_SRC/dev/dioxus/main" ]; then
    copy_overlay_dir \
        "$ANDROID_FLAVOR_KOTLIN_SRC/dev/dioxus/main" \
        "$kotlin_out"
fi
patch_kotlin_app_id_imports "$kotlin_out" "$APP_ID"

build_dx_android

echo ""
echo "--- Step 2b: Clean non-Android files ---"
removed_claude_count=$(find "$DX_ANDROID" -name "CLAUDE.md" -type f -print -delete 2>/dev/null | wc -l | tr -d '[:space:]')
if [ "$removed_claude_count" -gt 0 ]; then
    echo "Cleaned CLAUDE.md files"
else
    echo "No CLAUDE.md files to clean"
fi

echo ""
echo "--- Step 2b.i: Normalize Android metadata ---"
require_file "$GRADLE_APP" "Generated Android Gradle config not found"
require_file "$GENERATED_MAIN_ACTIVITY" "Generated Android MainActivity not found"
normalize_gradle_properties
python3 - "$GRADLE_APP" "$ANDROID_VERSION_CODE" <<'PY'
from pathlib import Path
import re
import sys

path = Path(sys.argv[1])
version_code = sys.argv[2]
content = path.read_text()
content, count = re.subn(r'versionCode = \d+', f'versionCode = {version_code}', content, count=1)
if count != 1:
    raise SystemExit(f"failed to patch versionCode in {path}")
path.write_text(content)
PY
python3 - "$GENERATED_MAIN_ACTIVITY" "$APP_ID" <<'PY'
from pathlib import Path
import re
import sys

path = Path(sys.argv[1])
app_id = sys.argv[2]
content = path.read_text()
content, r_count = re.subn(
    r'^import [A-Za-z0-9_.]+\.R$',
    f'import {app_id}.R',
    content,
    count=1,
    flags=re.MULTILINE,
)
if r_count != 1:
    raise SystemExit(f"failed to patch R import in {path}")
content, count = re.subn(
    r'typealias BuildConfig = [A-Za-z0-9_.]+\.BuildConfig',
    f'typealias BuildConfig = {app_id}.BuildConfig',
    content,
    count=1,
)
if count != 1:
    raise SystemExit(f"failed to patch BuildConfig alias in {path}")
path.write_text(content)
PY
verify_gradle_value "applicationId" "$APP_ID" '^[[:space:]]*applicationId = "\([^\"]*\)"$'
verify_gradle_value "namespace" "$APP_ID" '^[[:space:]]*namespace[[:space:]]*=[[:space:]]*"\([^\"]*\)"$'
verify_gradle_value "compileSdk" "$ANDROID_COMPILE_SDK" '^[[:space:]]*compileSdk[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)$'
verify_gradle_value "minSdk" "$ANDROID_MIN_SDK" '^[[:space:]]*minSdk[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)$'
verify_gradle_value "targetSdk" "$ANDROID_TARGET_SDK" '^[[:space:]]*targetSdk[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)$'
verify_gradle_value "versionName" "$CARGO_VERSION" '^[[:space:]]*versionName = "\([^\"]*\)"$'
verify_gradle_value "versionCode" "$ANDROID_VERSION_CODE" '^[[:space:]]*versionCode = \([0-9][0-9]*\)$'
echo "Normalized Gradle metadata for $APP_ID"

echo ""
echo "--- Step 2c: Ensure OpenSSL libs ---"
# Prefer the repo-vendored 16 KB OpenSSL prebuilt (already installed into
# the dx prebuilt dir pre-build for cargo linking); the dx-extracted 4 KB
# libs are a fallback that fails the alignment gate below with a clear
# error. libdioxusmain.so links against the SAME lib we package here —
# a build-time/package-time mismatch crashes at dlopen (DT_VERNEED).
REPO_OPENSSL="$PROJECT_ROOT/android/prebuilt/openssl/arm64-v8a"
OPENSSL_PREBUILT=""
if [ -f "$REPO_OPENSSL/libssl.so" ] && [ -f "$REPO_OPENSSL/libcrypto.so" ]; then
    OPENSSL_PREBUILT="$REPO_OPENSSL"
    echo "Using repo-vendored 16 KB OpenSSL prebuilt: $REPO_OPENSSL"
else
    if [ -n "${DX_HOME:-}" ]; then
        OPENSSL_SEARCH="${DX_HOME}/prebuilt"
    elif [ -n "${XDG_DATA_HOME:-}" ]; then
        OPENSSL_SEARCH="${XDG_DATA_HOME}/.dx/prebuilt"
    elif [ "$(uname -s)" = "Darwin" ]; then
        OPENSSL_SEARCH="$HOME/.dx/prebuilt"
    else
        OPENSSL_SEARCH="$HOME/.local/share/.dx/prebuilt"
    fi
    if [ -d "$OPENSSL_SEARCH" ]; then
        for dir in "$OPENSSL_SEARCH"/openssl*/ssl/libs/android.arm64-v8a; do
            if [ -f "$dir/libssl.so" ] && [ -f "$dir/libcrypto.so" ]; then
                OPENSSL_PREBUILT="$dir"
                break
            fi
        done
    fi
fi
if [ -z "$OPENSSL_PREBUILT" ]; then
    echo "ERROR: No OpenSSL prebuilt found (repo $REPO_OPENSSL nor dx prebuilts)" >&2
    echo "  Run 'dx build --platform android' once to extract prebuilt libs" >&2
    exit 1
fi
echo "OpenSSL prebuilt: $OPENSSL_PREBUILT"

# Always (re)copy from the chosen prebuilt so a stale 4 KB copy left by the
# dx CLI never survives into the APK, and gate on 16 KB alignment.
verify_elf_load_alignment() {
    local lib="$1"
    local alignments
    alignments="$(readelf -lW "$lib" 2>/dev/null | awk '/^  LOAD/ { print $NF }')"
    if [ -z "$alignments" ]; then
        echo "none"
        return 1
    fi
    local align
    for align in $alignments; do
        # Parse hex (`0x...`) or decimal numerically; Play requires every LOAD
        # segment to be aligned to at least 16 KiB (0x4000 == 16384), including
        # valid larger alignments such as 0x10000 (64 KiB).
        if ! [[ "$align" =~ ^(0x[0-9a-fA-F]+|[0-9]+)$ ]]; then
            echo "$align"
            return 1
        fi
        local align_num=$(( align ))
        if [ "$align_num" -lt 16384 ]; then
            echo "$align"
            return 1
        fi
    done
    return 0
}
JNILIBS="$DX_ANDROID/app/src/main/jniLibs/arm64-v8a"
mkdir -p "$JNILIBS"
cp "$OPENSSL_PREBUILT/libssl.so" "$JNILIBS/"
cp "$OPENSSL_PREBUILT/libcrypto.so" "$JNILIBS/"
echo "Copied OpenSSL libs to jniLibs"
# Gate every native lib on 16 KB ELF LOAD alignment (Play requirement for
# targetSdk 35+; the official check is every LOAD align >= 2**14) and on the
# GNU_RELRO security flag. OpenSSL comes from the vendored prebuilt; the
# Rust lib gets its alignment from the CARGO_TARGET_..._RUSTFLAGS exported
# in build_dx_android — without them NDK r27- (CI) links at 4 KB while
# NDK r28+ (local) defaults to 16 KB.
for jni_lib in "$JNILIBS"/*.so; do
    if ! bad_align="$(verify_elf_load_alignment "$jni_lib")"; then
        echo "ERROR: $(basename "$jni_lib") has a LOAD segment below 16 KB alignment ($bad_align)." >&2
        echo "  Play requires 16 KB page-size support (every LOAD align >= 0x4000) for targetSdk 35+." >&2
        echo "  OpenSSL: rebuild the vendored prebuilt (android/prebuilt/openssl/README.md)." >&2
        echo "  Rust: build via this script — it exports the 16 KB link flags" >&2
        echo "  (-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384, required" >&2
        echo "  for NDK r27 and lower whose lld defaults arm64 to 4 KB)." >&2
        exit 1
    fi
    if ! readelf -lW "$jni_lib" 2>/dev/null | grep -q "GNU_RELRO"; then
        echo "ERROR: $(basename "$jni_lib") is missing the GNU_RELRO segment." >&2
        echo "  Relocation read-only is required for 16 KB devices (mixing" >&2
        echo "  RELRO and non-RELRO sections on one page crashes at load)." >&2
        exit 1
    fi
done
echo "All native libs verified 16 KB-aligned with GNU_RELRO"

echo ""
echo "--- Step 3: Copy ProGuard rules ---"
PROGUARD_SRC="$PROJECT_ROOT/android/proguard-rules.pro"
PROGUARD_DST="$DX_ANDROID/app/proguard-rules.pro"
if [ -f "$PROGUARD_SRC" ]; then
    cp "$PROGUARD_SRC" "$PROGUARD_DST"
    echo "Copied custom proguard-rules.pro (JNI keep rules)"
else
    echo "WARNING: $PROGUARD_SRC not found, skipping ProGuard rules"
fi

echo ""
echo "--- Step 4: Overlay Android resources ---"
rm -f "$DX_ANDROID/app/src/main/res/xml/automotive_app_desc.xml"
rm -f "$DX_ANDROID/app/src/main/res/values/oauth.xml"
if [ -d "$ANDROID_RES_SRC" ]; then
    copy_overlay_dir \
        "$ANDROID_RES_SRC" \
        "$DX_ANDROID/app/src/main/res"
    echo "Copied repo-owned Android resources from android/res"
else
    echo "WARNING: $ANDROID_RES_SRC not found, skipping Android resource overlay"
fi
if [ -d "$ANDROID_FLAVOR_RES_SRC" ]; then
    copy_overlay_dir \
        "$ANDROID_FLAVOR_RES_SRC" \
        "$DX_ANDROID/app/src/main/res"
    echo "Copied flavor Android resources from $ANDROID_FLAVOR_RES_SRC"
fi
apply_flavor_oauth_res_override

echo ""
echo "--- Step 4b: Copy runtime WebView JS/media assets from public/ ---"
ANDROID_ASSETS_OUT="$DX_ANDROID/app/src/main/assets"
mkdir -p "$ANDROID_ASSETS_OUT/vendor"
for rel_file in \
    "moq-nest.js" \
    "voice-recorder.js" \
    "webrtc-call.js" \
    "vendor/moq-net.esm.js" \
    "vendor/hls.min.js" \
    "vendor/mermaid.min.js"; do
    src_file="$PROJECT_ROOT/public/$rel_file"
    if [ -f "$src_file" ]; then
        mkdir -p "$ANDROID_ASSETS_OUT/$(dirname "$rel_file")"
        cp "$src_file" "$ANDROID_ASSETS_OUT/$rel_file"
    else
        echo "ERROR: Missing runtime WebView asset $src_file (run 'npm run build:assets' first)" >&2
        exit 1
    fi
done
for rel_dir in "vendor/map" "pieces/chess" "docs"; do
    if [ -d "$PROJECT_ROOT/public/$rel_dir" ]; then
        copy_overlay_dir "$PROJECT_ROOT/public/$rel_dir" "$ANDROID_ASSETS_OUT/$rel_dir"
    fi
done
echo "Copied runtime WebView assets (moq-nest, voice-recorder, webrtc-call, hls, mermaid, map, chess, docs) to Android assets"

echo ""
echo "--- Step 4c: Copy Android Kotlin sources ---"
rm -f \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/CloudAuthBridge.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/AutoMediaBridge.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/BrowseCache.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/MediaBrowseTree.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/WavlakeClient.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/UnifiedPushBridge.kt" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/FcmPushBridge.kt"
for stale_flavor_kt in "$PROJECT_ROOT"/android/flavors/*/kotlin/dev/dioxus/main/*.kt; do
    [ -f "$stale_flavor_kt" ] || continue
    rm -f "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main/$(basename "$stale_flavor_kt")"
done
copy_overlay_dir \
    "$ANDROID_KOTLIN_SRC/dev/dioxus/main" \
    "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main"
if [ -d "$ANDROID_FLAVOR_KOTLIN_SRC/dev/dioxus/main" ]; then
    copy_overlay_dir \
        "$ANDROID_FLAVOR_KOTLIN_SRC/dev/dioxus/main" \
        "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main"
fi
patch_kotlin_app_id_imports "$DX_ANDROID/app/src/main/kotlin/dev/dioxus/main" "$APP_ID"
echo "Copied native Android Kotlin sources (base + flavor '$ANDROID_FLAVOR')"

echo ""
echo "--- Step 4d: Verify Android resource overrides ---"
require_files \
    "$DX_ANDROID/app/src/main/res/values/strings.xml" "generated app strings.xml" \
    "$DX_ANDROID/app/src/main/res/xml/file_paths.xml" "generated file_paths.xml" \
    "$DX_ANDROID/app/src/main/res/mipmap-anydpi-v26/ic_launcher.xml" "generated adaptive launcher icon" \
    "$DX_ANDROID/app/src/main/res/mipmap-xxxhdpi/ic_launcher.webp" "generated launcher icon density asset" \
    "$DX_ANDROID/app/src/main/res/mipmap-hdpi/ic_launcher_foreground.png" "generated launcher foreground asset (hdpi)" \
    "$DX_ANDROID/app/src/main/res/mipmap-mdpi/ic_launcher_foreground.png" "generated launcher foreground asset (mdpi)" \
    "$DX_ANDROID/app/src/main/res/mipmap-xhdpi/ic_launcher_foreground.png" "generated launcher foreground asset (xhdpi)" \
    "$DX_ANDROID/app/src/main/res/mipmap-xxhdpi/ic_launcher_foreground.png" "generated launcher foreground asset (xxhdpi)" \
    "$DX_ANDROID/app/src/main/res/mipmap-xxxhdpi/ic_launcher_foreground.png" "generated launcher foreground asset (xxxhdpi)" \
    "$DX_ANDROID/app/src/main/assets/moq-nest.js" "bundled Nests MoQ audio runtime" \
    "$DX_ANDROID/app/src/main/assets/vendor/moq-net.esm.js" "bundled @moq/net ESM module" \
    "$DX_ANDROID/app/src/main/assets/voice-recorder.js" "bundled voice recorder runtime" \
    "$DX_ANDROID/app/src/main/assets/webrtc-call.js" "bundled WebRTC call runtime" \
    "$DX_ANDROID/app/src/main/assets/vendor/hls.min.js" "bundled HLS.js runtime" \
    "$DX_ANDROID/app/src/main/assets/vendor/map/engine.js" "bundled map engine runtime"

echo ""
echo "--- Step 5: Run Gradle packaging ---"
cd "$DX_ANDROID"
GRADLE_WRAPPER="$DX_ANDROID/gradlew"
if [ ! -f "$GRADLE_WRAPPER" ] || [ ! -x "$GRADLE_WRAPPER" ]; then
    echo "ERROR: Gradle wrapper missing or not executable at $GRADLE_WRAPPER; cannot run task $FINAL_GRADLE_TASK" >&2
    exit 1
fi
GRADLE_TASK_ARGS=("$FINAL_GRADLE_TASK")
if [ "$ANDROID_GRADLE_VARIANT" = "release" ]; then
    # AGP 8.9 + the dx 0.7 gradle template crashes lintVital* on release
    # builds (DioxusLabs/dioxus#5251: AndroidLintWorkAction "25.0.2").
    # Lint gating is not required to ship the release artifacts, and the
    # Kotlin sources are exercised by the debug-variant CI build.
    GRADLE_TASK_ARGS+=(
        "-x" "lintVitalAnalyzeRelease"
        "-x" "lintVitalRelease"
        "-x" "lintVitalReportRelease"
    )
fi
"$GRADLE_WRAPPER" "${GRADLE_TASK_ARGS[@]}"

echo ""
echo "--- Step 6: Copy $ARTIFACT_LABEL ---"
ARTIFACT_SRC="$DX_ANDROID/$ARTIFACT_SRC_REL"
if [ -f "$ARTIFACT_SRC" ]; then
    cp "$ARTIFACT_SRC" "$ARTIFACT_DST"
    echo "$ARTIFACT_LABEL: $ARTIFACT_DST"

    # Play 16 KB requirement, packaging side: uncompressed .so files must
    # be 16 KB zip-aligned in the APK (AGP 8.5.1+ aligns by default; this
    # verifies). Requires build-tools 35.0.0+ (zipalign -P).
    if [ "$ANDROID_PACKAGE_FORMAT" = "apk" ]; then
        ZIPALIGN="$(find "${ANDROID_SDK_ROOT:-$ANDROID_HOME}/build-tools" -name zipalign -type f 2>/dev/null | sort -V | tail -n1)"
        if [ -z "$ZIPALIGN" ] || [ ! -x "$ZIPALIGN" ]; then
            echo "ERROR: zipalign not found under build-tools (need 35.0.0+)." >&2
            exit 1
        fi
        if ! "$ZIPALIGN" -c -P 16 -v 4 "$ARTIFACT_DST" >/dev/null 2>&1; then
            echo "ERROR: $ARTIFACT_DST failed zipalign 16 KB verification." >&2
            echo "  Uncompressed native libs must be 16 KB zip-aligned for" >&2
            echo "  16 KB devices (AGP 8.5.1+; see developer.android.com/guide/practices/page-sizes)." >&2
            exit 1
        fi
        echo "APK zipalign 16 KB verification successful"
    fi

    if command -v unzip &>/dev/null; then
        echo ""
        if [ "$ANDROID_PACKAGE_FORMAT" = "apk" ]; then
            echo "Native libs in APK:"
            unzip -l "$ARTIFACT_DST" "lib/*" 2>/dev/null | grep "\.so" | awk '{print $NF}' || true
        else
            echo "Bundle contents:"
            unzip -l "$ARTIFACT_DST" | sed -n '1,20p'
        fi
    fi
else
    echo "ERROR: $ARTIFACT_LABEL not found at $ARTIFACT_SRC"
    exit 1
fi

echo ""
echo "=== Build complete ==="
