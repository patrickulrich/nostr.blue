#!/usr/bin/env python3
"""Audit release Web WASM size by section, crate, vertical, monomorphization, and data blob.

Works without requiring `twiggy` by parsing the WebAssembly binary directly.
When given a pre-strip WASM binary (e.g. `target/wasm32-unknown-unknown/wasm-release/nostrblue.wasm`),
demangles the `name` section via `c++filt` to produce crate, vertical, and monomorphization reports.

Usage:
  python3 scripts/audit-wasm-symbols.py [opt_wasm_path] [--named pre_strip_wasm_path] [--top 25]
"""

import argparse
import collections
import gzip
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

SECTION_NAMES = {
    0: "custom",
    1: "type",
    2: "import",
    3: "function",
    4: "table",
    5: "memory",
    6: "global",
    7: "export",
    8: "start",
    9: "element",
    10: "code",
    11: "data",
    12: "datacount",
}

VERTICAL_PATTERNS = [
    ("articles / wiki / publications / citations / nips", r"(::articles\b|::wiki\b|::publication|::citation|::nips\b|Article|Wiki|Publication|Citation|nips_registry|jotdown|pulldown_cmark|asciidoc|Djot)"),
    ("cashu wallet (cdk)", r"(::cashu\b|\bcdk\b|cdk_|Cashu|::nip60)"),
    ("code hosting", r"(::code\b|::code_|git_hosting|git_native|CodeRepo|CodeIssue|CodePull|nip34)"),
    ("music / podcasts / radio", r"(::music\b|::podcast|::radio\b|::audio\b|wavlake|Music|Podcast|Radio|TrackCard|AlbumCard)"),
    ("events / calendar", r"(::events\b|::calendar\b|Calendar|EventDetail|nip52)"),
    ("mostro", r"(mostro|Mostro)"),
    ("places / maps", r"(::places\b|::maps\b|::map\b|btcmap|geocoding|geohash|Place|Map)"),
    ("shop / marketplace", r"(::shop\b|::shop_|shop_store|ShopProduct|ShopHome|ShopCart|ShopOrder|ShopMerchant|ShopCollection|nip15|nip99)"),
    ("scruple wallet", r"(scruple|Scruple|sqisign|Sqisign)"),
    ("communities / groups / topics / chats", r"(::community\b|::groups\b|::topics\b|::chats\b|Community|GroupWorkspace|Topic|Channel)"),
    ("video / live / verts", r"(::video\b|::live\b|Verts|Video|LiveStream|hls)"),
    ("marmot / openmls", r"(marmot|Marmot|openmls|Openmls|mls_)"),
    ("ai_chat & mcp", r"(ai_chat|ai_tools|AIChat|ppq|routstr|Routstr|Ppq|Mcp|mcp_client)"),
    ("blossom / media / image", r"(blossom|Blossom|\bimage\b|zune_jpeg|\bpng\b)"),
    ("faith / scripture", r"(::faith\b|::bible\b|::quran\b|::scripture|Bible|Quran|Faith|Scripture)"),
    ("sqlite / nostr-sqlite", r"(sqlite|fts5|rtree|yy_reduce|whereLoop|resolveExpr|selectExpander|vdbe|btree|pager)"),
    ("bch wallet", r"(::bch\b|nostrblue_bch|Bch|bitcoincash)"),
    ("btc wallet", r"(::btc\b|nostrblue_btc|BtcWallet|BtcHub|bip84|bip352|nip_bc|esplora)"),
    ("spark wallet", r"(::spark\b|nostrblue_spark|Spark)"),
    ("weather", r"(nostrblue_weather|::weather\b|Weather)"),
]


def read_u32(data: bytes, pos: int) -> tuple[int, int]:
    res = 0
    shift = 0
    while True:
        b = data[pos]
        pos += 1
        res |= (b & 0x7F) << shift
        if not (b & 0x80):
            return res, pos
        shift += 7


def parse_wasm(path: Path):
    data = path.read_bytes()
    if data[:4] != b"\x00asm":
        raise SystemExit(f"Not a valid WASM binary: {path}")
    pos = 8
    sections = []
    num_imp = 0
    code_sizes = []
    func_names = {}
    data_seg0 = b""

    while pos < len(data):
        sid = data[pos]
        pos += 1
        sz, pos = read_u32(data, pos)
        start = pos
        end = pos + sz
        cname = ""
        if sid == 0:
            nlen, p = read_u32(data, pos)
            cname = data[p : p + nlen].decode("utf-8", "replace")
            p += nlen
            if cname == "name":
                while p < end:
                    subid = data[p]
                    p += 1
                    subsz, p = read_u32(data, p)
                    subend = p + subsz
                    if subid == 1:
                        fcnt, q = read_u32(data, p)
                        for _ in range(fcnt):
                            fidx, q = read_u32(data, q)
                            fl, q = read_u32(data, q)
                            func_names[fidx] = data[q : q + fl].decode("utf-8", "replace")
                            q += fl
                    p = subend
        elif sid == 2:
            cnt, p = read_u32(data, pos)
            for _ in range(cnt):
                ml, p = read_u32(data, p)
                p += ml
                nl, p = read_u32(data, p)
                p += nl
                kind = data[p]
                p += 1
                if kind == 0:
                    num_imp += 1
                    _, p = read_u32(data, p)
                elif kind == 1:
                    p += 1
                    fl, p = read_u32(data, p)
                    _, p = read_u32(data, p)
                    if fl & 1:
                        _, p = read_u32(data, p)
                elif kind == 2:
                    fl, p = read_u32(data, p)
                    _, p = read_u32(data, p)
                    if fl & 1:
                        _, p = read_u32(data, p)
                elif kind == 3:
                    p += 2
        elif sid == 10:
            cnt, p = read_u32(data, pos)
            for i in range(cnt):
                bsz, p = read_u32(data, p)
                code_sizes.append((num_imp + i, bsz))
                p += bsz
        elif sid == 11:
            cnt, p = read_u32(data, pos)
            for i in range(cnt):
                fl, p = read_u32(data, pos)
                if fl == 0:
                    p += 1
                    while data[p - 1] != 0x0B:
                        p += 1
                elif fl == 2:
                    _, p = read_u32(data, pos)
                    p += 1
                    while data[p - 1] != 0x0B:
                        p += 1
                dlen, p = read_u32(data, p)
                if i == 0:
                    data_seg0 = data[p : p + dlen]
                p += dlen

        sections.append((SECTION_NAMES.get(sid, str(sid)), cname, start, sz))
        pos = end

    return data, sections, code_sizes, func_names, data_seg0


def demangle_all(names: list[str]) -> list[str]:
    tool = shutil.which("c++filt") or shutil.which("rustfilt")
    if not tool:
        return names
    proc = subprocess.run([tool], input="\n".join(names), text=True, capture_output=True, check=False)
    out = proc.stdout.splitlines()
    return out if len(out) == len(names) else names


def strip_generics(s: str) -> str:
    s = re.sub(r"\[[0-9a-f]+\]", "", s)
    out = []
    depth = 0
    for ch in s:
        if ch == "<":
            if depth == 0:
                out.append("<_>")
            depth += 1
        elif ch == ">":
            depth = max(0, depth - 1)
        elif depth == 0:
            out.append(ch)
    return re.sub(r"::\{closure#\d+\}", "::{closure}", "".join(out))


def classify_crate(name: str) -> str:
    s = re.sub(r"\[[0-9a-f]+\]::", "::", name)
    s = re.sub(r"::h[0-9a-f]{16}$", "", s)
    if s.startswith("<"):
        m = re.search(r"(nostrblue[a-z0-9_]*)", s)
        if m:
            return m.group(1)
        m2 = re.match(r"^<[&*\(\[\s]*(?:mut\s+)?([a-zA-Z_][a-zA-Z0-9_]*)", s)
        return m2.group(1) if m2 else "<impl>"
    if "::" not in s:
        if s.startswith("sqlite3"):
            return "<C:sqlite3>"
        if s.startswith("secp256k1") or s.startswith("rustsecp256k1"):
            return "<C:secp256k1>"
        return "<C/runtime>"
    return s.split("::", 1)[0]


def report_sections(label: str, data: bytes, sections) -> None:
    gz_total = len(gzip.compress(data, 6))
    print(f"=== {label} (raw={len(data)/1048576:.2f} MiB, gzip~={gz_total/1048576:.2f} MiB) ===")
    for sname, cname, start, sz in sections:
        if sz < 4096 and sname not in ("code", "data"):
            continue
        gz = len(gzip.compress(data[start : start + sz], 6))
        tag = f"{sname}({cname})" if cname else sname
        print(f"  {tag:30s} raw={sz/1048576:6.2f} MiB  gzip~={gz/1048576:6.2f} MiB")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("opt_wasm", nargs="?", help="Optimized WASM file (auto-detected if omitted)")
    ap.add_argument("--named", default="target/wasm32-unknown-unknown/wasm-release/nostrblue.wasm", help="Pre-strip WASM with name section")
    ap.add_argument("--top", type=int, default=20, help="Rows per summary table")
    args = ap.parse_args()

    opt_path = Path(args.opt_wasm) if args.opt_wasm else None
    if opt_path is None:
        root = Path("target/dx/nostrblue/release/web/public")
        cands = [
            p for p in root.rglob("*.wasm")
            if not any(
                part in p.parts
                for part in ("scruple-sdk", "spark-sdk", "cashu-sdk", "marmot-sdk", "bch-sdk", "btc-sdk", "qr-sdk")
            )
            and not p.name.startswith(("module_", "chunk_"))
        ] if root.is_dir() else []
        if cands:
            opt_path = max(cands, key=lambda p: p.stat().st_mtime)

    if opt_path and opt_path.is_file():
        data, secs, _, _, _ = parse_wasm(opt_path)
        report_sections(f"Optimized: {opt_path.name}", data, secs)

    named_path = Path(args.named)
    if not named_path.is_file():
        print(f"(No pre-strip named WASM found at {named_path}; skipping symbol tables.)")
        return

    ndata, nsecs, code_sizes, func_names, data_seg0 = parse_wasm(named_path)
    report_sections(f"Pre-strip: {named_path.name}", ndata, nsecs)

    raw_names = [func_names.get(fidx, "<unnamed>") for fidx, _ in code_sizes]
    demangled = demangle_all(raw_names)
    total_code = sum(sz for _, sz in code_sizes) or 1

    crate_b = collections.Counter()
    mono_b = collections.Counter()
    mono_n = collections.Counter()
    vert_b = collections.Counter()
    for (_, sz), dn in zip(code_sizes, demangled):
        crate_b[classify_crate(dn)] += sz
        base = strip_generics(dn)
        mono_b[base] += sz
        mono_n[base] += 1
        for vname, pat in VERTICAL_PATTERNS:
            if re.search(pat, dn):
                vert_b[vname] += sz
                break

    print(f"\n--- Top {args.top} Crates (code={total_code/1048576:.2f} MiB) ---")
    for c, b in crate_b.most_common(args.top):
        print(f"  {b/1048576:6.2f} MiB ({100*b/total_code:5.2f}%)  {c}")

    print(f"\n--- Top {args.top} Monomorphization Families ---")
    shown = 0
    for base, b in mono_b.most_common():
        if mono_n[base] < 2:
            continue
        print(f"  {b/1048576:5.2f} MiB ({mono_n[base]:5d}x)  {base[:100]}")
        shown += 1
        if shown >= args.top:
            break

    print("\n--- Vertical Attribution ---")
    for vname, b in vert_b.most_common():
        print(f"  {b/1048576:5.2f} MiB ({100*b/total_code:4.1f}%)  {vname}")

    # Highlight high-entropy (>85% gzip) data blobs >= 32 KiB
    print("\n--- High-Entropy Data Blobs (>= 32 KiB, >85% gzip) ---")
    in_run = False
    run_start = 0
    for off in range(0, len(data_seg0), 4096):
        chunk = data_seg0[off : off + 4096]
        if len(chunk) < 1024:
            continue
        ratio = len(gzip.compress(chunk, 6)) / len(chunk)
        if ratio > 0.85 and not in_run:
            in_run = True
            run_start = off
        elif ratio <= 0.85 and in_run:
            in_run = False
            if off - run_start >= 32768:
                print(f"  0x{1048576+run_start:x}..0x{1048576+off:x}  {(off-run_start)/1024:6.1f} KiB")
    if in_run and len(data_seg0) - run_start >= 32768:
        print(f"  0x{1048576+run_start:x}..END  {(len(data_seg0)-run_start)/1024:6.1f} KiB")


if __name__ == "__main__":
    main()
