#!/bin/sh
# Audited, zero-dependency installer for Evitern (macOS and Linux).
# Verifies SHA-256 checksums before extracting, installs to ~/.local/bin, updates user PATH,
# and clears macOS Gatekeeper quarantine when present.
set -eu

DEFAULT_REPO="__EVITERN_DEFAULT_REPO__"
DEFAULT_VERSION="__EVITERN_DEFAULT_VERSION__"

REPO="${EVITERN_REPO:-$DEFAULT_REPO}"
VERSION="${EVITERN_VERSION:-$DEFAULT_VERSION}"
INSTALL_DIR="${EVITERN_INSTALL_DIR:-$HOME/.local/bin}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Error: required command '$1' was not found in PATH." >&2
        exit 1
    fi
}

need_cmd grep
need_cmd awk
need_cmd curl
need_cmd tar
need_cmd uname

case "$REPO" in
    ""|*"DEFAULT_REPO__"*)
        echo "Error: EVITERN_REPO must be set to '<owner>/<repo>' when running install.sh directly from source." >&2
        exit 1
        ;;
esac
if ! printf '%s' "$REPO" | grep -Eq '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'; then
    echo "Error: invalid EVITERN_REPO '${REPO}' (expected '<owner>/<repo>')." >&2
    exit 1
fi
if printf '%s' "$INSTALL_DIR" | LC_ALL=C grep -q '[[:cntrl:]"'\''`$;|&()]'; then
    echo "Error: EVITERN_INSTALL_DIR contains unsafe shell characters." >&2
    exit 1
fi

OS_RAW="$(uname -s)"
ARCH_RAW="$(uname -m)"

case "$OS_RAW" in
    Darwin)
        case "$ARCH_RAW" in
            arm64|aarch64) PLATFORM="macos-apple-silicon" ;;
            x86_64|amd64)  PLATFORM="macos-intel" ;;
            *)
                echo "Error: unsupported macOS architecture '$ARCH_RAW'." >&2
                exit 1
                ;;
        esac
        ;;
    Linux)
        case "$ARCH_RAW" in
            x86_64|amd64)
                PLATFORM="linux-x64"
                if [ ! -e /lib64/ld-linux-x86-64.so.2 ] || ldd --version 2>&1 | grep -qi musl; then
                    PLATFORM="linux-x64-musl"
                elif command -v getconf >/dev/null 2>&1; then
                    GLIBC_VER="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{ print $2 }')"
                    if [ -n "$GLIBC_VER" ]; then
                        GLIBC_MAJOR="$(printf '%s' "$GLIBC_VER" | awk -F. '{ print $1 + 0 }')"
                        GLIBC_MINOR="$(printf '%s' "$GLIBC_VER" | awk -F. '{ print $2 + 0 }')"
                        if [ "$GLIBC_MAJOR" -lt 2 ] || { [ "$GLIBC_MAJOR" -eq 2 ] && [ "$GLIBC_MINOR" -lt 35 ]; }; then
                            PLATFORM="linux-x64-musl"
                        fi
                    fi
                fi
                ;;
            aarch64|arm64) PLATFORM="linux-arm64" ;;
            *)
                echo "Error: unsupported Linux architecture '$ARCH_RAW'." >&2
                exit 1
                ;;
        esac
        ;;
    *)
        echo "Error: unsupported operating system '$OS_RAW'. On Windows, use install.ps1." >&2
        exit 1
        ;;
esac

case "$VERSION" in
    ""|"latest"|*"DEFAULT_VERSION__"*)
        LATEST_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
        VERSION="${LATEST_URL##*/}"
        if [ -z "$VERSION" ] || [ "$VERSION" = "releases" ]; then
            echo "Error: could not resolve latest release tag for ${REPO}." >&2
            exit 1
        fi
        ;;
esac
if ! printf '%s' "$VERSION" | grep -Eq '^v?[0-9A-Za-z._-]+$'; then
    echo "Error: invalid EVITERN_VERSION '${VERSION}'." >&2
    exit 1
fi

ARCHIVE="evitern-${VERSION}-${PLATFORM}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

TMP_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

echo "Downloading ${ARCHIVE} (${VERSION})..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

EXPECTED_HASH="$(awk -v file="$ARCHIVE" '$2 == file || $2 == "*" file { print $1; exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "$EXPECTED_HASH" ]; then
    echo "Error: checksum for ${ARCHIVE} not found in SHA256SUMS.txt." >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL_HASH="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
    ACTUAL_HASH="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
else
    echo "Error: neither sha256sum nor shasum is available to verify checksums." >&2
    exit 1
fi

if [ "$ACTUAL_HASH" != "$EXPECTED_HASH" ]; then
    echo "Error: SHA-256 verification failed for ${ARCHIVE}!" >&2
    echo "  expected: ${EXPECTED_HASH}" >&2
    echo "  actual:   ${ACTUAL_HASH}" >&2
    exit 1
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" --no-same-owner -C "${TMP_DIR}" evitern 2>/dev/null \
    || tar -xzf "${TMP_DIR}/${ARCHIVE}" --no-same-owner -C "${TMP_DIR}" ./evitern
if [ ! -f "${TMP_DIR}/evitern" ] || [ -L "${TMP_DIR}/evitern" ]; then
    echo "Error: extracted evitern entry is not a regular file." >&2
    exit 1
fi
mkdir -p "${INSTALL_DIR}"
mv "${TMP_DIR}/evitern" "${INSTALL_DIR}/evitern"
chmod 0755 "${INSTALL_DIR}/evitern"

if [ "$OS_RAW" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "${INSTALL_DIR}/evitern" 2>/dev/null || true
fi

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        PATH_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
        SHELL_NAME="$(basename "${SHELL:-sh}")"
        case "$SHELL_NAME" in
            zsh)  PROFILE_FILE="$HOME/.zshrc" ;;
            bash)
                if [ "$OS_RAW" = "Darwin" ] && { [ -f "$HOME/.bash_profile" ] || [ ! -f "$HOME/.bashrc" ]; }; then
                    PROFILE_FILE="$HOME/.bash_profile"
                else
                    PROFILE_FILE="$HOME/.bashrc"
                fi
                ;;
            fish)
                PROFILE_FILE="$HOME/.config/fish/config.fish"
                PATH_LINE="fish_add_path \"${INSTALL_DIR}\" 2>/dev/null; or set -gx PATH \"${INSTALL_DIR}\" \$PATH"
                ;;
            *)    PROFILE_FILE="$HOME/.profile" ;;
        esac
        mkdir -p "$(dirname "$PROFILE_FILE")"
        if [ ! -f "$PROFILE_FILE" ] || ! grep -Fq "$INSTALL_DIR" "$PROFILE_FILE"; then
            printf '\n# Added by Evitern installer\n%s\n' "$PATH_LINE" >> "$PROFILE_FILE"
            echo "Added ${INSTALL_DIR} to ${PROFILE_FILE} (restart your terminal or run: ${PATH_LINE})."
        fi
        ;;
esac

echo "Installed evitern to ${INSTALL_DIR}/evitern."
echo "Run 'evitern init' to connect your AI provider and start."
