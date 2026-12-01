#!/usr/bin/env sh
# Downloads, SHA-256 verifies, and installs the pinned Mihomo sidecar binary for macOS / Linux.
# Usage:
#   ./scripts/fetch-mihomo.sh [--out-dir DIR] [--target TARGET] [--force] [--verify-only]

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
MANIFEST="$SCRIPT_DIR/mihomo-sidecar.json"

OUT_DIR="$REPO_ROOT/target/debug"
TARGET_KEY=""
FORCE=0
VERIFY_ONLY=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out-dir)
            OUT_DIR="$2"
            shift 2
            ;;
        --target)
            TARGET_KEY="$2"
            shift 2
            ;;
        --force)
            FORCE=1
            shift
            ;;
        --verify-only)
            VERIFY_ONLY=1
            shift
            ;;
        -h|--help)
            echo "Usage: $0 [--out-dir DIR] [--target macos-aarch64|macos-x86_64|linux-x86_64|linux-aarch64] [--force] [--verify-only]"
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [ ! -f "$MANIFEST" ]; then
    echo "Pinned manifest not found: $MANIFEST" >&2
    exit 1
fi

detect_target() {
    os=$(uname -s | tr '[:upper:]' '[:lower:]')
    arch=$(uname -m | tr '[:upper:]' '[:lower:]')

    case "$os" in
        darwin) os_key="macos" ;;
        linux) os_key="linux" ;;
        *)
            echo "Unsupported OS: $os (use scripts/fetch-mihomo.ps1 on Windows)" >&2
            exit 1
            ;;
    esac

    case "$arch" in
        x86_64|amd64) arch_key="x86_64" ;;
        arm64|aarch64) arch_key="aarch64" ;;
        *)
            echo "Unsupported architecture: $arch" >&2
            exit 1
            ;;
    esac

    printf '%s-%s\n' "$os_key" "$arch_key"
}

if [ -z "$TARGET_KEY" ]; then
    TARGET_KEY=$(detect_target)
fi

read_manifest_fields() {
    if command -v python3 >/dev/null 2>&1; then
        python3 - "$MANIFEST" "$TARGET_KEY" <<'PY'
import json, sys
manifest_path, target_key = sys.argv[1], sys.argv[2]
with open(manifest_path, "r", encoding="utf-8") as fh:
    data = json.load(fh)
version = data.get("version", "")
target = data.get("targets", {}).get(target_key)
if not version or not target:
    sys.stderr.write(f"Target '{target_key}' not found in {manifest_path}\n")
    sys.exit(1)
print(version)
print(target["asset"])
print(target["url"])
print(target["sha256"].lower())
print(target["binary"])
PY
    elif command -v jq >/dev/null 2>&1; then
        jq -er --arg t "$TARGET_KEY" '
            .version,
            (.targets[$t] // error("Target not found") | .asset, .url, (.sha256 | ascii_downcase), .binary)
        ' "$MANIFEST"
    else
        echo "Either python3 or jq is required to parse $MANIFEST" >&2
        exit 1
    fi
}

FIELDS=$(read_manifest_fields)
PINNED_VERSION=$(printf '%s\n' "$FIELDS" | sed -n '1p')
ASSET_NAME=$(printf '%s\n' "$FIELDS" | sed -n '2p')
DOWNLOAD_URL=$(printf '%s\n' "$FIELDS" | sed -n '3p')
EXPECTED_SHA256=$(printf '%s\n' "$FIELDS" | sed -n '4p')
BINARY_NAME=$(printf '%s\n' "$FIELDS" | sed -n '5p')

DEST_BIN="$OUT_DIR/$BINARY_NAME"

verify_installed_binary() {
    if [ ! -x "$DEST_BIN" ]; then
        return 1
    fi
    version_out=$("$DEST_BIN" -v 2>&1 || true)
    case "$version_out" in
        *"$PINNED_VERSION"*)
            printf '%s\n' "$version_out"
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

if [ "$VERIFY_ONLY" -eq 1 ]; then
    if out=$(verify_installed_binary); then
        echo "Verified $DEST_BIN ($PINNED_VERSION): $out"
        exit 0
    fi
    echo "Verification failed for $DEST_BIN (expected $PINNED_VERSION)" >&2
    exit 1
fi

if [ "$FORCE" -eq 0 ]; then
    if verify_installed_binary >/dev/null 2>&1; then
        echo "Pinned Mihomo $PINNED_VERSION already present at $DEST_BIN"
        exit 0
    fi
fi

compute_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print tolower($1)}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print tolower($1)}'
    else
        echo "Neither sha256sum nor shasum is available" >&2
        exit 1
    fi
}

download_file() {
    if command -v curl >/dev/null 2>&1; then
        curl -fL --retry 3 --silent --show-error -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        echo "Neither curl nor wget is available" >&2
        exit 1
    fi
}

mkdir -p "$OUT_DIR"
TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/verve-mihomo-fetch.XXXXXX")
STAGED_BIN=""

cleanup() {
    if [ -n "$STAGED_BIN" ] && [ -e "$STAGED_BIN" ]; then
        rm -f "$STAGED_BIN"
    fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

ARCHIVE_PATH="$TMP_DIR/$ASSET_NAME"
echo "Downloading Mihomo $PINNED_VERSION ($TARGET_KEY) from $DOWNLOAD_URL ..."
download_file "$DOWNLOAD_URL" "$ARCHIVE_PATH"

ACTUAL_SHA256=$(compute_sha256 "$ARCHIVE_PATH")
if [ "$ACTUAL_SHA256" != "$EXPECTED_SHA256" ]; then
    echo "SHA-256 checksum mismatch for $ASSET_NAME!" >&2
    echo "Expected: $EXPECTED_SHA256" >&2
    echo "Actual:   $ACTUAL_SHA256" >&2
    exit 1
fi
echo "Verified SHA-256: $ACTUAL_SHA256"

STAGED_BIN="$OUT_DIR/.${BINARY_NAME}.tmp.$$"
gzip -dc "$ARCHIVE_PATH" > "$STAGED_BIN"
chmod +x "$STAGED_BIN"
mv -f "$STAGED_BIN" "$DEST_BIN"
STAGED_BIN=""

if out=$(verify_installed_binary); then
    echo "Installed Mihomo $PINNED_VERSION to $DEST_BIN"
    echo "$out"
else
    echo "Installed binary $DEST_BIN failed version check (expected $PINNED_VERSION)" >&2
    exit 1
fi
