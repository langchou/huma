<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma logo" src="./assets/logo.png" width="96">
</picture>

# Huma

**Pure-Rust, multi-harness AI coding session asset manager and high-concurrency sync engine.**

Capture, search, fork, synthesize, and hand off AI coding conversations across **33 AI coding harnesses**, machines, and clouds — as a single native **Huma Desktop** app (zero CLI, zero `git`, zero `rclone` required) with optional enterprise self-hosted **`huma-server`**.

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

**English** · [简体中文](./README.zh-CN.md)

[Install Huma Desktop](#install-huma-desktop) · [Why Huma v2](#why-huma-v2) · [Sync Modes (Mode A & Mode B)](#dual-mode-sync-mode-a--mode-b) · [Security (DLP & HUMAENC2)](#security-layered-dlp--humaenc2) · [Supported Harnesses (33)](#supported-harnesses-33-ai-coding-agents) · [Self-Hosted `huma-server`](#self-hosted-huma-server-mode-b) · [Architecture](#architecture) · [Development](#contributing--development)

</div>

---

## Why Huma v2?

AI-assisted engineering produces irreplaceable context — design trade-offs, debugging trails, tool runs, and artifacts — yet it remains fragmented across dozens of local agent databases and laptops.

**Huma v2** replaces legacy Git-monorepo and Bun CLI tooling with an **in-process Pure-Rust Cargo workspace** (`huma-core`, `huma-storage`, `huma-adapters`, `huma-server`) embedded directly inside **Huma Desktop** (Tauri v2 + React 19):

| Challenge | How Huma v2 Solves It |
| :--- | :--- |
| **External runtimes, CLI sidecars, and brittle daemon processes** | **Zero CLI, zero `git`, zero `rclone` required.** Huma Desktop embeds the entire Rust core engine and an in-process Tokio tray sync service in one native binary — instant `<20ms` startup and zero subprocess overhead. |
| **Concurrent coding on two laptops or switching agents mid-task** | **Multi-Head Fork-First Causal DAG.** Every logical session has a globally unique `UUIDv7` ID and supports `1..N` independent `SessionHead`s (keyed by device & harness). Continue on Laptop A in Antigravity while Laptop B forks in Claude Code or Codex — zero overwrites, zero merge conflicts, and explicit **Synthesize** whenever you want to unify heads. |
| **Slow clones and multi-gigabyte binary mirror bloat** | **On-Demand Lazy Hydration + FastCDC + Zstd.** Local SQLite (WAL + FTS5 trigram & CJK search) and text turns sync automatically in milliseconds. Large native binary mirrors (`.db` / `.pb`) are chunk-deduplicated via FastCDC and hydrated **on demand** when you inspect or restore (or toggled to `eager` per remote). |
| **Cloud lock-in or single-file manifest write contention** | **Mode A (Zero-Server, Pure-Rust)** uses lock-free **Per-Writer Partitioned Append-Only WAL** over native S3, Cloudflare R2, Aliyun OSS, MinIO, WebDAV/NAS, Google Drive REST PKCE, or Local Synced Folders (plus optional `rclone://`). Scale to teams anytime with **Mode B (`huma-server`)** for PostgreSQL/SQLite MVCC, presigned S3 transfers, RBAC, and SSE live sync. |
| **Accidental secret leaks into cloud backups or enterprise audits** | **Layered Pre-Sync DLP + `HUMAENC2` Dual-Tier Encryption.** Secrets are deterministically redacted before hashing/encryption, binary mirrors are scanned before upload (`StripMirror` / `AllowWithWarning` / `BlockSession`), and every object is envelope-encrypted via **Zero-Knowledge E2EE** or **Enterprise KMS**. |
| **Upgrading from Huma v1 without losing history** | **Built-in Non-Destructive v1 → v2 Migration Wizard** imports `~/.huma/repo/` directly in pure Rust (zero `git` binary needed) into isolated `~/.huma/v2/`, plus a one-click **Export to Git Layout** escape hatch anytime. |

---

## Install Huma Desktop

Huma Desktop is a native **Tauri v2 + React 19** application for **macOS, Windows, and Linux** featuring a Menu Bar / System Tray bento popover, built-in Tokio background sync, multi-head Fork Tree UI, FTS5 instant search, DLP audit center, storage maintenance controls, and automatic in-app updates.

### One-Line Installer (macOS & Linux)

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

The installer verifies canonical `SHA256SUMS` (plus `codesign --verify --deep --strict` on macOS), clears macOS quarantine flags automatically, refreshes LaunchServices/Dock icon caches, and atomically installs `Huma.app` (Apple Silicon & Intel) or `Huma.AppImage` (Linux x64).

### Direct Downloads ([GitHub Releases](https://github.com/langchou/huma/releases/latest))

- **macOS (Apple Silicon & Intel)**: `Huma-darwin-arm64.dmg` / `Huma-darwin-x64.dmg` (auto-updater `.zip` archives also provided)
- **Windows (x64)**: `Huma-windows-x64-setup.exe` (NSIS installer with silent quit-time updates)
- **Linux (x64)**: `Huma-linux-x64.AppImage` (in-app self-updating) or `Huma-linux-x64.deb`

> **Upgrading from Huma Desktop `v0.3.4`?** Existing installs automatically detect, verify (`SHA256SUMS` + `codesign`), and apply v2 updates right inside the app via the built-in GUI auto-updater. On first launch, the **v1 → v2 Migration Wizard** offers non-destructive one-click migration of your existing `~/.huma/repo/` sessions into `~/.huma/v2/`.

> **macOS Gatekeeper & Signing Note**: Official releases support Apple Developer ID hardened-runtime signing and notarization whenever signing secrets are configured in Release CI. For ad-hoc signed community builds, use the `install-desktop.sh` one-liner above to verify `SHA256SUMS` and clear quarantine cleanly.

### What's Inside Huma Desktop

- **Menu Bar / System Tray Popover & Sub-20ms Local Loading**: Alabaster (Light) & Matte Obsidian (Dark) Editorial Bento UI backed directly by local SQLite WAL — instant session counts, Day/Week activity curves, remote quota ring, and live background sync controls.
- **Multi-Head Fork Tree, FTS5 Instant Search & Cross-Harness Restore**: Search turns and sessions instantly across English and CJK, visualize per-device / per-agent `SessionHead` lineage graphs, fork new heads, synthesize multiple heads, trigger on-demand native mirror hydration, and restore directly into native harness storage or portable `HANDOFF.md`.
- **Per-Agent Opt-In & Zero-Syscall macOS TCC Protection**: Dedicated **Agents** workspace with official brand icons and `Connected / Not connected` toggles across all 33 AI tools, protected by lexical zero-syscall macOS TCC path guards (`~/Desktop`, `~/Documents`, `~/Downloads`, `~/Library/Mobile Documents`) and a **Permissions & Privacy** center.
- **In-Process Tokio Sync Service & Resource Profiles**: Choose **Eco**, **Balanced**, or **Fast** resource profiles with idle-aware snapshots, round-robin harness pacing, live `~/.huma/v2/sync.log` inspection, and graceful flush on quit.
- **Remotes, Quota Monitoring & Explicit Maintenance**: Guided pure-Rust setup for **Cloudflare R2**, **Google Drive (native PKCE OAuth)**, **S3 / MinIO / Aliyun OSS**, **WebDAV / NAS**, **Local Synced Folder**, **Enterprise `huma-server`**, and optional **`rclone://`**, with per-remote **Hydration Mode** (`on-demand` / `eager`), **Encryption Tier** (`E2EE` / `Enterprise KMS`), and explicit **Compact WAL → Epoch** + **Garbage Collection** (with Dry-Run preview).
- **Safe Uninstall**: Open **Settings › General › Danger Zone** (or run the standalone POSIX uninstaller below) — `~/.huma/` local session data and credentials are preserved by default unless you explicitly enable data purge:
  ```bash
  curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
  ```

---

## Dual-Mode Sync (Mode A & Mode B)

Huma v2 strictly separates the **Data Plane** (immutable content-addressed `.hpack` turn/snapshot packs and FastCDC `.hchk` chunks) from the **Catalog Plane** (`SyncCatalog` trait):

### Mode A — Zero-Server Pure-Rust Object Storage

Daily sync is strictly **Append-Only** with **Per-Writer Partitioned WAL** (`v2/writers/<deviceId>/wal/<hlc>-<ulid>.hwal`) — zero locks, zero conditional-write storms, and zero silent background deletes. **Epoch Compaction** (`v2/epochs/*.hepoch`) and **Grace-Period GC** (default 7 days) run only when explicitly triggered in Huma Desktop with Dry-Run preview.

| Backend | URL Scheme | External Dependencies | Highlights |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2** | `r2://...` / `s3://...` | **None** (Pure Rust SigV4) | Native Rust S3 SigV4, 10 GB free-tier quota tracking, zero `wrangler` required |
| **Google Drive** | `gdrive://...` | **None** (Pure Rust REST + Loopback PKCE) | Built-in OAuth2 PKCE flow, resumable uploads, 15 GB quota meter |
| **Amazon S3 / MinIO / Aliyun OSS** | `s3://...` / `oss://...` | **None** (Pure Rust SigV4) | Native SigV4 & path-style/virtual-host endpoints, FastCDC deduplication |
| **WebDAV / NAS** | `webdavs://...` / `webdav://...` | **None** (Pure Rust HTTP) | Nextcloud, Jianguoyun, Synology NAS, Alist; automatic `MKCOL` & UTF-8 paths |
| **Local Synced Folder** | `file:///path/to/vault` | **None** (Pure Rust FS) | Atomic local object store synced by iCloud, Syncthing, Dropbox, or NAS mount |
| **Generic `rclone://` (Optional)** | `rclone://<remote>/<path>` | Optional `rclone` binary | Escape hatch for 70+ niche cloud storage providers |

### Mode B — Enterprise Self-Hosted `huma-server`

For engineering organizations that need team collaboration, centralized governance, and instant sync:
- **Presigned Direct Object Transfers**: `POST /v2/objects/presign` performs batch hash deduplication and issues short-lived presigned URLs directly to your enterprise S3 / R2 / MinIO / OSS bucket — heavy payloads never bottleneck the catalog server.
- **Dual Database Drivers**: **PostgreSQL** (row-level MVCC for high-concurrency enterprise scale) or **SQLite** (zero-ops single-binary deployment for small teams).
- **Real-Time SSE & Governance**: `POST /v2/sync/push`, `GET /v2/sync/pull`, `GET /v2/sync/stream` (Server-Sent Events), Org/Project RBAC, KMS KEK/DEK key management, audit logging, and crypto-shredding.

---

## Security: Layered DLP & `HUMAENC2`

1. **Pre-Sync Layered DLP (`crates/huma-core/src/dlp`)**:
   - Runs **before** computing `turnHash` or encrypting packs/chunks.
   - Deterministically redacts high-confidence secrets (cloud credentials, LLM API keys, SSH/TLS private keys, JWTs, DB connection strings, and custom rules) in Canonical Turns and text artifacts into `[REDACTED:<RULE>:<sha8>]`.
   - Performs read-only byte/UTF-8 scanning on native binary mirrors (`.db` / `.pb`) with configurable policy: **`StripMirror`** (default safe mode — strips tainted mirror while keeping redacted turns for safe reconstruction), **`AllowWithWarning`** (private E2EE vaults), or **`BlockSession`**.
2. **`HUMAENC2` Dual-Tier Envelope Encryption (`crates/huma-core/src/crypto`)**:
   - Unified authenticated envelope framing (`Zstd` + `AES-256-GCM`) with independent per-project/session 256-bit DEKs and rotatable `keyId`s (plus read-only `HUMAENC1` / `HUMACMP1` support for v1 migration).
   - **Tier 1 — Zero-Knowledge E2EE**: KEK stays exclusively on client devices (Argon2id/scrypt passphrase or X25519 multi-recipient public-key envelopes); cloud storage and `huma-server` never see plaintext; search runs locally via SQLite FTS5.
   - **Tier 2 — Enterprise KMS**: KEK managed by AWS KMS / GCP KMS / HashiCorp Vault; object storage stays strongly encrypted with instant offboarding revocation via KEK revoke + DEK rotation, while enabling controlled intranet search and compliance audits in `huma-server`.
3. **Local Secrets Isolation**: Remote credentials and keys stay strictly in `~/.huma/credentials.json` (`chmod 0600`) and are never synchronized.

---

## Supported Harnesses (33 AI Coding Agents)

`crates/huma-adapters` natively supports all **33 session-backed AI coding harnesses** (100% Magpie catalog parity) in pure Rust — with strictly read-only SQLite + WAL snapshot fallback, zero-syscall macOS TCC path guards, multi-head UUIDv5 anti-overwrite native writeback, pre-write backups, and portable `HANDOFF.md` cross-agent handoff:

| Harness Family | Harness IDs | Native Storage & Restore Highlights |
| :--- | :--- | :--- |
| **Antigravity & Gemini** | `antigravity` (Desktop + Insiders), `agy-cli`, `gemini-cli` | `.db` / `.pb` native mirror + SQLite mirror restore, cross-portable Desktop ↔ CLI, Gemini chat transcripts |
| **Claude Family** | `claude-code`, `claude-desktop`, `qoder`, `qoder-cn` | Native project JSONL read/writeback (`claude --resume`) |
| **OpenAI Codex** | `codex` | Native rollout JSONL read/writeback (`codex resume`) |
| **OpenCode & Cursor** | `opencode`, `cursor` | Read-only SQLite + legacy JSON/workspace ingestion + portable `HANDOFF.md` |
| **Kimi / Moonshot** | `kimi`, `kimi-code` | Native `context.jsonl` + `wire.jsonl` + `state.json` writeback |
| **ZCode** | `zcode` | Transactional SQLite `session` / `message` / `part` writeback |
| **Pi Tree-JSONL Family** | `pi`, `pi-desktop`, `omp`, `stepcode`, `raft`, `cindy` | Native v3 tree-structured JSONL & `pi.sqlite` writeback |
| **WorkBuddy / CodeBuddy** | `workbuddy`, `workbuddy-ai`, `codebuddy` | Native JSONL + SQLite writeback & nested project ingestion |
| **Additional Coding Agents** | `cline`, `droid`, `grok`, `dsh`, `hermes`, `devin`, `minimax-code`, `catpaw`, `amp`, `openfang`, `liveagent`, `alma`, `openmausbot`, `dim` | Declarative JSONL/SQLite ingestion + portable cross-harness `HANDOFF.md` restore |

---

## Self-Hosted `huma-server` (Mode B)

Download the precompiled single binary for your platform from [GitHub Releases](https://github.com/langchou/huma/releases/latest) (`huma-server-linux-x64`, `huma-server-linux-arm64`, `huma-server-darwin-arm64`, `huma-server-darwin-x64`), or build from source with Cargo:

```bash
# Quickstart (single-binary SQLite mode for small teams)
./huma-server \
  --bind 0.0.0.0:8787 \
  --database-url sqlite://./huma-server.db \
  --default-org acme \
  --admin-token "replace-with-strong-secret-token" \
  --s3-bucket acme-huma-sessions \
  --s3-region us-east-1

# Production PostgreSQL mode (via environment variables)
HUMA_SERVER_BIND=0.0.0.0:8787 \
HUMA_SERVER_DATABASE_URL="postgres://huma:password@db.internal:5432/huma" \
HUMA_SERVER_DEFAULT_ORG="acme" \
HUMA_SERVER_ADMIN_TOKEN="replace-with-strong-secret-token" \
HUMA_SERVER_S3_BUCKET="acme-huma-sessions" \
HUMA_SERVER_S3_ENDPOINT="https://s3.internal.example" \
HUMA_SERVER_S3_REGION="auto" \
HUMA_SERVER_S3_ACCESS_KEY_ID="..." \
HUMA_SERVER_S3_SECRET_ACCESS_KEY="..." \
  ./huma-server
```

Then open **Huma Desktop › Remotes › Enterprise `huma-server`**, enter your server URL (`https://huma.internal.example`) and Bearer token, verify connectivity, and start syncing with live SSE updates.

---

## Architecture

```mermaid
flowchart TD
    subgraph Desktop["Huma Desktop (Tauri v2 + React 19 — Single Native Binary)"]
        UI["React 19 Editorial Bento UI (Fork Tree · FTS5 Search · DLP · GC · Migration)"]
        TAURI["apps/desktop/src-tauri (In-Process IPC & Tokio Tray Sync Service)"]
        ADAPT["crates/huma-adapters (33 Pure-Rust Harnesses · TCC Safe)"]
    end

    subgraph Core["Local Engine (crates/huma-core · ~/.huma/v2/)"]
        DB["SQLite Index (WAL + FTS5 Trigram + Multi-Head DAG)"]
        CAS["Local CAS (FastCDC + Zstd · Immutable Packs & Chunks)"]
        SEC["Layered DLP -> HUMAENC2 (Zero-Knowledge E2EE / Enterprise KMS)"]
    end

    subgraph Sync["Dual-Mode Sync (crates/huma-storage)"]
        DATA["Data Plane: Pure-Rust S3 / R2 / OSS / WebDAV / GDrive / Local (+ rclone)"]
        MODEA["Mode A (Zero-Server): Per-Writer Append-Only WAL + Explicit Compact/GC"]
        MODEB["Mode B (Enterprise): crates/huma-server (Postgres/SQLite MVCC · RBAC · SSE)"]
    end

    UI <--> TAURI
    TAURI <--> ADAPT
    TAURI <--> DB
    ADAPT --> DB
    DB <--> CAS --> SEC
    SEC --> DATA
    SEC --> MODEA
    SEC --> MODEB
    MODEB -. "Presigned Direct URLs" .-> DATA
```

<details>
<summary>Cargo Workspace & Local <code>~/.huma/v2/</code> Layout</summary>

```text
huma/
├── Cargo.toml                  # Pure-Rust Cargo Workspace Root
├── docs/ARCHITECTURE_V2.md     # Full Huma v2 Architecture RFC (ADR-1 ~ ADR-12)
├── crates/
│   ├── huma-core/              # Domain model, UUIDv7, HLC, SQLite WAL+FTS5, FastCDC CAS, DLP, HUMAENC2, v1 migrator, Git exporter
│   ├── huma-storage/           # Pure-Rust object stores (S3/R2/OSS/WebDAV/GDrive/Local + rclone), Mode A WAL, Mode B client
│   ├── huma-adapters/          # 33 pure-Rust AI coding harness adapters + declarative JSONL/SQLite framework
│   └── huma-server/            # Single-binary enterprise Sync Catalog Server (Postgres / SQLite + presign + RBAC + SSE)
└── apps/desktop/               # Tauri v2 + React 19 Desktop GUI (self-contained frontend + in-process Rust host)
```

```text
~/.huma/
├── config.json                 # Device ID, remote configs, DLP & hydration policies (no secrets)
├── credentials.json            # Local-only credentials & keys (chmod 0600, never synced)
├── device-paths.json           # Local machine path <-> project fingerprint map
└── v2/
    ├── index.db                # SQLite WAL + FTS5 index & multi-head lineage graph
    ├── cas/                    # Content-addressed immutable packs (.hpack) & FastCDC chunks (.hchk)
    └── sync.log                # In-process Tokio sync service diagnostics
```

</details>

See [**`docs/ARCHITECTURE_V2.md`**](./docs/ARCHITECTURE_V2.md) for the complete Huma v2 architecture RFC (ADR-1 through ADR-12).

---

## Contributing & Development

**Prerequisites**: Rust stable (`>= 1.82`) and Bun (`>= 1.2`, used for building the React/Vite desktop frontend and running Tauri bundling scripts).

```bash
git clone https://github.com/langchou/huma.git
cd huma

# Verify all Rust crates (core, storage, adapters, server, desktop host)
bun run rust:clippy        # cargo clippy --workspace --all-targets -- -D warnings
bun run rust:test          # cargo test --workspace

# Verify & run Huma Desktop frontend / app
cd apps/desktop && bun install --frozen-lockfile && cd ..
bun run desktop:typecheck  # tsc --noEmit (apps/desktop)
bun run desktop:test       # bun test src/lib/__tests__ (apps/desktop)
bun run desktop:dev        # Launch Huma Desktop in dev mode (Tauri v2 + Vite)

# Package cross-platform Huma Desktop release installers (.dmg/.zip, .exe, .AppImage/.deb)
bun run build:desktop

# Run self-hosted enterprise huma-server locally
bun run server:run -- --help
```

Issues and pull requests are welcome!

## License

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
