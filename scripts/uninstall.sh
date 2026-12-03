#!/usr/bin/env sh
# Huma CLI & Desktop uninstaller — https://github.com/langchou/huma
#
# Usage:
#   curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
#   sh scripts/uninstall.sh [--cli-only | --desktop-only] [--purge] [--dry-run] [-y|--yes]
#
# Optional environment variables:
#   HUMA_HOME               Override Huma data directory (default: $HOME/.huma)
#   HUMA_BIN_DIR            Override custom CLI binary directory (default: $HOME/.local/bin)
#   HUMA_INSTALL_DIR        Alias for HUMA_BIN_DIR
#   HUMA_APP_DIR            Optional custom macOS .app directory containing Huma.app
#   HUMA_SKIP_SYSTEM_CALLS  Set to 1 to skip host process/LaunchServices/systemd calls (for testing)

set -eu

CLI_ONLY=0
DESKTOP_ONLY=0
PURGE=0
DRY_RUN=0
ASSUME_YES=0

HUMA_HOME_DIR="${HUMA_HOME:-$HOME/.huma}"
BIN_DIR="${HUMA_BIN_DIR:-${HUMA_INSTALL_DIR:-$HOME/.local/bin}}"
CUSTOM_APP_DIR="${HUMA_APP_DIR:-}"
SKIP_SYS="${HUMA_SKIP_SYSTEM_CALLS:-0}"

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

usage() {
  cat <<'EOF'
Usage: uninstall.sh [options]

Options:
  --cli-only       Remove only the huma CLI binary and daemon autostart
  --desktop-only   Remove only Huma Desktop app, caches, and desktop autostart
  --purge          Also permanently delete local session repository & credentials (~/.huma/)
  --remove-data    Alias for --purge
  --dry-run        Preview what would be removed without modifying any files
  -y, --yes        Skip confirmation prompt (required in non-interactive mode)
  -h, --help       Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --cli-only)
      CLI_ONLY=1
      ;;
    --desktop-only)
      DESKTOP_ONLY=1
      ;;
    --purge|--remove-data)
      PURGE=1
      ;;
    --dry-run)
      DRY_RUN=1
      ;;
    -y|--yes)
      ASSUME_YES=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "unknown option: $1 (run with --help for usage)"
      ;;
  esac
  shift
done

if [ "$CLI_ONLY" -eq 1 ] && [ "$DESKTOP_ONLY" -eq 1 ]; then
  err "conflicting options: --cli-only and --desktop-only cannot be combined"
fi

REMOVE_CLI=1
REMOVE_DESKTOP=1
if [ "$CLI_ONLY" -eq 1 ]; then
  REMOVE_DESKTOP=0
fi
if [ "$DESKTOP_ONLY" -eq 1 ]; then
  REMOVE_CLI=0
fi

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$OS" in
  darwin) OS="darwin" ;;
  linux) OS="linux" ;;
  *) err "unsupported operating system: $OS (supported: macOS, Linux)" ;;
esac

normalize_path() {
  raw="$1"
  if [ -z "$raw" ]; then
    printf ''
    return 0
  fi
  cleaned="$(printf '%s' "$raw" | sed 's://*:/:g')"
  if [ "$cleaned" != "/" ]; then
    cleaned="$(printf '%s' "$cleaned" | sed 's:/*$::')"
  fi
  printf '%s' "$cleaned"
}

is_safe_path() {
  target="$(normalize_path "$1")"
  home_norm="$(normalize_path "$HOME")"

  if [ -z "$target" ] || [ -z "$home_norm" ]; then
    return 1
  fi

  case "$target" in
    */../*|*/..|../*|..)
      return 1
      ;;
  esac

  if [ "$target" = "$home_norm" ]; then
    return 1
  fi

  lower="$(printf '%s' "$target" | tr '[:upper:]' '[:lower:]')"
  home_lower="$(printf '%s' "$home_norm" | tr '[:upper:]' '[:lower:]')"

  # Refuse filesystem root and system root directories
  case "$lower" in
    /|/applications|/bin|/dev|/etc|/home|/library|/opt|/private|/proc|/root|/sbin|/sys|/system|/tmp|/users|/usr|/usr/bin|/usr/local|/usr/local/bin|/var)
      return 1
      ;;
  esac

  # Refuse any ancestor of $HOME
  case "$home_lower" in
    "${lower}/"*)
      return 1
      ;;
  esac

  # Refuse macOS TCC-protected folders
  if [ "$OS" = "darwin" ]; then
    case "$lower" in
      "${home_lower}/desktop"|"${home_lower}/desktop/"*|\
      "${home_lower}/documents"|"${home_lower}/documents/"*|\
      "${home_lower}/downloads"|"${home_lower}/downloads/"*|\
      "${home_lower}/library/mobile documents"|"${home_lower}/library/mobile documents/"*)
        return 1
        ;;
    esac
  fi

  return 0
}

is_safe_cli_path() {
  target="$(normalize_path "$1")"
  if ! is_safe_path "$target"; then
    return 1
  fi
  base="$(basename -- "$target")"
  if [ "$base" != "huma" ]; then
    return 1
  fi
  return 0
}

is_safe_macos_app_path() {
  target="$(normalize_path "$1")"
  if ! is_safe_path "$target"; then
    return 1
  fi
  base="$(basename -- "$target")"
  case "$base" in
    *.app)
      [ "$base" != ".app" ] || return 1
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

if [ "$PURGE" -eq 1 ]; then
  if ! is_safe_path "$HUMA_HOME_DIR"; then
    err "refusing to purge unsafe HUMA_HOME path: ${HUMA_HOME_DIR}"
  fi
fi

# Non-interactive safety check
if [ "$DRY_RUN" -eq 0 ] && [ "$ASSUME_YES" -eq 0 ]; then
  if [ ! -t 0 ]; then
    err "non-interactive uninstall requires --yes (or pass --dry-run to preview)"
  fi
  say "This will uninstall Huma from your system:"
  if [ "$REMOVE_CLI" -eq 1 ]; then
    say "  - Huma CLI binary and daemon autostart"
  fi
  if [ "$REMOVE_DESKTOP" -eq 1 ]; then
    say "  - Huma Desktop application, caches, and desktop autostart"
  fi
  if [ "$PURGE" -eq 1 ]; then
    say "  - WARNING: --purge will permanently delete ${HUMA_HOME_DIR} (local session history & credentials)"
  else
    say "  - Preserving local data & credentials at ${HUMA_HOME_DIR}"
  fi
  printf 'Continue? [y/N] '
  read -r reply || reply=""
  case "$reply" in
    y|Y|yes|YES)
      ;;
    *)
      say "Uninstall cancelled. No files were modified."
      exit 0
      ;;
  esac
fi

remove_file_safe() {
  kind="$1"
  target="$(normalize_path "$2")"
  if [ ! -e "$target" ] && [ ! -L "$target" ]; then
    return 0
  fi
  if [ "$kind" = "cli" ]; then
    if ! is_safe_cli_path "$target"; then
      warn "refusing unsafe CLI path: ${target}"
      return 0
    fi
    if [ -d "$target" ] && [ ! -L "$target" ]; then
      warn "refusing to remove directory at CLI path: ${target}"
      return 0
    fi
  else
    if ! is_safe_path "$target"; then
      warn "refusing unsafe path: ${target}"
      return 0
    fi
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    say "[dry-run] would remove ${kind}: ${target}"
    return 0
  fi

  if rm -f -- "$target" 2>/dev/null; then
    say "Removed ${kind}: ${target}"
  else
    warn "could not remove ${target} (check permissions)"
  fi
}

remove_dir_safe() {
  kind="$1"
  target="$(normalize_path "$2")"
  if [ ! -e "$target" ] && [ ! -L "$target" ]; then
    return 0
  fi
  if [ "$kind" = "app" ] && [ "$OS" = "darwin" ]; then
    if ! is_safe_macos_app_path "$target"; then
      warn "refusing unsafe macOS app path: ${target}"
      return 0
    fi
  else
    if ! is_safe_path "$target"; then
      warn "refusing unsafe directory path: ${target}"
      return 0
    fi
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    say "[dry-run] would remove ${kind}: ${target}"
    return 0
  fi

  if [ "$kind" = "app" ] && [ "$OS" = "darwin" ] && [ "$SKIP_SYS" != "1" ]; then
    lsreg="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
    if [ -x "$lsreg" ]; then
      "$lsreg" -u "$target" >/dev/null 2>&1 || true
    fi
  fi

  if rm -rf -- "$target" 2>/dev/null; then
    say "Removed ${kind}: ${target}"
  else
    warn "could not remove ${target} (check permissions)"
  fi
}

# Step 1: Stop background huma daemon
stop_daemon() {
  pid_file="${HUMA_HOME_DIR}/daemon.pid"
  if [ "$DRY_RUN" -eq 1 ]; then
    if [ -f "$pid_file" ]; then
      say "[dry-run] would stop huma daemon (${pid_file})"
    fi
    return 0
  fi

  if [ "$SKIP_SYS" != "1" ] && command -v huma >/dev/null 2>&1; then
    huma --home "$HUMA_HOME_DIR" daemon stop >/dev/null 2>&1 || true
  fi

  if [ -f "$pid_file" ]; then
    pid="$(tr -d '[:space:]' < "$pid_file" 2>/dev/null || true)"
    case "$pid" in
      ''|*[!0-9]*)
        ;;
      *)
        if [ "$SKIP_SYS" != "1" ] && kill -0 "$pid" 2>/dev/null; then
          kill -TERM "$pid" 2>/dev/null || true
          sleep 1
          if kill -0 "$pid" 2>/dev/null; then
            kill -KILL "$pid" 2>/dev/null || true
          fi
        fi
        ;;
    esac
    rm -f "$pid_file" 2>/dev/null || true
    say "Stopped huma daemon."
  fi
}

# Step 2: Quit running Huma Desktop app
quit_desktop() {
  if [ "$REMOVE_DESKTOP" -eq 0 ] || [ "$DRY_RUN" -eq 1 ] || [ "$SKIP_SYS" = "1" ]; then
    return 0
  fi
  if [ "$OS" = "darwin" ]; then
    osascript -e 'tell application "Huma" to quit' >/dev/null 2>&1 || true
    sleep 1
    pkill -x "Huma" >/dev/null 2>&1 || true
    pkill -x "huma-desktop" >/dev/null 2>&1 || true
  elif [ "$OS" = "linux" ]; then
    pkill -x "huma-desktop" >/dev/null 2>&1 || true
  fi
}

# Step 3: Remove autostart entries
remove_autostart() {
  if [ "$OS" = "darwin" ]; then
    la_dir="${HOME}/Library/LaunchAgents"
    uid="$(id -u)"
    if [ "$REMOVE_CLI" -eq 1 ]; then
      plist="${la_dir}/dev.huma.daemon.plist"
      if [ -f "$plist" ] && [ "$DRY_RUN" -eq 0 ] && [ "$SKIP_SYS" != "1" ]; then
        launchctl bootout "gui/${uid}" "$plist" >/dev/null 2>&1 || true
      fi
      remove_file_safe "autostart" "$plist"
    fi
    if [ "$REMOVE_DESKTOP" -eq 1 ]; then
      for name in dev.huma.menubar.plist Huma.plist dev.huma.app.plist io.huma.app.plist; do
        plist="${la_dir}/${name}"
        if [ -f "$plist" ] && [ "$DRY_RUN" -eq 0 ] && [ "$SKIP_SYS" != "1" ]; then
          launchctl bootout "gui/${uid}" "$plist" >/dev/null 2>&1 || true
        fi
        remove_file_safe "autostart" "$plist"
      done
    fi
  elif [ "$OS" = "linux" ]; then
    xdg_cfg="${XDG_CONFIG_HOME:-$HOME/.config}"
    if [ "$REMOVE_CLI" -eq 1 ]; then
      svc="${xdg_cfg}/systemd/user/huma-daemon.service"
      if [ -f "$svc" ] && [ "$DRY_RUN" -eq 0 ] && [ "$SKIP_SYS" != "1" ] && command -v systemctl >/dev/null 2>&1; then
        systemctl --user disable --now huma-daemon.service >/dev/null 2>&1 || true
      fi
      remove_file_safe "autostart" "$svc"
    fi
    if [ "$REMOVE_DESKTOP" -eq 1 ]; then
      for entry in huma.desktop Huma.desktop dev.huma.menubar.desktop; do
        remove_file_safe "autostart" "${xdg_cfg}/autostart/${entry}"
      done
    fi
  fi
}

# Step 4: Remove allowlisted CLI binaries
remove_cli() {
  if [ "$REMOVE_CLI" -eq 0 ]; then
    return 0
  fi
  remove_file_safe "cli" "${HUMA_HOME_DIR}/bin/huma"
  remove_file_safe "cli" "${HOME}/.local/bin/huma"
  if [ -n "$BIN_DIR" ] && [ "$BIN_DIR" != "${HOME}/.local/bin" ]; then
    remove_file_safe "cli" "${BIN_DIR}/huma"
  fi
  if [ "$SKIP_SYS" != "1" ]; then
    remove_file_safe "cli" "/usr/local/bin/huma"
  fi
}

# Step 5: Remove Desktop app & caches
remove_desktop() {
  if [ "$REMOVE_DESKTOP" -eq 0 ]; then
    return 0
  fi

  if [ "$OS" = "darwin" ]; then
    if [ "$SKIP_SYS" != "1" ]; then
      remove_dir_safe "app" "/Applications/Huma.app"
    fi
    if [ -n "$CUSTOM_APP_DIR" ]; then
      remove_dir_safe "app" "${CUSTOM_APP_DIR}/Huma.app"
    fi
    remove_dir_safe "app" "${HOME}/Applications/Huma.app"

    for bid in dev.huma.menubar io.huma.app; do
      remove_dir_safe "cache" "${HOME}/Library/Caches/${bid}"
      remove_dir_safe "cache" "${HOME}/Library/WebKit/${bid}"
      remove_dir_safe "cache" "${HOME}/Library/Application Support/${bid}"
      remove_dir_safe "cache" "${HOME}/Library/Saved Application State/${bid}.savedState"
      remove_file_safe "cache" "${HOME}/Library/Preferences/${bid}.plist"
    done
  elif [ "$OS" = "linux" ]; then
    xdg_cfg="${XDG_CONFIG_HOME:-$HOME/.config}"
    xdg_cache="${XDG_CACHE_HOME:-$HOME/.cache}"
    xdg_data="${XDG_DATA_HOME:-$HOME/.local/share}"

    remove_file_safe "app" "${HOME}/.local/bin/Huma.AppImage"
    remove_file_safe "app" "${HOME}/.local/bin/Huma-linux-x64.AppImage"
    if [ -n "$CUSTOM_APP_DIR" ]; then
      remove_file_safe "app" "${CUSTOM_APP_DIR}/Huma.AppImage"
    fi
    remove_file_safe "app" "${xdg_data}/applications/huma.desktop"
    remove_file_safe "app" "${xdg_data}/applications/Huma.desktop"

    for bid in dev.huma.menubar io.huma.app; do
      remove_dir_safe "cache" "${xdg_cfg}/${bid}"
      remove_dir_safe "cache" "${xdg_cache}/${bid}"
      remove_dir_safe "cache" "${xdg_data}/${bid}"
    done
  fi
}

# Step 6: Optionally purge ~/.huma/ data & credentials
purge_data() {
  if [ "$PURGE" -eq 1 ]; then
    remove_dir_safe "data" "$HUMA_HOME_DIR"
  else
    say "Preserved local session repository & credentials at ${HUMA_HOME_DIR} (pass --purge to remove)."
  fi
}

stop_daemon
quit_desktop
remove_autostart
remove_cli
remove_desktop
purge_data

if [ "$DRY_RUN" -eq 1 ]; then
  say "Dry run complete — no files were modified."
else
  say "Huma uninstall complete."
fi
