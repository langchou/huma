# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

Individual software developers and engineers working across multiple computers (such as a work MacBook and a home Mac Studio) who use multiple AI coding agents in parallel — including Claude Code, Antigravity, Antigravity CLI, Codex, Kimi Code, WorkBuddy, and peer harnesses — and need to back up, search, and seamlessly resume coding conversations across machines.

## Product Purpose

Huma is a local-first, encrypted AI coding session vault. It captures coding conversations from installed AI agents into a pure-Rust SQLite + FTS5 local vault, syncs them across the user's own storage backends, and restores or mirrors sessions back into native agent runtimes so developers can pick up where they left off on any machine. Success means zero-anxiety continuous backup, sub-second retrieval across hundreds of multi-device sessions, and effortless cross-device continuation without leaking secrets.

## Positioning

- **Zero-server personal ownership (Mode A only):** Syncs directly to the user's own object storage (`r2`/`cf-r2`, `gdrive`, `s3`, `oss`, `webdav`, `local`, `rclone`) with batched `.hpak` packfile hydration — no centralized Huma cloud account, no hosted SaaS lock-in, and no Mode B enterprise server dependency.
- **Privacy and security by construction:** Client-side `HUMAENC2` end-to-end encryption, automatic pre-upload DLP secret redaction, atomic `0600` local credential storage, and explicit user consent before scanning local agent directories.
- **Multi-harness native fidelity:** Supports cross-agent lineage (Fork Tree), FastCDC chunked deduplication, Per-Writer WAL conflict-free merging, and native binary mirroring (including Antigravity `project_id` remapping and proto reconciliation).

## Operating Context

- **Primary surfaces:** Tauri v2 desktop application (`apps/desktop`) targeting macOS, Windows, and Linux, paired with a compact macOS menubar Popover (`400×520`) for glanceable sync status and quick activity checks.
- **Daily workflows:** Background daemon auto-syncing silently while coding; occasional deep dives into the desktop app to resume a recent cross-device session, search 850+ historical transcripts via FTS5, inspect DLP redactions, toggle per-agent auto-mirroring, or configure personal cloud storage remotes.
- **Language:** Bilingual UI supporting Simplified Chinese (`zh-CN`) and English (`en`) with strict key parity (`apps/desktop/src/lib/i18n.ts`).

## Capabilities and Constraints

- **Architecture:** Pure-Rust core (`crates/huma-core`, `crates/huma-storage`, `crates/huma-adapters`) with React 19 + TypeScript Tauri v2 frontend (`apps/desktop`).
- **Strictly personal Mode A remotes:** Exactly 7 supported personal providers (`Cloudflare R2`, `Google Drive`, `S3`, `Alibaba OSS`, `WebDAV`, `Local`, `Rclone`). Enterprise/Mode B concepts are explicitly excluded.
- **Hard performance & E2E gates (`AGENTS.md`):**
  - Boot to interactive `< 3000ms`; view switches `< 500ms`.
  - 850-row virtualized session scrolling must sustain 60fps (`scrollHeightDelta === 0`, `postWheelRunawayEvents === 0`, `blankFrames === 0`, `maxDomItems <= 48`, `detailMutationsDuringScroll === 0`, `rowBackdropFilterCount === 0`, rAF p95 `< 32ms`).
  - Zero console/page errors, zero horizontal overflow, zero pill/descender clipping, zero overlaps at `880px` and `1200px`.
- **Platform nuances:** Native Antigravity session mirroring requires restarting Antigravity for newly mirrored sessions to appear; first-run directory scanning must remain consent-gated.
- **Undecided product facts:** Team/multi-user collaboration and formal accessibility certification level remain out of scope for now.

## Brand Commitments

- **Name & Mark:** Huma, represented by the Huma bird mark (`HumaBirdMark`).
- **Voice:** Clear, direct, developer-respectful, and trustworthy — communicate concrete user outcomes (backup safety, device provenance, secret protection) rather than exposing unnecessary internal plumbing jargon.
- **Visual Direction:** Currently transitioning to a user-directed Spotify Desktop-inspired visual and interaction language (documented separately from this product record).

## Evidence on Hand

- **Live desktop codebase & mock harness:** `apps/desktop/src/` and `apps/desktop/e2e/tauri-mock-harness.ts` (850 multi-device sessions, 10 connected agents, 2 Mode A remotes, realistic FTS5/DLP/Fork Tree fixtures).
- **Agent brand icon assets:** `apps/desktop/src/assets/agent-icons/` (with `ATTRIBUTION.md`).
- **Automated verification suite:** `apps/desktop/e2e/desktop-e2e.ts` and `scripts/run-e2e.ts` (`bun run e2e`).
- **Absences (do not fabricate):** No customer testimonials, press quotes, commercial pricing tiers, or published third-party benchmarks exist.

## Product Principles

1. **Content over plumbing:** Put the user's AI coding sessions and quick continuation front and center; keep Git/WAL/storage mechanics in the background unless explicitly inspected.
2. **Privacy without anxiety:** Be transparent about what is read, encrypted, and redacted; never perform destructive credential wipes, remote removals, or local overwrites without explicit confirmation.
3. **Zero-friction multi-device continuity:** Switching machines or AI coding harnesses should feel instantaneous, predictable, and clear about which device owns which work.
4. **Native-grade speed at scale:** Every view, search, and scroll interaction must feel instant and rock-solid even with 850+ sessions and 10+ connected agents.
