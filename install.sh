#!/bin/sh
# Installs pilotos on a Mac, and optionally adds it to your agents.
#
#   curl -fsSL https://raw.githubusercontent.com/feryadialoi/pilotos/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/feryadialoi/pilotos/main/install.sh | sh -s -- --claude
#
# Builds main from source with cargo. Run from a clone (./install.sh), it builds the local
# checkout.
#
# Options:
#   --claude     Also add it to Claude Code, for all your projects
#   --codex      Also add it to Codex
#   --dir DIR    Install into DIR (or set PILOTOS_INSTALL_DIR); default: where pilotos already is,
#                else ~/.local/bin
set -eu

REPO="https://github.com/feryadialoi/pilotos"
CLAUDE=0
CODEX=0
DIR="${PILOTOS_INSTALL_DIR:-}"

while [ $# -gt 0 ]; do
  case "$1" in
    --claude) CLAUDE=1 ;;
    --codex) CODEX=1 ;;
    --dir) shift; DIR="${1:?--dir needs a folder}" ;;
    -h|--help) sed -n '2,14p' "$0" 2>/dev/null || true; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '\033[1mpilotos:\033[0m %s\n' "$*"; }
die() { say "$*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || die "PilotOS works on macOS only"
command -v cargo >/dev/null 2>&1 || die "cargo not found. Install Rust first: https://rustup.rs"
[ "$CLAUDE" = 0 ] || command -v claude >/dev/null 2>&1 || die "--claude: claude is not on PATH"
[ "$CODEX" = 0 ] || command -v codex >/dev/null 2>&1 || die "--codex: codex is not on PATH"

# A local checkout is used when the script runs from one.
LOCAL=""
case "$0" in
  */install.sh|install.sh)
    d=$(cd "$(dirname "$0")" && pwd)
    [ -f "$d/crates/app/Cargo.toml" ] && grep -q '^name = "pilotos"' "$d/crates/app/Cargo.toml" && LOCAL="$d"
    ;;
esac

if [ -z "$DIR" ]; then
  if old=$(command -v pilotos 2>/dev/null) && [ -w "$(dirname "$old")" ]; then
    DIR=$(dirname "$old")
  else
    DIR="$HOME/.local/bin"
  fi
fi
mkdir -p "$DIR"
DIR=$(cd "$DIR" && pwd)

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

if [ -n "$LOCAL" ]; then
  say "building $LOCAL"
  src="$LOCAL"
else
  say "building $REPO (main)"
  curl -fsSL "$REPO/archive/refs/heads/main.tar.gz" -o "$TMP/main.tar.gz" || die "could not download the source"
  tar -xzf "$TMP/main.tar.gz" -C "$TMP"
  src="$TMP/pilotos-main"
fi
CARGO_INCREMENTAL=0 cargo build --locked --release --manifest-path "$src/Cargo.toml" --target-dir "$TMP/target"

# Through a rename, so that a running copy keeps its old file.
cp "$TMP/target/release/pilotos" "$DIR/pilotos.new"
chmod 755 "$DIR/pilotos.new"
mv -f "$DIR/pilotos.new" "$DIR/pilotos"
say "installed $DIR/pilotos ($("$DIR/pilotos" --version))"
case ":$PATH:" in
  *":$DIR:"*) ;;
  *) say "note: $DIR is not on PATH; add it, for example: export PATH=\"$DIR:\$PATH\"" ;;
esac

if [ "$CLAUDE" = 1 ]; then
  if claude mcp get pilotos >/dev/null 2>&1; then
    say "Claude Code already has pilotos"
  else
    claude mcp add --scope user pilotos -- "$DIR/pilotos" mcp
  fi
fi
if [ "$CODEX" = 1 ]; then
  codex mcp add pilotos -- "$DIR/pilotos" mcp
fi
if [ "$CLAUDE$CODEX" = 00 ]; then
  say "add it to Claude Code: claude mcp add --scope user pilotos -- $DIR/pilotos mcp"
fi

say "checking what macOS allows this terminal:"
"$DIR/pilotos" check || true
