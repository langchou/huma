import { existsSync, readFileSync } from "node:fs";
import { createHumaPaths, type HumaLocale, LocaleSchema } from "@huma/core";

export type { HumaLocale };

export const SUPPORTED_LOCALES = ["en", "zh-CN"] as const;
export const DEFAULT_LOCALE: HumaLocale = "en";

export type LocaleSource = "flag" | "env" | "config" | "system" | "default";

export interface ResolveLocaleOptions {
  flag?: string | null;
  configLang?: HumaLocale | string | null;
  env?: Record<string, string | undefined>;
  intlLocale?: string | null;
}

export interface ResolvedLocale {
  locale: HumaLocale;
  source: LocaleSource;
}

export type TranslationParams = Record<string, string | number>;

const enMessages = {
  // Common labels & errors
  "common.errorPrefix": "error:",
  "common.warning": "Warning:",
  "common.none": "(none)",
  "common.ok": "OK:",
  "common.failed": "FAILED:",
  "common.on": "on",
  "common.off": "off",
  "common.nextSteps": "Next steps:",
  "common.invalidOptionValue": 'Invalid {{option}} value: "{{value}}"',
  "common.unsupportedLanguage":
    'Unsupported language "{{value}}". Supported languages: en, zh-CN.',

  // CLI program description & global options
  "cli.description": "Git-Native Zero-Server Multi-Harness AI Coding Session Version Control",
  "cli.opt.home": "Override ~/.huma home directory (or set HUMA_HOME)",
  "cli.opt.harnessHome": "Override user home for harness discovery (or set HUMA_HARNESS_HOME)",
  "cli.opt.cwd": "Run as if invoked inside the given project directory",
  "cli.opt.lang": "CLI display language (en|zh-CN, overrides HUMA_LANG and config)",
  "cli.opt.json": "Output machine-readable JSON",

  // Command descriptions
  "cmd.init.desc": "Initialize ~/.huma/ session repository and scan installed harnesses",
  "cmd.mount.desc":
    "Mount Cloudflare R2 directly via browser OAuth (zero server, zero manual API keys)",
  "cmd.logout.desc": "Remove stored credentials and encryption passphrase for a storage remote",
  "cmd.clone.desc":
    "Initialize ~/.huma/ on a new machine and pull existing sessions from a storage remote",
  "cmd.status.desc":
    "Show current project fingerprint, branch, pending changes, and live harness deltas",
  "cmd.list.desc": "List sessions aggregated across tracked repo and live harnesses",
  "cmd.commit.desc": "Ingest live harness deltas and commit session snapshots to ~/.huma/repo/",
  "cmd.setup.desc": "Install local AI harness integrations (e.g. Antigravity sidebar restore skill)",
  "cmd.setup.antigravity.desc":
    "Install the huma Skill into ~/.gemini/config/skills/huma/ so Antigravity can pull and restore sessions straight into your sidebar",
  "cmd.checkout.desc": "Restore a session into a target harness (or switch session branches)",
  "cmd.checkpoint.desc": "Create a named milestone commit and annotated tag",
  "cmd.branch.desc": "List, create, switch, or delete session branches",
  "cmd.merge.desc":
    "Merge another branch, remote ref, commit, or checkpoint with automatic structural conflict resolution",
  "cmd.log.desc": "Inspect session commit history, branches, and checkpoints",
  "cmd.diff.desc": "Show semantic diff of sessions, turns, artifacts, and context",
  "cmd.remote.desc":
    "Manage switchable storage backends (Cloudflare R2, Google Drive, Native Git, WebDAV, S3/R2, or rclone://)",
  "cmd.remote.list.desc": "List configured storage remotes",
  "cmd.remote.add.desc":
    "Add a new storage remote (credentials stored securely in ~/.huma/credentials.json)",
  "cmd.remote.setUrl.desc":
    "Switch an existing remote to another Cloudflare R2, Google Drive, Git, WebDAV, S3/R2, or rclone backend",
  "cmd.remote.remove.desc": "Remove a configured storage remote",
  "cmd.remote.verify.desc": "Verify connectivity to the configured storage remote",
  "cmd.remote.mountGdrive.desc":
    "Mount Google Drive with 1-click browser sign-in (rclone OAuth or native PKCE OAuth 2.0)",
  "cmd.remote.quota.desc": "Inspect remote storage usage, free-tier headroom, and quota policy",
  "cmd.remote.quota.show.desc": "Show current storage usage, free-tier headroom, and active quota policy",
  "cmd.remote.quota.set.desc": "Configure per-remote storage quota caps and rotation policy",
  "cmd.remote.rotate.desc": "Safely compact bundles, prune orphan blobs, and reclaim remote storage space",
  "cmd.push.desc": "Push session commits, tags, and large blobs to the configured storage backend",
  "cmd.pull.desc": "Pull session commits, tags, and blobs from the configured storage backend",
  "cmd.sync.desc": "Ingest live harness deltas, commit, pull, and push bidirectionally",
  "cmd.daemon.desc": "Manage the background auto-snapshot and auto-sync daemon",
  "cmd.daemon.start.desc": "Start the background huma daemon",
  "cmd.daemon.stop.desc": "Stop the running background huma daemon",
  "cmd.daemon.status.desc": "Show background huma daemon status, PID, and recent sync stats",
  "cmd.daemon.pause.desc": "Pause background auto-snapshot and auto-upload without stopping the daemon",
  "cmd.daemon.resume.desc": "Resume background auto-snapshot and auto-upload",
  "cmd.daemon.syncNow.desc":
    "Trigger an immediate local snapshot and remote upload (bypasses idle wait)",
  "cmd.daemon.tick.desc":
    "Execute a single auto-snapshot and sync cycle immediately (useful for hooks/cron)",
  "cmd.daemon.autostart.desc": "Manage macOS Login Autostart LaunchAgent for the background daemon",
  "cmd.daemon.autostart.install.desc":
    "Install macOS LaunchAgent plist to start huma daemon automatically at login",
  "cmd.daemon.autostart.uninstall.desc": "Unload and remove huma daemon macOS LaunchAgent plist",
  "cmd.daemon.autostart.status.desc": "Show macOS Login Autostart LaunchAgent installation status",
  "cmd.session.desc": "Create and inspect Canonical IR sessions directly",
  "cmd.session.new.desc": "Create a new Canonical IR session for the current project",
  "cmd.session.turn.desc": "Append a turn to a session",
  "cmd.session.artifact.desc":
    "Attach a file to a session (large files automatically become blob pointers)",
  "cmd.session.show.desc": "Show detailed session metadata, turns, and artifacts",
  "cmd.lang.desc": "Show or persist the CLI display language (en|zh-CN|auto)",
  "cmd.config.desc": "View and update persistent ~/.huma/config.json settings",
  "cmd.config.profile.desc": "Show or set background daemon resource profile (eco|balanced|fast)",
  "cmd.update.desc":
    "Check for and install the latest huma release with release notes and SHA-256 verification",
  "cmd.uninstall.desc":
    "Uninstall Huma CLI, Desktop app, autostart entries, and caches (preserves ~/.huma/ unless --purge is passed)",

  // Update command & self-update messages
  "update.checking": "Checking for updates...",
  "update.checkingVersion": "Checking release {{version}}...",
  "update.available": "Update available: v{{current}} → v{{latest}}",
  "update.upToDate": "Already up to date (v{{current}}).",
  "update.alreadyUpToDateDetail": "Already up to date: huma v{{current}} (latest: v{{latest}})",
  "update.reinstalling": "Reinstalling v{{version}} (--force)...",
  "update.whatsNew": "What's New",
  "update.whatsNewHeader": "What's New in {{tag}}:",
  "update.releaseUrl": "Release: {{url}}",
  "update.publishedAt": "Published: {{date}}",
  "update.noReleaseNotes": "(No release notes provided for this release.)",
  "update.installMethodLabel": "Install method:",
  "update.binaryLabel": "Binary:",
  "update.assetLabel": "Asset:",
  "update.checksumLabel": "Checksum:",
  "update.checksumVerifiedShort": "verified (sha256: {{hash}})",
  "update.releaseLabel": "Release:",
  "update.commandLabel": "Command:",
  "update.downloading": "Downloading {{asset}}...",
  "update.downloadingChecksums": "Downloading checksums.txt...",
  "update.verifyingChecksum": "Verifying SHA-256 checksum...",
  "update.checksumVerified": "SHA-256 checksum verified ({{sha256}}).",
  "update.installing": "Installing v{{version}} to {{path}}...",
  "update.dryRunReady":
    "Dry run complete: v{{version}} downloaded and verified (binary not replaced).",
  "update.dryRunDetail":
    "Dry run: ready to update huma v{{current}} -> v{{latest}} (no files modified)",
  "update.success": "Updated huma: v{{from}} → v{{to}}",
  "update.updatedSuccess": "Updated huma: v{{current}} -> v{{latest}}",
  "update.packageManagerUpdated": "Updated huma via {{method}}: v{{current}} -> v{{latest}}",
  "update.manualSourceNotice": "huma is running from source. To update, run:",
  "update.checkHint": 'Run "huma update" to upgrade.',
  "update.runToUpgrade": 'Run "huma update" to install {{tag}}.',
  "update.runWithForce": 'Run "huma update --force" to reinstall.',
  "update.installMethod.npm": "Installed via npm. Upgrade with: {{command}}",
  "update.installMethod.bun": "Installed via Bun. Upgrade with: {{command}}",
  "update.installMethod.source": "Running from source checkout. Update with: {{command}}",
  "update.runningPackageManager": "Running: {{command}}",
  "update.error.fetchFailed": "Failed to fetch release info from GitHub: {{reason}}",
  "update.error.networkHint":
    "Hint: Check your network connection or set HTTPS_PROXY (e.g. HTTPS_PROXY=http://127.0.0.1:7890 huma update).",
  "update.error.noAsset": "No prebuilt binary found for {{platform}}-{{arch}} in release {{tag}}.",
  "update.error.downloadFailed": "Failed to download {{asset}}: {{reason}}",
  "update.error.emptyDownload": "Downloaded binary {{asset}} is empty.",
  "update.error.checksumMismatch":
    "SHA-256 checksum mismatch for {{asset}} (expected {{expected}}, got {{actual}}). Aborting update.",
  "update.error.checksumMissingEntry": "checksums.txt does not contain an entry for {{asset}}.",
  "update.error.notWritable":
    "Cannot write to {{path}} (permission denied). Re-run with appropriate permissions or reinstall to a user-writable directory.",
  "update.error.packageManagerFailed":
    "Package manager upgrade failed (exit code {{code}}): {{reason}}",

  // Update reminder banner
  "update.banner.available": "Update available: v{{current}} -> v{{latest}}",
  "update.banner.whatsNew": "What's new:",
  "update.banner.action": 'Run "huma update" to upgrade',
  "update.banner.silence": "set HUMA_NO_UPDATE_CHECK=1 to silence",
  "update.banner.upgradeHint":
    'Run "huma update" to upgrade (set HUMA_NO_UPDATE_CHECK=1 to silence)',

  // Harnesses
  "harness.detected": "detected",
  "harness.notFound": "not found",
  "harness.notDetected": "not detected",

  // Status output
  "status.onBranch": "on branch",
  "status.detachedHead": "(detached HEAD)",
  "status.unborn": "(unborn)",
  "status.homeDevice": "  Home: {{home}}  Device: {{device}}",
  "status.projectLabel": "Project:",
  "status.tracked": "tracked",
  "status.notYetTracked": "not yet tracked",
  "status.remoteLine": "  Remote: {{url}}",
  "status.codeLine": "  Code:   {{ref}}",
  "status.sessionsSummary":
    "  Sessions: {{current}} in current project ({{total}} total across {{projects}} projects)",
  "status.clean": "Working tree clean — no uncommitted session changes.",
  "status.uncommittedSingle": "Uncommitted changes ({{count}} file):",
  "status.uncommittedPlural": "Uncommitted changes ({{count}} files):",
  "status.bucket.turns": "{{count}} turn(s)",
  "status.bucket.artifacts": "{{count}} artifact(s)",
  "status.bucket.context": "{{count}} context",
  "status.bucket.meta": "{{count}} meta",
  "status.bucket.other": "{{count}} other",
  "status.moreFiles": "    … and {{count}} more files",
  "status.otherProjectsPending":
    "  (No pending changes in current project; {{count}} other project(s) have changes. Run with --all to inspect.)",
  "status.liveHeading": "Live Harness Sessions",
  "status.liveCounts": "({{total}} found, {{unsynced}} unsynced)",
  "status.badge.synced": "[synced]",
  "status.badge.modified": "[modified]",
  "status.badge.new": "[new]",
  "status.stepsInline": " · {{count}} steps",
  "status.moreLiveSessions": "  … and {{count}} more live sessions",
  "status.harnessesHeading": "Harnesses:",

  // Branches output
  "branch.empty": "No branches yet.",
  "branch.deleted": "Deleted branch",
  "branch.switched": "Switched to branch",
  "branch.created": "Created branch",
  "branch.createdAndSwitched": "Created and switched to branch",

  // List / sessions output
  "list.empty": "No sessions recorded or discovered yet.",
  "list.badge.liveUpdates": "[live +updates]",
  "list.badge.synced": "[synced]",
  "list.badge.untracked": "[untracked]",
  "list.sessionStats": "{{turns}} turn(s), {{artifacts}} artifact(s) · {{device}} · {{updatedAt}}",
  "list.untrackedHeading": "Untracked Live Harness Sessions:",
  "list.stepsCount": "{{count}} step(s)",
  "list.transcript": "transcript",

  // Checkout output
  "checkout.sessionsVisible": "  {{count}} session(s) visible on this branch",
  "checkout.restoredSidebar": "Restored into Antigravity sidebar",
  "checkout.restoredNative": "Restored native {{harness}} session",
  "checkout.preparedHandoff": "Prepared session handoff",
  "checkout.ref": "  Ref:      ",
  "checkout.project": "  Project:  ",
  "checkout.target": "  Target:   ",
  "checkout.modeLabel": "(mode: {{mode}})",
  "checkout.turnsArtifacts": "  Turns:    {{turns}} · Artifacts: {{artifacts}}",
  "checkout.convId": "  Conv ID:  ",
  "checkout.native": "  Native:   ",
  "checkout.backup": "  Backup:   ",
  "checkout.handoff": "  Handoff:  ",
  "checkout.missingBlobs": "{{count}} blob artifact(s) not cached locally",
  "checkout.antigravityNativeRestart":
    "Important: Fully quit and reopen Antigravity if it is running so the sidebar reloads this conversation.",
  "checkout.antigravityExternalNote":
    "Note: External terminals cannot directly add items to the Antigravity sidebar.",
  "checkout.antigravityTipNative":
    "  • Native mirror (scrollable history, experimental): `huma checkout {{slug}} --mode native`",
  "checkout.antigravityTipSidebar":
    "  • Sidebar API restore: run `huma setup antigravity` once, then ask Antigravity to run `huma checkout {{slug}}`.",
  "checkout.antigravityTipExec":
    "  • Or resume directly in this terminal with `huma checkout {{slug}} --exec`.",
  "checkout.continueInTerminal": "Continue in terminal:",

  // Remotes output
  "remotes.empty":
    "No remotes configured. Run `huma mount cloudflare`, `huma remote mount-gdrive`, or `huma remote add origin cf-r2://... | gdrive://... | webdavs://... | r2://... | git@...`",
  "remotes.encrypted": " (encrypted)",
  "remotes.authSaved": " (auth saved)",
  "remotes.added": "Added remote",
  "remotes.credentialsSavedFull": " (credentials saved to credentials.json)",
  "remotes.updated": "Updated remote",
  "remotes.credentialsSaved": " (credentials saved)",
  "remotes.removed": "Removed remote",

  // Quota & Rotate output
  "quota.header": "Remote Quota: {{remote}} [{{kind}}] -> {{url}}",
  "quota.unsupported": "Storage quota estimation is not supported for this remote: {{reason}}",
  "quota.used": "  Used:         {{used}} (manifest gen {{gen}})",
  "quota.freeTierR2": "  R2 Free Tier: {{bar}} {{percent}}% ({{used}} / {{limit}}, safe cap {{safeCap}})",
  "quota.freeTierR2Ops": "                Class A: {{classA}}/mo · Class B: {{classB}}/mo",
  "quota.freeTierGdrive":
    "  Google Drive: {{bar}} {{percent}}% ({{used}} / {{limit}}, safe cap {{safeCap}})",
  "quota.capUsage": "  Quota Cap:    {{bar}} {{percent}}% ({{used}} / {{limit}})",
  "quota.capUnlimited": "  Quota Cap:    unlimited",
  "quota.overCap": "  Status:       EXCEEDED CAP",
  "quota.overWarning": "  Status:       WARNING (>= {{warnPercent}}%)",
  "quota.breakdownHeading": "Breakdown:",
  "quota.bundles":
    "  Bundles:      {{total}} ({{count}} total · active {{active}} · superseded {{superseded}} / {{supersededCount}})",
  "quota.blobs":
    "  Blobs:        {{total}} ({{count}} total · referenced {{referenced}} · orphan {{orphan}} / {{orphanCount}})",
  "quota.manifest": "  Manifest:     {{size}} ({{refs}} active ref(s))",
  "quota.reclaimable": "  Reclaimable:  {{size}} (safe rotation, zero active data loss)",
  "quota.unfetchedWarning":
    '  Note:         {{count}} remote ref(s) not fetched locally ({{refs}}) — blob orphan check kept conservative. Run "huma pull {{remote}}" first.',
  "quota.policyHeading": "Policy:",
  "quota.policySummary":
    "  Preset: {{preset}} · Cap: {{cap}} · Warn: {{warnPercent}}% · On exceed: {{onExceed}}",
  "quota.rotateSummary":
    "  Rotate: compact={{compact}}, keep={{keep}}, prune-orphans={{pruneOrphans}}, evict-oldest={{evictOldest}}, target={{targetPercent}}%{{maxAge}}",
  "quota.maxAgeSuffix": ", max-age={{days}}d",
  "quota.setSaved": "Updated quota policy for remote {{remote}}",
  "quota.conflictOptions": "Conflicting options: {{detail}}",

  "rotate.unsupported": "Storage rotation is not supported for this remote: {{reason}}",
  "rotate.dryRunHeader": "Dry run — Remote Storage Rotation: {{remote}} (no remote changes made)",
  "rotate.appliedHeader": "Rotated remote storage: {{remote}}",
  "rotate.usageDelta": "  Usage:        {{before}} -> {{after}} (freed {{freed}})",
  "rotate.bundlesStage": "  Bundles:      removed {{count}}, freed {{freed}}{{compacted}}",
  "rotate.compactedSuffix": " (compacted -> {{key}})",
  "rotate.orphansStage": "  Orphan Blobs: removed {{count}}, freed {{freed}}",
  "rotate.evictedStage": "  Evicted Blobs: removed {{count}}, freed {{freed}} (FIFO oldest-first)",
  "rotate.skippedUnfetched": "  Preserved {{count}} unfetched remote ref(s): {{refs}}",
  "rotate.nothingToReclaim": "  Nothing to reclaim — remote storage is already compact.",
  "sync.autoRotated":
    "  Auto-rotated: {{before}} -> {{after}} (freed {{freed}}, bundles -{{bundles}}, orphans -{{orphans}}, evicted -{{evicted}})",

  // Sync / Push / Pull output
  "sync.verb.push": "Push",
  "sync.verb.pull": "Pull",
  "sync.status.diverged": "Diverged",
  "sync.status.updated": "Updated",
  "sync.status.upToDate": "Up to date",
  "sync.deviceBranch": "  Device branch: ",
  "sync.autoMerged": "  Auto-merged: ",
  "sync.extra.encrypted": "encrypted",
  "sync.extra.conflictsResolved": "conflicts auto-resolved: {{count}}",
  "sync.extra.blobsUp": "blobs up: {{count}}",
  "sync.extra.blobsCached": "blobs cached: {{count}}",
  "sync.extra.blobsDown": "blobs down: {{count}}",
  "sync.extra.transfer": "transfer: {{raw}} -> {{wire}}",
  "sync.extra.manifestGen": "manifest gen: {{gen}}",
  "sync.divergedHint":
    'Heads diverged — local work is safely backed up on "{{branch}}". Run "huma merge" to reconcile.',
  "sync.committed": "Committed",

  // Merge output
  "merge.upToDate": "Already up to date with {{ref}} ({{sha}}).",
  "merge.skippedDirty":
    'Skipped merge: working tree has uncommitted changes. Run "huma commit" first.',
  "merge.fastForwarded": "Fast-forwarded {{branch}} to {{ref}} ({{sha}})",
  "merge.merged": "Merged {{ref}} into {{branch}} ({{sha}})",
  "merge.dryRun": "Dry run — ready to merge {{ref}} into {{branch}} (no repository changes made)",
  "merge.commits": "  Commits:   {{ours}} + {{theirs}}",
  "merge.base": "  Base:      {{sha}}",
  "merge.conflictsResolved": "  Conflicts: {{count}} auto-resolved",
  "merge.sessionsUpdated": "  Sessions:  {{count}} updated ({{sessions}})",
  "merge.sessionsUpdatedNone": "  Sessions:  0 updated",
  "merge.recordsWritten": "  Records:   {{count}} MergeRecord(s) written",

  // Daemon output
  "daemon.running": "RUNNING",
  "daemon.stopped": "STOPPED",
  "daemon.paused": "PAUSED",
  "daemon.pid": "  PID:       ",
  "daemon.phase": "  Phase:     {{phase}}",
  "daemon.phase.idle": "idle",
  "daemon.phase.watching": "watching",
  "daemon.phase.snapshotting": "snapshotting",
  "daemon.phase.uploading": "uploading",
  "daemon.phase.paused": "paused",
  "daemon.phase.error": "error",
  "daemon.interval": "  Interval:  {{seconds}}s",
  "daemon.idleThreshold": "  Idle sync: {{seconds}}s",
  "daemon.idleImmediate": "  Idle sync: immediate (0s)",
  "daemon.pendingUpload": "  Pending:   {{commits}} local commit(s) waiting for idle upload",
  "daemon.sessionsTracked": "  Sessions:  {{count}} tracked",
  "daemon.remote": "  Remote:    {{remote}} (auto-push: {{autoPush}})",
  "daemon.stats":
    "  Stats:     {{ticks}} tick(s), {{commits}} auto-commit(s), {{syncs}} remote sync(s)",
  "daemon.lastTick": "  Last tick: {{time}}",
  "daemon.lastUpload": "  Last sync: {{time}}",
  "daemon.lastError": "Last error:",
  "daemon.logFile": "  Log file:  ",
  "daemon.stoppedOk": "Stopped huma daemon",
  "daemon.stoppedPid": "(PID {{pid}})",
  "daemon.notRunning": "huma daemon is not running.",
  "daemon.pausedOk": "Paused huma daemon auto-sync.",
  "daemon.resumedOk": "Resumed huma daemon auto-sync.",
  "daemon.syncNowQueued": "Triggered immediate sync on running daemon (PID {{pid}}).",
  "daemon.syncNowCompleted": "Immediate sync completed via daemon (PID {{pid}}).",
  "daemon.syncNowDirect": "Daemon not running — completed direct sync cycle.",
  "daemon.tickCompleted": "Daemon tick completed",
  "daemon.tickIngested":
    "  Ingested: {{created}} new, {{updated}} updated (+{{turns}} turn(s), {{artifacts}} artifact(s))",
  "daemon.tickCommitLabel": "  Commit:   ",
  "daemon.tickNoChanges": "no changes",
  "daemon.tickSync": "  Sync:     remote={{remote}} pulled={{pulled}} pushed={{pushed}}{{forked}}",
  "daemon.tickForked": " forked={{branch}}",

  // Autostart output
  "autostart.installed": "Installed macOS Login Autostart LaunchAgent",
  "autostart.dryRun": "Dry run — LaunchAgent plist generated (not written)",
  "autostart.uninstalled": "Removed macOS Login Autostart LaunchAgent",
  "autostart.noneInstalled": "No huma LaunchAgent was installed.",
  "autostart.statusHeading": "macOS Login Autostart",
  "autostart.unsupported": "Not supported on {{platform}} (macOS LaunchAgents only).",
  "autostart.daemonLabel": "  Daemon:   ",
  "autostart.stateInstalled": "installed",
  "autostart.stateNotInstalled": "not installed",
  "autostart.stateLoaded": "loaded",
  "autostart.stateNotLoaded": "not loaded",

  // Log output
  "log.empty": "No commits found.",
  "log.commit": "commit {{sha}}",
  "log.author": "Author: {{author}}",
  "log.device": "device: {{device}}",
  "log.date": "Date:   {{date}}",
  "log.sessions": "    Sessions: {{sessions}}",
  "log.projects": "    Projects: {{projects}}",

  // Diff output
  "diff.noRawDiff": "No differences.",
  "diff.noChanges": "No session differences between {{refA}} and {{refB}}.",
  "diff.heading": "Session Diff:",
  "diff.filesCount": "({{count}} file(s))",
  "diff.mergeBase": "Merge base: {{sha}}",
  "diff.project": "Project {{name}}",
  "diff.session": "Session {{slug}}",
  "diff.meta": "meta",
  "diff.turns": "Turns ({{count}}):",
  "diff.artifacts": "Artifacts ({{count}}):",
  "diff.context": "Context:",
  "diff.contextUpdated": "context.md updated",
  "diff.merges": "Merges ({{count}}):",
  "diff.otherFiles": "Other Repository Files:",

  // Init output
  "init.alreadyInitialized": "huma already initialized",
  "init.initialized": "Initialized huma session repository",
  "init.at": "at",
  "init.repo": "  Repo:      {{path}}",
  "init.deviceId": "  Device ID: ",
  "init.branch": "  Branch:    ",
  "init.head": "  HEAD:      ",
  "init.scannedHarnesses": "Scanned Harnesses:",

  // Mount & Clone & Logout output
  "mount.unsupportedProvider":
    'Unsupported browser-mount provider "{{provider}}". Currently supported: cloudflare (alias: r2). For WebDAV/S3/Git, use `huma remote add origin <url>`.',
  "mount.success": "Mounted Cloudflare R2 via browser OAuth!",
  "mount.remote": "  Remote:    ",
  "mount.bucket": "  Bucket:    ",
  "mount.bucketNewlyCreated": " (newly created)",
  "mount.bucketExisting": " (existing)",
  "mount.deviceId": "  Device ID: ",
  "mount.pull": "  Pull:      ",
  "mount.pullSynced": "Synced",
  "mount.pullReady": "Ready",
  "mount.sessions": "  Sessions:  {{projects}} project(s), {{sessions}} session(s){{blobs}}",
  "mount.blobsFetched": ", {{count}} blob(s) fetched",
  "mount.next.list": "  huma list --all                  # Inspect synced sessions",
  "mount.next.checkout": "  huma checkout <session-slug>     # Resume any session locally",
  "mount.next.daemon": "  huma daemon start                # Enable automatic background sync",
  "mount.next.sync": "  huma sync                        # Push local sessions to Cloudflare R2",
  "mount.next.otherDeviceEncrypted":
    "  # On any other computer, run: `huma mount cloudflare --passphrase <secret>`",
  "mount.next.otherDevice": "  # On any other computer, simply run: `huma mount cloudflare`",
  "mount.cf.checkingAuth": "Checking Cloudflare authentication…",
  "mount.cf.openingBrowser":
    "Opening your browser to authorize Cloudflare via OAuth (`wrangler login`)…",
  "mount.cf.loginFailed":
    "Cloudflare browser authorization (`wrangler login`) was cancelled or failed.",
  "mount.cf.ensuringBucket": 'Ensuring Cloudflare R2 bucket "{{bucket}}" exists…',
  "mount.cf.usingExistingBucket": 'Using existing R2 bucket "{{bucket}}".',
  "mount.cf.r2NotEnabled":
    "Cloudflare R2 is not activated on your account yet.\nOpen {{url}} (free tier includes 10 GB/month) to enable R2 with one click, then re-run.",
  "mount.cf.createBucketFailed": 'Failed to create R2 bucket "{{bucket}}":\n{{details}}',
  "mount.cf.createdBucket": 'Created R2 bucket "{{bucket}}".',
  "mount.gdrive.checkingAuth": "Checking saved Google Drive credentials...",
  "mount.gdrive.openingBrowser":
    "Opening your browser to sign in with Google Drive via OAuth 2.0 PKCE...",
  "mount.gdrive.rcloneCheckingAuth": "Checking existing rclone Google Drive authorization...",
  "mount.gdrive.rcloneOpeningBrowser":
    "Opening your browser to sign in with Google Drive (zero-config rclone OAuth)...",
  "mount.gdrive.rcloneAuthFailed": "Google Drive browser sign-in via rclone failed: {{detail}}",
  "mount.gdrive.rcloneVerified": "Mounted Google Drive ({{folder}}) via 1-click browser sign-in",
  "mount.gdrive.manualUrlHint": "If the browser does not open automatically, visit: {{url}}",
  "mount.gdrive.openUrlPrompt": "Open this URL in your browser to authorize Google Drive:",
  "mount.gdrive.exchangingCode": "Exchanging Google OAuth authorization code for tokens...",
  "mount.gdrive.verifyingAccess": "Verifying Google Drive folder access...",
  "mount.gdrive.missingClientId":
    'Google Drive 1-click sign-in requires rclone ("brew install rclone") or a custom OAuth Client ID (--client-id / Advanced OAuth).',
  "mount.gdrive.stateMismatch":
    "OAuth state verification failed (possible CSRF or stale callback). Please try signing in again.",
  "mount.gdrive.oauthDenied": "Google OAuth sign-in was cancelled or denied: {{detail}}",
  "mount.gdrive.missingCode": "Google OAuth callback did not include an authorization code.",
  "mount.gdrive.timeout": "Timed out waiting for Google OAuth callback after {{seconds}}s.",
  "mount.gdrive.success": "Mounted Google Drive remote via OAuth 2.0",
  "mount.gdrive.folder": "  Folder:    ",
  "mount.gdrive.account": "  Account:   ",
  "mount.gdrive.quotaPreset": "  Quota:     {{preset}} (cap {{cap}})",
  "mount.gdrive.next.sync": "  huma sync                        # Sync local sessions with Google Drive",
  "config.profile.current": "Resource profile: {{profile}} (poll {{pollSeconds}}s, {{harnessesPerPoll}} harness/tick, concurrency {{concurrency}})",
  "config.profile.saved": "Saved background resource profile: {{profile}}",
  "uninstall.dryRunHeader": "Uninstall preview (--dry-run) — no files were modified:",
  "uninstall.completedHeader": "Huma uninstall completed",
  "uninstall.cancelled": "Uninstall cancelled. No files were removed.",
  "uninstall.requireYes":
    "Non-interactive uninstall requires --yes (or pass --dry-run to preview what would be removed).",
  "uninstall.confirmPrompt": "Proceed with uninstalling Huma ({{count}} existing item(s))? [y/N] ",
  "uninstall.confirmPurgeWarn":
    "WARNING: --purge will permanently delete {{path}} (local session history and credentials).",
  "uninstall.dataPreserved":
    "Local session repository & credentials preserved at {{path}} (pass --purge to remove).",
  "uninstall.dataPurged": "Removed local session repository & credentials at {{path}}.",
  "uninstall.nothingFound": "No installed Huma files were found to remove.",
  "uninstall.errorsHeader": "Some items could not be removed:",

  "logout.cleared": "Cleared saved credentials",
  "logout.forRemote": "for remote",
  "logout.none": 'No saved credentials found for remote "{{remote}}".',

  "clone.success": "Cloned huma sessions",
  "clone.into": "into",
  "clone.remote": "  Remote:    ",
  "clone.deviceId": "  Device ID: ",
  "clone.pull": "  Pull:      ",
  "clone.done": "Done",
  "clone.synced": "  Synced:    {{projects}} project(s), {{sessions}} session(s){{blobs}}",
  "clone.next.checkout": "  huma checkout <session-slug>     # Resume any session on this machine",

  // Commit & Checkpoint output
  "commit.ingested":
    "Ingested live sessions: {{created}} new, {{updated}} updated (+{{turns}} turn(s), {{artifacts}} artifact(s))",
  "commit.filesCommitted": "{{count}} file(s) committed",
  "commit.nothingToCommit":
    "Nothing to commit (working tree and live harness sessions up to date).",

  "checkpoint.created": "Checkpoint created:",
  "checkpoint.commit": "  Commit:  ",
  "checkpoint.on": "on",
  "checkpoint.message": "  Message: {{message}}",

  // Setup output
  "setup.antigravity.installed": "Installed huma Antigravity Skill",
  "setup.antigravity.at": "at",
  "setup.antigravity.trySaying": "Now inside Antigravity you can simply say:",
  "setup.antigravity.example1": '"Pull and restore my latest huma session into the sidebar"',
  "setup.antigravity.example2": '"Run huma checkout <slug>"',
  "setup.antigravity.removed": "Removed huma Antigravity Skill",
  "setup.antigravity.notInstalled": "huma Antigravity Skill is not installed at {{path}}.",

  // Session commands output
  "session.created": "Created session",
  "session.appendedTurn": "Appended turn",
  "session.blobPointer": "blob pointer",
  "session.inline": "inline",
  "session.attachedArtifact": "Attached artifact",
  "session.notFound": 'Session "{{slug}}" not found in project "{{project}}".',
  "session.show.meta": "  Project: {{project}} · Harness: {{harness}} · Device: {{device}}",
  "session.show.counts": "  Turns: {{turns}} · Artifacts: {{artifacts}} · Merges: {{merges}}",
  "session.show.turnsHeading": "Turns:",
  "session.show.artifactsHeading": "Artifacts:",

  // Lang / config command output
  "lang.current": "Current language: {{locale}} (source: {{source}})",
  "lang.savedConfig": "  Saved in config: {{value}}",
  "lang.savedConfigAuto": "auto-detect",
  "lang.supported": "  Supported:       {{locales}}",
  "lang.setSuccess": "Saved CLI display language: {{locale}}",
  "lang.resetSuccess": "Cleared saved language preference; using auto-detect ({{locale}}).",
  "lang.source.flag": "--lang flag",
  "lang.source.env": "HUMA_LANG",
  "lang.source.config": "config.json",
  "lang.source.system": "system locale",
  "lang.source.default": "default",
} as const;

export type MessageKey = keyof typeof enMessages;

const zhCNMessages: Record<MessageKey, string> = {
  // Common labels & errors
  "common.errorPrefix": "错误：",
  "common.warning": "警告：",
  "common.none": "（无）",
  "common.ok": "正常：",
  "common.failed": "失败：",
  "common.on": "开启",
  "common.off": "关闭",
  "common.nextSteps": "下一步：",
  "common.invalidOptionValue": '无效的 {{option}} 参数值："{{value}}"',
  "common.unsupportedLanguage": '不支持的语言 "{{value}}"。支持的语言：en、zh-CN。',

  // CLI program description & global options
  "cli.description": "面向多端 AI Coding Session 的 Git 原生、零服务端版本控制工具",
  "cli.opt.home": "覆盖 ~/.huma 主目录（或设置 HUMA_HOME）",
  "cli.opt.harnessHome": "覆盖用于发现 AI Harness 的用户主目录（或设置 HUMA_HARNESS_HOME）",
  "cli.opt.cwd": "指定项目工作目录运行",
  "cli.opt.lang": "CLI 显示语言（en|zh-CN，优先级高于 HUMA_LANG 与配置）",
  "cli.opt.json": "输出机器可读的 JSON",

  // Command descriptions
  "cmd.init.desc": "初始化 ~/.huma/ 会话仓库并扫描已安装的 AI Harness",
  "cmd.mount.desc": "通过浏览器 OAuth 一键挂载 Cloudflare R2（零服务端、无需手动配置密钥）",
  "cmd.logout.desc": "清除指定远端已保存的凭据与加密口令",
  "cmd.clone.desc": "在新设备上初始化 ~/.huma/ 并从远端拉取已有会话",
  "cmd.status.desc": "查看当前项目指纹、分支、未提交变更及实时 Harness 增量",
  "cmd.list.desc": "列出仓库已追踪及本地 Harness 实时会话",
  "cmd.commit.desc": "采集实时 Harness 增量并提交会话快照至 ~/.huma/repo/",
  "cmd.setup.desc": "安装本地 AI Harness 集成（如 Antigravity 侧边栏还原 Skill）",
  "cmd.setup.antigravity.desc":
    "安装 huma Skill 至 ~/.gemini/config/skills/huma/，让 Antigravity 直接拉取并还原会话到侧边栏",
  "cmd.checkout.desc": "将会话还原至目标 Harness（或切换会话分支）",
  "cmd.checkpoint.desc": "创建命名里程碑提交与附注标签",
  "cmd.branch.desc": "列出、创建、切换或删除会话分支",
  "cmd.merge.desc": "合并其他分支、远端引用、提交或里程碑（自动进行结构化冲突解决）",
  "cmd.log.desc": "查看会话提交历史、分支与里程碑",
  "cmd.diff.desc": "查看会话、轮次、产物与上下文的语义对比",
  "cmd.remote.desc":
    "管理可热切换的存储后端（Cloudflare R2、Google Drive、原生 Git、WebDAV、S3/R2 或 rclone://）",
  "cmd.remote.list.desc": "列出已配置的存储远端",
  "cmd.remote.add.desc": "添加新的存储远端（凭据安全保存于 ~/.huma/credentials.json）",
  "cmd.remote.setUrl.desc":
    "将已有远端切换至其他 Cloudflare R2、Google Drive、Git、WebDAV、S3/R2 或 rclone 后端",
  "cmd.remote.remove.desc": "移除已配置的存储远端",
  "cmd.remote.verify.desc": "验证存储远端的连通性",
  "cmd.remote.mountGdrive.desc":
    "通过一键浏览器登录挂载 Google Drive（支持免配置 rclone OAuth 与原生 PKCE OAuth 2.0）",
  "cmd.remote.quota.desc": "查看远端存储用量、免费额度余量与配额策略",
  "cmd.remote.quota.show.desc": "查看当前远端存储用量、免费额度余量与生效配额策略",
  "cmd.remote.quota.set.desc": "配置指定远端的容量上限与自动轮换策略",
  "cmd.remote.rotate.desc": "安全压缩打包历史、清理孤立文件块并回收远端存储空间",
  "cmd.push.desc": "推送会话提交、标签及大文件产物至远端存储",
  "cmd.pull.desc": "从远端存储拉取会话提交、标签及大文件产物",
  "cmd.sync.desc": "采集实时 Harness 增量、提交并与远端双向同步",
  "cmd.daemon.desc": "管理后台自动快照与自动同步守护进程",
  "cmd.daemon.start.desc": "启动 huma 后台守护进程",
  "cmd.daemon.stop.desc": "停止运行中的 huma 后台守护进程",
  "cmd.daemon.status.desc": "查看后台守护进程状态、PID 及近期同步统计",
  "cmd.daemon.pause.desc": "暂停后台自动快照与自动上传（不终止守护进程）",
  "cmd.daemon.resume.desc": "恢复后台自动快照与自动上传",
  "cmd.daemon.syncNow.desc": "立即触发一次本地快照并上传至远端（跳过空闲等待）",
  "cmd.daemon.tick.desc": "立即执行一次自动快照与同步（适用于 hooks/cron）",
  "cmd.daemon.autostart.desc": "管理后台守护进程的 macOS 开机自启动 LaunchAgent",
  "cmd.daemon.autostart.install.desc": "安装 macOS LaunchAgent plist 以在登录时自动启动 huma 后台守护进程",
  "cmd.daemon.autostart.uninstall.desc": "卸载并移除 huma 后台守护进程的 macOS LaunchAgent plist",
  "cmd.daemon.autostart.status.desc": "查看 macOS 开机自启动 LaunchAgent 安装状态",
  "cmd.session.desc": "直接创建与查看规范 IR 会话",
  "cmd.session.new.desc": "为当前项目创建新的规范 IR 会话",
  "cmd.session.turn.desc": "向会话追加一轮对话",
  "cmd.session.artifact.desc": "向会话附加文件产物（大文件将自动转为 Blob 指针）",
  "cmd.session.show.desc": "查看会话详细元数据、对话轮次与产物",
  "cmd.lang.desc": "查看或保存 CLI 显示语言（en|zh-CN|auto）",
  "cmd.config.desc": "查看和修改 ~/.huma/config.json 持久化配置",
  "cmd.config.profile.desc": "查看或设置后台守护进程资源占用模式（eco|balanced|fast）",
  "cmd.update.desc": "检查并安装最新 huma 版本（展示更新内容并校验 SHA-256）",
  "cmd.uninstall.desc":
    "卸载 Huma CLI、桌面端应用、自启动项与缓存（默认保留 ~/.huma/，传入 --purge 可一并清除）",

  // Update command & self-update messages
  "update.checking": "正在检查更新...",
  "update.checkingVersion": "正在检查版本 {{version}}...",
  "update.available": "发现新版本：v{{current}} → v{{latest}}",
  "update.upToDate": "当前已是最新版本 (v{{current}})。",
  "update.alreadyUpToDateDetail": "已是最新版本：huma v{{current}}（最新：v{{latest}}）",
  "update.reinstalling": "正在重新安装 v{{version}}（--force）...",
  "update.whatsNew": "更新内容",
  "update.whatsNewHeader": "{{tag}} 更新内容：",
  "update.releaseUrl": "发布页面：{{url}}",
  "update.publishedAt": "发布时间：{{date}}",
  "update.noReleaseNotes": "（此版本未提供更新说明。）",
  "update.installMethodLabel": "安装方式：",
  "update.binaryLabel": "可执行文件：",
  "update.assetLabel": "下载文件：",
  "update.checksumLabel": "SHA-256：",
  "update.checksumVerifiedShort": "校验通过 ({{hash}})",
  "update.releaseLabel": "发布页面：",
  "update.commandLabel": "执行命令：",
  "update.downloading": "正在下载 {{asset}}...",
  "update.downloadingChecksums": "正在下载 checksums.txt...",
  "update.verifyingChecksum": "正在校验 SHA-256 校验和...",
  "update.checksumVerified": "SHA-256 校验通过（{{sha256}}）。",
  "update.installing": "正在将 v{{version}} 安装至 {{path}}...",
  "update.dryRunReady": "演练完成：v{{version}} 已下载并校验通过（未替换本地二进制文件）。",
  "update.dryRunDetail": "演练模式：已验证可更新 huma v{{current}} -> v{{latest}}（未修改任何文件）",
  "update.success": "huma 已更新：v{{from}} → v{{to}}",
  "update.updatedSuccess": "已更新 huma：v{{current}} -> v{{latest}}",
  "update.packageManagerUpdated": "已通过 {{method}} 更新 huma：v{{current}} -> v{{latest}}",
  "update.manualSourceNotice": "当前从源码运行 huma，请执行以下命令更新：",
  "update.checkHint": '运行 "huma update" 即可更新。',
  "update.runToUpgrade": '运行 "huma update" 以安装 {{tag}}。',
  "update.runWithForce": '如需重新安装，请运行 "huma update --force"。',
  "update.installMethod.npm": "检测到通过 npm 安装，请运行更新命令：{{command}}",
  "update.installMethod.bun": "检测到通过 Bun 安装，请运行更新命令：{{command}}",
  "update.installMethod.source": "当前正从源码运行，请使用以下命令更新：{{command}}",
  "update.runningPackageManager": "正在执行：{{command}}",
  "update.error.fetchFailed": "无法从 GitHub 获取版本信息：{{reason}}",
  "update.error.networkHint":
    "提示：请检查网络连接，或设置 HTTPS_PROXY 代理后重试（例如：HTTPS_PROXY=http://127.0.0.1:7890 huma update）。",
  "update.error.noAsset": "版本 {{tag}} 中未找到适用于 {{platform}}-{{arch}} 的预编译二进制文件。",
  "update.error.downloadFailed": "下载 {{asset}} 失败：{{reason}}",
  "update.error.emptyDownload": "下载的二进制文件 {{asset}} 为空。",
  "update.error.checksumMismatch":
    "{{asset}} 的 SHA-256 校验和不匹配（期望 {{expected}}，实际 {{actual}}），已中止更新。",
  "update.error.checksumMissingEntry": "checksums.txt 中未包含 {{asset}} 的校验记录。",
  "update.error.notWritable":
    "无法写入 {{path}}（权限不足）。请使用具备写权限的身份重试，或重新安装至用户可写目录。",
  "update.error.packageManagerFailed": "包管理器更新失败（退出码 {{code}}）：{{reason}}",

  // Update reminder banner
  "update.banner.available": "发现新版本：v{{current}} -> v{{latest}}",
  "update.banner.whatsNew": "更新内容：",
  "update.banner.action": '运行 "huma update" 更新',
  "update.banner.silence": "设置 HUMA_NO_UPDATE_CHECK=1 可关闭提醒",
  "update.banner.upgradeHint":
    '运行 "huma update" 更新（设置 HUMA_NO_UPDATE_CHECK=1 可关闭提醒）',

  // Harnesses
  "harness.detected": "已检测到",
  "harness.notFound": "未发现",
  "harness.notDetected": "未检测到",

  // Status output
  "status.onBranch": "当前分支",
  "status.detachedHead": "（分离头指针 HEAD）",
  "status.unborn": "（尚未提交）",
  "status.homeDevice": "  主目录：{{home}}  设备：{{device}}",
  "status.projectLabel": "项目：",
  "status.tracked": "已追踪",
  "status.notYetTracked": "尚未追踪",
  "status.remoteLine": "  代码远端：{{url}}",
  "status.codeLine": "  代码版本：{{ref}}",
  "status.sessionsSummary":
    "  会话统计：当前项目 {{current}} 个（共 {{projects}} 个项目，总计 {{total}} 个会话）",
  "status.clean": "工作区干净 — 没有未提交的会话变更。",
  "status.uncommittedSingle": "未提交的变更（{{count}} 个文件）：",
  "status.uncommittedPlural": "未提交的变更（{{count}} 个文件）：",
  "status.bucket.turns": "{{count}} 轮对话",
  "status.bucket.artifacts": "{{count}} 个产物",
  "status.bucket.context": "{{count}} 份上下文",
  "status.bucket.meta": "{{count}} 份元数据",
  "status.bucket.other": "{{count}} 个其他文件",
  "status.moreFiles": "    … 还有 {{count}} 个文件",
  "status.otherProjectsPending":
    "  （当前项目无待提交变更；另有 {{count}} 个项目存在变更，使用 --all 查看。）",
  "status.liveHeading": "实时 Harness 会话",
  "status.liveCounts": "（发现 {{total}} 个，{{unsynced}} 个未同步）",
  "status.badge.synced": "[已同步]",
  "status.badge.modified": "[有更新]",
  "status.badge.new": "[新会话]",
  "status.stepsInline": " · {{count}} 步",
  "status.moreLiveSessions": "  … 还有 {{count}} 个实时会话",
  "status.harnessesHeading": "AI Harness 状态：",

  // Branches output
  "branch.empty": "暂无分支。",
  "branch.deleted": "已删除分支",
  "branch.switched": "已切换至分支",
  "branch.created": "已创建分支",
  "branch.createdAndSwitched": "已创建并切换至分支",

  // List / sessions output
  "list.empty": "暂未记录或发现任何会话。",
  "list.badge.liveUpdates": "[实时有更新]",
  "list.badge.synced": "[已同步]",
  "list.badge.untracked": "[未追踪]",
  "list.sessionStats": "{{turns}} 轮对话，{{artifacts}} 个产物 · {{device}} · {{updatedAt}}",
  "list.untrackedHeading": "未追踪的实时 Harness 会话：",
  "list.stepsCount": "{{count}} 步",
  "list.transcript": "对话记录",

  // Checkout output
  "checkout.sessionsVisible": "  该分支下共有 {{count}} 个可见会话",
  "checkout.restoredSidebar": "已还原至 Antigravity 侧边栏",
  "checkout.restoredNative": "已还原原生 {{harness}} 会话",
  "checkout.preparedHandoff": "已生成便携会话交接包",
  "checkout.ref": "  引用：    ",
  "checkout.project": "  项目：    ",
  "checkout.target": "  目标：    ",
  "checkout.modeLabel": "（模式：{{mode}}）",
  "checkout.turnsArtifacts": "  轮次：    {{turns}} · 产物：{{artifacts}}",
  "checkout.convId": "  会话 ID： ",
  "checkout.native": "  原生文件：",
  "checkout.backup": "  备份文件：",
  "checkout.handoff": "  交接文件：",
  "checkout.missingBlobs": "{{count}} 个 Blob 产物尚未缓存在本地",
  "checkout.antigravityNativeRestart":
    "重要提示：如 Antigravity 正在运行，请先完全退出再重新打开，以让侧边栏重新加载该会话。",
  "checkout.antigravityExternalNote":
    "提示：外部终端无法直接向 Antigravity 侧边栏添加会话条目。",
  "checkout.antigravityTipNative":
    "  • 原生镜像还原（可滚动查看历史，实验性）：`huma checkout {{slug}} --mode native`",
  "checkout.antigravityTipSidebar":
    "  • 侧边栏 API 还原：先运行一次 `huma setup antigravity`，随后在 Antigravity 内执行 `huma checkout {{slug}}`。",
  "checkout.antigravityTipExec":
    "  • 或在当前终端直接续聊：`huma checkout {{slug}} --exec`。",
  "checkout.continueInTerminal": "在终端继续会话：",

  // Remotes output
  "remotes.empty":
    "尚未配置任何存储远端。请运行 `huma mount cloudflare`、`huma remote mount-gdrive` 或 `huma remote add origin cf-r2://... | gdrive://... | webdavs://... | r2://... | git@...`",
  "remotes.encrypted": " (已加密)",
  "remotes.authSaved": " (已保存凭据)",
  "remotes.added": "已添加远端",
  "remotes.credentialsSavedFull": "（凭据已保存至 credentials.json）",
  "remotes.updated": "已更新远端",
  "remotes.credentialsSaved": "（凭据已保存）",
  "remotes.removed": "已移除远端",

  // Quota & Rotate output
  "quota.header": "远端配额：{{remote}} [{{kind}}] -> {{url}}",
  "quota.unsupported": "该远端不支持存储配额估算：{{reason}}",
  "quota.used": "  已用空间：    {{used}}（清单代际 {{gen}}）",
  "quota.freeTierR2": "  R2 免费额度： {{bar}} {{percent}}%（{{used}} / {{limit}}，建议安全上限 {{safeCap}}）",
  "quota.freeTierR2Ops": "                Class A：{{classA}} 次/月 · Class B：{{classB}} 次/月",
  "quota.freeTierGdrive":
    "  Google Drive：{{bar}} {{percent}}%（{{used}} / {{limit}}，建议安全上限 {{safeCap}}）",
  "quota.capUsage": "  配额上限：    {{bar}} {{percent}}%（{{used}} / {{limit}}）",
  "quota.capUnlimited": "  配额上限：    无限制",
  "quota.overCap": "  配额状态：    已超出上限",
  "quota.overWarning": "  配额状态：    已达预警线（>= {{warnPercent}}%）",
  "quota.breakdownHeading": "存储明细：",
  "quota.bundles":
    "  打包文件：    {{total}}（共 {{count}} 个 · 活跃 {{active}} · 过期可清理 {{superseded}} / {{supersededCount}} 个）",
  "quota.blobs":
    "  大文件块：    {{total}}（共 {{count}} 个 · 引用中 {{referenced}} · 孤立可清理 {{orphan}} / {{orphanCount}} 个）",
  "quota.manifest": "  清单文件：    {{size}}（{{refs}} 个活跃引用）",
  "quota.reclaimable": "  可安全回收：  {{size}}（安全轮换，不丢失活跃数据）",
  "quota.unfetchedWarning":
    '  提示：        有 {{count}} 个远端引用尚未拉取到本地（{{refs}}）— 已保守保留全部大文件块。请先运行 "huma pull {{remote}}"。',
  "quota.policyHeading": "当前策略：",
  "quota.policySummary":
    "  预设：{{preset}} · 上限：{{cap}} · 预警：{{warnPercent}}% · 超限动作：{{onExceed}}",
  "quota.rotateSummary":
    "  轮换：压缩打包={{compact}}，保留包数={{keep}}，清理孤立块={{pruneOrphans}}，淘汰最旧块={{evictOldest}}，目标={{targetPercent}}%{{maxAge}}",
  "quota.maxAgeSuffix": "，最大保留={{days}}天",
  "quota.setSaved": "已更新远端 {{remote}} 的配额策略",
  "quota.conflictOptions": "参数冲突：{{detail}}",

  "rotate.unsupported": "该远端不支持存储轮换：{{reason}}",
  "rotate.dryRunHeader": "演练模式 — 远端存储轮换：{{remote}}（未修改远端对象）",
  "rotate.appliedHeader": "已完成远端存储轮换：{{remote}}",
  "rotate.usageDelta": "  空间变化：    {{before}} -> {{after}}（释放 {{freed}}）",
  "rotate.bundlesStage": "  打包压缩：    移除 {{count}} 个，释放 {{freed}}{{compacted}}",
  "rotate.compactedSuffix": "（已合并为 {{key}}）",
  "rotate.orphansStage": "  孤立文件块：  移除 {{count}} 个，释放 {{freed}}",
  "rotate.evictedStage": "  淘汰旧文件块：移除 {{count}} 个，释放 {{freed}}（按时间最旧优先）",
  "rotate.skippedUnfetched": "  已安全跳过 {{count}} 个未拉取的远端引用：{{refs}}",
  "rotate.nothingToReclaim": "  无需清理 — 远端存储已处于紧凑状态。",
  "sync.autoRotated":
    "  自动轮换：{{before}} -> {{after}}（释放 {{freed}}，清理包 {{bundles}} 个，孤立块 {{orphans}} 个，淘汰块 {{evicted}} 个）",

  // Sync / Push / Pull output
  "sync.verb.push": "推送",
  "sync.verb.pull": "拉取",
  "sync.status.diverged": "已分叉",
  "sync.status.updated": "已更新",
  "sync.status.upToDate": "已是最新",
  "sync.deviceBranch": "  设备分支：",
  "sync.autoMerged": "  自动合并：",
  "sync.extra.encrypted": "已加密",
  "sync.extra.conflictsResolved": "自动解决冲突：{{count}}",
  "sync.extra.blobsUp": "上传产物块：{{count}}",
  "sync.extra.blobsCached": "跳过已有产物块：{{count}}",
  "sync.extra.blobsDown": "下载产物块：{{count}}",
  "sync.extra.transfer": "传输压缩：{{raw}} -> {{wire}}",
  "sync.extra.manifestGen": "清单代际：{{gen}}",
  "sync.divergedHint":
    '分支出现分叉 — 本地提交已安全备份至 "{{branch}}"，请运行 "huma merge" 合并。',
  "sync.committed": "已提交",

  // Merge output
  "merge.upToDate": "当前已是最新，已包含 {{ref}}（{{sha}}）。",
  "merge.skippedDirty": '已跳过合并：工作区存在未提交变更，请先运行 "huma commit"。',
  "merge.fastForwarded": "已快进分支 {{branch}} 至 {{ref}}（{{sha}}）",
  "merge.merged": "已将 {{ref}} 合并至 {{branch}}（{{sha}}）",
  "merge.dryRun": "演练模式 — 可将 {{ref}} 合并至 {{branch}}（未修改仓库）",
  "merge.commits": "  合并提交：{{ours}} + {{theirs}}",
  "merge.base": "  共同祖先：{{sha}}",
  "merge.conflictsResolved": "  冲突处理：自动解决 {{count}} 处",
  "merge.sessionsUpdated": "  涉及会话：更新 {{count}} 个（{{sessions}}）",
  "merge.sessionsUpdatedNone": "  涉及会话：更新 0 个",
  "merge.recordsWritten": "  合并记录：已写入 {{count}} 份 MergeRecord",

  // Daemon output
  "daemon.running": "运行中",
  "daemon.stopped": "已停止",
  "daemon.paused": "已暂停",
  "daemon.pid": "  进程 PID：",
  "daemon.phase": "  当前阶段：{{phase}}",
  "daemon.phase.idle": "空闲",
  "daemon.phase.watching": "监听中",
  "daemon.phase.snapshotting": "正在本地快照",
  "daemon.phase.uploading": "正在上传同步",
  "daemon.phase.paused": "已暂停",
  "daemon.phase.error": "错误",
  "daemon.interval": "  轮询间隔：{{seconds}} 秒",
  "daemon.idleThreshold": "  空闲上传：{{seconds}} 秒",
  "daemon.idleImmediate": "  空闲上传：立即上传（0 秒）",
  "daemon.pendingUpload": "  待上传：  {{commits}} 个本地提交等待空闲上传",
  "daemon.sessionsTracked": "  追踪会话：{{count}} 个",
  "daemon.remote": "  同步远端：{{remote}}（自动推送：{{autoPush}}）",
  "daemon.stats":
    "  运行统计：{{ticks}} 次轮询，{{commits}} 次自动提交，{{syncs}} 次远端同步",
  "daemon.lastTick": "  上次轮询：{{time}}",
  "daemon.lastUpload": "  上次上传：{{time}}",
  "daemon.lastError": "最近错误：",
  "daemon.logFile": "  日志文件：",
  "daemon.stoppedOk": "已停止 huma 后台守护进程",
  "daemon.stoppedPid": "（PID {{pid}}）",
  "daemon.notRunning": "huma 后台守护进程未运行。",
  "daemon.pausedOk": "已暂停 huma 后台自动同步。",
  "daemon.resumedOk": "已恢复 huma 后台自动同步。",
  "daemon.syncNowQueued": "已向运行中的守护进程（PID {{pid}}）触发立即同步。",
  "daemon.syncNowCompleted": "守护进程（PID {{pid}}）已完成立即同步。",
  "daemon.syncNowDirect": "守护进程未运行 — 已直接执行一次完整同步。",
  "daemon.tickCompleted": "守护进程单次同步完成",
  "daemon.tickIngested":
    "  已采集：新增 {{created}} 个，更新 {{updated}} 个（+{{turns}} 轮对话，{{artifacts}} 个产物）",
  "daemon.tickCommitLabel": "  提交：  ",
  "daemon.tickNoChanges": "无变更",
  "daemon.tickSync":
    "  同步：  远端={{remote}} 已拉取={{pulled}} 已推送={{pushed}}{{forked}}",
  "daemon.tickForked": " 已分叉={{branch}}",

  // Autostart output
  "autostart.installed": "已安装 macOS 开机自启动 LaunchAgent",
  "autostart.dryRun": "演练模式 — 已生成 LaunchAgent plist（未写入磁盘）",
  "autostart.uninstalled": "已卸载 macOS 开机自启动 LaunchAgent",
  "autostart.noneInstalled": "未发现已安装的 huma LaunchAgent。",
  "autostart.statusHeading": "macOS 开机自启动",
  "autostart.unsupported": "当前系统 {{platform}} 不支持（仅限 macOS LaunchAgents）。",
  "autostart.daemonLabel": "  守护进程：",
  "autostart.stateInstalled": "已安装",
  "autostart.stateNotInstalled": "未安装",
  "autostart.stateLoaded": "已加载",
  "autostart.stateNotLoaded": "未加载",

  // Log output
  "log.empty": "暂无提交记录。",
  "log.commit": "提交 {{sha}}",
  "log.author": "作者：{{author}}",
  "log.device": "设备：{{device}}",
  "log.date": "日期：{{date}}",
  "log.sessions": "    涉及会话：{{sessions}}",
  "log.projects": "    涉及项目：{{projects}}",

  // Diff output
  "diff.noRawDiff": "无差异。",
  "diff.noChanges": "{{refA}} 与 {{refB}} 之间没有会话差异。",
  "diff.heading": "会话差异：",
  "diff.filesCount": "（{{count}} 个文件）",
  "diff.mergeBase": "共同祖先：{{sha}}",
  "diff.project": "项目 {{name}}",
  "diff.session": "会话 {{slug}}",
  "diff.meta": "元数据",
  "diff.turns": "对话轮次（{{count}}）：",
  "diff.artifacts": "产物（{{count}}）：",
  "diff.context": "上下文：",
  "diff.contextUpdated": "context.md 已更新",
  "diff.merges": "合并记录（{{count}}）：",
  "diff.otherFiles": "其他仓库文件：",

  // Init output
  "init.alreadyInitialized": "huma 已初始化",
  "init.initialized": "已初始化 huma 会话仓库",
  "init.at": "路径：",
  "init.repo": "  仓库路径：{{path}}",
  "init.deviceId": "  设备 ID： ",
  "init.branch": "  默认分支：",
  "init.head": "  当前 HEAD：",
  "init.scannedHarnesses": "扫描到的 AI Harness：",

  // Mount & Clone & Logout output
  "mount.unsupportedProvider":
    '暂不支持浏览器挂载服务商 "{{provider}}"。当前支持：cloudflare（别名：r2）。如需 WebDAV/S3/Git，请使用 `huma remote add origin <url>`。',
  "mount.success": "已通过浏览器 OAuth 成功挂载 Cloudflare R2！",
  "mount.remote": "  远端：    ",
  "mount.bucket": "  存储桶：  ",
  "mount.bucketNewlyCreated": "（新建）",
  "mount.bucketExisting": "（复用已有）",
  "mount.deviceId": "  设备 ID： ",
  "mount.pull": "  拉取：    ",
  "mount.pullSynced": "已同步",
  "mount.pullReady": "就绪",
  "mount.sessions": "  会话统计：{{projects}} 个项目，{{sessions}} 个会话{{blobs}}",
  "mount.blobsFetched": "，已下载 {{count}} 个产物块",
  "mount.next.list": "  huma list --all                  # 查看已同步的全部会话",
  "mount.next.checkout": "  huma checkout <session-slug>     # 在本地还原并续聊任意会话",
  "mount.next.daemon": "  huma daemon start                # 开启后台自动同步",
  "mount.next.sync": "  huma sync                        # 将本地会话推送至 Cloudflare R2",
  "mount.next.otherDeviceEncrypted":
    "  # 在其他电脑上只需运行：`huma mount cloudflare --passphrase <secret>`",
  "mount.next.otherDevice": "  # 在其他电脑上只需运行：`huma mount cloudflare`",
  "mount.cf.checkingAuth": "正在检查 Cloudflare 登录状态…",
  "mount.cf.openingBrowser": "正在打开浏览器完成 Cloudflare OAuth 授权（`wrangler login`）…",
  "mount.cf.loginFailed": "Cloudflare 浏览器授权（`wrangler login`）已取消或失败。",
  "mount.cf.ensuringBucket": '正在检查并准备 Cloudflare R2 存储桶 "{{bucket}}"…',
  "mount.cf.usingExistingBucket": '复用已有的 R2 存储桶 "{{bucket}}"。',
  "mount.cf.r2NotEnabled":
    "你的 Cloudflare 账号尚未开通 R2 服务。\n请打开 {{url}}（免费额度 10 GB/月）一键开通后重试。",
  "mount.cf.createBucketFailed": '创建 R2 存储桶 "{{bucket}}" 失败：\n{{details}}',
  "mount.cf.createdBucket": '已创建 R2 存储桶 "{{bucket}}"。',
  "mount.gdrive.checkingAuth": "正在检查已保存的 Google Drive 凭据...",
  "mount.gdrive.openingBrowser": "正在打开浏览器通过 OAuth 2.0 PKCE 登录 Google Drive...",
  "mount.gdrive.rcloneCheckingAuth": "正在检查已有的 rclone Google Drive 授权状态...",
  "mount.gdrive.rcloneOpeningBrowser":
    "正在打开浏览器一键登录 Google Drive（免填 Client ID，通过 rclone OAuth）...",
  "mount.gdrive.rcloneAuthFailed": "通过 rclone 浏览器登录 Google Drive 失败：{{detail}}",
  "mount.gdrive.rcloneVerified": "已通过一键浏览器登录挂载 Google Drive（{{folder}}）",
  "mount.gdrive.manualUrlHint": "如浏览器未自动打开，请手动访问：{{url}}",
  "mount.gdrive.openUrlPrompt": "请在浏览器中打开以下链接以授权 Google Drive：",
  "mount.gdrive.exchangingCode": "正在使用 Google OAuth 授权码换取访问令牌...",
  "mount.gdrive.verifyingAccess": "正在验证 Google Drive 文件夹访问权限...",
  "mount.gdrive.missingClientId":
    "一键登录 Google Drive 需要安装 rclone（运行 brew install rclone），或在“高级”选项中填写自定义 Google OAuth Client ID（--client-id）。",
  "mount.gdrive.stateMismatch": "OAuth state 校验失败（可能存在 CSRF 或过期回调），请重新发起登录。",
  "mount.gdrive.oauthDenied": "Google OAuth 登录已取消或被拒绝：{{detail}}",
  "mount.gdrive.missingCode": "Google OAuth 回调未包含授权码。",
  "mount.gdrive.timeout": "等待 Google OAuth 登录回调超时（{{seconds}} 秒）。",
  "mount.gdrive.success": "已通过 OAuth 2.0 成功挂载 Google Drive 远端",
  "mount.gdrive.folder": "  文件夹：  ",
  "mount.gdrive.account": "  账号：    ",
  "mount.gdrive.quotaPreset": "  配额策略：{{preset}}（上限 {{cap}}）",
  "mount.gdrive.next.sync": "  huma sync                        # 与 Google Drive 双向同步本地会话",
  "config.profile.current": "后台资源模式：{{profile}}（轮询 {{pollSeconds}} 秒，每次 {{harnessesPerPoll}} 个 Agent，上传并发 {{concurrency}}）",
  "config.profile.saved": "已保存后台资源占用模式：{{profile}}",
  "uninstall.dryRunHeader": "卸载预览（--dry-run）——未修改任何文件：",
  "uninstall.completedHeader": "已完成 Huma 卸载",
  "uninstall.cancelled": "已取消卸载，未删除任何文件。",
  "uninstall.requireYes":
    "非交互环境下卸载需要传入 --yes 参数（或使用 --dry-run 预览将被清理的项目）。",
  "uninstall.confirmPrompt": "确认卸载 Huma（共检测到 {{count}} 个已安装项目）？[y/N] ",
  "uninstall.confirmPurgeWarn":
    "警告：--purge 将永久删除 {{path}}（包含本地会话历史与凭据，远端云备份不受影响）。",
  "uninstall.dataPreserved":
    "已保留本地会话仓库与凭据：{{path}}（如需一并删除请附加 --purge）。",
  "uninstall.dataPurged": "已删除本地会话仓库与凭据：{{path}}。",
  "uninstall.nothingFound": "未检测到需要清理的 Huma 安装文件。",
  "uninstall.errorsHeader": "以下项目未能自动删除：",

  "logout.cleared": "已清除保存的凭据",
  "logout.forRemote": "，远端：",
  "logout.none": '未找到远端 "{{remote}}" 保存的凭据。',

  "clone.success": "已克隆 huma 会话仓库",
  "clone.into": "至",
  "clone.remote": "  远端：    ",
  "clone.deviceId": "  设备 ID： ",
  "clone.pull": "  拉取：    ",
  "clone.done": "完成",
  "clone.synced": "  已同步：  {{projects}} 个项目，{{sessions}} 个会话{{blobs}}",
  "clone.next.checkout": "  huma checkout <session-slug>     # 在本机还原并续聊任意会话",

  // Commit & Checkpoint output
  "commit.ingested":
    "已采集实时会话：新增 {{created}} 个，更新 {{updated}} 个（+{{turns}} 轮对话，{{artifacts}} 个产物）",
  "commit.filesCommitted": "已提交 {{count}} 个文件",
  "commit.nothingToCommit": "无需提交（工作区与实时 Harness 会话均已是最新）。",

  "checkpoint.created": "已创建里程碑：",
  "checkpoint.commit": "  提交：  ",
  "checkpoint.on": "位于分支",
  "checkpoint.message": "  说明：  {{message}}",

  // Setup output
  "setup.antigravity.installed": "已安装 huma Antigravity Skill",
  "setup.antigravity.at": "路径：",
  "setup.antigravity.trySaying": "现在你可以在 Antigravity 中直接说：",
  "setup.antigravity.example1": '"拉取并将我最近的 huma 会话还原到侧边栏"',
  "setup.antigravity.example2": '"运行 huma checkout <slug>"',
  "setup.antigravity.removed": "已移除 huma Antigravity Skill",
  "setup.antigravity.notInstalled": "{{path}} 未安装 huma Antigravity Skill。",

  // Session commands output
  "session.created": "已创建会话",
  "session.appendedTurn": "已追加轮次",
  "session.blobPointer": "Blob 指针",
  "session.inline": "内联存储",
  "session.attachedArtifact": "已附加产物",
  "session.notFound": '项目 "{{project}}" 中未找到会话 "{{slug}}"。',
  "session.show.meta": "  项目：{{project}} · Harness：{{harness}} · 设备：{{device}}",
  "session.show.counts": "  轮次：{{turns}} · 产物：{{artifacts}} · 合并记录：{{merges}}",
  "session.show.turnsHeading": "对话轮次：",
  "session.show.artifactsHeading": "产物列表：",

  // Lang / config command output
  "lang.current": "当前语言：{{locale}}（来源：{{source}}）",
  "lang.savedConfig": "  配置文件保存值：{{value}}",
  "lang.savedConfigAuto": "自动检测",
  "lang.supported": "  支持语言：      {{locales}}",
  "lang.setSuccess": "已保存 CLI 显示语言：{{locale}}",
  "lang.resetSuccess": "已清除保存的语言配置，恢复自动检测（当前：{{locale}}）。",
  "lang.source.flag": "--lang 参数",
  "lang.source.env": "HUMA_LANG 环境变量",
  "lang.source.config": "config.json 配置",
  "lang.source.system": "系统语言环境",
  "lang.source.default": "默认语言",
};

export const messages: Readonly<Record<HumaLocale, Readonly<Record<MessageKey, string>>>> = {
  en: enMessages,
  "zh-CN": zhCNMessages,
};

let activeLocale: HumaLocale = DEFAULT_LOCALE;

/**
 * Normalize an arbitrary locale string (CLI flag, env var, POSIX locale, BCP-47 tag)
 * into one of huma's supported locales (`"en"` | `"zh-CN"`), or `null` if unsupported.
 */
export function normalizeLocale(raw?: string | null): HumaLocale | null {
  if (typeof raw !== "string") {
    return null;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return null;
  }

  // Strip optional POSIX encoding (`.UTF-8`) and modifier (`@euro`) suffixes.
  const base = (trimmed.split(/[.@]/)[0] ?? "").trim().toLowerCase().replace(/_/g, "-");
  if (base.length === 0) {
    return null;
  }

  if (base === "zh" || base.startsWith("zh-")) {
    return "zh-CN";
  }

  if (base === "en" || base.startsWith("en-") || base === "c" || base === "posix") {
    return "en";
  }

  return null;
}

function detectIntlLocale(): string | null {
  try {
    return Intl.DateTimeFormat().resolvedOptions().locale ?? null;
  } catch {
    return null;
  }
}

/**
 * Resolve the active locale and record which configuration source selected it.
 *
 * Priority order:
 * 1. Explicit `--lang` CLI flag
 * 2. `HUMA_LANG` environment variable
 * 3. Persisted `config.language` in `~/.huma/config.json`
 * 4. System locale (`LC_ALL`, `LC_MESSAGES`, `LANG`, then `Intl.DateTimeFormat().resolvedOptions().locale`)
 * 5. Fallback `"en"`
 */
export function resolveLocaleWithSource(options?: ResolveLocaleOptions): ResolvedLocale {
  const flagLocale = normalizeLocale(options?.flag);
  if (flagLocale) {
    return { locale: flagLocale, source: "flag" };
  }

  const env = options?.env ?? process.env;

  const envLocale = normalizeLocale(env.HUMA_LANG);
  if (envLocale) {
    return { locale: envLocale, source: "env" };
  }

  const configLocale = normalizeLocale(options?.configLang);
  if (configLocale) {
    return { locale: configLocale, source: "config" };
  }

  // POSIX locale precedence: LC_ALL > LC_MESSAGES > LANG
  const posixCandidates = [env.LC_ALL, env.LC_MESSAGES, env.LANG];
  for (const candidate of posixCandidates) {
    if (typeof candidate === "string" && candidate.trim().length > 0) {
      const normalized = normalizeLocale(candidate);
      if (normalized) {
        return { locale: normalized, source: "system" };
      }
      // An explicit non-empty higher-precedence POSIX locale for an unsupported language
      // falls back to English rather than leaking a lower-priority var or host Intl locale.
      return { locale: DEFAULT_LOCALE, source: "default" };
    }
  }

  const intlCandidate =
    options?.intlLocale !== undefined ? options.intlLocale : detectIntlLocale();
  const intlLocale = normalizeLocale(intlCandidate);
  if (intlLocale) {
    return { locale: intlLocale, source: "system" };
  }

  return { locale: DEFAULT_LOCALE, source: "default" };
}

/**
 * Resolve the active locale according to huma's precedence rules.
 */
export function resolveLocale(options?: ResolveLocaleOptions): HumaLocale {
  return resolveLocaleWithSource(options).locale;
}

export function getLocale(): HumaLocale {
  return activeLocale;
}

export function setLocale(locale: HumaLocale): HumaLocale {
  activeLocale = locale;
  return activeLocale;
}

/**
 * Translate a catalog message key with `{{name}}` placeholder interpolation.
 */
export function t(
  key: MessageKey,
  params?: TranslationParams,
  locale: HumaLocale = activeLocale,
): string {
  const catalog = messages[locale] ?? messages[DEFAULT_LOCALE];
  const template = catalog[key] ?? messages[DEFAULT_LOCALE][key];
  if (!params) {
    return template;
  }
  return template.replace(/\{\{(\w+)\}\}/g, (match, name: string) => {
    const val = params[name];
    return val !== undefined ? String(val) : match;
  });
}

/**
 * Create a locale-bound translator function.
 */
export function createTranslator(
  locale: HumaLocale,
): (key: MessageKey, params?: TranslationParams) => string {
  return (key, params) => t(key, params, locale);
}

/**
 * Safely read the persisted `language` field from `~/.huma/config.json` without throwing
 * if huma has not been initialized yet or the config file is unreadable.
 */
export function readConfigLanguage(humaHome?: string): HumaLocale | undefined {
  try {
    const { configPath } = createHumaPaths(humaHome);
    if (!existsSync(configPath)) {
      return undefined;
    }
    const raw = JSON.parse(readFileSync(configPath, "utf-8")) as { language?: unknown };
    const parsed = LocaleSchema.safeParse(raw?.language);
    return parsed.success ? parsed.data : undefined;
  } catch {
    return undefined;
  }
}

const LANG_COMMENT_BLOCK_RE =
  /<!--\s*lang\s*:\s*([a-zA-Z0-9_-]+)\s*-->([\s\S]*?)<!--\s*\/\s*lang(?:\s*:\s*\1)?\s*-->/gi;

const EN_HEADING_RE =
  /^(?:what['’]?s\s+(?:new|changed)(?:\s+in\s+v?[\w.-]+)?(?:\s*\(en(?:glish)?\))?|english(?:\s+(?:release\s+notes|changelog|notes))?(?:\s*\(en\))?|release\s+notes(?:\s*\(en(?:glish)?\))?|changelog(?:\s*\(en(?:glish)?\))?)$/i;

const ZH_HEADING_RE =
  /^(?:(?:中文更新说明|更新说明|更新日志|更新内容|新版特性|版本说明|简体中文|中文(?:版|说明|更新日志)?)(?:\s*\(zh(?:-cn)?\))?|(?:what['’]?s\s+new|release\s+notes|changelog)\s*\(zh(?:-cn)?\))$/i;

function classifyBilingualHeading(headingText: string): HumaLocale | null {
  // Strip optional surrounding decoration/emoji-like punctuation or trailing colons
  const cleaned = headingText
    .replace(/[`*_~]/g, "")
    .replace(/[:：]+$/, "")
    .trim();
  if (cleaned.length === 0) {
    return null;
  }
  if (ZH_HEADING_RE.test(cleaned)) {
    return "zh-CN";
  }
  if (EN_HEADING_RE.test(cleaned)) {
    return "en";
  }
  return null;
}

function trimMarkdownDividers(text: string): string {
  const lines = text.split("\n");
  let start = 0;
  let end = lines.length;

  const isBlankOrRule = (line: string): boolean => {
    const trimmed = line.trim();
    return trimmed.length === 0 || /^(-{3,}|\*{3,}|_{3,})$/.test(trimmed);
  };

  while (start < end && isBlankOrRule(lines[start]!)) {
    start += 1;
  }
  while (end > start && isBlankOrRule(lines[end - 1]!)) {
    end -= 1;
  }
  return lines.slice(start, end).join("\n").trim();
}

/**
 * Extract localized release notes from a GitHub Release markdown body.
 *
 * Supports:
 * 1. Explicit HTML comment blocks: `<!-- lang:en --> ... <!-- /lang:en -->` and `<!-- lang:zh-CN --> ... <!-- /lang:zh-CN -->`
 * 2. Bilingual markdown headings when both an English heading (e.g. `## What's New`) and a Chinese heading
 *    (e.g. `## 中文更新说明`) are present.
 * 3. Clean fallback to the trimmed full release body for monolingual releases.
 */
export function extractLocalizedReleaseNotes(
  body: string,
  locale: HumaLocale = activeLocale,
): string {
  const normalized = body.replace(/\r\n/g, "\n").trim();
  if (normalized.length === 0) {
    return "";
  }

  // Strategy 1: Explicit HTML comment markers (`<!-- lang:zh-CN --> ... <!-- /lang:zh-CN -->`)
  const blocksByLocale: Record<HumaLocale, string[]> = { en: [], "zh-CN": [] };
  let matchedAnyCommentBlock = false;
  LANG_COMMENT_BLOCK_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = LANG_COMMENT_BLOCK_RE.exec(normalized)) !== null) {
    const tagLocale = normalizeLocale(match[1]);
    const inner = trimMarkdownDividers(match[2] ?? "");
    if (tagLocale) {
      matchedAnyCommentBlock = true;
      if (inner.length > 0) {
        blocksByLocale[tagLocale].push(inner);
      }
    }
  }

  if (matchedAnyCommentBlock) {
    if (blocksByLocale[locale].length > 0) {
      return blocksByLocale[locale].join("\n\n");
    }
    const fallbackLocale: HumaLocale = locale === "en" ? "zh-CN" : "en";
    if (blocksByLocale[fallbackLocale].length > 0) {
      return blocksByLocale[fallbackLocale].join("\n\n");
    }
  }

  // Strategy 2: Bilingual headings (only split when BOTH English and Chinese section headings exist)
  const lines = normalized.split("\n");
  const markers: Array<{ lineIndex: number; locale: HumaLocale }> = [];
  let inCodeFence = false;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]!;
    if (/^\s*```/.test(line)) {
      inCodeFence = !inCodeFence;
      continue;
    }
    if (inCodeFence) {
      continue;
    }
    const headingMatch = /^(#{1,3})\s+(.+?)\s*$/.exec(line);
    if (!headingMatch) {
      continue;
    }
    const headingLocale = classifyBilingualHeading(headingMatch[2]!);
    if (headingLocale) {
      markers.push({ lineIndex: i, locale: headingLocale });
    }
  }

  const hasEn = markers.some((m) => m.locale === "en");
  const hasZh = markers.some((m) => m.locale === "zh-CN");

  if (hasEn && hasZh) {
    const sections: string[] = [];
    for (let i = 0; i < markers.length; i += 1) {
      const current = markers[i]!;
      if (current.locale !== locale) {
        continue;
      }
      const next = markers[i + 1];
      const endLine = next ? next.lineIndex : lines.length;
      const slice = lines.slice(current.lineIndex + 1, endLine).join("\n");
      const cleaned = trimMarkdownDividers(slice);
      if (cleaned.length > 0) {
        sections.push(cleaned);
      }
    }
    if (sections.length > 0) {
      return sections.join("\n\n");
    }
  }

  // Strategy 3: Monolingual or unrecognized format -> return full trimmed release body
  return normalized;
}
