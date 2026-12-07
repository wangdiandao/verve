#!/usr/bin/env python3
"""Generates or checks `assets/THIRD-PARTY-LICENSES.txt` for the shipped Verve binaries.

Usage:
    python scripts/third-party-licenses.py          # regenerate the notices file
    python scripts/third-party-licenses.py --check  # fail if the committed file is stale

The script resolves the normal (non-dev, non-build) dependency closure of the shipped binaries
(`verve-app`, `verve-service`) for the shipped Windows targets via `cargo metadata --locked`,
copies every license / notice file found in each crate package (identical texts are written once)
and appends the SPDX standard text from `scripts/licenses/` for crates whose packages carry no
license text. License compatibility itself is enforced by `cargo deny check licenses`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "assets" / "THIRD-PARTY-LICENSES.txt"
STANDARD_TEXTS = ROOT / "scripts" / "licenses"
SIDECAR_MANIFEST = ROOT / "scripts" / "mihomo-sidecar.json"

# Workspace members whose binaries are distributed in the installer and portable zip.
SHIPPED_MEMBERS = ("verve-app", "verve-service")
# Windows targets Verve currently ships (keep in sync with scripts/build-nsis-installer.ps1).
TARGETS = ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")

# File-name prefixes (case-insensitive) treated as license files; the first three carry license text.
LICENSE_PREFIXES = ("licen", "copying", "unlicense", "notice", "copyright")
LICENSE_TEXT_PREFIXES = LICENSE_PREFIXES[:3]
RULE = "-" * 80
WIDTH = 100


def cargo_metadata(target: str) -> dict:
    cargo = os.environ.get("CARGO", "cargo")
    result = subprocess.run(
        [cargo, "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=ROOT,
        check=True,
        capture_output=True,
    )
    return json.loads(result.stdout)


def normalize(text: str) -> str:
    """Unifies newlines, strips trailing whitespace and surrounding blank lines."""
    lines = [line.rstrip() for line in text.lstrip("\ufeff").splitlines()]
    return "\n".join(lines).strip("\n")


def is_license_file(name: str, prefixes: tuple[str, ...] = LICENSE_PREFIXES) -> bool:
    lower = name.lower()
    return any(lower.startswith(prefix) for prefix in prefixes)


def read_crate(package: dict) -> dict:
    pkg_dir = Path(package["manifest_path"]).parent
    paths = {p for p in pkg_dir.iterdir() if p.is_file() and is_license_file(p.name)}
    if package.get("license_file"):
        paths.add((pkg_dir / package["license_file"]).resolve())
    files = []
    for path in sorted(paths):
        try:
            name = path.relative_to(pkg_dir).as_posix()
        except ValueError:
            name = path.name
        files.append((name, normalize(path.read_bytes().decode("utf-8", errors="replace"))))
    license_expr = (package.get("license") or "").strip()
    if not license_expr:
        if not package.get("license_file"):
            raise SystemExit(f"{package['name']} {package['version']} declares no license")
        license_expr = "LicenseRef-file"
    return {
        "name": package["name"],
        "version": package["version"],
        "license": license_expr,
        "files": files,
    }


def shipped_crates() -> dict[tuple[str, str], dict]:
    crates: dict[tuple[str, str], dict] = {}
    for target in TARGETS:
        meta = cargo_metadata(target)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        members = set(meta["workspace_members"])
        stack = [pid for pid in members if packages[pid]["name"] in SHIPPED_MEMBERS]
        if len(stack) != len(SHIPPED_MEMBERS):
            raise SystemExit("could not find every shipped workspace member in cargo metadata")
        seen: set[str] = set()
        while stack:
            pid = stack.pop()
            if pid in seen:
                continue
            seen.add(pid)
            for dep in nodes[pid]["deps"]:
                # `kind` is null for normal dependencies; skip dev- and build-only edges.
                if any(kind.get("kind") is None for kind in dep["dep_kinds"]):
                    stack.append(dep["pkg"])
        for pid in seen - members:
            package = packages[pid]
            key = (package["name"], package["version"])
            if key not in crates:
                crates[key] = read_crate(package)
    return dict(sorted(crates.items()))


def license_ids(expr: str) -> list[str]:
    tokens = expr.replace("/", " OR ").replace("(", " ").replace(")", " ").split()
    ids: list[str] = []
    skip_next = False
    for token in tokens:
        if skip_next:
            skip_next = False
            continue
        if token == "WITH":
            skip_next = True
            continue
        if token in ("AND", "OR") or token in ids:
            continue
        ids.append(token)
    return ids


def wrap(words: list[str]) -> str:
    lines: list[str] = []
    line = ""
    for word in words:
        if line and len(line) + 1 + len(word) > WIDTH:
            lines.append(line)
            line = ""
        line = f"{line} {word}" if line else word
    lines.append(line)
    return "\n".join(lines) + "\n"


def wrap_list(head: str, items: list[str]) -> str:
    words = head.split(" ")
    words += [f"{item}," for item in items[:-1]] + items[-1:]
    return wrap(words)


def mihomo_section() -> str:
    sidecar = json.loads(SIDECAR_MANIFEST.read_text(encoding="utf-8"))
    version = sidecar.get("version", "unknown")
    repo = sidecar.get("upstream_repo", "MetaCubeX/mihomo")
    text = (
        f"Verve installers and portable archives also bundle the unmodified Mihomo {version} "
        f"executable (mihomo.exe) from https://github.com/{repo}, distributed under GPL-3.0. "
        f"Its complete corresponding source code is available at "
        f"https://github.com/{repo}/tree/{version}. The GPL-3.0 text is in the LICENSE file next "
        f"to this notice."
    )
    geodata_text = (
        "Verve installers and portable archives also bundle default GeoIP/GeoSite/ASN databases "
        "(geodata/Country.mmdb, geodata/GeoIP.dat, geodata/GeoSite.dat, geodata/ASN.mmdb) from "
        "https://github.com/MetaCubeX/meta-rules-dat (GPL-3.0). This product includes GeoLite2 "
        "data created by MaxMind, available from https://www.maxmind.com."
    )
    return (
        "Bundled executables and data\n----------------------------\n\n"
        + wrap(text.split(" "))
        + "\n"
        + wrap(geodata_text.split(" "))
    )


def render(crates: dict[tuple[str, str], dict]) -> str:
    out = ["Third-party licenses\n====================\n\n"]
    intro = (
        "Verve is licensed under GPL-3.0-or-later (see LICENSE). Its Windows builds "
        f"({', '.join(TARGETS)}) include the {len(crates)} Rust crates listed below. Their "
        "license and notice files are reproduced after the list; identical texts are shown once."
    )
    out.append(wrap(intro.split(" ")))
    out.append("\nGenerated by `python scripts/third-party-licenses.py`. Do not edit by hand.\n\n")
    out.append(mihomo_section())
    out.append("\nCrates\n------\n\n")
    labels = {key: f"{c['name']} {c['version']}" for key, c in crates.items()}
    width = max((len(label) for label in labels.values()), default=0)
    for key, crate in crates.items():
        out.append(f"{labels[key]:<{width}}  {crate['license']}\n")

    texts: dict[str, list[str]] = {}
    standard: dict[str, list[str]] = {}
    for key, crate in crates.items():
        for file_name, text in crate["files"]:
            texts.setdefault(text, []).append(f"{labels[key]} ({file_name})")
        has_text = any(
            is_license_file(name.rsplit("/", 1)[-1], LICENSE_TEXT_PREFIXES)
            for name, _ in crate["files"]
        )
        if not has_text:
            for spdx in license_ids(crate["license"]):
                standard.setdefault(spdx, []).append(labels[key])

    out.append("\nLicense texts\n-------------\n")
    for text, users in texts.items():
        out.append(f"\n{RULE}\n")
        out.append(wrap_list("Used by:", users))
        out.append(f"\n{text}\n")
    for spdx in sorted(standard):
        users = standard[spdx]
        path = STANDARD_TEXTS / f"{spdx}.txt"
        if not path.is_file():
            raise SystemExit(
                f"{users[0]} ships no license text; add the SPDX text of {spdx} to {path}"
            )
        out.append(f"\n{RULE}\n")
        head = f"Standard text of {spdx}, for crates whose packages include no license text:"
        out.append(wrap_list(head, users))
        out.append(f"\n{normalize(path.read_text(encoding='utf-8'))}\n")
    return "".join(out)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if the notices file is stale")
    args = parser.parse_args()

    text = render(shipped_crates())
    relative = OUTPUT.relative_to(ROOT).as_posix()
    if args.check:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.is_file() else ""
        if current.replace("\r\n", "\n") != text:
            print(
                f"{relative} is out of date; run `python scripts/third-party-licenses.py`",
                file=sys.stderr,
            )
            return 1
        print(f"{relative} is up to date")
        return 0
    OUTPUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {relative}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
