#!/usr/bin/env sh
# huma installer — https://github.com/langchou/huma
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh
#
# Optional environment variables:
#   HUMA_REPO         GitHub repository (default: langchou/huma)
#   HUMA_VERSION      Release tag to install, e.g. v0.2.0 (default: latest)
#   HUMA_INSTALL_DIR  Destination directory for the `huma` binary (default: $HOME/.local/bin)
#   HUMA_FROM_SOURCE  Set to 1 to force building from source with Bun

set -eu

REPO="${HUMA_REPO:-langchou/huma}"
VERSION="${HUMA_VERSION:-latest}"
INSTALL_DIR="${HUMA_INSTALL_DIR:-$HOME/.local/bin}"
FROM_SOURCE="${HUMA_FROM_SOURCE:-0}"
BIN_NAME="huma"

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command '$1' was not found in PATH"
  fi
}

detect_target() {
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"

  case "$os" in
    darwin) os="darwin" ;;
    linux) os="linux" ;;
    *) err "unsupported operating system: $os (supported: macOS, Linux)" ;;
  esac

  case "$arch" in
    arm64|aarch64) arch="arm64" ;;
    x86_64|amd64) arch="x64" ;;
    *) err "unsupported architecture: $arch (supported: arm64, x64)" ;;
  esac

  printf '%s-%s' "$os" "$arch"
}

verify_sha256() {
  file="$1"
  expected="$2"

  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$file" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$file" | awk '{print $1}')"
  else
    say "warn: neither sha256sum nor shasum found; skipping checksum verification"
    return 0
  fi

  if [ "$actual" != "$expected" ]; then
    err "checksum mismatch for $file (expected $expected, got $actual)"
  fi
}

install_from_release() {
  target="$1"
  asset="huma-${target}"
  tmpdir="$2"

  if [ "$VERSION" = "latest" ]; then
    base_url="https://github.com/${REPO}/releases/latest/download"
  else
    base_url="https://github.com/${REPO}/releases/download/${VERSION}"
  fi

  bin_url="${base_url}/${asset}"
  checksums_url="${base_url}/checksums.txt"

  say "Downloading ${asset} from ${bin_url}..."
  if ! curl -fsSL "$bin_url" -o "${tmpdir}/${BIN_NAME}"; then
    return 1
  fi

  if curl -fsSL "$checksums_url" -o "${tmpdir}/checksums.txt" 2>/dev/null; then
    expected="$(awk -v name="$asset" '$2 == name || $2 == ("*" name) { print $1; exit }' "${tmpdir}/checksums.txt")"
    if [ -n "$expected" ]; then
      verify_sha256 "${tmpdir}/${BIN_NAME}" "$expected"
      say "Verified SHA-256 checksum."
    fi
  fi

  chmod +x "${tmpdir}/${BIN_NAME}"
  mkdir -p "$INSTALL_DIR"
  mv "${tmpdir}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"
  return 0
}

install_from_source() {
  tmpdir="$1"
  need_cmd git

  if ! command -v bun >/dev/null 2>&1; then
    say "Bun is not installed. Installing Bun to build huma from source..."
    curl -fsSL https://bun.sh/install | bash
    export BUN_INSTALL="${BUN_INSTALL:-$HOME/.bun}"
    export PATH="$BUN_INSTALL/bin:$PATH"
    if ! command -v bun >/dev/null 2>&1; then
      err "Bun installation finished, but 'bun' is still not in PATH. Restart your shell and re-run."
    fi
  fi

  repo_url="https://github.com/${REPO}.git"
  src_dir="${tmpdir}/src"

  say "Building huma from source (${repo_url})..."
  if [ "$VERSION" = "latest" ]; then
    git clone --depth 1 "$repo_url" "$src_dir"
  else
    git clone --depth 1 --branch "$VERSION" "$repo_url" "$src_dir"
  fi

  (
    cd "$src_dir"
    bun install --no-cache
    bun run scripts/build-binary.ts --outfile "${tmpdir}/${BIN_NAME}"
  )

  chmod +x "${tmpdir}/${BIN_NAME}"
  mkdir -p "$INSTALL_DIR"
  mv "${tmpdir}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"
}

main() {
  need_cmd curl
  target="$(detect_target)"
  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT INT TERM

  installed="0"
  if [ "$FROM_SOURCE" != "1" ]; then
    if install_from_release "$target" "$tmpdir"; then
      installed="1"
    else
      say "No prebuilt release binary found for ${target} (${VERSION}); falling back to source build..."
    fi
  fi

  if [ "$installed" != "1" ]; then
    install_from_source "$tmpdir"
  fi

  say ""
  say "huma installed successfully to: ${INSTALL_DIR}/${BIN_NAME}"

  case ":$PATH:" in
    *":${INSTALL_DIR}:"*)
      ;;
    *)
      say ""
      say "Add ${INSTALL_DIR} to your PATH to run 'huma' directly:"
      say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
      say ""
      say "Persist it in your shell profile (~/.zshrc or ~/.bashrc):"
      say "  echo 'export PATH=\"${INSTALL_DIR}:\$PATH\"' >> ~/.zshrc"
      ;;
  esac

  say ""
  say "Next steps:"
  say "  huma mount cloudflare            # Zero-server: open browser to authorize Cloudflare R2 & sync"
  say "  huma host deploy                 # Optional: add a Cloudflare Workers Web Portal on top of R2"
  say "  huma sync                        # Snapshot & sync local AI coding sessions"
}

main "$@"
