import pc from "picocolors";
import type {
  BranchInfo,
  DaemonStatusReport,
  HumaLocale,
  HumaLogEntry,
  HumaStatusResult,
  ReconcileBranchesResult,
  SemanticDiffResult,
  SessionSummary,
} from "@huma/core";
import type {
  BidirectionalSyncResult,
  ConfiguredRemote,
  StorageSyncResult,
} from "@huma/storage";
import type {
  CheckoutActionResult,
  HarnessDetectionResult,
  LiveSessionStatus,
} from "@huma/adapters";
import type { AutostartStatusResult } from "./autostart.ts";
import { createTranslator, getLocale, type MessageKey } from "./i18n.ts";
import type { MenubarStatusReport } from "./menubar-macos.ts";

export function formatBytes(bytes: number | null): string {
  if (bytes === null) {
    return "0 B";
  }
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

export function formatHarnessDetections(
  results: HarnessDetectionResult[],
  locale?: HumaLocale,
): string[] {
  const tr = createTranslator(locale ?? getLocale());
  return results.map((r) => {
    const icon = r.detected ? pc.green("●") : pc.dim("○");
    const status = r.detected
      ? pc.green(tr("harness.detected"))
      : pc.dim(tr("harness.notFound"));
    const dirPart = r.dataDir ? pc.dim(` (${r.dataDir})`) : "";
    return `  ${icon} ${r.displayName.padEnd(28)} ${status}${dirPart}`;
  });
}

export function formatStatusOutput(
  status: HumaStatusResult,
  showAll: boolean,
  liveSessions?: LiveSessionStatus[],
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  const lines: string[] = [];
  const branchLabel = status.branch
    ? pc.cyan(status.branch)
    : pc.yellow(tr("status.detachedHead"));
  const headLabel = status.headShortSha
    ? pc.dim(`@ ${status.headShortSha}`)
    : pc.dim(tr("status.unborn"));

  lines.push(`${pc.bold("huma")} ${tr("status.onBranch")} ${branchLabel} ${headLabel}`);
  lines.push(
    pc.dim(tr("status.homeDevice", { home: status.humaHome, device: status.deviceId })),
  );
  lines.push("");

  if (status.currentProject) {
    const p = status.currentProject;
    const regBadge = status.currentProjectRegistered
      ? pc.green(tr("status.tracked"))
      : pc.dim(tr("status.notYetTracked"));
    lines.push(
      `${pc.bold(tr("status.projectLabel"))} ${pc.bold(p.name)} ${pc.dim(`[${p.fingerprint}]`)} (${regBadge})`,
    );
    if (p.gitRemoteUrl) {
      lines.push(pc.dim(tr("status.remoteLine", { url: p.gitRemoteUrl })));
    }
    if (p.codeBranch || p.codeCommitSha) {
      const codeRef = [p.codeBranch, p.codeCommitSha?.slice(0, 7)].filter(Boolean).join(" @ ");
      lines.push(pc.dim(tr("status.codeLine", { ref: codeRef })));
    }
    lines.push(
      pc.dim(
        tr("status.sessionsSummary", {
          current: status.currentProjectSessions,
          total: status.totalSessions,
          projects: status.totalProjects,
        }),
      ),
    );
    lines.push("");
  }

  if (status.isClean) {
    lines.push(pc.green(tr("status.clean")));
  } else {
    lines.push(
      pc.yellow(
        tr(
          status.pending.totalFiles === 1
            ? "status.uncommittedSingle"
            : "status.uncommittedPlural",
          { count: status.pending.totalFiles },
        ),
      ),
    );
    const currentFp = status.currentProject?.fingerprint;
    const projectEntries = Object.entries(status.pending.byProject).sort(([a], [b]) =>
      a.localeCompare(b),
    );

    let printedAny = false;
    for (const [fp, bucket] of projectEntries) {
      if (!showAll && currentFp && fp !== currentFp) {
        continue;
      }
      printedAny = true;
      const parts: string[] = [];
      if (bucket.turns > 0) parts.push(tr("status.bucket.turns", { count: bucket.turns }));
      if (bucket.artifacts > 0)
        parts.push(tr("status.bucket.artifacts", { count: bucket.artifacts }));
      if (bucket.context > 0) parts.push(tr("status.bucket.context", { count: bucket.context }));
      if (bucket.metadata > 0) parts.push(tr("status.bucket.meta", { count: bucket.metadata }));
      if (bucket.other > 0) parts.push(tr("status.bucket.other", { count: bucket.other }));
      lines.push(`  ${pc.bold(fp)}: ${parts.join(", ")}`);
      for (const f of bucket.files.slice(0, 10)) {
        const code = `${f.indexStatus}${f.workTreeStatus}`.trim() || "?";
        lines.push(`    ${pc.yellow(code.padEnd(2))} ${pc.dim(f.path)}`);
      }
      if (bucket.files.length > 10) {
        lines.push(pc.dim(tr("status.moreFiles", { count: bucket.files.length - 10 })));
      }
    }

    if (!printedAny && projectEntries.length > 0) {
      lines.push(
        pc.dim(tr("status.otherProjectsPending", { count: projectEntries.length })),
      );
    }

    for (const f of status.pending.otherFiles) {
      const code = `${f.indexStatus}${f.workTreeStatus}`.trim() || "?";
      lines.push(`  ${pc.yellow(code.padEnd(2))} ${f.path}`);
    }
  }

  if (liveSessions && liveSessions.length > 0) {
    lines.push("");
    const unsyncedCount = liveSessions.filter((s) => s.syncState !== "synced").length;
    lines.push(
      `${pc.bold(tr("status.liveHeading"))} ${pc.dim(tr("status.liveCounts", { total: liveSessions.length, unsynced: unsyncedCount }))}:`,
    );
    for (const item of liveSessions.slice(0, 12)) {
      const stateBadge =
        item.syncState === "synced"
          ? pc.green(tr("status.badge.synced"))
          : item.syncState === "modified"
            ? pc.yellow(tr("status.badge.modified"))
            : pc.cyan(tr("status.badge.new"));
      const idShort = pc.dim(item.summary.conversationId.slice(0, 8));
      const steps =
        item.summary.stepCount !== undefined
          ? pc.dim(tr("status.stepsInline", { count: item.summary.stepCount }))
          : "";
      lines.push(
        `  ${stateBadge} ${pc.cyan(`[${item.summary.harness}]`)} ${item.summary.title} ${idShort}${steps}`,
      );
    }
    if (liveSessions.length > 12) {
      lines.push(pc.dim(tr("status.moreLiveSessions", { count: liveSessions.length - 12 })));
    }
  }

  const harnessKeys = Object.entries(status.detectedHarnesses);
  if (harnessKeys.length > 0) {
    lines.push("");
    lines.push(pc.bold(tr("status.harnessesHeading")));
    for (const [name, info] of harnessKeys) {
      if (!info) continue;
      const icon = info.detected ? pc.green("●") : pc.dim("○");
      const label = info.detected
        ? pc.green(tr("harness.detected"))
        : pc.dim(tr("harness.notDetected"));
      lines.push(`  ${icon} ${name.padEnd(14)} ${label}`);
    }
  }

  return lines.join("\n");
}

export function formatBranchesOutput(branches: BranchInfo[], locale?: HumaLocale): string {
  const tr = createTranslator(locale ?? getLocale());
  if (branches.length === 0) {
    return pc.dim(tr("branch.empty"));
  }
  const maxNameLen = Math.max(16, ...branches.map((b) => b.name.length));
  return branches
    .map((b) => {
      const marker = b.isCurrent ? pc.green("*") : " ";
      const padded = b.name.padEnd(maxNameLen);
      const name = b.isCurrent ? pc.green(pc.bold(padded)) : padded;
      const sha = pc.yellow(b.shortSha);
      const date = pc.dim(b.committedAt.slice(0, 10));
      return `${marker} ${name}  ${sha} ${date} ${b.subject}`;
    })
    .join("\n");
}

export function formatSessionsOutput(
  sessions: SessionSummary[],
  liveOnly: LiveSessionStatus[] = [],
  liveByConvId?: Map<string, LiveSessionStatus>,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  if (sessions.length === 0 && liveOnly.length === 0) {
    return pc.dim(tr("list.empty"));
  }
  const lines: string[] = [];

  if (sessions.length > 0) {
    for (const s of sessions) {
      const harnessBadge = pc.cyan(`[${s.meta.sourceHarness}]`);
      const liveMatch = s.meta.sourceConversationId
        ? liveByConvId?.get(`${s.meta.sourceHarness}:${s.meta.sourceConversationId}`)
        : undefined;
      const syncTag = liveMatch
        ? liveMatch.syncState === "modified"
          ? ` ${pc.yellow(tr("list.badge.liveUpdates"))}`
          : ` ${pc.green(tr("list.badge.synced"))}`
        : "";
      const stats = pc.dim(
        tr("list.sessionStats", {
          turns: s.turnCount,
          artifacts: s.artifactCount,
          device: s.meta.sourceDevice,
          updatedAt: s.meta.updatedAt.slice(0, 19).replace("T", " "),
        }),
      );
      lines.push(
        `${pc.bold(s.meta.slug)} ${harnessBadge}${syncTag} ${s.meta.title} ${pc.dim(`(${s.projectFingerprint})`)}`,
      );
      lines.push(`  ${stats}`);
    }
  }

  if (liveOnly.length > 0) {
    if (lines.length > 0) {
      lines.push("");
      lines.push(pc.bold(tr("list.untrackedHeading")));
    }
    for (const item of liveOnly) {
      const harnessBadge = pc.cyan(`[${item.summary.harness}]`);
      const stateBadge = pc.yellow(tr("list.badge.untracked"));
      const idShort = pc.dim(item.summary.conversationId.slice(0, 8));
      const steps =
        item.summary.stepCount !== undefined
          ? tr("list.stepsCount", { count: item.summary.stepCount })
          : tr("list.transcript");
      lines.push(
        `${idShort} ${harnessBadge} ${stateBadge} ${item.summary.title} ${pc.dim(`(${item.projectFingerprint})`)}`,
      );
      lines.push(
        `  ${pc.dim(`${steps} · ${item.summary.updatedAt.slice(0, 19).replace("T", " ")} · conv=${item.summary.conversationId}`)}`,
      );
    }
  }

  return lines.join("\n");
}

export function formatCheckoutOutput(
  result: CheckoutActionResult,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  if (result.kind === "branch_switched") {
    return [
      `${tr("branch.switched")} ${pc.green(pc.bold(result.branch.name))} ${pc.dim(`(${result.branch.shortSha})`)}`,
      pc.dim(tr("checkout.sessionsVisible", { count: result.sessionsOnBranch })),
    ].join("\n");
  }

  const { snapshot, restore } = result;
  const createdInSidebar = restore.mode === "conversation-service" && Boolean(restore.conversationId);
  const restoredNative = restore.mode === "native";
  const header = createdInSidebar
    ? `${pc.green(tr("checkout.restoredSidebar"))} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`
    : restoredNative
      ? `${pc.green(tr("checkout.restoredNative", { harness: restore.harness }))} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`
      : `${pc.yellow(tr("checkout.preparedHandoff"))} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`;

  const lines = [
    header,
    `${tr("checkout.ref")}${pc.yellow(snapshot.ref)} ${pc.dim(`(${snapshot.commitSha.slice(0, 7)})`)}`,
    `${tr("checkout.project")}${snapshot.projectMeta?.name ?? snapshot.projectFingerprint} ${pc.dim(`[${snapshot.projectFingerprint}]`)}`,
    `${tr("checkout.target")}${pc.cyan(restore.harness)} ${pc.dim(tr("checkout.modeLabel", { mode: restore.mode }))}`,
    tr("checkout.turnsArtifacts", {
      turns: snapshot.turns.length,
      artifacts: restore.handoffBundle.artifacts.length,
    }),
  ];

  if (restore.conversationId) {
    lines.push(`${tr("checkout.convId")}${pc.green(pc.bold(restore.conversationId))}`);
  }
  if (restore.nativePath) {
    lines.push(`${tr("checkout.native")}${pc.cyan(restore.nativePath)}`);
  }
  if (restore.backupPath) {
    lines.push(`${tr("checkout.backup")}${pc.dim(restore.backupPath)}`);
  }
  lines.push(`${tr("checkout.handoff")}${restore.handoffBundle.handoffPath}`);
  if (restore.handoffBundle.missingBlobs.length > 0) {
    lines.push(
      `  ${pc.yellow(tr("common.warning"))} ${tr("checkout.missingBlobs", { count: restore.handoffBundle.missingBlobs.length })}`,
    );
  }
  if (restore.warnings && restore.warnings.length > 0) {
    for (const warning of restore.warnings) {
      lines.push(`  ${pc.yellow(tr("common.warning"))} ${pc.yellow(warning)}`);
    }
  }
  if (restoredNative && restore.harness === "antigravity") {
    lines.push("");
    lines.push(pc.yellow(tr("checkout.antigravityNativeRestart")));
  } else if (!createdInSidebar && !restoredNative && restore.harness === "antigravity") {
    lines.push("");
    lines.push(pc.yellow(tr("checkout.antigravityExternalNote")));
    lines.push(pc.dim(tr("checkout.antigravityTipNative", { slug: snapshot.meta.slug })));
    lines.push(pc.dim(tr("checkout.antigravityTipSidebar", { slug: snapshot.meta.slug })));
    lines.push(pc.dim(tr("checkout.antigravityTipExec", { slug: snapshot.meta.slug })));
  }
  if (restore.launchCommand && restore.mode !== "conversation-service") {
    lines.push("");
    lines.push(pc.bold(tr("checkout.continueInTerminal")));
    lines.push(`  ${pc.cyan(restore.launchCommand)}`);
  }

  return lines.join("\n");
}

function formatTransportKindBadge(kind: ConfiguredRemote["kind"]): string {
  switch (kind) {
    case "cf-r2":
      return pc.yellow("[cf-r2]");
    case "webdav":
      return pc.blue("[webdav]");
    case "s3":
      return pc.yellow("[s3]");
    case "rclone":
      return pc.magenta("[rclone]");
    default:
      return pc.cyan("[git]");
  }
}

export function formatRemotesOutput(remotes: ConfiguredRemote[], locale?: HumaLocale): string {
  const tr = createTranslator(locale ?? getLocale());
  if (remotes.length === 0) {
    return pc.dim(tr("remotes.empty"));
  }
  return remotes
    .map((r) => {
      const def = r.isDefault ? pc.green("*") : " ";
      const kindBadge = formatTransportKindBadge(r.kind);
      const encNote = r.hasEncryptionPassphrase ? pc.green(tr("remotes.encrypted")) : "";
      const authNote = r.hasStoredCredentials ? pc.dim(tr("remotes.authSaved")) : "";
      const epNote = r.endpoint ? pc.dim(` endpoint=${r.endpoint}`) : "";
      return `${def} ${pc.bold(r.name.padEnd(14))} ${kindBadge} ${r.url}${epNote}${encNote}${authNote}`;
    })
    .join("\n");
}

export function formatSyncResultOutput(
  verb: "Push" | "Pull",
  res: StorageSyncResult,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  const verbLabel = verb === "Push" ? tr("sync.verb.push") : tr("sync.verb.pull");
  const kindBadge = formatTransportKindBadge(res.transportKind);
  const lines = [
    `${pc.bold(verbLabel)} ${kindBadge} ${pc.bold(res.remoteName)}/${pc.cyan(res.branch)}`,
    `  ${
      res.diverged
        ? pc.yellow(res.message ?? tr("sync.status.diverged"))
        : res.updated
          ? pc.green(res.message ?? tr("sync.status.updated"))
          : pc.dim(res.message ?? tr("sync.status.upToDate"))
    }`,
  ];
  if (res.deviceBranchCreated) {
    lines.push(`${tr("sync.deviceBranch")}${pc.yellow(res.deviceBranchCreated)}`);
  }
  if (res.merged && res.mergedRefs && res.mergedRefs.length > 0) {
    lines.push(`${tr("sync.autoMerged")}${pc.cyan(res.mergedRefs.join(", "))}`);
  }
  const extras: string[] = [];
  if (res.encrypted) extras.push(tr("sync.extra.encrypted"));
  if (res.conflictsAutoResolved && res.conflictsAutoResolved > 0) {
    extras.push(tr("sync.extra.conflictsResolved", { count: res.conflictsAutoResolved }));
  }
  if (res.blobsUploaded && res.blobsUploaded > 0) {
    extras.push(tr("sync.extra.blobsUp", { count: res.blobsUploaded }));
  }
  if (res.blobsSkippedExisting && res.blobsSkippedExisting > 0) {
    extras.push(tr("sync.extra.blobsCached", { count: res.blobsSkippedExisting }));
  }
  if (res.blobsDownloaded && res.blobsDownloaded > 0) {
    extras.push(tr("sync.extra.blobsDown", { count: res.blobsDownloaded }));
  }
  if (
    res.rawBytesUploaded &&
    res.rawBytesUploaded > 0 &&
    res.wireBytesUploaded !== undefined &&
    res.wireBytesUploaded >= 0
  ) {
    extras.push(
      tr("sync.extra.transfer", {
        raw: formatBytes(res.rawBytesUploaded),
        wire: formatBytes(res.wireBytesUploaded),
      }),
    );
  }
  if (res.manifestGeneration !== undefined) {
    extras.push(tr("sync.extra.manifestGen", { gen: res.manifestGeneration }));
  }
  if (extras.length > 0) {
    lines.push(`  ${pc.dim(extras.join(" · "))}`);
  }
  if (res.missingLocalBlobs && res.missingLocalBlobs.length > 0) {
    lines.push(
      `  ${pc.yellow(tr("common.warning"))} ${res.missingLocalBlobs.length} referenced blob(s) missing from local cache during push (${res.missingLocalBlobs.slice(0, 3).map((s) => s.slice(0, 10)).join(", ")}).`,
    );
  }
  if (res.missingRemoteBlobs && res.missingRemoteBlobs.length > 0) {
    lines.push(
      `  ${pc.yellow(tr("common.warning"))} ${res.missingRemoteBlobs.length} referenced blob(s) missing on remote "${res.remoteName}" (${res.missingRemoteBlobs.slice(0, 3).map((s) => s.slice(0, 10)).join(", ")}).`,
    );
  }
  return lines.join("\n");
}

export function formatBidirectionalSyncOutput(
  res: BidirectionalSyncResult,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  const lines = [
    formatSyncResultOutput("Pull", res.pull, locale),
    formatSyncResultOutput("Push", res.push, locale),
  ];
  if (res.diverged) {
    lines.push(
      pc.yellow(
        tr("sync.divergedHint", { branch: res.deviceBranchCreated ?? res.branch }),
      ),
    );
  }
  return lines.join("\n");
}

export function formatMergeOutput(
  result: ReconcileBranchesResult,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());

  if (result.status === "up_to_date") {
    return pc.dim(
      tr("merge.upToDate", {
        ref: result.theirsRef,
        sha: result.theirsCommit.slice(0, 7),
      }),
    );
  }

  if (result.status === "skipped_dirty") {
    return pc.yellow(tr("merge.skippedDirty"));
  }

  if (result.status === "fast_forwarded") {
    const lines = [
      pc.green(
        tr("merge.fastForwarded", {
          branch: result.oursBranch,
          ref: result.theirsRef,
          sha: result.shortSha ?? result.theirsCommit.slice(0, 7),
        }),
      ),
      result.sessionsTouched.length > 0
        ? tr("merge.sessionsUpdated", {
            count: result.sessionsTouched.length,
            sessions: result.sessionsTouched.join(", "),
          })
        : tr("merge.sessionsUpdatedNone"),
    ];
    return lines.join("\n");
  }

  const header =
    result.status === "dry_run"
      ? pc.cyan(
          pc.bold(
            tr("merge.dryRun", {
              ref: result.theirsRef,
              branch: result.oursBranch,
            }),
          ),
        )
      : pc.green(
          pc.bold(
            tr("merge.merged", {
              ref: result.theirsRef,
              branch: result.oursBranch,
              sha: result.shortSha ?? "",
            }),
          ),
        );

  const lines: string[] = [
    header,
    tr("merge.commits", {
      ours: pc.yellow(result.oursCommit.slice(0, 7)),
      theirs: pc.yellow(result.theirsCommit.slice(0, 7)),
    }),
  ];

  if (result.baseCommit) {
    lines.push(pc.dim(tr("merge.base", { sha: result.baseCommit.slice(0, 7) })));
  }

  lines.push(tr("merge.conflictsResolved", { count: result.conflictsResolved }));
  for (const r of result.resolutions.slice(0, 12)) {
    lines.push(`    ${pc.cyan("•")} ${r.path} ${pc.dim(`[${r.chosenSide}]`)} — ${r.detail}`);
  }
  if (result.resolutions.length > 12) {
    lines.push(pc.dim(`    … +${result.resolutions.length - 12}`));
  }

  lines.push(
    result.sessionsTouched.length > 0
      ? tr("merge.sessionsUpdated", {
          count: result.sessionsTouched.length,
          sessions: result.sessionsTouched.join(", "),
        })
      : tr("merge.sessionsUpdatedNone"),
  );

  if (result.mergeRecordsWritten.length > 0) {
    lines.push(pc.dim(tr("merge.recordsWritten", { count: result.mergeRecordsWritten.length })));
  }

  return lines.join("\n");
}

export function formatDaemonStatusOutput(
  report: DaemonStatusReport,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  const statusBadge = report.running
    ? report.state?.paused
      ? pc.yellow(tr("daemon.paused"))
      : pc.green(tr("daemon.running"))
    : pc.dim(tr("daemon.stopped"));
  const lines = [`${pc.bold("huma daemon")}: ${statusBadge}`];
  if (report.pid !== null) {
    lines.push(`${tr("daemon.pid")}${pc.cyan(String(report.pid))}`);
  }
  if (report.state) {
    if (report.state.phase) {
      const phaseKey = `daemon.phase.${report.state.phase}` as MessageKey;
      const phaseText = tr(phaseKey);
      const coloredPhase =
        report.state.phase === "error"
          ? pc.red(phaseText)
          : report.state.phase === "paused"
            ? pc.yellow(phaseText)
            : report.state.phase === "uploading" || report.state.phase === "snapshotting"
              ? pc.cyan(phaseText)
              : pc.dim(phaseText);
      lines.push(tr("daemon.phase", { phase: coloredPhase }));
    }
    lines.push(tr("daemon.interval", { seconds: Math.round(report.state.intervalMs / 1000) }));
    const idleSec = report.state.idleSeconds ?? 60;
    lines.push(
      idleSec > 0
        ? tr("daemon.idleThreshold", { seconds: idleSec })
        : tr("daemon.idleImmediate"),
    );
    lines.push(
      tr("daemon.remote", {
        remote: report.state.remoteName
          ? pc.cyan(report.state.remoteName)
          : pc.dim(tr("common.none")),
        autoPush: report.state.autoPush ? tr("common.on") : tr("common.off"),
      }),
    );
    if (report.state.pendingUpload || (report.state.pendingUploadCommits ?? 0) > 0) {
      lines.push(
        pc.yellow(
          tr("daemon.pendingUpload", {
            commits: Math.max(1, report.state.pendingUploadCommits ?? 1),
          }),
        ),
      );
    }
    if ((report.state.trackedSessionsCount ?? 0) > 0) {
      lines.push(tr("daemon.sessionsTracked", { count: report.state.trackedSessionsCount }));
    }
    lines.push(
      tr("daemon.stats", {
        ticks: report.state.totalTicks,
        commits: report.state.totalCommits,
        syncs: report.state.totalSyncs,
      }),
    );
    if (report.state.lastTickAt) {
      lines.push(tr("daemon.lastTick", { time: report.state.lastTickAt }));
    }
    if (report.state.lastUploadAt) {
      lines.push(tr("daemon.lastUpload", { time: report.state.lastUploadAt }));
    }
    if (report.state.lastError) {
      lines.push(`  ${pc.red(tr("daemon.lastError"))} ${report.state.lastError}`);
    }
  }
  lines.push(`${tr("daemon.logFile")}${pc.dim(report.logPath)}`);
  return lines.join("\n");
}

export function formatAutostartStatusOutput(
  status: AutostartStatusResult,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  const lines = [pc.bold(tr("autostart.statusHeading"))];
  if (!status.supported) {
    lines.push(`  ${pc.yellow(tr("autostart.unsupported", { platform: status.platform }))}`);
  }

  const formatEntry = (
    labelPrefix: string,
    entry: {
      installed: boolean;
      loaded: boolean | null;
      plistPath: string;
      idleSeconds?: number | null;
    },
  ): string => {
    const instBadge = entry.installed
      ? pc.green(tr("autostart.stateInstalled"))
      : pc.dim(tr("autostart.stateNotInstalled"));
    const loadedPart =
      entry.loaded === true
        ? ` (${pc.green(tr("autostart.stateLoaded"))})`
        : entry.loaded === false
          ? ` (${pc.yellow(tr("autostart.stateNotLoaded"))})`
          : "";
    const idlePart =
      entry.idleSeconds !== undefined && entry.idleSeconds !== null
        ? pc.dim(` · idle=${entry.idleSeconds}s`)
        : "";
    const pathPart = entry.installed ? pc.dim(` · ${entry.plistPath}`) : "";
    return `${labelPrefix}${instBadge}${loadedPart}${idlePart}${pathPart}`;
  };

  lines.push(formatEntry(tr("autostart.daemonLabel"), status.daemon));
  lines.push(formatEntry(tr("autostart.menubarLabel"), status.menubar));
  return lines.join("\n");
}

export function formatMenubarStatusOutput(
  report: MenubarStatusReport,
  locale?: HumaLocale,
  extra?: { compiled?: boolean },
): string {
  const tr = createTranslator(locale ?? getLocale());
  const statusBadge = !report.supported
    ? pc.yellow(tr("bar.unsupported", { platform: process.platform }))
    : report.running
      ? pc.green(tr("bar.running"))
      : pc.dim(tr("bar.stopped"));
  const lines = [`${pc.bold(tr("bar.heading"))}: ${statusBadge}`];
  if (report.pid !== null) {
    lines.push(`${tr("bar.pid")}${pc.cyan(String(report.pid))}`);
  }
  if (extra?.compiled) {
    lines.push(pc.cyan(tr("bar.compiledFresh")));
  }
  const cacheLabel = report.binaryCached
    ? pc.green(tr("bar.cached"))
    : pc.dim(tr("bar.notCompiled"));
  lines.push(`${tr("bar.binary")}${pc.dim(report.binaryPath)} (${cacheLabel})`);
  lines.push(`${tr("bar.logFile")}${pc.dim(report.logPath)}`);
  return lines.join("\n");
}

export function formatLogOutput(
  entries: HumaLogEntry[],
  oneline: boolean,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  if (entries.length === 0) {
    return pc.dim(tr("log.empty"));
  }

  if (oneline) {
    return entries
      .map((e) => {
        const badges = formatLogBadges(e);
        return `${pc.yellow(e.shortSha)}${badges} ${e.subject} ${pc.dim(`(${e.authoredAt.slice(0, 10)})`)}`;
      })
      .join("\n");
  }

  const blocks: string[] = [];
  for (const e of entries) {
    const badges = formatLogBadges(e);
    const lines: string[] = [];
    lines.push(`${pc.yellow(tr("log.commit", { sha: e.sha }))}${badges}`);
    const device = e.trailers["Huma-Device"];
    const authorLine = device
      ? `${e.authorName} <${e.authorEmail}> · ${tr("log.device", { device })}`
      : `${e.authorName} <${e.authorEmail}>`;
    lines.push(pc.dim(tr("log.author", { author: authorLine })));
    lines.push(pc.dim(tr("log.date", { date: e.authoredAt })));
    lines.push("");
    lines.push(`    ${pc.bold(e.subject)}`);
    if (e.sessionsTouched.length > 0) {
      lines.push(pc.dim(tr("log.sessions", { sessions: e.sessionsTouched.join(", ") })));
    } else if (e.projectsTouched.length > 0) {
      lines.push(pc.dim(tr("log.projects", { projects: e.projectsTouched.join(", ") })));
    }
    blocks.push(lines.join("\n"));
  }
  return blocks.join("\n\n");
}

function formatLogBadges(entry: HumaLogEntry): string {
  const parts: string[] = [];
  for (const b of entry.branches) {
    parts.push(pc.green(b));
  }
  for (const cp of entry.checkpoints) {
    parts.push(pc.magenta(`checkpoint:${cp}`));
  }
  if (parts.length === 0) {
    return "";
  }
  return ` (${parts.join(", ")})`;
}

export function formatDiffOutput(
  diff: SemanticDiffResult,
  raw: boolean,
  locale?: HumaLocale,
): string {
  const tr = createTranslator(locale ?? getLocale());
  if (raw) {
    return diff.rawDiff.trim().length > 0
      ? diff.rawDiff.trimEnd()
      : pc.dim(tr("diff.noRawDiff"));
  }

  if (!diff.hasChanges) {
    return pc.dim(tr("diff.noChanges", { refA: diff.refA, refB: diff.refB }));
  }

  const lines: string[] = [];
  lines.push(
    `${pc.bold(tr("diff.heading"))} ${pc.yellow(diff.refA)} → ${pc.yellow(diff.refB)} ${pc.dim(tr("diff.filesCount", { count: diff.totalFilesChanged }))}`,
  );
  if (diff.mergeBase) {
    lines.push(pc.dim(tr("diff.mergeBase", { sha: diff.mergeBase.slice(0, 7) })));
  }

  for (const project of diff.projects) {
    lines.push("");
    const pName = project.metaAfter?.name ?? project.metaBefore?.name ?? project.fingerprint;
    lines.push(
      `${formatKindBadge(project.kind)} ${pc.bold(tr("diff.project", { name: pName }))} ${pc.dim(`[${project.fingerprint}]`)}`,
    );

    for (const session of project.sessions) {
      lines.push(
        `  ${formatKindBadge(session.kind)} ${pc.bold(tr("diff.session", { slug: session.sessionSlug }))} — ${session.title}`,
      );

      for (const change of session.metaChanges) {
        lines.push(
          `    ${pc.cyan(tr("diff.meta"))} ${change.field}: ${pc.red(JSON.stringify(change.before))} → ${pc.green(JSON.stringify(change.after))}`,
        );
      }

      if (session.turns.length > 0) {
        lines.push(`    ${pc.bold(tr("diff.turns", { count: session.turns.length }))}`);
        for (const turn of session.turns) {
          const turnObj = turn.after ?? turn.before;
          const seq = turnObj ? `#${String(turnObj.sequence).padStart(4, "0")}` : turn.filename;
          const role = turnObj ? turnObj.role : "unknown";
          const typeTag = turnObj && turnObj.type !== "message" ? `/${turnObj.type}` : "";
          const model = turnObj?.model ? pc.dim(` (${turnObj.model})`) : "";
          const dev = turnObj ? pc.dim(` @${turnObj.sourceDevice}`) : "";
          lines.push(
            `      ${formatKindSign(turn.kind)} ${pc.cyan(seq)} [${role}${typeTag}]${model}${dev} ${turn.contentPreview}`,
          );
        }
      }

      if (session.artifacts.length > 0) {
        lines.push(`    ${pc.bold(tr("diff.artifacts", { count: session.artifacts.length }))}`);
        for (const a of session.artifacts) {
          const blobTag = a.isBlobPointer ? pc.magenta(" [blob]") : "";
          const sizeInfo =
            a.kind === "added"
              ? formatBytes(a.afterSizeBytes)
              : a.kind === "deleted"
                ? formatBytes(a.beforeSizeBytes)
                : `${formatBytes(a.beforeSizeBytes)} → ${formatBytes(a.afterSizeBytes)}`;
          lines.push(
            `      ${formatKindSign(a.kind)} ${a.artifactName}${blobTag} ${pc.dim(`(${sizeInfo})`)}`,
          );
        }
      }

      if (session.contextChanged) {
        lines.push(`    ${pc.bold(tr("diff.context"))} ${pc.yellow(tr("diff.contextUpdated"))}`);
      }

      if (session.mergesAdded.length > 0) {
        lines.push(`    ${pc.bold(tr("diff.merges", { count: session.mergesAdded.length }))}`);
        for (const m of session.mergesAdded) {
          lines.push(`      ${pc.green("+")} ${m.id} (${m.strategy}): ${m.summary}`);
        }
      }
    }
  }

  if (diff.otherFiles.length > 0) {
    lines.push("");
    lines.push(pc.bold(tr("diff.otherFiles")));
    for (const f of diff.otherFiles) {
      lines.push(`  ${pc.dim(f.status)} ${f.path}`);
    }
  }

  return lines.join("\n");
}

function formatKindBadge(kind: "added" | "modified" | "deleted"): string {
  if (kind === "added") return pc.green("[+]");
  if (kind === "deleted") return pc.red("[-]");
  return pc.yellow("[~]");
}

function formatKindSign(kind: "added" | "modified" | "deleted"): string {
  if (kind === "added") return pc.green("+");
  if (kind === "deleted") return pc.red("-");
  return pc.yellow("~");
}
