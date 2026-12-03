#!/usr/bin/env sh
# Huma Desktop installer — https://github.com/langchou/huma
#
# Usage:
#   curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
#
# Optional environment variables:
#   HUMA_REPO           GitHub repository (default: langchou/huma)
#   HUMA_VERSION        Release tag to install, e.g. v0.3.0 (default: latest)
#   HUMA_APP_DIR        Destination directory for Huma.app (macOS default: /Applications,
#                       falling back to ~/Applications) or Huma.AppImage (Linux default: ~/.local/bin)
#   HUMA_BIN_DIR        Destination directory for the bundled `huma` CLI (default: ~/.local/bin)
#   HUMA_UPDATE_MIRROR  Optional HTTPS mirror prefix for bulk archive downloads only
#                       (integrity metadata latest.json & SHA256SUMS always come from GitHub)
#   HUMA_NO_CLI         Set to 1 to skip installing bundled `huma` CLI to ~/.local/bin/huma
#   HUMA_OPEN           Set to 1 to open Huma.app automatically after macOS installation

set -eu

REPO="${HUMA_REPO:-langchou/huma}"
VERSION="${HUMA_VERSION:-latest}"
BIN_DIR="${HUMA_BIN_DIR:-${HUMA_INSTALL_DIR:-$HOME/.local/bin}}"
MIRROR_RAW="${HUMA_UPDATE_MIRROR:-}"
NO_CLI="${HUMA_NO_CLI:-0}"
OPEN_APP="${HUMA_OPEN:-0}"
GITHUB_BASE="${HUMA_GITHUB_BASE:-https://github.com}"
GITHUB_API_BASE="${HUMA_GITHUB_API_BASE:-https://api.github.com}"

TMPDIR_WORK=""
SAME_FS_STAGE=""
CLI_STAGE=""

say() {
  printf '%s\n' "$*"
}

warn() {
  printf 'warning: %s\n' "$*" >&2
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [ -n "$CLI_STAGE" ] && [ -e "$CLI_STAGE" ]; then
    rm -f "$CLI_STAGE" 2>/dev/null || true
  fi
  if [ -n "$SAME_FS_STAGE" ] && [ -e "$SAME_FS_STAGE" ]; then
    rm -rf "$SAME_FS_STAGE" 2>/dev/null || true
  fi
  if [ -n "$TMPDIR_WORK" ] && [ -d "$TMPDIR_WORK" ]; then
    rm -rf "$TMPDIR_WORK" 2>/dev/null || true
  fi
}

trap cleanup EXIT INT TERM

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command '$1' was not found in PATH"
  fi
}

validate_repo() {
  repo_val="$1"
  case "$repo_val" in
    */*)
      owner="${repo_val%%/*}"
      name="${repo_val#*/}"
      case "$name" in
        */*) err "invalid HUMA_REPO '${repo_val}': expected <owner>/<repo>" ;;
      esac
      if [ -z "$owner" ] || [ -z "$name" ] || [ "$owner" = "." ] || [ "$owner" = ".." ] || [ "$name" = "." ] || [ "$name" = ".." ]; then
        err "invalid HUMA_REPO '${repo_val}': path traversal is not allowed"
      fi
      case "$repo_val" in
        *[!A-Za-z0-9._/-]*) err "invalid HUMA_REPO '${repo_val}': unsupported characters" ;;
      esac
      ;;
    *)
      err "invalid HUMA_REPO '${repo_val}': expected <owner>/<repo>"
      ;;
  esac
}

is_loopback_url() {
  case "$1" in
    http://127.0.0.1:*|http://localhost:*) return 0 ;;
    *) return 1 ;;
  esac
}

curl_fetch() {
  target_url="$1"
  shift
  if is_loopback_url "$target_url"; then
    curl "$@" "$target_url"
  else
    curl --proto '=https' --tlsv1.2 "$@" "$target_url"
  fi
}

validate_base_url() {
  url_val="$1"
  label="$2"
  case "$url_val" in
    https://*|http://127.0.0.1:*|http://localhost:*)
      ;;
    *)
      err "refusing insecure ${label} URL '${url_val}': only https:// is allowed"
      ;;
  esac
  case "$url_val" in
    *[[:space:]]*|*\?*|*\#*|*@*)
      err "invalid ${label} URL '${url_val}'"
      ;;
  esac
}

validate_mirror_url() {
  raw="$1"
  if [ -z "$raw" ]; then
    printf ''
    return 0
  fi
  cleaned="$(printf '%s' "$raw" | sed 's:/*$::')"
  case "$cleaned" in
    https://*|http://127.0.0.1:*|http://localhost:*)
      ;;
    *)
      warn "ignoring invalid HUMA_UPDATE_MIRROR '${raw}' (must start with https://)"
      printf ''
      return 0
      ;;
  esac
  case "$cleaned" in
    *[[:space:]]*|*\?*|*\#*|*@*)
      warn "ignoring invalid HUMA_UPDATE_MIRROR '${raw}'"
      printf ''
      return 0
      ;;
  esac
  printf '%s' "$cleaned"
}

validate_tag() {
  tag_val="$1"
  case "$tag_val" in
    *..*|*/*|*[[:space:]]*)
      err "invalid release tag '${tag_val}'"
      ;;
  esac
  if ! printf '%s\n' "$tag_val" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)([-+][0-9A-Za-z.-]+)?$'; then
    err "invalid release tag '${tag_val}': expected SemVer tag such as v0.3.0"
  fi
}

detect_sha256_cmd() {
  if command -v shasum >/dev/null 2>&1; then
    printf 'shasum'
  elif command -v sha256sum >/dev/null 2>&1; then
    printf 'sha256sum'
  else
    err "neither 'shasum' nor 'sha256sum' is available; refusing unverified installation"
  fi
}

compute_sha256() {
  sha_tool="$1"
  file_path="$2"
  if [ "$sha_tool" = "shasum" ]; then
    shasum -a 256 "$file_path" | awk '{print tolower($1)}'
  else
    sha256sum "$file_path" | awk '{print tolower($1)}'
  fi
}

extract_first_json_string() {
  field="$1"
  json_file="$2"
  # Split JSON into one key/value segment per line so top-level fields are matched
  # before any nested `recentReleases` entries on both BSD and GNU userlands.
  tr ',{}[]\r' '\n\n\n\n\n ' < "$json_file" \
    | sed -n "s/^[[:space:]]*\"${field}\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" \
    | head -n 1
}

lookup_checksum() {
  sums_file="$1"
  asset_name="$2"
  awk -v target="$asset_name" '
    /^[[:space:]]*#/ || /^[[:space:]]*$/ { next }
    {
      hash = $1
      name = $2
      sub(/^\*/, "", name)
      sub(/^\.\//, "", name)
      n = split(name, parts, "/")
      base = parts[n]
      if (name == target || base == target) {
        print tolower(hash)
        exit
      }
    }
  ' "$sums_file"
}

validate_sha256_hex() {
  hash_val="$1"
  if [ "${#hash_val}" -ne 64 ]; then
    return 1
  fi
  case "$hash_val" in
    *[!0-9a-f]*) return 1 ;;
  esac
  return 0
}

resolve_platform_and_asset() {
  os_raw="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch_raw="$(uname -m)"

  case "$os_raw" in
    darwin)
      PLATFORM="darwin"
      if [ "$arch_raw" = "x86_64" ] && command -v sysctl >/dev/null 2>&1; then
        translated="$(sysctl -n sysctl.proc_translated 2>/dev/null || printf '0')"
        if [ "$translated" = "1" ]; then
          arch_raw="arm64"
          say "Detected Rosetta 2 on Apple Silicon; selecting native arm64 build."
        fi
      fi
      case "$arch_raw" in
        arm64|aarch64) ARCH="arm64" ;;
        x86_64|amd64) ARCH="x64" ;;
        *) err "unsupported macOS architecture: ${arch_raw} (supported: arm64, x64)" ;;
      esac
      ASSET="Huma-darwin-${ARCH}.zip"
      ;;
    linux)
      PLATFORM="linux"
      case "$arch_raw" in
        x86_64|amd64) ARCH="x64" ;;
        *)
          err "unsupported Linux desktop architecture: ${arch_raw} (currently supported: x64 AppImage; for Linux arm64 CLI use install.sh)"
          ;;
      esac
      ASSET="Huma-linux-${ARCH}.AppImage"
      ;;
    *)
      err "unsupported operating system: ${os_raw} (supported: macOS, Linux; on Windows download Huma-windows-x64-setup.exe from GitHub Releases)"
      ;;
  esac
}

resolve_release_tag() {
  if [ "$VERSION" != "latest" ]; then
    case "$VERSION" in
      v*) RESOLVED_TAG="$VERSION" ;;
      V*) RESOLVED_TAG="v${VERSION#V}" ;;
      *) RESOLVED_TAG="v${VERSION}" ;;
    esac
    validate_tag "$RESOLVED_TAG"
    return 0
  fi

  latest_json="${TMPDIR_WORK}/latest.json"
  manifest_url="${GITHUB_BASE}/${REPO}/releases/latest/download/latest.json"
  say "Checking latest Huma release via ${manifest_url}..."

  RESOLVED_TAG=""
  if curl_fetch "$manifest_url" -fsSL --connect-timeout 15 --max-time 30 -o "$latest_json" 2>/dev/null; then
    RESOLVED_TAG="$(extract_first_json_string "tag" "$latest_json" || true)"
  fi

  if [ -z "$RESOLVED_TAG" ]; then
    api_json="${TMPDIR_WORK}/release-api.json"
    api_url="${GITHUB_API_BASE}/repos/${REPO}/releases/latest"
    say "Falling back to GitHub Releases API (${api_url})..."
    if ! curl_fetch "$api_url" -fsSL --connect-timeout 15 --max-time 30 \
      -H "Accept: application/vnd.github+json" \
      -H "User-Agent: huma-desktop-installer" \
      -o "$api_json"; then
      err "failed to resolve latest Huma release from GitHub"
    fi
    RESOLVED_TAG="$(extract_first_json_string "tag_name" "$api_json" || true)"
  fi

  if [ -z "$RESOLVED_TAG" ]; then
    err "could not determine latest release tag from GitHub metadata"
  fi

  validate_tag "$RESOLVED_TAG"
}

download_and_verify_asset() {
  sha_tool="$1"
  download_base="${GITHUB_BASE}/${REPO}/releases/download/${RESOLVED_TAG}"
  sums_file="${TMPDIR_WORK}/SHA256SUMS"
  sums_url="${download_base}/SHA256SUMS"

  say "Fetching canonical SHA-256 checksums for ${RESOLVED_TAG}..."
  if ! curl_fetch "$sums_url" -fsSL --connect-timeout 15 --max-time 30 -o "$sums_file"; then
    if [ "$PLATFORM" = "darwin" ]; then
      legacy_sums_url="${download_base}/checksums-macos-app.txt"
      if ! curl_fetch "$legacy_sums_url" -fsSL --connect-timeout 15 --max-time 30 -o "$sums_file"; then
        err "failed to download SHA256SUMS or checksums-macos-app.txt for ${RESOLVED_TAG}; refusing unverified install"
      fi
    else
      err "failed to download SHA256SUMS for ${RESOLVED_TAG}; refusing unverified install"
    fi
  fi

  EXPECTED_SHA256="$(lookup_checksum "$sums_file" "$ASSET")"
  if ! validate_sha256_hex "$EXPECTED_SHA256"; then
    err "no valid SHA-256 entry found for '${ASSET}' in canonical checksums; refusing unverified install"
  fi

  canonical_asset_url="${download_base}/${ASSET}"
  DOWNLOADED_ASSET="${TMPDIR_WORK}/${ASSET}"
  MIRROR="$(validate_mirror_url "$MIRROR_RAW")"

  verified="0"
  if [ -n "$MIRROR" ]; then
    case "$canonical_asset_url" in
      https://github.com/*)
        mirrored_url="${MIRROR}/${canonical_asset_url}"
        say "Downloading ${ASSET} via mirror..."
        if curl_fetch "$mirrored_url" -fL --retry 2 --connect-timeout 15 -o "$DOWNLOADED_ASSET" 2>/dev/null; then
          actual_sha="$(compute_sha256 "$sha_tool" "$DOWNLOADED_ASSET")"
          if [ "$actual_sha" = "$EXPECTED_SHA256" ]; then
            verified="1"
          else
            warn "mirror SHA-256 mismatch for ${ASSET}; retrying directly from GitHub..."
            rm -f "$DOWNLOADED_ASSET"
          fi
        else
          warn "mirror download failed; falling back directly to GitHub..."
          rm -f "$DOWNLOADED_ASSET"
        fi
        ;;
    esac
  fi

  if [ "$verified" != "1" ]; then
    say "Downloading ${ASSET} (${RESOLVED_TAG})..."
    if ! curl_fetch "$canonical_asset_url" -fL --retry 3 --retry-delay 2 --connect-timeout 15 -o "$DOWNLOADED_ASSET"; then
      err "failed to download ${canonical_asset_url}"
    fi
    if [ ! -s "$DOWNLOADED_ASSET" ]; then
      err "downloaded file ${ASSET} is empty"
    fi
    actual_sha="$(compute_sha256 "$sha_tool" "$DOWNLOADED_ASSET")"
    if [ "$actual_sha" != "$EXPECTED_SHA256" ]; then
      err "SHA-256 checksum mismatch for ${ASSET} (expected ${EXPECTED_SHA256}, got ${actual_sha}); aborting without modifying system"
    fi
  fi

  say "Verified SHA-256 checksum (${EXPECTED_SHA256})."
}

install_macos_app() {
  need_cmd ditto

  extract_dir="${TMPDIR_WORK}/extract"
  mkdir -p "$extract_dir"
  say "Extracting ${ASSET}..."
  ditto -xk "$DOWNLOADED_ASSET" "$extract_dir"

  extracted_app="${extract_dir}/Huma.app"
  if [ -L "$extracted_app" ]; then
    err "refusing symlinked Huma.app in extracted archive"
  fi
  if [ ! -d "$extracted_app" ] || [ ! -f "${extracted_app}/Contents/Info.plist" ]; then
    err "extracted archive does not contain a valid Huma.app bundle"
  fi

  # Verify macOS code signature integrity before installing
  if command -v codesign >/dev/null 2>&1; then
    if ! codesign --verify --deep --strict "$extracted_app" >/dev/null 2>&1; then
      err "codesign verification failed for extracted Huma.app; refusing unverified install"
    fi
  fi

  # Clear quarantine attribute before installation so Gatekeeper does not block launch
  if command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$extracted_app" 2>/dev/null || true
  fi

  if [ -n "${HUMA_APP_DIR:-}" ]; then
    app_dir="$HUMA_APP_DIR"
    if [ -L "$app_dir" ]; then
      err "refusing to install into symlinked app directory ${app_dir}"
    fi
    mkdir -p "$app_dir"
  elif [ -d "/Applications" ] && [ -w "/Applications" ]; then
    app_dir="/Applications"
  else
    app_dir="${HOME}/Applications"
    if [ -L "$app_dir" ]; then
      err "refusing to install into symlinked app directory ${app_dir}"
    fi
    mkdir -p "$app_dir"
    say "Note: /Applications is not writable; installing Huma.app into ${app_dir}."
  fi

  dest_app="${app_dir}/Huma.app"
  if [ -L "$dest_app" ]; then
    err "refusing to replace symlink at ${dest_app}"
  fi
  SAME_FS_STAGE="${app_dir}/.Huma.app.staging.$$"
  backup_app="${app_dir}/.Huma.app.backup.$$"

  rm -rf "$SAME_FS_STAGE" "$backup_app"
  ditto "$extracted_app" "$SAME_FS_STAGE"
  if command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$SAME_FS_STAGE" 2>/dev/null || true
  fi

  had_existing="0"
  if [ -e "$dest_app" ]; then
    had_existing="1"
    mv "$dest_app" "$backup_app"
  fi

  if mv "$SAME_FS_STAGE" "$dest_app"; then
    SAME_FS_STAGE=""
    if [ "$had_existing" = "1" ] && [ -e "$backup_app" ]; then
      rm -rf "$backup_app" 2>/dev/null || true
    fi
  else
    if [ "$had_existing" = "1" ] && [ -e "$backup_app" ]; then
      mv "$backup_app" "$dest_app" 2>/dev/null || true
    fi
    rm -rf "$SAME_FS_STAGE" 2>/dev/null || true
    SAME_FS_STAGE=""
    err "failed to install Huma.app into ${dest_app}; previous version restored"
  fi

  if command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$dest_app" 2>/dev/null || true
  fi

  # Refresh macOS LaunchServices / Finder / Dock icon cache (best-effort, non-fatal)
  touch "$dest_app" 2>/dev/null || true
  if [ -x /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister ]; then
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest_app" >/dev/null 2>&1 || true
  fi

  say "Installed Huma.app (${RESOLVED_TAG}) to ${dest_app} (quarantine cleared)."

  cli_installed="0"
  bundled_cli="${dest_app}/Contents/Resources/bin/huma"
  if [ "$NO_CLI" != "1" ] && [ -f "$bundled_cli" ] && [ ! -L "$bundled_cli" ]; then
    if [ -L "$BIN_DIR" ]; then
      err "refusing to install bundled CLI into symlinked directory ${BIN_DIR}"
    fi
    mkdir -p "$BIN_DIR"
    if [ -L "${BIN_DIR}/huma" ]; then
      err "refusing to overwrite symlink at ${BIN_DIR}/huma"
    fi
    CLI_STAGE="${BIN_DIR}/.huma.tmp.$$"
    cp "$bundled_cli" "$CLI_STAGE"
    chmod 0755 "$CLI_STAGE"
    if command -v xattr >/dev/null 2>&1; then
      xattr -d com.apple.quarantine "$CLI_STAGE" 2>/dev/null || true
    fi
    mv -f "$CLI_STAGE" "${BIN_DIR}/huma"
    CLI_STAGE=""
    cli_installed="1"
    say "Installed bundled CLI to ${BIN_DIR}/huma."
  fi

  if [ "$OPEN_APP" = "1" ] && command -v open >/dev/null 2>&1; then
    open "$dest_app" || true
  fi

  if [ "$cli_installed" = "1" ]; then
    case ":${PATH}:" in
      *":${BIN_DIR}:"*)
        ;;
      *)
        say ""
        say "Add ${BIN_DIR} to your PATH to run 'huma' directly:"
        say "  export PATH=\"${BIN_DIR}:\$PATH\""
        say ""
        say "Persist it in your shell profile (~/.zshrc):"
        say "  echo 'export PATH=\"${BIN_DIR}:\$PATH\"' >> ~/.zshrc"
        ;;
    esac
  fi

  say ""
  say "Next steps:"
  say "  open \"${dest_app}\"            # Launch Huma Desktop"
  if [ "$cli_installed" = "1" ]; then
    say "  huma --version                 # Verify bundled CLI installation"
  fi
  say "  huma mount cloudflare          # Zero-server Cloudflare R2 setup (or configure in Desktop Remotes)"
}

install_linux_appimage() {
  app_dir="${HUMA_APP_DIR:-$HOME/.local/bin}"
  if [ -L "$app_dir" ]; then
    err "refusing to install into symlinked directory ${app_dir}"
  fi
  mkdir -p "$app_dir"

  dest_app="${app_dir}/Huma.AppImage"
  if [ -L "$dest_app" ]; then
    err "refusing to replace symlink at ${dest_app}"
  fi
  SAME_FS_STAGE="${app_dir}/.Huma.AppImage.staging.$$"
  backup_app="${app_dir}/.Huma.AppImage.backup.$$"

  rm -f "$SAME_FS_STAGE" "$backup_app"
  cp "$DOWNLOADED_ASSET" "$SAME_FS_STAGE"
  chmod 0755 "$SAME_FS_STAGE"

  had_existing="0"
  if [ -e "$dest_app" ]; then
    had_existing="1"
    mv "$dest_app" "$backup_app"
  fi

  if mv "$SAME_FS_STAGE" "$dest_app"; then
    SAME_FS_STAGE=""
    if [ "$had_existing" = "1" ] && [ -e "$backup_app" ]; then
      rm -f "$backup_app" 2>/dev/null || true
    fi
  else
    if [ "$had_existing" = "1" ] && [ -e "$backup_app" ]; then
      mv "$backup_app" "$dest_app" 2>/dev/null || true
    fi
    rm -f "$SAME_FS_STAGE" 2>/dev/null || true
    SAME_FS_STAGE=""
    err "failed to install Huma.AppImage into ${dest_app}; previous version restored"
  fi

  say "Installed Huma Desktop (${RESOLVED_TAG}) to ${dest_app}."

  case ":${PATH}:" in
    *":${app_dir}:"*)
      ;;
    *)
      say ""
      say "Add ${app_dir} to your PATH to launch 'Huma.AppImage' from anywhere:"
      say "  export PATH=\"${app_dir}:\$PATH\""
      ;;
  esac

  say ""
  say "Next steps:"
  say "  \"${dest_app}\"                 # Launch Huma Desktop"
  if ! command -v huma >/dev/null 2>&1; then
    say "  curl -fsSL ${GITHUB_BASE}/${REPO}/releases/latest/download/install.sh | sh  # Optional standalone CLI"
  fi
}

main() {
  need_cmd curl
  need_cmd awk
  need_cmd sed
  need_cmd tr
  need_cmd grep
  need_cmd head

  validate_repo "$REPO"
  GITHUB_BASE="$(printf '%s' "$GITHUB_BASE" | sed 's:/*$::')"
  GITHUB_API_BASE="$(printf '%s' "$GITHUB_API_BASE" | sed 's:/*$::')"
  validate_base_url "$GITHUB_BASE" "GitHub"
  validate_base_url "$GITHUB_API_BASE" "GitHub API"

  sha_tool="$(detect_sha256_cmd)"
  resolve_platform_and_asset

  TMPDIR_WORK="$(mktemp -d)"

  resolve_release_tag
  download_and_verify_asset "$sha_tool"

  if [ "$PLATFORM" = "darwin" ]; then
    install_macos_app
  else
    install_linux_appimage
  fi
}

main "$@"
