<div align="center">

# `sgit`

**Git-native version control for your AI coding sessions.**

Branch, checkpoint, diff, sync, and hand off AI coding conversations across machines, cloud backends, and harnesses — without ever polluting your code repositories.

[![CI](https://github.com/langchou/sgit/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/sgit/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/release.yml)
[![npm version](https://img.shields.io/npm/v/sgit-cli.svg)](https://www.npmjs.com/package/sgit-cli)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

**English** · [简体中文](./README.zh-CN.md)

[AI Quick Start](#-ai-agent-quick-start) · [Install](#-installation) · [Storage Backends](#-bring-your-own-storage) · [CLI Usage](#-usage) · [Architecture](#-architecture) · [Roadmap](#-roadmap)

</div>

---

```bash
$ cd ~/code/my-app
$ sgit status
sgit on branch main @ f5c4ec9
Project: my-app [my-app-217375793d43] (tracked)
Live Harness Sessions (1 found, 1 unsynced):
  [new] [antigravity] Refactor Auth Pipeline 46068662 · 156 steps

$ sgit commit -m "Finalize JWT rotation design"
Ingested live sessions: 1 new, 0 updated (+41 turn(s), 2 artifact(s))
[main 1803161] Finalize JWT rotation design

$ sgit checkpoint v1-auth -m "Baseline before experimenting with passkeys"
$ sgit branch exp/passkeys v1-auth -c
$ sgit diff main exp/passkeys
Session Diff: main → exp/passkeys (3 file(s))
[~] Project my-app [my-app-217375793d43]
  [~] Session refactor-auth-pipeline — Refactor Auth Pipeline
    Turns (1):
      + #0042 [assistant] (gemini-4-neon) Switch refresh flow to WebAuthn passkeys

$ sgit sync                         # Push to Git / WebDAV / R2 / S3 / rclone
$ sgit checkout v1-auth:refactor-auth-pipeline --to claude-code
```

---

## Why `sgit`?

Modern AI-assisted development produces some of your highest-value engineering context — architectural trade-offs, debugging trails, plans, and generated artifacts — yet today it lives in fragile, machine-local silos:

| Pain Point | How `sgit` Solves It |
| :--- | :--- |
| **Switch laptops or reinstall your IDE → context gone** | Every conversation is normalized into a Git-tracked Canonical IR (`~/.sgit/repo/`) and synced automatically via `sgit daemon`. |
| **Sessions shouldn't clutter your business code repo** | Zero files written inside your project directory. `sgit` links sessions to projects automatically via **Git Root Commit + normalized Remote URL fingerprint**. |
| **Concurrent work across two laptops causes overwrite conflicts** | Each turn is stored as an individual file (`0001_<device>_<hash>.json`), and divergent pushes automatically fork to `device/<deviceId>/<branch>` — never force-overwriting another machine's work. |
| **Locked into one cloud vendor or third-party sync tool** | Built-in zero-dependency **Native Git**, **Native WebDAV** (HTTP `ETag`/`If-Match` CAS), and **Native S3 / Cloudflare R2 / MinIO** (`Bun.S3Client`), plus optional `rclone://` for 70+ cloud drives. Switch backends with one command. |
| **Want to continue an old checkpoint in another AI harness** | `sgit checkout <ref>:<session> --to <harness>` reconstructs any historical commit's turns & artifacts into a live Antigravity conversation or portable `HANDOFF.md` bundle. |

---

## 🤖 AI Agent Quick Start

Don't configure it by hand — paste this prompt directly into **Antigravity**, **Claude Code**, **Codex CLI**, **Cursor**, or **Windsurf**, and let your agent install and configure `sgit` for you:

```text
Please install and set up sgit (Git-native AI coding session version control) on my machine:
1. Install the `sgit` CLI globally using the best option for this environment:
   - With Bun: `bun install -g sgit-cli`
   - With npm: `npm install -g sgit-cli`
   - Or standalone binary (no Node/Bun needed): `curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh`
2. Verify installation with `sgit --version` (if installed via install.sh, ensure ~/.local/bin is in PATH).
3. Run `sgit init` to initialize ~/.sgit/ and detect installed AI harnesses.
4. Run `sgit status` and `sgit list --all` to show detected projects and existing sessions.
5. Ask me which storage backend I want to use (GitHub/GitLab private repo, WebDAV, Cloudflare R2 / S3 / MinIO, or rclone), then configure `sgit remote add origin ...`, test with `sgit remote verify origin`, run an initial `sgit sync`, and ask if I want background auto-sync enabled via `sgit daemon start`.
```

---

## ⚡ Installation

### Bun / npm (Recommended)

```bash
# Global install via Bun (runs bundled CLI directly, zero extra download)
bun install -g sgit-cli

# Global install via npm (uses Bun if available, or auto-fetches standalone binary on pure Node)
npm install -g sgit-cli

# Or run without installing
bunx sgit-cli status
npx sgit-cli status
```

### Standalone Binary Installer (macOS / Linux — No Node or Bun Required)

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh
```

The installer detects your OS/arch (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`), verifies SHA-256 against GitHub Releases, and installs into `~/.local/bin/sgit` (with automatic source-build fallback if a prebuilt binary isn't published yet).

<details>
<summary>Installer options & building from source</summary>

```bash
# Custom install directory or version
SGIT_INSTALL_DIR=/usr/local/bin SGIT_VERSION=v0.1.0 \
  curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh

# Build from source (requires Bun >= 1.3)
git clone https://github.com/langchou/sgit.git
cd sgit
bun install
bun run build:binary
install -m 755 dist/sgit ~/.local/bin/sgit
```

</details>

---

## ☁️ Bring Your Own Storage

Switch storage backends at any time with `sgit remote set-url origin <new-url>`. Secrets are isolated locally in `~/.sgit/credentials.json` (`0600`) and never committed to Git.

| Backend | URL Scheme | External Deps | Concurrency & Large Files |
| :--- | :--- | :--- | :--- |
| **Native Git** (GitHub / GitLab / SSH / NAS) | `git@github.com:...` / `https://...` | `git` only | Git fast-forward + device branch auto-fork |
| **Native WebDAV** (Nextcloud / Jianguoyun / Synology / Alist) | `webdavs://...` / `webdav://...` | **None** | Auto `MKCOL` + HTTP `ETag`/`If-Match` CAS + Blob Store |
| **Native S3 / Cloudflare R2 / MinIO / OSS** | `r2://...` / `s3://...` | **None** | `Bun.S3Client` SigV4 + Manifest CAS + Blob Store |
| **rclone** (Google Drive / OneDrive / Dropbox / `crypt`) | `rclone://<remote>/<path>` | `rclone` CLI | Bundle transport + Advisory lease CAS + Blob Store |

```bash
# Native WebDAV (Jianguoyun / Nextcloud / Synology NAS / Alist)
sgit remote add origin webdavs://dav.example.com/dav/sgit \
  --username alice --password app-password

# Native Cloudflare R2 (zero rclone required)
sgit remote add origin r2://my-sgit-bucket/sessions \
  --account-id <cf-account-id> --access-key <key> --secret-key <secret>

# Native S3 / MinIO / Aliyun OSS
sgit remote add origin s3://my-bucket/sgit \
  --endpoint https://minio.example.com --access-key <key> --secret-key <secret>

# Native Git (private GitHub/GitLab repo)
sgit remote add origin git@github.com:you/my-ai-sessions.git

# Optional rclone (Google Drive, OneDrive, rclone crypt, etc.)
sgit remote add origin rclone://gdrive/sgit

# Verify & hot-switch anytime
sgit remote verify origin
sgit remote set-url origin r2://my-sgit-bucket/sessions --account-id <id> --access-key <k> --secret-key <s>
```

---

## 🚀 Usage

### Daily Workflow

```bash
# 1. Initialize once per machine
sgit init

# 2. Inside any project directory, inspect live harness sessions & repo status
sgit status
sgit list                  # Current project (all harnesses aggregated)
sgit list --all            # Every project + _global sessions

# 3. Incrementally snapshot live sessions (idempotent — only new turns/artifacts are written)
sgit commit -m "Capture auth refactor discussion"
sgit commit --all          # Snapshot across all projects

# 4. Sync manually or turn on the background daemon
sgit sync                  # Ingest → Commit → Pull (FF) → Push (or auto-fork on diverge)
sgit daemon start          # Auto-watch + auto-snapshot + auto-sync every 30s
sgit daemon status
sgit daemon stop

# 5. Join from a second computer in one command
sgit clone webdavs://dav.example.com/dav/sgit --username alice --password app-password
sgit list --all
sgit checkout <session-slug>
```

### Branching, Checkpoints, Semantic Diff & Time-Travel Checkout

```bash
# Tag a named milestone (creates annotated tag checkpoint/<name>)
sgit checkpoint v1-spec -m "API contract approved"

# Fork a session branch from a checkpoint
sgit branch exp/graphql v1-spec -c

# Inspect structured semantic diff (turns, artifacts, metadata, context.md)
sgit diff main exp/graphql
sgit diff main exp/graphql --raw

# Inspect commit tree & milestones
sgit log --graph --all

# Restore any current or historical session into Antigravity or another harness
sgit checkout my-session-slug
sgit checkout v1-spec:my-session-slug --handoff-only
sgit checkout my-session-slug --to claude-code
sgit checkout my-session-slug --to codex
```

<details>
<summary>Full CLI Command Reference</summary>

| Command | Description |
| :--- | :--- |
| `sgit init` | Initialize `~/.sgit/` and detect installed local AI harnesses |
| `sgit status [--all] [--no-live]` | Show project fingerprint, pending repo changes, and live harness deltas |
| `sgit list [--all \| --project <fp>]` | List tracked and live sessions aggregated by project |
| `sgit commit [-m "..."] [--all \| --conversation <id>]` | Incrementally ingest live harness deltas and commit to `~/.sgit/repo/` |
| `sgit checkpoint [name] [-m "..."]` | Create a named milestone commit and `checkpoint/<name>` annotated tag |
| `sgit branch [name] [fromRef] [-c \| -s \| -d]` | List, create, switch, or delete session branches |
| `sgit diff [refA] [refB] [--raw] [--project]` | Semantic diff of projects, sessions, turns, artifacts, and `context.md` |
| `sgit log [--graph] [--all] [--project] [--oneline]` | Inspect commit graph, branches, and checkpoints |
| `sgit checkout <target> [--to <harness>] [--handoff-only]` | Restore a session at `HEAD` or `<ref>:<slug>`, or switch branches |
| `sgit remote [list \| add \| set-url \| remove \| verify]` | Configure and switch between Git, WebDAV, S3/R2, and rclone remotes |
| `sgit push / pull / sync` | Push, pull, or bidirectionally sync commits, tags, and large blobs |
| `sgit daemon [start \| stop \| status \| tick]` | Manage background auto-snapshot and auto-sync daemon |

All commands support `--json`, `--home <dir>` (or `SGIT_HOME`), and `--cwd <dir>`.

</details>

---

## 📐 Architecture

```mermaid
flowchart LR
    H["AI Harnesses\n(Antigravity · Claude Code · Codex · Gemini CLI)"] --> A["@sgit/adapters\nTranscript & Artifact Parsers"]
    A --> C["@sgit/core\nCanonical IR (Zod) · Project Fingerprint · Git Engine · Semantic Diff"]
    C --> R["~/.sgit/repo/\nIsolated Git Repository"]
    R --> S["@sgit/storage\nNative Git · WebDAV · S3/R2 · rclone + Blob Store"]
    D["sgit daemon\nfs.watch + Poll Loop"] -. auto-snapshot & sync .-> A
    D -.-> S
    C --> O["sgit checkout\nConversationService / agy / Portable HANDOFF.md"]
```

<details>
<summary>Repository & <code>~/.sgit/</code> Layout</summary>

```text
~/.sgit/
├── config.json                  # Device ID, default branch, remote URLs (no secrets)
├── credentials.json             # Local-only secrets (chmod 0600, never synced)
├── device-paths.json            # Local machine path ↔ project fingerprint map
├── daemon.pid / daemon.log      # Background daemon PID, telemetry, and logs
├── cache/                       # Content-addressed blob cache, bundles, checkout handoffs
└── repo/                        # Real Git repository managed by sgit
    ├── sgit.json
    └── projects/
        ├── _global/
        └── <project-fingerprint>/
            ├── project.yaml
            └── sessions/<session-slug>/
                ├── meta.yaml
                ├── turns/0001_<device>_<hash>.json
                ├── artifacts/   # Large files (>1 MiB) become .sgit-blob.json pointers
                ├── context.md
                └── merges/
```

</details>

---

## 🗺️ Roadmap

- [x] **Phase 1 — Core Git IR Engine & CLI**: Canonical IR (Zod), cross-machine Git project fingerprinting, `~/.sgit/` isolation, semantic IR diff, `init / status / commit / checkpoint / branch / log / diff`
- [x] **Phase 2 — Antigravity Adapter**: Read-only `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + artifact sync, incremental `list / commit / checkout` (`ConversationService` / `agy` / portable Handoff)
- [x] **Phase 3 — Switchable Storage Backends & Daemon**: Native Git, zero-dependency Native WebDAV (`ETag` CAS) & Native S3/R2 (`Bun.S3Client`), optional `rclone://` Bundle Transport, large-file Blob Store, and `sgit daemon`
- [ ] **Phase 4 — Dual-Layer 3-Way `sgit merge`**: Layer 1 lossless structural turn/artifact merge + Layer 2 pluggable LLM (Gemini / Anthropic / OpenAI / Ollama) semantic synthesis & conflict resolution (`--no-llm` fallback)
- [ ] **Phase 5 — Multi-Harness Parsers**: Native transcript ingestion & bidirectional checkout for Claude Code (`~/.claude/projects/`), Codex CLI (`~/.codex/sessions/`), and Gemini CLI

See [DESIGN.md](./DESIGN.md) for the full architecture specification.

---

## 🤝 Contributing & Development

```bash
git clone https://github.com/langchou/sgit.git
cd sgit
bun install
bun run typecheck    # Strict TypeScript check across all workspaces
bun test             # 27 hermetic unit & integration tests (isolated temp dirs)
bun run build:binary # Compile standalone single-file executable (dist/sgit)
bun run build:npm    # Stage publishable sgit-cli npm package (dist/npm)
```

Issues and PRs are welcome!

## 📄 License

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
