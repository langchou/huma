# Huma Repository Agent Guidelines

## Architecture Overview
- `crates/huma-core`: Pure-Rust SQLite+FTS5 session vault, FastCDC chunking, HUMAENC2 E2EE, DLP policy, and Per-Writer WAL state machine.
- `crates/huma-storage`: Personal Mode A object-store sync engine (`r2`/`cf-r2`, `gdrive`, `s3`, `oss`, `webdav`, `local`, `rclone`) with batched `.hpak` packfile hydration.
- `crates/huma-adapters`: Multi-harness AI coding session readers/restorers (including Antigravity native binary mirror `project_id` remapping and proto reconciler).
- `apps/desktop`: Tauri v2 desktop backend (`src-tauri/`) + React 19 Liquid Glass UI (`src/`, menubar popover + main window).
- `apps/desktop/e2e/` & `scripts/run-e2e.ts`: Zero-dependency Headless Chrome CDP + Rust Backend E2E verification suite.

## Mandatory Post-Feature E2E Quality Gate

After implementing **any** new feature, UI adjustment, sync/mirror change, or bug fix, you **MUST** execute the E2E suite before finishing or committing:

```bash
# Full Functional + Performance E2E (UI Headless Chrome + Rust Backend)
bun run e2e

# Fast targeted loops while iterating
bun run e2e:ui          # Stage 1: Headless Chrome Functional + Performance E2E
bun run e2e:ui --skip-build
bun run e2e:rust        # Stage 2: Targeted Rust Backend E2E
```

### What `bun run e2e` Enforces
1. **Functional E2E (Dark & Light themes, `400×520`, `1200×820`, `880×820`)**:
   - Menubar Popover Liquid Glass fusion, `AgentSelect` filtering, heatmap mode switching, edge-cell tooltip viewport containment.
   - OverviewView 3-in-1 hero glass sheet, 24-bar histogram, heatmap, and `管理上游` navigation.
   - AgentsView per-agent `自动镜像` toggle, Antigravity restart hint, Claude Code cross-agent scope, and `立即镜像` -> `已镜像 N` badge transition.
   - SessionsView 850-row multi-device list: device filters (`scrollTop === 0`), FTS5 search + snippets, detail tabs (`.head-tree-panel` & `.dlp-banner-card` non-collapse), and duplicate `(projectFingerprint, slug)` selection disambiguation.
   - HistoryView DAG graph, commit inspector updates, and opaque hollow merge dots.
   - RemotesView: strictly 7 personal Mode A providers, zero enterprise/Mode B leftovers, inline `.remote-edit-drawer`, zero `.remote-entry-head` pill/button overlaps at `880px`.
   - SettingsView General & Daemon Log tabs and Light <-> Dark theme switching.
2. **Performance & Scroll Regression Gates (Hard Budgets)**:
   - Boot to interactive `< 3000ms`; every view switch (including 850-row Sessions) `< 500ms`.
   - 850-row free-spin wheel stress: `scrollHeightDelta === 0`, `postWheelRunawayEvents === 0`, `blankFrames === 0` (`minVisibleRows >= 4`), `maxDomItems <= 48`, `detailMutationsDuringScroll === 0`, `rowBackdropFilterCount === 0`, rAF p95 `< 32ms`.
   - Zero console errors, zero uncaught page errors, zero horizontal overflow, zero clipped pills, zero remote device pill descender clipping.
3. **Rust Backend E2E**:
   - Mode A batch `.hpak` hydration & batch pull, Antigravity native mirror `project_id` remapping + proto reconciler + LS-exit watcher + daemon `Auto` tick capture/backfill, echo-loop prevention, user-edit overwrite protection, and legacy config compatibility.

### Fix-First Rule
If `bun run e2e` reports **any** functional regression, visual/layout defect, or performance budget breach, **fix the root cause in the application code** and re-run `bun run e2e` until 100% green. Never weaken assertions or loosen performance budgets to silence a real regression.

## Execution & Hygiene Rules
- **Headless Only**: E2E browser runs must strictly use `--headless=new` — never launch visible macOS GUI windows during automated checks, and always ensure Chrome + static server terminate cleanly on exit.
- **Standard Pre-Commit Checks**:
  - Frontend: `cd apps/desktop && bun run test && bun run typecheck && bun run build`
  - Rust: `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
  - E2E: `bun run e2e`
- **Never commit `.wrangler/`** or temporary local artifacts.
