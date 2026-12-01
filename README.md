<div align="center">

# `huma`

**Git-native AI coding session version control & self-hostable session hub.**

Branch, checkpoint, diff, sync, browse, and hand off AI coding conversations across machines, harnesses, and clouds — without ever polluting your code repositories.

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

**English** · [简体中文](./README.zh-CN.md)

[Install](#-installation) · [Huma Host](#-huma-host-your-personal-session-hub) · [Connect a Second Device](#-connect-a-second-computer-in-1-command) · [BYO Storage](#%EF%B8%8F-bring-your-own-storage) · [CLI Usage](#-usage) · [Architecture](#-architecture)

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

> Want a GitHub-like **Web Portal** on top of the exact same R2 bucket (browse sessions from any phone/browser & mint per-device tokens)? Run **`huma host deploy`** anytime — zero data migration.

---

## Why `huma`?

AI-assisted coding produces high-value engineering context — architectural trade-offs, debugging trails, plans, and artifacts — yet today it is trapped in fragile, machine-local silos:

| Pain Point | How `huma` Solves It |
| :--- | :--- |
| **Hard to clone sessions on a new machine with raw disks** | **Huma Host** gives you a GitHub-like Web Portal + sync API (`Cloudflare Workers + R2` or `Docker` / `huma serve`). New computers onboard with `huma login <url> --clone` and 1-click browser approval. |
| **Too many API keys & CLI configs just to deploy a host** | `huma host deploy` opens your browser for Cloudflare OAuth (`wrangler login`), provisions the R2 bucket, deploys your Worker + Web Portal, and binds your local CLI automatically. |
| **Sessions shouldn't clutter your business code repo** | Zero files written inside your project directory. `huma` links sessions to projects automatically via **Git Root Commit + normalized Remote URL fingerprint** inside isolated `~/.huma/repo/`. |
| **Concurrent work across two laptops causes overwrites** | Every turn is an individual file (`0001_<device>_<hash>.json`), and divergent pushes auto-fork to `device/<deviceId>/<branch>` — never force-overwriting another machine's work. |
| **Locked into one hosting model or cloud vendor** | Use **Huma Host** (Cloudflare Workers / Docker / `huma serve`) OR hot-switch anytime to **Native Git**, **Native WebDAV**, **Native S3 / R2 / MinIO**, or **rclone://** (70+ clouds). |
| **Want to continue an old checkpoint in another AI harness** | `huma checkout <ref>:<session> --to <harness>` reconstructs any historical commit's turns & artifacts into a live Antigravity conversation or portable `HANDOFF.md` bundle. |

---

## ⚡ Installation

### Standalone Binary (macOS / Linux — Recommended)

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh
```

Automatically detects your OS/arch (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`), verifies SHA-256 checksums against GitHub Releases, and installs into `~/.local/bin/huma` (with automatic source-build fallback). The standalone binary also embeds the Cloudflare Worker bundle so `huma host deploy` works anywhere without cloning this repository.

<details>
<summary>Alternative: Bun / npm or build from source</summary>

```bash
# Global install via Bun or npm
bun install -g huma-git
npm install -g huma-git

# Custom installer directory or version
HUMA_INSTALL_DIR=/usr/local/bin HUMA_VERSION=v0.2.0 \
  curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# Build from source (requires Bun >= 1.3)
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run build:binary
install -m 755 dist/huma ~/.local/bin/huma
```

</details>

---

## 🌐 Huma Host (Your Personal Session Hub)

Huma Host is a single lightweight **Hono** server with a built-in **Web Portal** where you can browse Projects, Sessions, Turns, `context.md`, Artifacts, Branches, Checkpoints, manage per-device API tokens, and copy 1-click `huma checkout` / `huma login` commands.

### Option A: 1-Command Deploy to Cloudflare Workers + R2 (Browser OAuth)

No manual API tokens or dashboard clicks — `huma` opens your browser for Cloudflare OAuth, creates your R2 bucket, sets your `HUMA_ADMIN_TOKEN`, deploys the Worker, and binds your local CLI:

```bash
huma host deploy
```

<details>
<summary>Cloudflare deploy options</summary>

```bash
huma host deploy \
  --name my-huma-hub \
  --bucket my-huma-storage \
  --remote origin
```

</details>

### Option B: Self-Host with Docker (VPS / Homelab / NAS)

```bash
git clone https://github.com/langchou/huma.git
cd huma
docker compose up -d
```

Open `http://localhost:8787` (check `docker compose logs huma-host` for the auto-generated `HUMA_ADMIN_TOKEN`, or pass your own via `.env`).

### Option C: Local Single-Process Server

```bash
huma serve --host 0.0.0.0 --port 8787 --open
```

---

## 💻 Connect a Second Computer in 1 Command

On any new laptop or workstation:

```bash
# 1. Install huma
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 2. Authenticate via 1-click browser approval & pull all sessions
huma login https://huma-host.you.workers.dev --clone

# 3. Inspect, resume, and enable automatic background sync
huma list --all
huma checkout <session-slug>
huma daemon start
```

> **Headless / SSH machines?** Mint a revocable device token in the Huma Hub Web Portal (`+ Connect Device` or `Tokens`) and run:
> ```bash
> huma login https://huma-host.you.workers.dev --token huma_tok_... --clone
> ```

---

## ☁️ Bring Your Own Storage

Prefer direct cloud storage without running a host server? Huma keeps all zero-dependency BYO backends — hot-switch anytime with `huma remote set-url origin <url>`. Secrets stay isolated in `~/.huma/credentials.json` (`0600`).

| Backend | URL Scheme | External Deps | Concurrency & Large Files |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2 (Browser OAuth, Zero Server)** | `cf-r2://huma-storage` | `wrangler` (auto via `huma mount cloudflare`) | **1-click browser login**, zero keys, zero server, auto-clone on new laptops |
| **Huma Host** (Cloudflare Workers / Docker / `huma serve`) | `https://...` / `huma://...` | **None** | Web Portal + Device OAuth + HTTP `ETag` CAS + Blob Store |
| **Native Git** (GitHub / GitLab / SSH / NAS) | `git@github.com:...` / `https://...git` | `git` only | Git fast-forward + device branch auto-fork |
| **Native WebDAV** (Nextcloud / Jianguoyun / Synology / Alist) | `webdavs://...` / `webdav://...` | **None** | Auto `MKCOL` + HTTP `ETag`/`If-Match` CAS + Blob Store |
| **Native S3 / Cloudflare R2 / MinIO / OSS** | `r2://...` / `s3://...` | **None** | `Bun.S3Client` SigV4 + Manifest CAS + Blob Store |
| **Optional `rclone://`** (Google Drive / OneDrive / `crypt`) | `rclone://<remote>/<path>` | `rclone` CLI | Bundle transport + Advisory lease CAS + Blob Store |

```bash
# Native WebDAV (Jianguoyun / Nextcloud / Synology NAS / Alist)
huma remote add origin webdavs://dav.example.com/dav/huma \
  --username alice --password app-password

# Native Cloudflare R2 / S3 / MinIO
huma remote add origin r2://my-huma-bucket/sessions \
  --account-id <cf-account-id> --access-key <key> --secret-key <secret>

# Native Git (private GitHub/GitLab repo)
huma remote add origin git@github.com:you/my-ai-sessions.git

# Verify & hot-switch anytime
huma remote verify origin
```

---

## 🤖 AI Agent Quick Start

Paste this prompt into **Antigravity**, **Claude Code**, **Codex CLI**, or **Cursor** to let your coding agent set everything up for you:

```text
Please install and set up huma (Git-native AI coding session version control & hub) on my machine:
1. Install `huma` using: `curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh`
2. Verify installation with `huma --version` (add ~/.local/bin to PATH if needed).
3. Run `huma init` to initialize ~/.huma/ and detect installed AI harnesses.
4. Run `huma status` and `huma list --all` to show detected projects and existing sessions.
5. Ask me if I want to deploy a personal Huma Host to Cloudflare Workers + R2 (`huma host deploy`), connect to an existing Huma Host (`huma login <url> --clone`), or attach a BYO backend (WebDAV / R2 / S3 / Git), then help me run an initial `huma sync` and `huma daemon start`.
```

---

## 🚀 Usage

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

# Sync manually or turn on the background daemon
huma sync                  # Ingest → Commit → Pull (FF) → Push (auto-fork on diverge)
huma daemon start          # Auto-watch + auto-snapshot + auto-sync every 30s
huma daemon status
huma daemon stop
```

### Branching, Checkpoints, Semantic Diff & Time-Travel Checkout

```bash
# Tag a named milestone (creates annotated tag checkpoint/<name>)
huma checkpoint v1-spec -m "API contract approved"

# Fork a session branch from a checkpoint
huma branch exp/graphql v1-spec -c

# Inspect structured semantic diff (turns, artifacts, metadata, context.md)
huma diff main exp/graphql
huma diff main exp/graphql --raw

# Inspect commit tree & milestones
huma log --graph --all

# Restore any current or historical session with full scrollable history
huma checkout my-session-slug --to claude-code   # Native ~/.claude/projects/ JSONL writeback (`claude --resume`)
huma checkout my-session-slug --to codex         # Native ~/.codex/sessions/ rollout writeback (`codex resume`)
huma checkout my-session-slug --mode native      # Experimental Antigravity native `.pb` + SQLite mirror restore
huma checkout v1-spec:my-session-slug --handoff-only
```

<details>
<summary>Full CLI Command Reference</summary>

| Command | Description |
| :--- | :--- |
| `huma mount cloudflare [--bucket <name>]` | **Zero-server** browser Cloudflare OAuth mount (`cf-r2://`) + auto-pull existing sessions |
| `huma host deploy` | Optional: 1-command Cloudflare Workers + R2 Web Portal deployment with browser OAuth |
| `huma serve` | Start local / self-hosted Huma Host server + Web Portal |
| `huma login <hostUrl> [--clone] [--token <tok>]` | Authenticate with Huma Host (1-click browser approval or device token) |
| `huma logout [remote]` | Clear stored credentials for a remote |
| `huma clone [url]` | Initialize `~/.huma/` and pull sessions from a Huma Host or storage URL |
| `huma init` | Initialize `~/.huma/` and detect installed local AI harnesses |
| `huma status [--all] [--no-live]` | Show project fingerprint, pending repo changes, and live harness deltas |
| `huma list [--all \| --project <fp>]` | List tracked and live sessions aggregated by project |
| `huma commit [-m "..."] [--all \| --conversation <id>]` | Incrementally ingest live harness deltas and commit to `~/.huma/repo/` |
| `huma checkpoint [name] [-m "..."]` | Create a named milestone commit and `checkpoint/<name>` annotated tag |
| `huma branch [name] [fromRef] [-c \| -s \| -d]` | List, create, switch, or delete session branches |
| `huma diff [refA] [refB] [--raw] [--project]` | Semantic diff of projects, sessions, turns, artifacts, and `context.md` |
| `huma log [--graph] [--all] [--project] [--oneline]` | Inspect commit graph, branches, and checkpoints |
| `huma setup antigravity` | Install the built-in Antigravity Skill (`~/.gemini/config/skills/huma/`) for 1-sentence sidebar restore |
| `huma checkout <target> [--to <harness>] [--exec]` | Restore a session into Antigravity sidebar / terminal (`--exec`) or switch branches |
| `huma remote [list \| add \| set-url \| remove \| verify]` | Configure and switch between Huma Host, Git, WebDAV, S3/R2, and rclone |
| `huma push / pull / sync` | Push, pull, or bidirectionally sync commits, tags, blobs, and portal index |
| `huma daemon [start \| stop \| status \| tick]` | Manage background auto-snapshot and auto-sync daemon |

All commands support `--json`, `--home <dir>` (or `HUMA_HOME`), and `--cwd <dir>`.

</details>

---

## 📐 Architecture

```mermaid
flowchart LR
    H["AI Harnesses\n(Antigravity · Claude Code · Codex · Gemini CLI)"] --> A["@huma/adapters\nTranscript & Artifact Parsers"]
    A --> C["@huma/core\nCanonical IR (Zod) · Project Fingerprint · Git Engine · Semantic Diff"]
    C --> R["~/.huma/repo/\nIsolated Git Repository"]
    R --> S["@huma/storage\nHuma HTTP · Native Git · WebDAV · S3/R2 · rclone"]
    S --> HUB["@huma/server (Hono)\nCloudflare Workers + R2  OR  Docker / huma serve"]
    HUB --> WEB["Huma Hub Web Portal\nBrowse Sessions · Device Approval · Copy Checkout"]
    D["huma daemon\nfs.watch + Poll Loop"] -. auto-snapshot & sync .-> A
    D -.-> S
    C --> O["huma checkout\nConversationService / agy / Portable HANDOFF.md"]
```

<details>
<summary>Repository & <code>~/.huma/</code> Layout</summary>

```text
~/.huma/
├── config.json                  # Device ID, default branch, remote URLs (no secrets)
├── credentials.json             # Local-only secrets & device tokens (chmod 0600, never synced)
├── device-paths.json            # Local machine path ↔ project fingerprint map
├── daemon.pid / daemon.log      # Background daemon PID, telemetry, and logs
├── server-data/                 # Default storage directory for local `huma serve`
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

---

## 🗺️ Roadmap

- [x] **Phase 1 — Core Git IR Engine & CLI**: Canonical IR (Zod), cross-machine Git project fingerprinting, `~/.huma/` isolation, semantic IR diff, `init / status / commit / checkpoint / branch / log / diff`
- [x] **Phase 2 — Antigravity Adapter**: Read-only `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + artifact sync, incremental `list / commit / checkout` (`ConversationService` / `agy` / portable Handoff)
- [x] **Phase 3 — Switchable Storage Backends & Daemon**: Native Git, zero-dependency Native WebDAV (`ETag` CAS) & Native S3/R2 (`Bun.S3Client`), optional `rclone://` Bundle Transport, large-file Blob Store, and `huma daemon`
- [x] **Phase 3.5 — Huma Host & Browser-First Onboarding**: Dual-runtime Hono server (`Cloudflare Workers + R2` & `Docker` / `huma serve`), built-in Web Portal, `huma host deploy` (browser Cloudflare OAuth), and `huma login --clone` (browser 1-click device approval)
- [ ] **Phase 4 — Dual-Layer 3-Way `huma merge`**: Layer 1 lossless structural turn/artifact merge + Layer 2 pluggable LLM (Gemini / Anthropic / OpenAI / Ollama) semantic synthesis & conflict resolution (`--no-llm` fallback)
- [x] **Phase 5 — Multi-Harness Native Sync & Writeback**: Bidirectional transcript ingestion & native scrollable-history writeback for **Claude Code** (`~/.claude/projects/`), **Codex CLI** (`~/.codex/sessions/`), plus experimental **Antigravity** native `.pb` + SQLite mirror (`--mode native`) and `huma setup antigravity` Skill

See [DESIGN.md](./DESIGN.md) for the full architecture specification.

---

## 🤝 Contributing & Development

```bash
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run typecheck    # Strict TypeScript check across all workspaces
bun test             # Full hermetic unit & integration test suite
bun run build:binary # Compile standalone single-file executable (dist/huma)
bun run build:npm    # Stage publishable huma-git npm package (dist/npm)
```

Issues and PRs are welcome!

## 📄 License

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
