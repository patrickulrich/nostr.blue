#!/usr/bin/env bash
# Verify Android variant isolation invariants for `mobile` (FOSS APK,
# com.nostr.blue.foss, zero Google Play Services) and `playstore` (Google Play
# AAB, com.nostr.blue, zero Cashu/Mostro/crypto URI schemes).
#
# Modes:
#   ./scripts/verify-android-variants.sh --source-only
#   ./scripts/verify-android-variants.sh --apk path/to/nostrblue-release.apk
#   ./scripts/verify-android-variants.sh --aab path/to/nostrblue-android-play-store-release.aab
#
# Multiple flags may be combined in one invocation.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

CHECK_SOURCE=0
APK_PATH=""
AAB_PATH=""
CHECK_CARGO_TREE=1

while [ "$#" -gt 0 ]; do
    case "$1" in
        --source-only)
            CHECK_SOURCE=1
            shift
            ;;
        --no-cargo-tree)
            CHECK_CARGO_TREE=0
            shift
            ;;
        --apk)
            APK_PATH="${2:?--apk requires a file path}"
            shift 2
            ;;
        --aab)
            AAB_PATH="${2:?--aab requires a file path}"
            shift 2
            ;;
        *)
            echo "ERROR: Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

if [ "$CHECK_SOURCE" -eq 0 ] && [ -z "$APK_PATH" ] && [ -z "$AAB_PATH" ]; then
    CHECK_SOURCE=1
fi

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

pass() {
    echo "PASS: $*"
}

verify_source_and_cargo() {
    echo "=== Auditing Android flavor sources & Rust dependency graphs ==="

    # 1. Zero Play Services / GMS references in base or mobile flavor sources/deps
    local gms_pattern='com\.google\.android\.gms|credentials-play-services|googleid|automotive_app_desc|projection\.gearhead|apps\.automotive\.media'
    if grep -rnE "$gms_pattern" \
        android/AndroidManifest.xml \
        android/MainActivity.kt \
        android/kotlin \
        android/flavors/mobile \
        Dioxus.toml; then
        fail "Found Google Play Services / Android Auto reference in base or mobile flavor!"
    fi
    pass "Base + mobile flavor sources and Dioxus.toml contain zero GMS / Android Auto references"

    # 2. Validate merged XML manifests for both flavors
    python3 - <<'PY'
from pathlib import Path
import xml.etree.ElementTree as ET

base = Path("android/AndroidManifest.xml").read_text(encoding="utf-8")
for flavor in ("mobile", "playstore"):
    fdir = Path("android/flavors") / flavor
    text = base
    for marker, filename in [
        ("<!-- FLAVOR_QUERIES -->", "manifest-queries.xml"),
        ("<!-- FLAVOR_ACTIVITY_INTENT_FILTERS -->", "manifest-activity-filters.xml"),
        ("<!-- FLAVOR_APPLICATION_METADATA -->", "manifest-app-metadata.xml"),
    ]:
        if marker not in text:
            raise SystemExit(f"Missing merge marker {marker} in android/AndroidManifest.xml")
        p = fdir / filename
        snippet = p.read_text(encoding="utf-8").rstrip("\n") if p.is_file() else ""
        text = text.replace(marker, snippet)
    ET.fromstring(text)
    for required_attr in (
        'android:launchMode="singleTask"',
        'android:autoVerify="true"',
        'android:host="nostr.blue"',
        'android:scheme="nostr"',
        'android:name="android.intent.action.SEND"',
        'android:name="android.intent.action.SEND_MULTIPLE"',
    ):
        if required_attr not in text:
            raise SystemExit(f"{flavor} merged manifest missing required deep-link/share declaration: {required_attr}")
    if flavor == "mobile":
        if "com.google.android.gms" in text:
            raise SystemExit("mobile merged manifest must not reference com.google.android.gms")
        for scheme in ("cashu", "bitcoin", "lightning", "payto", "scruple", "scash", "scruple-ecash", "bitcoincash", "spark"):
            if f'android:scheme="{scheme}"' not in text:
                raise SystemExit(f"mobile merged manifest missing expected scheme {scheme}")
    else:
        if "com.google.android.gms.car.application" not in text:
            raise SystemExit("playstore merged manifest missing Android Auto metadata")
        for scheme in ("cashu", "bitcoin", "lightning", "payto", "scruple", "scash", "scruple-ecash", "bitcoincash", "spark"):
            if f'android:scheme="{scheme}"' in text:
                raise SystemExit(f"playstore merged manifest must not declare crypto scheme {scheme}")
PY
    pass "Merged XML manifests validated for both mobile and playstore flavors"

    # 3. Verify Rust playstore dependency tree excludes Cashu, Mostro, BCH, Scruple, and Spark crates
    if [ "$CHECK_CARGO_TREE" -eq 1 ]; then
        local tree_out
        tree_out="$(cargo tree --no-default-features --features playstore --edges normal --prefix none)"
        for forbidden in \
            "cdk " "cdk-common " "cdk-redb " "nostrblue-cashu-engine " \
            "mostro-core " "nostrblue-mostro " "nostrblue-mostro-ui " "nostrblue-wallets-ui " \
            "nostrblue-bch " \
            "nostrblue-spark " "breez-sdk-spark " "spark-wallet " "spark " "flashnet " \
            "frost-core " "frost-secp256k1-tr " \
            "nostrblue-scruple " "scruple-cash-core " "scruple-cash-zk " \
            "winterfell " "sqisign " "fips204 "; do
            if grep -q "^${forbidden}" <<<"$tree_out"; then
                fail "playstore Cargo dependency graph includes forbidden crate: ${forbidden}"
            fi
        done
        pass "playstore Cargo dependency graph excludes Cashu, Mostro, BCH, Scruple, and Spark crates"
    fi

    # 4. Verify Play Store UI excludes ungated FundsKeyModal / self-custodial seed UI
    python3 - <<'PY'
from pathlib import Path

main_rs = Path("src/main.rs").read_text(encoding="utf-8")
if "components::FundsKeyModal {}" in main_rs:
    idx = main_rs.index("components::FundsKeyModal {}")
    window = main_rs[max(0, idx - 350):idx]
    if 'cfg(any(' not in window or 'feature = "cashu"' not in window:
        raise SystemExit("src/main.rs mounts components::FundsKeyModal without wallet feature cfg guard")

sections_rs = Path("src/routes/settings/sections_views.rs").read_text(encoding="utf-8")
if "Unified Funds Recovery Phrase" in sections_rs:
    idx = sections_rs.index("Unified Funds Recovery Phrase")
    window = sections_rs[max(0, idx - 450):idx]
    if 'cfg(any(' not in window or 'feature = "cashu"' not in window:
        raise SystemExit("src/routes/settings/sections_views.rs renders Unified Funds Recovery Phrase without wallet feature cfg guard")

login_rs = Path("src/components/login_section.rs").read_text(encoding="utf-8")
for forbidden_ungated in (
    "self-custodial Cashu / P2P keys",
    "self-custodial disclaimers for Cashu ecash",
):
    if forbidden_ungated in login_rs:
        idx = login_rs.index(forbidden_ungated)
        window = login_rs[max(0, idx - 250):idx]
        if 'cfg!(any(feature = "cashu"' not in window:
            raise SystemExit(f"src/components/login_section.rs exposes {forbidden_ungated!r} without cfg! guard")
PY
    pass "Play Store UI excludes ungated FundsKeyModal and self-custodial Cashu/Mostro copy"
}

verify_apk() {
    local apk="$1"
    [ -f "$apk" ] || fail "APK not found: $apk"
    echo "=== Auditing FOSS mobile APK: $apk ==="

    local sdk_root="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME}/Android/Sdk}}"
    local aapt=""
    if [ -d "$sdk_root/build-tools" ]; then
        aapt="$(find "$sdk_root/build-tools" -name aapt -type f 2>/dev/null | sort -V | tail -n1 || true)"
    fi

    if [ -n "$aapt" ] && [ -x "$aapt" ]; then
        local badging
        badging="$("$aapt" dump badging "$apk")"
        grep -q "package: name='com.nostr.blue.foss'" <<<"$badging" \
            || fail "APK package ID is not com.nostr.blue.foss"
        pass "APK package ID verified: com.nostr.blue.foss"

        local xmltree
        xmltree="$("$aapt" dump xmltree "$apk" AndroidManifest.xml)"
        if grep -q "com.google.android.gms" <<<"$xmltree"; then
            fail "FOSS APK AndroidManifest.xml contains com.google.android.gms metadata!"
        fi
        pass "FOSS APK manifest has zero com.google.android.gms entries"
    else
        echo "INFO: aapt not found; skipping badging/xmltree inspection"
    fi

    local apk_list
    apk_list="$(unzip -l "$apk")"
    if grep -q "automotive_app_desc" <<<"$apk_list"; then
        fail "FOSS APK unexpectedly bundles automotive_app_desc.xml!"
    fi
    pass "FOSS APK does not bundle Android Auto XML resources"

    # Scan classes*.dex strings for forbidden GMS / Play Services packages
    python3 - "$apk" <<'PY'
import sys, zipfile

forbidden = [
    b"Lcom/google/android/gms/",
    b"Lcom/google/android/libraries/identity/googleid/",
    b"Landroidx/credentials/playservices/",
]
with zipfile.ZipFile(sys.argv[1]) as zf:
    dex_files = [n for n in zf.namelist() if n.endswith(".dex")]
    if not dex_files:
        raise SystemExit("APK contains no DEX files")
    for dex in dex_files:
        data = zf.read(dex)
        for marker in forbidden:
            if marker in data:
                raise SystemExit(f"FOSS APK {dex} contains forbidden Play Services class marker: {marker!r}")
PY
    pass "FOSS APK DEX bytecode contains zero Google Play Services / googleid / credentials-play-services classes"

    # Verify 16KB page alignment (Android 15+ / GrapheneOS hygiene, `P3-3`) when zipalign is available.
    local zipalign=""
    if [ -d "$sdk_root/build-tools" ]; then
        zipalign="$(find "$sdk_root/build-tools" -name zipalign -type f 2>/dev/null | sort -V | tail -n1 || true)"
    fi
    if [ -n "$zipalign" ] && [ -x "$zipalign" ]; then
        if "$zipalign" -c -P 16 4 "$apk" >/dev/null 2>&1; then
            pass "FOSS APK passed 16KB page alignment check (zipalign -c -P 16 4)"
        else
            echo "WARN: FOSS APK is not 16KB-page-aligned (zipalign -c -P 16 4); verify AGP/packagingOptions extractNativeLibs" >&2
        fi
    fi
}

verify_aab() {
    local aab="$1"
    [ -f "$aab" ] || fail "AAB not found: $aab"
    echo "=== Auditing Play Store AAB: $aab ==="

    local aab_list
    aab_list="$(unzip -l "$aab")"
    grep -q "BundleConfig.pb" <<<"$aab_list" || fail "AAB missing BundleConfig.pb"
    grep -q "base/manifest/AndroidManifest.xml" <<<"$aab_list" || fail "AAB missing base/manifest/AndroidManifest.xml"
    grep -q "automotive_app_desc" <<<"$aab_list" || fail "Play Store AAB missing automotive_app_desc.xml"
    pass "Play Store AAB structure and Android Auto resources present"

    # Decode AAPT2 protobuf AndroidManifest.xml directly (works even without bundletool)
    # so ALL forbidden payment URI schemes — including `bitcoin` and `lightning` — are
    # verified strictly on `<data android:scheme="..."/>` attributes without false positives.
    python3 - "$aab" <<'PY'
import sys, zipfile

with zipfile.ZipFile(sys.argv[1]) as zf:
    manifest_bytes = zf.read("base/manifest/AndroidManifest.xml")

if b"com.nostr.blue" not in manifest_bytes:
    raise SystemExit("Play Store AAB manifest missing package com.nostr.blue")
if b"com.nostr.blue.foss" in manifest_bytes:
    raise SystemExit("Play Store AAB manifest unexpectedly references com.nostr.blue.foss")
if b"com.google.android.gms.car.application" not in manifest_bytes:
    raise SystemExit("Play Store AAB manifest missing com.google.android.gms.car.application")

# Minimal protobuf wire decoder for AAPT2 `aapt.pb.XmlNode`:
#   XmlNode:      field 1 = XmlElement (len-delimited)
#   XmlElement:   field 2 = name (string), field 3 = repeated XmlAttribute, field 4 = repeated XmlNode
#   XmlAttribute: field 2 = name (string), field 3 = value (string)
def iter_fields(buf):
    pos = 0
    end = len(buf)
    while pos < end:
        tag = 0
        shift = 0
        while pos < end:
            b = buf[pos]
            pos += 1
            tag |= (b & 0x7F) << shift
            if not (b & 0x80):
                break
            shift += 7
        field_num = tag >> 3
        wire_type = tag & 0x07
        if wire_type == 0:
            val = 0
            shift = 0
            while pos < end:
                b = buf[pos]
                pos += 1
                val |= (b & 0x7F) << shift
                if not (b & 0x80):
                    break
                shift += 7
            yield field_num, wire_type, val
        elif wire_type == 1:
            yield field_num, wire_type, buf[pos:pos + 8]
            pos += 8
        elif wire_type == 2:
            length = 0
            shift = 0
            while pos < end:
                b = buf[pos]
                pos += 1
                length |= (b & 0x7F) << shift
                if not (b & 0x80):
                    break
                shift += 7
            yield field_num, wire_type, buf[pos:pos + length]
            pos += length
        elif wire_type == 5:
            yield field_num, wire_type, buf[pos:pos + 4]
            pos += 4
        else:
            break

declared_schemes = set()

def walk_xml_node(buf):
    for fnum, wtype, val in iter_fields(buf):
        if fnum == 1 and wtype == 2:
            walk_xml_element(val)

def walk_xml_element(buf):
    el_name = ""
    attrs = []
    children = []
    for fnum, wtype, val in iter_fields(buf):
        if fnum == 2 and wtype == 2:
            el_name = val.decode("utf-8", errors="ignore")
        elif fnum == 3 and wtype == 2:
            attrs.append(val)
        elif fnum == 4 and wtype == 2:
            children.append(val)
    if el_name == "data":
        for attr_buf in attrs:
            aname = ""
            aval = ""
            for af, aw, av in iter_fields(attr_buf):
                if af == 2 and aw == 2:
                    aname = av.decode("utf-8", errors="ignore")
                elif af == 3 and aw == 2:
                    aval = av.decode("utf-8", errors="ignore")
            if aname == "scheme" and aval:
                declared_schemes.add(aval.lower())
    for child in children:
        walk_xml_node(child)

walk_xml_node(manifest_bytes)

forbidden = ("cashu", "bitcoin", "lightning", "payto", "scruple", "scash", "scruple-ecash", "bitcoincash", "spark")
for scheme in forbidden:
    if scheme in declared_schemes:
        raise SystemExit(f"Play Store AAB manifest still declares forbidden <data android:scheme=\"{scheme}\">")
PY
    pass "Play Store AAB manifest verified (com.nostr.blue, Android Auto enabled, zero forbidden payment schemes)"

    # Full bundletool manifest dump if bundletool jar is cached
    local bundletool=""
    bundletool="$(find "${GRADLE_USER_HOME:-$PROJECT_ROOT/.gradle-home}" "$HOME/.gradle" "$HOME/.cache" \
        -type f \( -name 'bundletool-all*.jar' -o -name 'bundletool*.jar' \) 2>/dev/null | head -n1 || true)"
    if [ -n "$bundletool" ] && unzip -p "$bundletool" META-INF/MANIFEST.MF 2>/dev/null | grep -q '^Main-Class:'; then
        local manifest_xml
        manifest_xml="$(java -jar "$bundletool" dump manifest --bundle="$aab")"
        grep -q 'package="com.nostr.blue"' <<<"$manifest_xml" || fail "bundletool: AAB package is not com.nostr.blue"
        grep -q 'com.google.android.gms.car.application' <<<"$manifest_xml" || fail "bundletool: missing Android Auto metadata"
        for scheme in cashu bitcoin lightning payto scruple scash scruple-ecash bitcoincash spark; do
            if grep -q "android:scheme=\"${scheme}\"" <<<"$manifest_xml"; then
                fail "bundletool: Play Store AAB declares forbidden scheme=${scheme}"
            fi
        done
        pass "bundletool manifest audit passed (com.nostr.blue, zero crypto schemes)"
    fi
}

if [ "$CHECK_SOURCE" -eq 1 ]; then
    verify_source_and_cargo
fi
if [ -n "$APK_PATH" ]; then
    verify_apk "$APK_PATH"
fi
if [ -n "$AAB_PATH" ]; then
    verify_aab "$AAB_PATH"
fi

echo "=== Android variant verification PASSED ==="
