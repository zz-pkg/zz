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

INSTALL_DIR="$(cd -- "$INSTALL_DIR" && pwd -P)"
GLOBAL_BIN="$HOME/.zz/bin"
mkdir -p "$GLOBAL_BIN"

add_sh_path() {
  profile="$1"
  directory="$2"
  # Quote a literal directory for use in a shell startup file.
  quoted="$(printf '%s' "$directory" | sed "s/'/'\\\\''/g")"
  line="case \":\${PATH-}:\" in *:'$quoted':*) ;; *) export PATH='$quoted'\${PATH:+:\$PATH} ;; esac"
  if ! grep -Fxq -- "$line" "$profile" 2>/dev/null; then
    printf '\n%s\n' "$line" >> "$profile"
  fi
}

add_fish_path() {
  profile="$1"
  directory="$2"
  quoted="$(printf '%s' "$directory" | sed "s/[\\\\']/\\\\&/g")"
  line="contains -- '$quoted' \$PATH; or set -gx PATH '$quoted' \$PATH"
  if ! grep -Fxq -- "$line" "$profile" 2>/dev/null; then
    printf '\n%s\n' "$line" >> "$profile"
  fi
}

login_shell="${SHELL:-sh}"
case "${login_shell##*/}" in
  bash)
    login_profile="$HOME/.profile"
    if [ -f "$HOME/.bash_profile" ]; then
      login_profile="$HOME/.bash_profile"
    elif [ -f "$HOME/.bash_login" ]; then
      login_profile="$HOME/.bash_login"
    fi
    for profile in "$login_profile" "$HOME/.bashrc"; do
      add_sh_path "$profile" "$GLOBAL_BIN"
      add_sh_path "$profile" "$INSTALL_DIR"
    done
    ;;
  zsh)
    profile="${ZDOTDIR:-$HOME}/.zshrc"
    add_sh_path "$profile" "$GLOBAL_BIN"
    add_sh_path "$profile" "$INSTALL_DIR"
    ;;
  fish)
    config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d"
    mkdir -p "$config_dir"
    add_fish_path "$config_dir/zz-path.fish" "$GLOBAL_BIN"
    add_fish_path "$config_dir/zz-path.fish" "$INSTALL_DIR"
    ;;
  *)
    add_sh_path "$HOME/.profile" "$GLOBAL_BIN"
    add_sh_path "$HOME/.profile" "$INSTALL_DIR"
    ;;
esac

echo "Installed zz to ${INSTALL_DIR}/zz"
echo "Open a new shell to use zz and globally installed package commands."
