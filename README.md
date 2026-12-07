<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma logo" src="./assets/logo.png" width="96">
</picture>

# Huma

**Sync, mirror, and search your AI coding sessions across machines and agents.**

A native desktop app for macOS, Windows, and Linux that captures conversations across **34 AI coding agents**, syncs them to your own cloud storage, and mirrors them back into your tools so you can pick up right where you left off.

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![LINUX DO](https://img.shields.io/badge/Community-LINUX_DO-1c1c1e?logo=linux&logoColor=white)](https://linux.do/)

**English** · [简体中文](./README.zh-CN.md)

[Highlights](#highlights) · [Install](#install) · [Supported Agents](#supported-agents) · [Storage Backends](#storage-backends) · [Security & Privacy](#security--privacy) · [Development](#development)

</div>

---

## Highlights

- **Fast incremental & batched sync** — Deduplicates content with FastCDC chunking, compresses with Zstd, and transfers batched `.hpak` packfiles. Text conversations sync incrementally in the background, while large native binary workspaces (`.db` / `.pb`) load on demand when you inspect or restore them (or eagerly if configured per remote).
- **Automatic native session mirroring** — Toggle **Auto-Mirror** per agent so synced conversations appear directly inside your local tools, ready to resume natively. Supports cross-agent mirroring across 16 text-based agents plus same-family native binary mirroring for Antigravity, with pre-write backups, echo-loop protection, and safeguards against overwriting local edits.
- **34 AI coding agents** — Works with Antigravity, Claude Code, Codex, Cursor, Pi, OpenCode, Gemini CLI, Kimi, Cline, T3 Code, and more — plus portable `HANDOFF.md` export for moving context into any agent.
- **Instant local full-text search** — Local SQLite FTS5 indexing searches across all synced projects, devices, and agents (including English and CJK text) with highlighted snippets.
- **Multi-device history, fork trees & safe merging** — Keep working on two laptops or switch agents mid-task without losing context. Inspect per-device and per-agent branches in a visual fork tree, run lossless 3-way merges, or synthesize multiple heads into a new branch.
- **End-to-end encryption & local secret filtering** — Optional client-side `HUMAENC2` encryption (Zstd + AES-256-GCM) encrypts data before upload. Pre-upload DLP scans and redacts API keys, tokens, private keys, and connection strings locally.
- **Desktop app & menubar popover** — Built with Tauri, Rust, and React, with Liquid Glass styling on macOS (light & dark themes), a quick menubar/tray popover, activity heatmap, live bidirectional upload/download progress, storage quota tracking, `Eco` / `Balanced` / `Fast` sync profiles, and built-in auto-updates.
- **Bring your own cloud storage** — Connect Cloudflare R2, Google Drive, Amazon S3 / MinIO, Aliyun OSS, WebDAV / NAS, a local synced folder, or any `rclone` remote.

---

## Install

### Quick Install (macOS & Linux)

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

The installer verifies `SHA256SUMS` (and `codesign` on macOS), clears macOS quarantine flags, and installs `Huma.app` (Apple Silicon & Intel) or `Huma.AppImage` (Linux x64).

### Direct Downloads

Grab the latest release from [GitHub Releases](https://github.com/langchou/huma/releases/latest):

- **macOS (Apple Silicon / Intel)**: `Huma-darwin-arm64.dmg` · `Huma-darwin-x64.dmg`
- **Windows (x64)**: `Huma-windows-x64-setup.exe`
- **Linux (x64)**: `Huma-linux-x64.AppImage` · `Huma-linux-x64.deb`

> **macOS note**: Community ad-hoc signed builds can trigger Gatekeeper when downloaded manually; using `install-desktop.sh` above verifies checksums and clears quarantine automatically.

### Quick Start

1. Open **Huma** and select the AI coding agents you want to track in **Agents**.
2. Go to **Remotes** to add a storage destination (and optionally set an encryption passphrase).
3. Enable **Auto-Mirror** on any agent where you want conversations from your other devices written back natively.

<details>
<summary>Uninstall</summary>

Uninstall from **Settings › General › Danger Zone**, or run the standalone script below. Local data and credentials in `~/.huma/` are kept by default unless you pass `--purge`:

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
```

</details>

---

## Supported Agents

Huma reads sessions from **34 AI coding agents** (read-only SQLite snapshots and JSONL parsers) and lets you inspect, search, or export any conversation as `HANDOFF.md`. Agents with native mirroring can also restore synced sessions directly into their local storage.

| Family | Agents | Native Auto-Mirror / Restore |
| :--- | :--- | :--- |
| **Antigravity & Gemini** | `antigravity`, `agy-cli`, `gemini-cli` | Same-family `.db` / `.pb` binary mirror (`antigravity`, `agy-cli`); cross-agent native mirror (`gemini-cli`) |
| **Claude** | `claude-code`, `claude-desktop`, `qoder`, `qoder-cn` | Cross-agent native JSONL mirror (`claude-code` / `claude --resume`, `qoder`, `qoder-cn`); `HANDOFF.md` (`claude-desktop`) |
| **Codex** | `codex` | Cross-agent native JSONL mirror (`codex resume`) |
| **Cursor & OpenCode** | `cursor`, `opencode` | Cross-agent native mirror |
| **Kimi & ZCode** | `kimi`, `zcode` | Cross-agent native mirror |
| **Pi** | `pi`, `pi-desktop`, `omp`, `stepcode`, `raft`, `cindy` | Cross-agent native mirror (`pi`, `pi-desktop`, `omp`, `stepcode`); `HANDOFF.md` (`raft`, `cindy`) |
| **WorkBuddy & CodeBuddy** | `workbuddy`, `workbuddy-ai`, `codebuddy` | Cross-agent native mirror |
| **More Agents** | `t3code`, `cline`, `droid`, `grok`, `dsh`, `hermes`, `devin`, `minimax-code`, `dim`, `liveagent`, `alma`, `openmausbot`, `catpaw` | Capture, search & portable `HANDOFF.md` handoff |

---

## Storage Backends

Huma syncs directly to your own storage using per-device append-only logs, batched packfiles, and optional **Compact** / **Garbage Collection** maintenance (with dry-run preview).

| Backend | URL Scheme | Client | Notes |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2** | `r2://...` / `s3://...` | Built-in Rust (S3 SigV4) | Free-tier quota tracking |
| **Google Drive** | `gdrive://...` / `rclone://huma-gdrive/...` | `rclone` OAuth or built-in REST PKCE | One-click browser OAuth via local `rclone` out of the box; direct `gdrive://` REST PKCE when configured with a Google OAuth Client ID |
| **Amazon S3 / MinIO** | `s3://...` | Built-in Rust (S3 SigV4) | Custom endpoints & path/virtual-host addressing |
| **Aliyun OSS** | `oss://...` | Built-in Rust (S3 SigV4) | Direct object storage with deduplicated chunks |
| **WebDAV / NAS** | `webdavs://...` / `webdav://...` | Built-in Rust (HTTP) | Nextcloud, Synology NAS, Jianguoyun, Alist (Basic & Bearer auth) |
| **Local Folder** | `file:///path/to/vault` | Built-in Rust (FS) | Sync with iCloud Drive, Dropbox, Syncthing, or a mounted NAS |
| **Any `rclone` Remote** | `rclone://<remote>/<path>` | Local `rclone` binary | Supports 70+ cloud providers with batched `rclone copy` transfers |

> **About `rclone`**: Cloudflare R2, S3/MinIO, Aliyun OSS, WebDAV, and local folders use Huma's built-in Rust clients directly. One-click Google Drive OAuth (when no Google OAuth Client ID is configured) and custom `rclone://` remotes use a local `rclone` binary — Huma checks `HUMA_RCLONE_BIN`, `PATH`, `~/.local/bin`, `/opt/homebrew/bin`, and `/usr/local/bin`.

Each remote supports configurable hydration (`on-demand` by default, or `eager` to download all native binary mirrors immediately).

---

## Security & Privacy

- **Client-side encryption (`HUMAENC2`)**: Optional Zstd + AES-256-GCM envelope encryption using a local passphrase (Argon2id/scrypt) or X25519 keys. Everything is encrypted before upload so your storage provider never sees plaintext.
- **Pre-upload secret filtering (DLP)**: Detects and deterministically redacts common secrets (cloud keys, LLM API keys, SSH/TLS private keys, JWTs, database URLs, and custom rules) before hashing or uploading. Binary mirror scanning supports configurable policies (`AllowWithWarning`, `StripMirror`, or `BlockSession`).
- **Local-only credentials & macOS privacy guards**: Remote credentials and encryption keys stay in `~/.huma/credentials.json` (`0600`) and are never uploaded. Huma only reads agent folders you explicitly enable and avoids protected macOS folders (`Desktop`, `Documents`, `Downloads`, iCloud Drive) unless you pick them yourself.

---

## Development

**Prerequisites**: Rust stable (`>= 1.82`) and [Bun](https://bun.sh) (`>= 1.2`).

**Workspace layout**:
- `crates/huma-core` — Domain model, SQLite + FTS5 index, FastCDC chunk store, DLP scanner, and `HUMAENC2` encryption
- `crates/huma-storage` — Object store clients (S3/R2/OSS, WebDAV, Google Drive, local FS, `rclone`) and sync engine
- `crates/huma-adapters` — Adapters for all 34 AI coding agents
- `apps/desktop` — Tauri v2 backend (`src-tauri/`) and React 19 UI (`src/`)

```bash
git clone https://github.com/langchou/huma.git
cd huma

# Rust lint & tests
bun run rust:clippy
bun run rust:test

# Desktop frontend setup, checks & dev mode
cd apps/desktop && bun install --frozen-lockfile && cd ../..
bun run desktop:typecheck
bun run desktop:test
bun run desktop:dev

# End-to-end suite (headless Chrome UI + Rust backend)
bun run e2e

# Build release packages
bun run build:desktop
```

Issues and pull requests are welcome.

## Community

Thanks to the **[LINUX DO](https://linux.do/)** community — a new ideal-driven technical community for developers. Feel free to share feedback, ideas, and bug reports via GitHub Issues or on [LINUX DO](https://linux.do/).

## License

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
