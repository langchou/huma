<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="huma logo" src="./assets/logo.png" width="96">
</picture>

# `huma`

**Git-native, zero-server AI coding session version control across harnesses and clouds.**

Branch, checkpoint, diff, sync, and hand off AI coding conversations across machines, harnesses, and your own cloud storage — without running a server or polluting your code repositories.

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

**English** · [简体中文](./README.zh-CN.md)

[Install](#installation) · [Huma Desktop](#huma-desktop-macos-windows-linux) · [1-Command Cloud Mount](#zero-server-cloudflare-r2-mount) · [Supported Harnesses](#supported-harnesses) · [Connect a Second Device](#connect-a-second-computer-in-1-command) · [BYO Storage](#bring-your-own-storage) · [CLI Usage](#usage) · [Architecture](#architecture)

</div>

---

```bash
# Laptop A — 1 command opens your browser to authorize Cloudflare R2 (zero server, zero API keys!)
$ huma mount cloudflare
Mounted Cloudflare R2 via browser OAuth!
  Remote:    origin [cf-r2] → cf-r2://huma-storage
  Bucket:    huma-storage (newly created)

$ huma sync
Committed [main 1803161] huma: sync snapshot (+41 turn(s), 2 artifact(s))
Push [cf-r2] origin/main — Pushed bundle for main (1803161)

# Laptop B — same single command! Opens browser → click Allow → auto-clones every session!
$ huma mount cloudflare
Mounted Cloudflare R2 via browser OAuth!
  Pull:      Joined remote repository: adopted origin/main (1803161)
  Sessions:  3 project(s), 12 session(s)

$ huma checkout refactor-auth-pipeline --to claude-code
```

---

## Why `huma`?

AI-assisted coding produces high-value engineering context — architectural trade-offs, debugging trails, plans, and artifacts — yet today it is trapped in fragile, machine-local silos:

| Pain Point | How `huma` Solves It |
| :--- | :--- |
| **Hard to sync & clone sessions across machines without running a server** | `huma mount cloudflare` mounts Cloudflare R2 directly via browser OAuth (`wrangler login`) — zero server to deploy or maintain, zero manual API keys, and automatic session clone on every new laptop. |
| **Sessions shouldn't clutter your business code repo** | Zero files written inside your project directory. `huma` links sessions to projects automatically via **Git Root Commit + normalized Remote URL fingerprint** inside isolated `~/.huma/repo/`. |
| **Concurrent work across two laptops causes overwrites or broken conflicts** | Every turn is an individual file (`0001_<device>_<hash>.json`). `huma pull` / `huma sync` / `huma daemon` perform automatic lossless structural 3-way merges with zero conflict markers, auto-fold remote `device/*` branches, and record structured `MergeRecord` metadata — never force-overwriting another machine's work. |
| **Locked into one cloud vendor or sync protocol** | Hot-switch anytime between **Cloudflare R2 (Browser OAuth or API Key)**, **1-Click Google Drive (zero-form OAuth via `rclone` or native PKCE `gdrive://`)**, **Native WebDAV** (Nextcloud / Jianguoyun / Synology / Alist), **Native S3 / MinIO / OSS**, **Local Synced Folder**, or **rclone://** (70+ clouds). |
| **Want to continue an old checkpoint in another AI harness** | `huma checkout <ref>:<session> --to <harness>` reconstructs any historical commit's turns & artifacts into native resumable transcripts or a portable `HANDOFF.md` bundle. |

---

## Installation

### Standalone Binary (macOS / Linux — Recommended for CLI)

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh
```

Automatically detects your OS/arch (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`), verifies SHA-256 checksums against GitHub Releases, and installs into `~/.local/bin/huma` (with automatic source-build fallback).

### Huma Desktop (macOS, Windows, Linux)

Huma Desktop is a native **Tauri v2 + React 19** cross-platform GUI with System Tray integration and a bundled `huma` CLI.

**One-line quarantine-free installer (macOS & Linux):**

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

Verifies canonical `SHA256SUMS` (and `codesign --verify --deep --strict` on macOS), clears macOS quarantine attributes automatically, installs `Huma.app` or `Huma.AppImage` atomically, and installs the bundled `huma` CLI to `~/.local/bin/huma`.

**Direct downloads from [GitHub Releases](https://github.com/langchou/huma/releases/latest):**

- **macOS (Apple Silicon & Intel)**: `Huma-darwin-arm64.dmg` / `Huma-darwin-x64.dmg` (or `.zip`)
- **Windows (x64)**: `Huma-windows-x64-setup.exe` (NSIS installer)
- **Linux (x64)**: `Huma-linux-x64.AppImage` (in-app self-updating) or `Huma-linux-x64.deb`

**What's included in Huma Desktop:**

- **Menu Bar Dropdown Popover (`Alabaster Editorial Bento` & `Matte Obsidian Bento`) & Instant Sub-20ms Local Loading**: Click the System Tray / Menu Bar icon for an instant bento dropdown powered by a pure-Rust native repository reader (zero subprocess spawns, non-blocking progressive paint) showing real-data Day/Week session activity curves, a circular cloud quota donut ring (Cloudflare R2 10 GB and Google Drive 15 GB), a live daemon control card, an isometric wireframe illustration, and one-click handoff to the main window.
- **Alabaster / Obsidian Editorial Bento GUI & Authentic Official Agent Icons**: Calm editorial bento card hierarchy in both Light (`Alabaster`) and Dark (`Matte Obsidian`) themes, a compact Overview Connected Agents card (Top 6 active + collapsible disclosure), crisp bare official brand icons across all 33 AI coding tools (MIT-licensed from `yetone/magpie` / `lobehub/icons`), pixel-exact macOS traffic light alignment, a theme-adaptive internal Huma mark, and a white-background / black-Huma external app icon (with automatic macOS LaunchServices / Dock icon cache refresh in `install-desktop.sh`).
- **Magpie-Style Top-Level `Agents` Opt-In View & Low-Impact Resource Profiles**: Dedicated sidebar workspace displaying `Connected / Not connected` toggles for every detected AI agent — enforced end-to-end across `@huma/core`, CLI ingest/commit/sync, and the background `huma daemon`. Choose **Eco**, **Balanced**, or **Fast** Resource Profiles (`Settings › General` or `huma config profile`) for low-impact background scanning and upload waves with OS QoS throttling (macOS `taskpolicy` efficiency-core + disk I/O throttle, Linux `renice` + `ionice`, Windows `BELOW_NORMAL_PRIORITY_CLASS`), round-robin harness pacing, and active-user deferral.
- **Compliant 3-Step Onboarding, Permanent macOS TCC Protection & Permissions Center**: Guided first-run setup (Welcome & Language -> Permissions & Preferences -> Agent Detection) backed by pure-lexical, zero-syscall macOS TCC path guards (`~/Desktop`, `~/Documents`, `~/Downloads`, `~/Library/Mobile Documents`) across `@huma/core` and all adapters so Huma never triggers surprise `Documents` permission popups on startup or reinstall. Includes silent Full Disk Access detection, allowlisted System Settings deep links, per-agent directory audits across all 33 agents, and a dedicated **Settings › Permissions & Privacy** tab.
- **Sessions by Agent with Custom Dropdown Filter**: Filter tracked and live sessions across all 33 supported AI agents via a calm single-row keyboard-accessible `AgentSelect` popover dropdown with bare official icons and tabular session counts, inspect turns, artifacts, and `context.md`, browse multi-device snapshot and merge timelines, and run native or cross-harness restore/handoff.
- **Git Commit History & Dual Diff**: Multi-lane SVG commit DAG graph, branch and checkpoint management, one-click structural 3-way merge, and Semantic Diff / Raw Git Diff inspection with direct session jump links.
- **Symmetrical 3×2 Brand-Colored Storage Providers & 1-Click Zero-Form Google Drive**: Guided setup, verification, and hot-switching across 6 brand-colored storage cards: **Cloudflare R2** (unified card with Browser OAuth / API Key toggle and 10 GB free-tier meter), **Google Drive** (1-click zero-form browser sign-in via `rclone` with zero Client ID/Secret required, plus collapsed Advanced custom native PKCE `gdrive://` OAuth and 15 GB free-tier 14 GB safe cap), **S3 / MinIO / OSS**, **WebDAV / NAS**, **Local Folder**, and **rclone**, with isolated `0600` credentials, optional client-side AES-256-GCM encryption, guaranteed writable Wrangler work dirs + macOS `scutil --proxy` inheritance, clean ANSI-free diagnostics, and an inline Quota & Rotation drawer.
- **5-Tab Settings, Safe Self-Uninstall & Multi-Version Updater**: General (including Resource Profile selector and safe Desktop/CLI Uninstall modal preserving `~/.huma/` unless local data deletion is chosen), Sync & Daemon, AI Agents, Permissions & Privacy, and Updates tabs with live `en` / `zh-CN` and Light / Dark / System switching, Header Update Pill, and a multi-version aggregated Update Modal with resumable downloads, optional HTTPS mirrors, background staging, quit-time silent install, snooze/skip controls, and fail-closed `SHA256SUMS` verification.

> **macOS Gatekeeper & Signing Note**: Official builds sign `Huma.app` inside-out and automatically upgrade to Apple Developer ID signing + notarization whenever `MACOS_CERTIFICATE_P12`, `MACOS_CERTIFICATE_PASSWORD`, `MACOS_SIGN_IDENTITY`, and Apple notarization secrets (`APPLE_NOTARY_PROFILE`, or `APPLE_ID` + `APPLE_TEAM_ID` + `APPLE_APP_PASSWORD`) are configured in Release CI. For ad-hoc signed community builds, use the one-line `install-desktop.sh` installer above so `SHA256SUMS` and `codesign` are verified and quarantine flags are cleared cleanly without Gatekeeper warnings.

<details>
<summary>Alternative: Bun / npm or build from source</summary>

```bash
# Global install via Bun or npm
bun install -g huma-git
npm install -g huma-git

# Custom installer directory or version
HUMA_INSTALL_DIR=/usr/local/bin HUMA_VERSION=v0.3.4 \
  curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# Build CLI from source (requires Bun >= 1.3)
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run build:binary
install -m 755 dist/huma ~/.local/bin/huma

# Build Huma Desktop installer from source (requires Bun >= 1.3 and Rust stable)
bun run build:desktop
```

</details>

---

## Zero-Server Cloudflare R2 Mount

No server to maintain and no access keys to copy — `huma` opens your browser for Cloudflare OAuth, creates (or reuses) your R2 bucket (10 GB/month free tier), binds `cf-r2://huma-storage`, and pulls any existing sessions automatically:

```bash
huma mount cloudflare
```

<details>
<summary>Custom bucket, prefix, or client-side AES-256-GCM encryption options</summary>

```bash
huma mount cloudflare \
  --bucket my-huma-storage \
  --prefix work \
  --remote origin \
  --passphrase "your-secret-passphrase"
```

</details>

---

## Connect a Second Computer in 1 Command

On any new laptop or workstation:

```bash
# 1. Install huma
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 2. Authorize Cloudflare R2 via browser OAuth (or clone from any configured storage URL)
huma mount cloudflare

# 3. Inspect, resume, and enable automatic background sync
huma list --all
huma checkout <session-slug>
huma daemon start
```

> **Using Google Drive, WebDAV, S3/R2 keys, Local Synced Folder, or `rclone://` instead?** Mount or clone directly on a new machine with:
> ```bash
> huma remote mount-gdrive HumaSync
> # or: huma clone webdavs://dav.example.com/dav/huma --username alice --password app-password
> ```

---

## Bring Your Own Storage

Every backend speaks huma's Git-native bundle + content-addressed blob protocol with zero server required — hot-switch anytime with `huma remote set-url origin <url>`. Secrets stay isolated in `~/.huma/credentials.json` (`0600`).

- **Parallel lossless compression and smart triage**: Git bundles and large blobs (`>1 MiB`, such as `.db` / `.pb` mirrors or long transcripts) are compressed across worker threads (`HUMACMP1` gzip level 4, with automatic raw `0x00` bypass for already-compressed media/archives), indexed in `manifest.blobs` to eliminate redundant remote checks, and transferred in parallel (`HUMA_SYNC_CONCURRENCY`, default `6`). Built-in content triage keeps essential mirrors while skipping cache/junk directories, large archives/videos, non-essential artifacts over `10 MiB` (`HUMA_MAX_ARTIFACT_BYTES`), and bloated `transcript_full.jsonl` files over `512 KiB` (`HUMA_SYNC_FULL_TRANSCRIPT=1` to include).
- **Optional client-side E2E encryption (`AES-256-GCM`)**: Pass `--passphrase <secret>` (on `mount`, `clone`, `remote add/set-url`, or one-off `push`/`pull`/`sync`) or set `HUMA_PASSPHRASE` / `HUMA_ENCRYPTION_KEY` to encrypt bundles and blobs (`HUMAENC1` with `scrypt` key derivation + authenticated GCM headers) before anything leaves your machine.
- **Cloudflare R2 (10 GB) & Google Drive (15 GB) free-tier quota caps & crash-safe 3-stage rotation**: Measure billed remote storage in a single manifest read (`huma remote quota`), enforce hard caps before uploading (`--preset r2-free` pins a `9.5 GB` safe cap; `--preset gdrive-free` pins a `14 GB` safe cap, both with `onExceed: "rotate"`, or choose `--on-exceed block|warn`), and reclaim space atomically with `huma remote rotate` (commit-before-delete bundle compaction, conservative unfetched-branch-safe orphan blob pruning, and opt-in FIFO oldest-blob eviction preserving every Git ref and text turn). Also manageable visually inside Huma Desktop's **Upload Destinations** capacity bar, Menu Bar popover donut ring, and rotation drawer.

| Backend | URL Scheme | External Deps | Concurrency & Large Files |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2 (Browser OAuth or API Key)** | `cf-r2://huma-storage` / `r2://...` | `wrangler` (OAuth) or **None** (API Key) | **1-click browser login** (`huma mount cloudflare`) or native `Bun.S3Client` SigV4, 10 GB free-tier cap, auto-clone on new laptops |
| **Google Drive (1-Click Zero-Form OAuth or Native PKCE)** | `rclone://huma-gdrive/HumaSync` / `gdrive://HumaSync` / `gdrive://appDataFolder` | `rclone` (1-click) or **None** (custom PKCE) | **1-click browser sign-in** (`huma remote mount-gdrive`, zero Client ID/Secret required), visible folder or hidden `--app-data` vault, 15 GB free-tier quota (`14 GB` safe cap) |
| **Native S3 / MinIO / OSS** | `s3://...` | **None** | `Bun.S3Client` SigV4 + Manifest CAS + Blob Store |
| **Native WebDAV / NAS** (Nextcloud / Jianguoyun / Synology / Alist) | `webdavs://...` / `webdav://...` | **None** | Auto `MKCOL` + HTTP `ETag`/`If-Match` CAS + Blob Store |
| **Local Synced Folder** (iCloud / Syncthing / Dropbox / NAS mount) | `file:///path/to/folder` | **None** | Local bare bundle/repo mirror synced by your existing drive client |
| **Generic `rclone://`** (OneDrive / Dropbox / `crypt` / 70+ clouds) | `rclone://<remote>/<path>` | `rclone` CLI | Bundle transport + Advisory lease CAS + Blob Store |

```bash
# 1-Click Zero-Form Google Drive OAuth (zero Client ID/Secret via rclone; or add --client-json for native PKCE)
huma remote mount-gdrive HumaSync --preset gdrive-free --passphrase "your-secret-passphrase"

# Native WebDAV (Jianguoyun / Nextcloud / Synology NAS / Alist)
huma remote add origin webdavs://dav.example.com/dav/huma \
  --username alice --password app-password

# Native Cloudflare R2 / S3 / MinIO (API Key mode)
huma remote add origin r2://my-huma-bucket/sessions \
  --account-id <cf-account-id> --access-key <key> --secret-key <secret>

# Verify & hot-switch anytime
huma remote verify origin

# Inspect R2 (10 GB) or Google Drive (15 GB) free-tier usage, enforce a safe cap, and preview/run rotation
huma remote quota origin
huma remote quota set origin --preset r2-free     # 9.5 GB cap, 80% warning, auto-rotate on exceed
huma remote quota set origin --preset gdrive-free # 14 GB cap, 80% warning, auto-rotate on exceed
huma remote rotate origin --dry-run               # Preview reclaimable bundles & orphan blobs
huma remote rotate origin                         # Compact bundles & prune orphan blobs (commit-before-delete)
```

---

## Supported Harnesses

`huma` supports **33 session-backed AI coding agents** (full Magpie catalog parity, plus `manual`) with automatic detection, strictly read-only SQLite + WAL snapshot fallback, bidirectional native writeback (with `.huma-backups/` backups and `--force` collision protection), and portable `HANDOFF.md` cross-agent handoff:

| Harness | `--harness` / `--to` ID | Local Session Store | Restore & Resume (`huma checkout --to <id>`) |
| :--- | :--- | :--- | :--- |
| **Antigravity Desktop (+ Insiders)** | `antigravity` | `~/.gemini/antigravity/` & `antigravity-insiders/` | `ConversationService` sidebar restore (`huma setup antigravity`) or `--mode native` `.db` / `.pb` + SQLite mirror |
| **Antigravity CLI** | `agy-cli` | `~/.gemini/antigravity-cli/` | Isolated CLI `.db` / `.pb` + `brain/` + SQLite mirror (`agy --resume <id>`, cross-portable with Desktop) |
| **Claude Code & Claude Desktop** | `claude-code`, `claude-desktop` | `~/.claude/projects/`, `<AppData>/Claude/` | Native project JSONL writeback (`claude --resume <id>`) |
| **Codex CLI** | `codex` | `~/.codex/sessions/` | Native rollout JSONL writeback (`codex resume <id>`) |
| **Gemini CLI** | `gemini-cli` | `~/.gemini/tmp/*/chats/` | Full `.json`/`.jsonl` session ingestion + portable `HANDOFF.md` launch (`gemini -i ...`) |
| **OpenCode** | `opencode` | `~/.local/share/opencode/` (`opencode.db` + legacy storage) | Read-only v2 SQLite & legacy JSON ingestion + portable `HANDOFF.md` |
| **Cursor** | `cursor` | `~/.cursor/chats/` & `<AppData>/Cursor/` | CLI chat SQLite & Editor workspace ingestion + portable `HANDOFF.md` |
| **Kimi CLI & Kimi Code** | `kimi`, `kimi-code` | `~/.kimi/sessions/`, `~/.kimi-code/` | Native `context.jsonl` + `wire.jsonl` + `state.json` (`kimi --work-dir <cwd> --session <id>`) |
| **ZCode** | `zcode` | `~/.zcode/cli/db/db.sqlite` | Transactional SQLite `session`/`message`/`part` + v2 task index (`zcode --resume <id>`) |
| **Pi, Pi Desktop & Oh My Pi** | `pi`, `pi-desktop`, `omp` | `~/.pi/agent/sessions/`, `~/.pi-desktop/pi.sqlite`, `~/.omp/` | Native v3 tree-structured JSONL & `pi.sqlite` writeback (`pi --session <path>`) |
| **WorkBuddy, WorkBuddy AI & CodeBuddy** | `workbuddy`, `workbuddy-ai`, `codebuddy` | `~/.workbuddy/`, `~/.workbuddy-ai/`, `~/.codebuddy/` | Native JSONL + SQLite writeback (`workbuddy`) & nested project ingestion |

<details>
<summary>All 33 Supported Session-Backed AI Agents (Full Magpie Parity)</summary>

- **Google / Antigravity / Gemini**: `antigravity` (Desktop + Insiders), `agy-cli`, `gemini-cli`
- **Anthropic / Claude Family**: `claude-code`, `claude-desktop`, `qoder`, `qoder-cn`
- **OpenAI / Codex**: `codex`
- **OpenCode & Cursor**: `opencode`, `cursor`
- **Kimi / Moonshot**: `kimi`, `kimi-code`
- **Pi Tree-JSONL Family**: `pi`, `pi-desktop`, `omp` (Oh My Pi), `stepcode` (StepCode), `raft`, `cindy`
- **WorkBuddy / CodeBuddy Family**: `workbuddy`, `workbuddy-ai`, `codebuddy`
- **Independent Coding & Agent Harnesses**: `zcode`, `cline`, `droid` (Factory Droid), `grok` (Grok Build), `dsh` (DeepSeek Harness), `hermes` (Hermes Agent), `devin` (Devin CLI), `minimax-code` (MiniMax Code), `catpaw`, `amp`, `openfang`, `liveagent`, `alma`, `openmausbot`, `dim`

</details>

---

## AI Agent Quick Start

Paste this prompt into **Antigravity**, **Claude Code**, **Codex CLI**, **Kimi CLI**, **ZCode**, **Pi**, or **WorkBuddy** to let your coding agent set everything up for you:

```text
Please install and set up huma (Git-native zero-server AI coding session version control) on my machine:
1. Install `huma` using: `curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh`
2. Verify installation with `huma --version` (add ~/.local/bin to PATH if needed).
3. Run `huma init` to initialize ~/.huma/ and detect installed AI harnesses.
4. Run `huma status` and `huma list --all` to show detected projects and existing sessions.
5. Ask me if I want to mount Cloudflare R2 via browser OAuth (`huma mount cloudflare`), 1-click Google Drive (`huma remote mount-gdrive`), or attach another BYO backend (WebDAV / S3 / Local Folder / rclone), then help me run an initial `huma sync` and `huma daemon start`.
```

---

## Usage

### Daily Workflow

```bash
# Initialize once per machine
huma init

# Inside any project directory, inspect live harness sessions & repo status
huma status
huma list                  # Current project (all harnesses aggregated)
huma list --all            # Every project + _global sessions

# Incrementally snapshot live sessions (idempotent)
huma commit -m "Capture auth refactor discussion"
huma commit --all          # Snapshot across all projects

# Sync manually (auto-merges concurrent edits & folds remote device/* branches) or run the idle-aware daemon
huma sync                           # Ingest → Commit → Pull (auto 3-way merge) → Push (parallel)
huma sync --no-auto-merge           # Strict fast-forward pull; auto-fork to device/<id>/<branch> on diverge
huma daemon start --idle-seconds 60 # Two-phase fs.watch local snapshot + idle-time cloud upload
huma config profile balanced        # Tune background resource profile (eco | balanced | fast)
huma daemon pause                   # Pause auto-sync without stopping the daemon
huma daemon resume                  # Resume auto-sync
huma daemon sync-now                # Trigger immediate ingest & cloud upload (bypassing idle wait)
huma daemon autostart install       # Install macOS LaunchAgent login autostart for the CLI daemon
huma daemon status
huma daemon stop
```

> Prefer a visual interface? Launch **Huma Desktop** on macOS, Windows, or Linux for the Menu Bar dropdown popover, Alabaster/Obsidian Editorial Bento GUI, Eco/Balanced/Fast Resource Profiles, per-agent Connect/Disconnect switches, full session browsing, Git DAG & Semantic Diff inspection, and 6 brand-colored cloud destinations (including Cloudflare R2 and 1-click Google Drive).

### Branching, Merging, Checkpoints, Semantic Diff & Time-Travel Checkout

```bash
# Tag a named milestone (creates annotated tag checkpoint/<name>)
huma checkpoint v1-spec -m "API contract approved"

# Fork a session branch from a checkpoint
huma branch exp/graphql v1-spec -c

# Lossless structural 3-way merge (also runs automatically during pull/sync/daemon)
huma merge exp/graphql                       # Merge another branch, remote ref, commit, or checkpoint
huma merge device/laptop-b/main --dry-run    # Preview structural conflict resolution without modifying repo
huma merge origin/main -m "Reconcile sessions"

# Inspect structured semantic diff (turns, artifacts, metadata, context.md)
huma diff main exp/graphql
huma diff main exp/graphql --raw

# Inspect commit tree & milestones
huma log --graph --all

# Restore any current or historical session into any supported harness
huma checkout my-session-slug --to claude-code   # Native ~/.claude/projects/ JSONL writeback (`claude --resume`)
huma checkout my-session-slug --to codex         # Native ~/.codex/sessions/ rollout writeback (`codex resume`)
huma checkout my-session-slug --to agy-cli       # Native ~/.gemini/antigravity-cli/ writeback (`agy --resume`)
huma checkout my-session-slug --to kimi          # Native ~/.kimi/sessions/ writeback (`kimi --session`)
huma checkout my-session-slug --to zcode         # Native ~/.zcode/ SQLite writeback (`zcode --resume`)
huma checkout my-session-slug --to pi            # Native ~/.pi/agent/sessions/ v3 tree JSONL writeback
huma checkout my-session-slug --to pi-desktop    # Native ~/.pi-desktop/ JSONL + SQLite writeback
huma checkout my-session-slug --to workbuddy     # Native ~/.workbuddy/ JSONL + SQLite writeback
huma checkout my-session-slug --mode native      # Antigravity Desktop `.db` / `.pb` + SQLite mirror restore (with automatic WAL cleanup & backup)
huma checkout v1-spec:my-session-slug --handoff-only
```

### Self-Update, Release Notes & CLI Language

```bash
# Check for new releases and inspect localized What's New notes without installing
huma update --check

# Upgrade in place (mandatory SHA-256 verification against SHA256SUMS + atomic replacement)
huma -v                        # Print version (also supports -V and --version)
huma update
huma update --version v0.3.4   # Inspect or install a specific release tag
huma update --dry-run          # Verify download & checksum without replacing the binary
huma update --force            # Reinstall even if already on the latest version

# Switch CLI language (en / zh-CN)
huma --lang zh-CN status       # One-off language override
HUMA_LANG=zh-CN huma list      # Environment variable override
huma lang zh-CN                # Persist language preference in ~/.huma/config.json
huma lang auto                 # Reset to system locale auto-detection
```

### Uninstall

Huma preserves your local session repository and credentials (`~/.huma/`) by default unless you explicitly pass `--purge` (or enable **Delete local data** in Huma Desktop):

```bash
# Preview what will be removed without modifying any files
huma uninstall --dry-run

# Uninstall both CLI and Desktop app (preserves ~/.huma/)
huma uninstall --yes

# Uninstall only CLI or only Desktop app
huma uninstall --cli-only --yes
huma uninstall --desktop-only --yes

# Complete removal including local repository & credentials (~/.huma/)
huma uninstall --purge --yes

# Standalone one-line POSIX uninstaller (macOS & Linux, no huma binary required)
curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
```

In **Huma Desktop**, open **Settings › General › Danger Zone** to preview every file, stop the daemon, remove autostart entries and caches, optionally remove the CLI binary or `~/.huma/`, and quit cleanly.

`huma update` fetches rate-limit-free `latest.json` release manifests (with seamless GitHub Releases API fallback), auto-discovers macOS system proxies via `scutil --proxy` (supporting HTTP, HTTPS, and SOCKS5 via automatic `curl` fallback), resumes interrupted transfers via HTTP `Range` with live download progress, and supports optional mirror/proxy settings in `~/.huma/config.json` (`update.mirror`, `update.proxy`) or `HUMA_UPDATE_MIRROR` / `HUMA_UPDATE_PROXY` while always fetching integrity metadata (`latest.json` and `SHA256SUMS`) directly from GitHub. Normal interactive CLI commands also check a local 24-hour cache (`~/.huma/update-check.json`) and print a concise non-intrusive update reminder with changelog highlights on `stderr` when a newer version is available. Set `HUMA_NO_UPDATE_CHECK=1` to silence it (it is automatically suppressed under `--json`, `CI`, and non-TTY streams).

<details>
<summary>Full CLI Command Reference</summary>

| Command | Description |
| :--- | :--- |
| `huma mount cloudflare [--bucket <name>] [--passphrase <secret>]` | **Zero-server** browser Cloudflare OAuth mount (`cf-r2://`) + optional E2E encryption + auto-pull |
| `huma clone [url] [--passphrase <secret>]` | Initialize `~/.huma/` and pull sessions from a storage remote |
| `huma logout [remote]` | Clear saved credentials and encryption passphrase for a storage remote |
| `huma init` | Initialize `~/.huma/` and detect installed local AI harnesses |
| `huma status [--all] [--no-live]` | Show project fingerprint, pending repo changes, and live harness deltas |
| `huma list [--all \| --project <fp>]` | List tracked and live sessions aggregated by project |
| `huma commit [-m "..."] [--all \| --conversation <id>] [--force-reingest]` | Incrementally ingest live harness deltas (with smart triage; opt-in `--include-full-transcript` / `--include-large-artifacts`) and commit to `~/.huma/repo/` |
| `huma checkpoint [name] [-m "..."]` | Create a named milestone commit and `checkpoint/<name>` annotated tag |
| `huma branch [name] [fromRef] [-c \| -s \| -d]` | List, create, switch, or delete session branches |
| `huma merge <ref> [-m "..."] [--dry-run]` | Lossless structural 3-way merge of another branch, remote ref, commit, or checkpoint (zero conflict markers) |
| `huma diff [refA] [refB] [--raw] [--project]` | Semantic diff of projects, sessions, turns, artifacts, and `context.md` |
| `huma log [--graph] [--all] [--project] [--oneline]` | Inspect commit graph, branches, and checkpoints |
| `huma setup antigravity` | Install the built-in Antigravity Skill (`~/.gemini/config/skills/huma/`) for 1-sentence sidebar restore |
| `huma checkout <target> [--to <harness>] [--mode native] [--exec]` | Restore a session (`.db`/`.pb` mirror, native harness, or handoff) or switch branches |
| `huma remote [list \| add \| set-url \| remove \| verify]` | Configure and switch between Cloudflare R2, Google Drive, S3/MinIO/OSS, WebDAV, Local Folder, and rclone (supports `--passphrase`) |
| `huma remote mount-gdrive [folder] [--app-data] [--client-json <file>]` | 1-click zero-form Google Drive browser OAuth via `rclone` (or native PKCE `gdrive://`), optional hidden `appDataFolder`, `--preset gdrive-free`, and E2E encryption |
| `huma remote quota [show \| set] [remote]` | Inspect remote storage usage and R2 10 GB / Google Drive 15 GB free-tier headroom, or configure capacity caps (`--preset r2-free\|gdrive-free`, `--max-gb`, `--on-exceed`) |
| `huma remote rotate [remote] [--dry-run] [--evict-oldest-blobs]` | Crash-safe commit-before-delete 3-stage rotation: compact delta bundles, prune orphan blobs, and optionally FIFO-evict oldest blobs |
| `huma push / pull / sync [--no-auto-merge] [--passphrase <secret>]` | Push, pull, or bidirectionally sync commits, tags, and blobs in parallel with automatic 3-way conflict merge & `device/*` branch auto-folding |
| `huma daemon [start \| stop \| status \| tick \| pause \| resume \| sync-now \| autostart]` | Manage low-impact paced background daemon, live controls, and macOS LaunchAgent autostart |
| `huma config profile [eco \| balanced \| fast]` | View or set the background daemon Resource Profile (OS QoS priority, harness pacing, upload wave throttling) |
| `huma uninstall [--cli-only \| --desktop-only] [--purge] [--dry-run] [--yes]` | Safely uninstall Huma CLI and/or Desktop app, autostart, and caches (preserves `~/.huma/` unless `--purge`) |
| `huma update [--check \| --version <tag> \| --dry-run \| --force]` | Self-update `huma` (alias `upgrade`) with SHA-256 checksum verification and localized What's New notes |
| `huma lang [en \| zh-CN \| auto]` | View or persist CLI display language (`huma config lang` alias) |

All commands support `-v` / `-V` / `--version`, `--lang <en|zh-CN>` (or `HUMA_LANG`), `--json`, `--home <dir>` (or `HUMA_HOME`), and `--cwd <dir>`. Sync tuning env vars: `HUMA_SYNC_CONCURRENCY` (default `6`), `HUMA_MAX_ARTIFACT_BYTES` (default `10485760`), and `HUMA_SYNC_FULL_TRANSCRIPT=1`.

</details>

---

## Architecture

```mermaid
flowchart LR
    H["33 Session-Backed AI Harnesses\n(Antigravity · Claude Code · Codex · OpenCode · Cursor · Gemini CLI · Kimi · Pi · ...)"] --> A["@huma/adapters\nBidirectional Transcript & State Adapters"]
    A --> C["@huma/core\nCanonical IR (Zod) · Project Fingerprint · Git Engine · Semantic Diff"]
    C --> R["~/.huma/repo/\nIsolated Git Repository"]
    R --> S["@huma/storage\nCloudflare R2 · Google Drive · S3/MinIO · WebDAV · Local Folder · rclone · E2E Crypto"]
    S --> B["Zero-Server Cloud Storage\nR2 Bucket · Google Drive · S3 · WebDAV · Local Synced Folder · rclone"]
    D["huma daemon\nfs.watch + Poll Loop"] -. auto-snapshot & sync .-> A
    D -.-> S
    C --> O["huma checkout\nNative Writeback / ConversationService / Portable HANDOFF.md"]
```

<details>
<summary>Repository & <code>~/.huma/</code> Layout</summary>

```text
~/.huma/
├── config.json                  # Device ID, default branch, remote URLs (no secrets)
├── credentials.json             # Local-only storage credentials (chmod 0600, never synced)
├── device-paths.json            # Local machine path ↔ project fingerprint map
├── daemon.pid / daemon.log      # Background daemon PID, telemetry, and logs
├── cache/                       # Content-addressed blob cache, bundles, checkout handoffs
└── repo/                        # Real Git repository managed by huma
    ├── huma.json
    └── projects/
        ├── _global/
        └── <project-fingerprint>/
            ├── project.yaml
            └── sessions/<session-slug>/
                ├── meta.yaml
                ├── turns/0001_<device>_<hash>.json
                ├── artifacts/   # Large files (>1 MiB) become .huma-blob.json pointers
                ├── context.md
                └── merges/
```

</details>

See [DESIGN.md](./DESIGN.md) for the full architecture specification.

---

## Contributing & Development

```bash
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run typecheck    # Strict TypeScript check across all workspaces
bun test             # Full hermetic unit & integration test suite
bun run build:binary             # Compile standalone single-file executable (dist/huma)
bun run build:desktop            # Build cross-platform Huma Desktop installer (Tauri v2)
bun run build:npm                # Stage publishable huma-git npm package (dist/npm)
```

Issues and PRs are welcome!

## License

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
