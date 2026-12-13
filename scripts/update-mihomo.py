#!/usr/bin/env python3
"""Checks for and applies upstream MetaCubeX/mihomo sidecar updates.

Usage:
    python scripts/update-mihomo.py --check            # check whether a newer stable release exists
    python scripts/update-mihomo.py                    # update manifest, third-party licenses, and CHANGELOG.md
    python scripts/update-mihomo.py --version v1.19.35 # pin a specific upstream release tag

The script queries the GitHub Releases API for the repository recorded in
`scripts/mihomo-sidecar.json`, downloads every configured platform asset to compute and cross-check
its SHA-256 digest, updates `scripts/mihomo-sidecar.json`, regenerates
`assets/THIRD-PARTY-LICENSES.txt`, and records the kernel bump under `CHANGELOG.md` `## Unreleased`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST_PATH = ROOT / "scripts" / "mihomo-sidecar.json"
CHANGELOG_PATH = ROOT / "CHANGELOG.md"
LICENSES_SCRIPT = ROOT / "scripts" / "third-party-licenses.py"

USER_AGENT = "verve-mihomo-updater"
DOWNLOAD_CHUNK_SIZE = 1024 * 1024
HTTP_TIMEOUT_SECONDS = 60
MAX_RETRIES = 3

SEMVER_TAG_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
CHANGELOG_BUMP_RE = re.compile(
    r"^- Updated bundled Mihomo kernel (?:from `(?P<from>v[^`\s]+)` )?to `v[^`\s]+`\.$",
    re.MULTILINE,
)


def parse_semver_tag(tag: str) -> tuple[int, int, int] | None:
    match = SEMVER_TAG_RE.match(tag.strip())
    if not match:
        return None
    return (int(match.group(1)), int(match.group(2)), int(match.group(3)))


def normalize_tag(version: str) -> str:
    cleaned = version.strip()
    if re.match(r"^\d+\.\d+\.\d+$", cleaned):
        return f"v{cleaned}"
    return cleaned


def github_headers(accept: str = "application/vnd.github+json") -> dict[str, str]:
    headers = {
        "Accept": accept,
        "User-Agent": USER_AGENT,
        "X-GitHub-Api-Version": "2022-11-28",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token.strip()}"
    return headers


def request_with_retry(req: urllib.request.Request):
    last_err: Exception | None = None
    for attempt in range(1, MAX_RETRIES + 1):
        try:
            return urllib.request.urlopen(req, timeout=HTTP_TIMEOUT_SECONDS)
        except (urllib.error.URLError, TimeoutError, OSError) as err:
            last_err = err
            if isinstance(err, urllib.error.HTTPError) and err.code in (400, 401, 403, 404):
                raise
            if attempt == MAX_RETRIES:
                raise
            time.sleep(attempt * 2)
    assert last_err is not None
    raise last_err


def fetch_release(repo: str, requested_version: str | None) -> dict:
    if requested_version:
        tag = normalize_tag(requested_version)
        url = f"https://api.github.com/repos/{repo}/releases/tags/{tag}"
    else:
        url = f"https://api.github.com/repos/{repo}/releases/latest"

    req = urllib.request.Request(url, headers=github_headers())
    try:
        with request_with_retry(req) as resp:
            release = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as err:
        detail = err.read().decode("utf-8", errors="replace").strip()
        raise SystemExit(f"GitHub API request failed ({err.code}) for {url}: {detail}") from err

    if not requested_version and (release.get("draft") or release.get("prerelease")):
        raise SystemExit(
            f"Refusing non-stable release '{release.get('tag_name')}' from {url}"
        )
    if not release.get("tag_name"):
        raise SystemExit(f"GitHub release payload from {url} is missing 'tag_name'")
    return release


def download_and_sha256(url: str) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    last_err: Exception | None = None
    for attempt in range(1, MAX_RETRIES + 1):
        try:
            hasher = hashlib.sha256()
            with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT_SECONDS) as resp:
                while True:
                    chunk = resp.read(DOWNLOAD_CHUNK_SIZE)
                    if not chunk:
                        break
                    hasher.update(chunk)
            return hasher.hexdigest().lower()
        except (urllib.error.URLError, TimeoutError, OSError) as err:
            last_err = err
            if isinstance(err, urllib.error.HTTPError) and err.code in (400, 401, 403, 404):
                raise
            if attempt == MAX_RETRIES:
                raise
            time.sleep(attempt * 2)
    assert last_err is not None
    raise last_err


def is_update_available(
    current_version: str, latest_version: str, explicit_version: bool
) -> bool:
    if latest_version == current_version:
        return False
    if explicit_version:
        return True
    current_semver = parse_semver_tag(current_version)
    latest_semver = parse_semver_tag(latest_version)
    if current_semver is not None and latest_semver is not None:
        return latest_semver > current_semver
    return True


def write_github_output(path: Path, values: dict[str, str]) -> None:
    lines: list[str] = []
    for key, value in values.items():
        if "\n" in value or "\r" in value:
            raise SystemExit(f"GITHUB_OUTPUT value for '{key}' contains a newline")
        lines.append(f"{key}={value}\n")
    with path.open("a", encoding="utf-8", newline="\n") as fh:
        fh.writelines(lines)


def update_manifest(manifest: dict, release: dict) -> dict:
    current_version = str(manifest["version"])
    latest_version = str(release["tag_name"])
    assets_by_name = {
        str(asset["name"]): asset for asset in release.get("assets", []) if asset.get("name")
    }

    updated = json.loads(json.dumps(manifest))
    updated["version"] = latest_version

    targets = updated.get("targets", {})
    if not targets:
        raise SystemExit(f"No targets defined in {MANIFEST_PATH}")

    for target_key, target in targets.items():
        old_asset = str(target["asset"])
        if current_version not in old_asset:
            raise SystemExit(
                f"Target '{target_key}' asset '{old_asset}' does not contain current version "
                f"'{current_version}'"
            )
        new_asset = old_asset.replace(current_version, latest_version)
        asset_meta = assets_by_name.get(new_asset)
        if asset_meta is None:
            raise SystemExit(
                f"Expected asset '{new_asset}' for target '{target_key}' was not found in "
                f"release '{latest_version}'"
            )

        download_url = str(asset_meta["browser_download_url"])
        print(f"Hashing {target_key}: {new_asset} ...", flush=True)
        computed_sha256 = download_and_sha256(download_url)

        api_digest = str(asset_meta.get("digest") or "").strip().lower()
        if api_digest.startswith("sha256:"):
            expected_digest = api_digest.split(":", 1)[1]
            if computed_sha256 != expected_digest:
                raise SystemExit(
                    f"SHA-256 mismatch against GitHub asset digest for {new_asset}: "
                    f"downloaded={computed_sha256}, api={expected_digest}"
                )

        target["asset"] = new_asset
        target["url"] = download_url
        target["sha256"] = computed_sha256
        print(f"  sha256: {computed_sha256}", flush=True)

    return updated


def update_changelog(old_version: str, new_version: str) -> bool:
    if not CHANGELOG_PATH.is_file():
        return False

    raw = CHANGELOG_PATH.read_text(encoding="utf-8")
    normalized = raw.replace("\r\n", "\n")

    unreleased_match = re.search(r"^## Unreleased[ \t]*$", normalized, re.MULTILINE)
    if not unreleased_match:
        raise SystemExit(f"Could not locate '## Unreleased' section in {CHANGELOG_PATH}")

    section_start = unreleased_match.end()
    next_release_match = re.search(r"^## ", normalized[section_start:], re.MULTILINE)
    section_end = section_start + next_release_match.start() if next_release_match else len(normalized)
    unreleased_body = normalized[section_start:section_end]

    existing_bump = CHANGELOG_BUMP_RE.search(unreleased_body)
    if existing_bump:
        original_from = existing_bump.group("from") or old_version
        replacement = f"- Updated bundled Mihomo kernel from `{original_from}` to `{new_version}`."
        new_body = (
            unreleased_body[: existing_bump.start()]
            + replacement
            + unreleased_body[existing_bump.end() :]
        )
    else:
        bullet = f"- Updated bundled Mihomo kernel from `{old_version}` to `{new_version}`."
        core_heading = re.search(r"^### Core & Kernel[ \t]*$", unreleased_body, re.MULTILINE)
        if core_heading:
            insert_at = core_heading.end()
            rest = unreleased_body[insert_at:]
            stripped = rest.lstrip("\n")
            new_body = unreleased_body[:insert_at] + "\n\n" + bullet + "\n" + stripped
        else:
            stripped = unreleased_body.lstrip("\n")
            spacer = "\n\n" if (stripped or next_release_match is not None) else "\n"
            new_body = f"\n\n### Core & Kernel\n\n{bullet}{spacer}{stripped}"

    updated_text = normalized[:section_start] + new_body + normalized[section_end:]
    if updated_text == normalized:
        return False

    CHANGELOG_PATH.write_text(updated_text, encoding="utf-8", newline="\n")
    return True


def regenerate_third_party_licenses() -> None:
    subprocess.run(
        [sys.executable, str(LICENSES_SCRIPT)],
        cwd=ROOT,
        check=True,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--check",
        action="store_true",
        help="only check whether a newer Mihomo release is available without modifying files",
    )
    parser.add_argument(
        "--fail-on-outdated",
        action="store_true",
        help="with --check, exit with code 1 if a newer Mihomo release is available",
    )
    parser.add_argument(
        "--version",
        default="",
        help="optional explicit upstream release tag to pin (defaults to latest stable release)",
    )
    parser.add_argument(
        "--no-licenses",
        action="store_true",
        help="skip regenerating assets/THIRD-PARTY-LICENSES.txt",
    )
    parser.add_argument(
        "--no-changelog",
        action="store_true",
        help="skip recording the update under CHANGELOG.md Unreleased",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=None,
        help="append key=value outputs to the given GITHUB_OUTPUT file",
    )
    parser.add_argument(
        "--release-notes-file",
        type=Path,
        default=None,
        help="write the upstream release notes markdown to the given file path",
    )
    args = parser.parse_args()

    if not MANIFEST_PATH.is_file():
        raise SystemExit(f"Sidecar manifest not found: {MANIFEST_PATH}")

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    repo = str(manifest.get("upstream_repo", "MetaCubeX/mihomo")).strip()
    current_version = str(manifest.get("version", "")).strip()
    if not current_version:
        raise SystemExit(f"Manifest {MANIFEST_PATH} is missing 'version'")

    requested_version = args.version.strip() or None
    release = fetch_release(repo, requested_version)
    latest_version = str(release["tag_name"]).strip()
    release_url = str(release.get("html_url") or f"https://github.com/{repo}/releases/tag/{latest_version}")
    published_at = str(release.get("published_at") or "")
    update_available = is_update_available(
        current_version, latest_version, explicit_version=requested_version is not None
    )

    if args.release_notes_file is not None:
        notes = str(release.get("body") or "").replace("\r\n", "\n").strip()
        max_chars = 16000
        if len(notes) > max_chars:
            notes = notes[:max_chars].rstrip() + "\n\n*(truncated — see full upstream release notes)*"
        args.release_notes_file.parent.mkdir(parents=True, exist_ok=True)
        args.release_notes_file.write_text((notes + "\n") if notes else "", encoding="utf-8", newline="\n")

    if args.github_output is not None:
        write_github_output(
            args.github_output,
            {
                "update_available": "true" if update_available else "false",
                "current_version": current_version,
                "latest_version": latest_version,
                "release_url": release_url,
                "published_at": published_at,
                "upstream_repo": repo,
            },
        )

    if not update_available:
        print(f"Bundled Mihomo is already up to date ({current_version}; upstream {latest_version}).")
        return 0

    print(f"Newer Mihomo release detected: {current_version} -> {latest_version} ({release_url})")
    if args.check:
        return 1 if args.fail_on_outdated else 0

    updated_manifest = update_manifest(manifest, release)
    MANIFEST_PATH.write_text(
        json.dumps(updated_manifest, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"Updated {MANIFEST_PATH.relative_to(ROOT).as_posix()} to {latest_version}")

    if not args.no_licenses:
        regenerate_third_party_licenses()

    if not args.no_changelog:
        if update_changelog(current_version, latest_version):
            print(f"Updated {CHANGELOG_PATH.relative_to(ROOT).as_posix()}")

    return 0


if __name__ == "__main__":
    sys.exit(main())
