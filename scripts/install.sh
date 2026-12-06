#!/usr/bin/env sh
set -eu

REPO="${ZZ_REPO:-zz-pkg/zz}"
INSTALL_DIR="${ZZ_INSTALL_DIR:-$HOME/.zz/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Linux)
    if ldd --version 2>&1 | grep -qi musl || ls /lib/ld-musl-* >/dev/null 2>&1; then
      OS_TAG="linux-musl"
    else
      OS_TAG="linux"
    fi
    ;;
  Darwin) OS_TAG="darwin" ;;
  *) echo "Unsupported OS: $OS" >&2; exit 1 ;;
esac

case "$ARCH" in
  x86_64|amd64)  ARCH_TAG="x64" ;;
  arm64|aarch64) ARCH_TAG="arm64" ;;
  *) echo "Unsupported architecture: $ARCH" >&2; exit 1 ;;
esac

ASSET="zz-${OS_TAG}-${ARCH_TAG}.tar.gz"
URL="https://github.com/${REPO}/releases/latest/download/${ASSET}"

mkdir -p "$INSTALL_DIR"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading zz from ${URL}..."
curl -fsSL "$URL" -o "${TMP_DIR}/${ASSET}"
tar -xzf "${TMP_DIR}/${ASSET}" -C "$INSTALL_DIR"
chmod +x "${INSTALL_DIR}/zz"

echo "Installed zz to ${INSTALL_DIR}/zz"
case ":$PATH:" in
  *":${INSTALL_DIR}:"*) ;;
  *) echo "Add ${INSTALL_DIR} to your PATH: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
esac
