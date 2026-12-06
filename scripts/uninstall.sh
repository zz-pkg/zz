#!/usr/bin/env sh
set -eu

INSTALL_DIR="${ZZ_INSTALL_DIR:-$HOME/.zz/bin}"
BIN_PATH="${INSTALL_DIR}/zz"

if [ -f "$BIN_PATH" ]; then
  rm -f "$BIN_PATH"
  echo "Removed ${BIN_PATH}"
else
  echo "zz binary not found at ${BIN_PATH}"
fi

if [ "${1:-}" = "--purge" ] && [ -d "$HOME/.zz" ]; then
  rm -rf "$HOME/.zz"
  echo "Removed $HOME/.zz"
fi
