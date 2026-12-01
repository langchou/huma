import pc from "picocolors";
import type {
  BranchInfo,
  DaemonStatusReport,
  SemanticDiffResult,
  SessionSummary,
  HumaLogEntry,
  HumaStatusResult,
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

export function formatHarnessDetections(results: HarnessDetectionResult[]): string[] {
  return results.map((r) => {
    const icon = r.detected ? pc.green("●") : pc.dim("○");
    const status = r.detected ? pc.green("detected") : pc.dim("not found");
    const dirPart = r.dataDir ? pc.dim(` (${r.dataDir})`) : "";
    return `  ${icon} ${r.displayName.padEnd(28)} ${status}${dirPart}`;
  });
}

export function formatStatusOutput(
  status: HumaStatusResult,
  showAll: boolean,
  liveSessions?: LiveSessionStatus[],
): string {
  const lines: string[] = [];
  const branchLabel = status.branch ? pc.cyan(status.branch) : pc.yellow("(detached HEAD)");
  const headLabel = status.headShortSha ? pc.dim(`@ ${status.headShortSha}`) : pc.dim("(unborn)");

  lines.push(`${pc.bold("huma")} on branch ${branchLabel} ${headLabel}`);
  lines.push(pc.dim(`  Home: ${status.humaHome}  Device: ${status.deviceId}`));
  lines.push("");

  if (status.currentProject) {
    const p = status.currentProject;
    const regBadge = status.currentProjectRegistered
      ? pc.green("tracked")
      : pc.dim("not yet tracked");
    lines.push(
      `${pc.bold("Project:")} ${pc.bold(p.name)} ${pc.dim(`[${p.fingerprint}]`)} (${regBadge})`,
    );
    if (p.gitRemoteUrl) {
      lines.push(pc.dim(`  Remote: ${p.gitRemoteUrl}`));
    }
    if (p.codeBranch || p.codeCommitSha) {
      const codeRef = [p.codeBranch, p.codeCommitSha?.slice(0, 7)].filter(Boolean).join(" @ ");
      lines.push(pc.dim(`  Code:   ${codeRef}`));
    }
    lines.push(
      pc.dim(
        `  Sessions: ${status.currentProjectSessions} in current project (${status.totalSessions} total across ${status.totalProjects} projects)`,
      ),
    );
    lines.push("");
  }

  if (status.isClean) {
    lines.push(pc.green("Working tree clean — no uncommitted session changes."));
  } else {
    lines.push(
      pc.yellow(
        `Uncommitted changes (${status.pending.totalFiles} file${status.pending.totalFiles === 1 ? "" : "s"}):`,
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
      if (bucket.turns > 0) parts.push(`${bucket.turns} turn(s)`);
      if (bucket.artifacts > 0) parts.push(`${bucket.artifacts} artifact(s)`);
      if (bucket.context > 0) parts.push(`${bucket.context} context`);
      if (bucket.metadata > 0) parts.push(`${bucket.metadata} meta`);
      if (bucket.other > 0) parts.push(`${bucket.other} other`);
      lines.push(`  ${pc.bold(fp)}: ${parts.join(", ")}`);
      for (const f of bucket.files.slice(0, 10)) {
        const code = `${f.indexStatus}${f.workTreeStatus}`.trim() || "?";
        lines.push(`    ${pc.yellow(code.padEnd(2))} ${pc.dim(f.path)}`);
      }
      if (bucket.files.length > 10) {
        lines.push(pc.dim(`    … and ${bucket.files.length - 10} more files`));
      }
    }

    if (!printedAny && projectEntries.length > 0) {
      lines.push(
        pc.dim(
          `  (No pending changes in current project; ${projectEntries.length} other project(s) have changes. Run with --all to inspect.)`,
        ),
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
      `${pc.bold("Live Harness Sessions")} ${pc.dim(`(${liveSessions.length} found, ${unsyncedCount} unsynced)`)}:`,
    );
    for (const item of liveSessions.slice(0, 12)) {
      const stateBadge =
        item.syncState === "synced"
          ? pc.green("[synced]")
          : item.syncState === "modified"
            ? pc.yellow("[modified]")
            : pc.cyan("[new]");
      const idShort = pc.dim(item.summary.conversationId.slice(0, 8));
      const steps =
        item.summary.stepCount !== undefined ? pc.dim(` · ${item.summary.stepCount} steps`) : "";
      lines.push(
        `  ${stateBadge} ${pc.cyan(`[${item.summary.harness}]`)} ${item.summary.title} ${idShort}${steps}`,
      );
    }
    if (liveSessions.length > 12) {
      lines.push(pc.dim(`  … and ${liveSessions.length - 12} more live sessions`));
    }
  }

  const harnessKeys = Object.entries(status.detectedHarnesses);
  if (harnessKeys.length > 0) {
    lines.push("");
    lines.push(pc.bold("Harnesses:"));
    for (const [name, info] of harnessKeys) {
      if (!info) continue;
      const icon = info.detected ? pc.green("●") : pc.dim("○");
      const label = info.detected ? pc.green("detected") : pc.dim("not detected");
      lines.push(`  ${icon} ${name.padEnd(14)} ${label}`);
    }
  }

  return lines.join("\n");
}

export function formatBranchesOutput(branches: BranchInfo[]): string {
  if (branches.length === 0) {
    return pc.dim("No branches yet.");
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
): string {
  if (sessions.length === 0 && liveOnly.length === 0) {
    return pc.dim("No sessions recorded or discovered yet.");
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
          ? ` ${pc.yellow("[live +updates]")}`
          : ` ${pc.green("[synced]")}`
        : "";
      const stats = pc.dim(
        `${s.turnCount} turn(s), ${s.artifactCount} artifact(s) · ${s.meta.sourceDevice} · ${s.meta.updatedAt.slice(0, 19).replace("T", " ")}`,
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
      lines.push(pc.bold("Untracked Live Harness Sessions:"));
    }
    for (const item of liveOnly) {
      const harnessBadge = pc.cyan(`[${item.summary.harness}]`);
      const stateBadge = pc.yellow("[untracked]");
      const idShort = pc.dim(item.summary.conversationId.slice(0, 8));
      const steps =
        item.summary.stepCount !== undefined ? `${item.summary.stepCount} step(s)` : "transcript";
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

export function formatCheckoutOutput(result: CheckoutActionResult): string {
  if (result.kind === "branch_switched") {
    return [
      `Switched to branch ${pc.green(pc.bold(result.branch.name))} ${pc.dim(`(${result.branch.shortSha})`)}`,
      pc.dim(`  ${result.sessionsOnBranch} session(s) visible on this branch`),
    ].join("\n");
  }

  const { snapshot, restore } = result;
  const createdInSidebar = restore.mode === "conversation-service" && Boolean(restore.conversationId);
  const restoredNative = restore.mode === "native";
  const header = createdInSidebar
    ? `${pc.green("Restored into Antigravity sidebar")} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`
    : restoredNative
      ? `${pc.green(`Restored native ${restore.harness} session`)} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`
      : `${pc.yellow("Prepared session handoff")} ${pc.bold(snapshot.meta.slug)} — ${snapshot.meta.title}`;

  const lines = [
    header,
    `  Ref:      ${pc.yellow(snapshot.ref)} ${pc.dim(`(${snapshot.commitSha.slice(0, 7)})`)}`,
    `  Project:  ${snapshot.projectMeta?.name ?? snapshot.projectFingerprint} ${pc.dim(`[${snapshot.projectFingerprint}]`)}`,
    `  Target:   ${pc.cyan(restore.harness)} ${pc.dim(`(mode: ${restore.mode})`)}`,
    `  Turns:    ${snapshot.turns.length} · Artifacts: ${restore.handoffBundle.artifacts.length}`,
  ];

  if (restore.conversationId) {
    lines.push(`  Conv ID:  ${pc.green(pc.bold(restore.conversationId))}`);
  }
  if (restore.nativePath) {
    lines.push(`  Native:   ${pc.cyan(restore.nativePath)}`);
  }
  if (restore.backupPath) {
    lines.push(`  Backup:   ${pc.dim(restore.backupPath)}`);
  }
  lines.push(`  Handoff:  ${restore.handoffBundle.handoffPath}`);
  if (restore.handoffBundle.missingBlobs.length > 0) {
    lines.push(
      `  ${pc.yellow("Warning:")} ${restore.handoffBundle.missingBlobs.length} blob artifact(s) not cached locally`,
    );
  }
  if (restoredNative && restore.harness === "antigravity") {
    lines.push("");
    lines.push(
      pc.yellow(
        "Important: Fully quit and reopen Antigravity if it is running so the sidebar reloads this conversation.",
      ),
    );
  } else if (!createdInSidebar && !restoredNative && restore.harness === "antigravity") {
    lines.push("");
    lines.push(
      pc.yellow(
        "Note: External terminals cannot directly add items to the Antigravity sidebar.",
      ),
    );
    lines.push(
      pc.dim(
        `  • Native mirror (scrollable history, experimental): \`huma checkout ${snapshot.meta.slug} --mode native\``,
      ),
    );
    lines.push(
      pc.dim(
        `  • Sidebar API restore: run \`huma setup antigravity\` once, then ask Antigravity to run \`huma checkout ${snapshot.meta.slug}\`.`,
      ),
    );
    lines.push(
      pc.dim(
        `  • Or resume directly in this terminal with \`huma checkout ${snapshot.meta.slug} --exec\`.`,
      ),
    );
  }
  if (restore.launchCommand && restore.mode !== "conversation-service") {
    lines.push("");
    lines.push(pc.bold("Continue in terminal:"));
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

export function formatRemotesOutput(remotes: ConfiguredRemote[]): string {
  if (remotes.length === 0) {
    return pc.dim(
      "No remotes configured. Run `huma mount cloudflare` or `huma remote add origin cf-r2://... | webdavs://... | r2://... | git@...`",
    );
  }
  return remotes
    .map((r) => {
      const def = r.isDefault ? pc.green("*") : " ";
      const kindBadge = formatTransportKindBadge(r.kind);
      const encNote = r.hasEncryptionPassphrase ? pc.green(" (encrypted)") : "";
      const authNote = r.hasStoredCredentials ? pc.dim(" (auth saved)") : "";
      const epNote = r.endpoint ? pc.dim(` endpoint=${r.endpoint}`) : "";
      return `${def} ${pc.bold(r.name.padEnd(14))} ${kindBadge} ${r.url}${epNote}${encNote}${authNote}`;
    })
    .join("\n");
}

export function formatSyncResultOutput(
  verb: "Push" | "Pull",
  res: StorageSyncResult,
): string {
  const kindBadge = formatTransportKindBadge(res.transportKind);
  const lines = [
    `${pc.bold(verb)} ${kindBadge} ${pc.bold(res.remoteName)}/${pc.cyan(res.branch)}`,
    `  ${res.diverged ? pc.yellow(res.message ?? "Diverged") : res.updated ? pc.green(res.message ?? "Updated") : pc.dim(res.message ?? "Up to date")}`,
  ];
  if (res.deviceBranchCreated) {
    lines.push(`  Device branch: ${pc.yellow(res.deviceBranchCreated)}`);
  }
  const extras: string[] = [];
  if (res.encrypted) extras.push("encrypted");
  if (res.blobsUploaded && res.blobsUploaded > 0) extras.push(`blobs up: ${res.blobsUploaded}`);
  if (res.blobsDownloaded && res.blobsDownloaded > 0) extras.push(`blobs down: ${res.blobsDownloaded}`);
  if (res.manifestGeneration !== undefined) extras.push(`manifest gen: ${res.manifestGeneration}`);
  if (extras.length > 0) {
    lines.push(`  ${pc.dim(extras.join(" · "))}`);
  }
  return lines.join("\n");
}

export function formatBidirectionalSyncOutput(res: BidirectionalSyncResult): string {
  const lines = [
    formatSyncResultOutput("Pull", res.pull),
    formatSyncResultOutput("Push", res.push),
  ];
  if (res.diverged) {
    lines.push(
      pc.yellow(
        `Heads diverged — local work is safely backed up on "${res.deviceBranchCreated ?? res.branch}". Run "huma merge" to reconcile.`,
      ),
    );
  }
  return lines.join("\n");
}

export function formatDaemonStatusOutput(report: DaemonStatusReport): string {
  const statusBadge = report.running ? pc.green("RUNNING") : pc.dim("STOPPED");
  const lines = [`${pc.bold("huma daemon")}: ${statusBadge}`];
  if (report.pid !== null) {
    lines.push(`  PID:       ${pc.cyan(String(report.pid))}`);
  }
  if (report.state) {
    lines.push(`  Interval:  ${Math.round(report.state.intervalMs / 1000)}s`);
    lines.push(
      `  Remote:    ${report.state.remoteName ? pc.cyan(report.state.remoteName) : pc.dim("(none)")} (auto-push: ${report.state.autoPush ? "on" : "off"})`,
    );
    lines.push(
      `  Stats:     ${report.state.totalTicks} tick(s), ${report.state.totalCommits} auto-commit(s), ${report.state.totalSyncs} remote sync(s)`,
    );
    if (report.state.lastTickAt) {
      lines.push(`  Last tick: ${report.state.lastTickAt}`);
    }
    if (report.state.lastError) {
      lines.push(`  ${pc.red("Last error:")} ${report.state.lastError}`);
    }
  }
  lines.push(`  Log file:  ${pc.dim(report.logPath)}`);
  return lines.join("\n");
}

export function formatLogOutput(entries: HumaLogEntry[], oneline: boolean): string {
  if (entries.length === 0) {
    return pc.dim("No commits found.");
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
    lines.push(`${pc.yellow(`commit ${e.sha}`)}${badges}`);
    const device = e.trailers["Huma-Device"];
    const authorLine = device
      ? `${e.authorName} <${e.authorEmail}> · device: ${device}`
      : `${e.authorName} <${e.authorEmail}>`;
    lines.push(pc.dim(`Author: ${authorLine}`));
    lines.push(pc.dim(`Date:   ${e.authoredAt}`));
    lines.push("");
    lines.push(`    ${pc.bold(e.subject)}`);
    if (e.sessionsTouched.length > 0) {
      lines.push(pc.dim(`    Sessions: ${e.sessionsTouched.join(", ")}`));
    } else if (e.projectsTouched.length > 0) {
      lines.push(pc.dim(`    Projects: ${e.projectsTouched.join(", ")}`));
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

export function formatDiffOutput(diff: SemanticDiffResult, raw: boolean): string {
  if (raw) {
    return diff.rawDiff.trim().length > 0 ? diff.rawDiff.trimEnd() : pc.dim("No differences.");
  }

  if (!diff.hasChanges) {
    return pc.dim(`No session differences between ${diff.refA} and ${diff.refB}.`);
  }

  const lines: string[] = [];
  lines.push(
    `${pc.bold("Session Diff:")} ${pc.yellow(diff.refA)} → ${pc.yellow(diff.refB)} ${pc.dim(`(${diff.totalFilesChanged} file(s))`)}`,
  );
  if (diff.mergeBase) {
    lines.push(pc.dim(`Merge base: ${diff.mergeBase.slice(0, 7)}`));
  }

  for (const project of diff.projects) {
    lines.push("");
    const pName = project.metaAfter?.name ?? project.metaBefore?.name ?? project.fingerprint;
    lines.push(
      `${formatKindBadge(project.kind)} ${pc.bold(`Project ${pName}`)} ${pc.dim(`[${project.fingerprint}]`)}`,
    );

    for (const session of project.sessions) {
      lines.push(
        `  ${formatKindBadge(session.kind)} ${pc.bold(`Session ${session.sessionSlug}`)} — ${session.title}`,
      );

      for (const change of session.metaChanges) {
        lines.push(
          `    ${pc.cyan("meta")} ${change.field}: ${pc.red(JSON.stringify(change.before))} → ${pc.green(JSON.stringify(change.after))}`,
        );
      }

      if (session.turns.length > 0) {
        lines.push(`    ${pc.bold(`Turns (${session.turns.length}):`)}`);
        for (const t of session.turns) {
          const turnObj = t.after ?? t.before;
          const seq = turnObj ? `#${String(turnObj.sequence).padStart(4, "0")}` : t.filename;
          const role = turnObj ? turnObj.role : "unknown";
          const typeTag = turnObj && turnObj.type !== "message" ? `/${turnObj.type}` : "";
          const model = turnObj?.model ? pc.dim(` (${turnObj.model})`) : "";
          const dev = turnObj ? pc.dim(` @${turnObj.sourceDevice}`) : "";
          lines.push(
            `      ${formatKindSign(t.kind)} ${pc.cyan(seq)} [${role}${typeTag}]${model}${dev} ${t.contentPreview}`,
          );
        }
      }

      if (session.artifacts.length > 0) {
        lines.push(`    ${pc.bold(`Artifacts (${session.artifacts.length}):`)}`);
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
        lines.push(`    ${pc.bold("Context:")} ${pc.yellow("context.md updated")}`);
      }

      if (session.mergesAdded.length > 0) {
        lines.push(`    ${pc.bold(`Merges (${session.mergesAdded.length}):`)}`);
        for (const m of session.mergesAdded) {
          lines.push(`      ${pc.green("+")} ${m.id} (${m.strategy}): ${m.summary}`);
        }
      }
    }
  }

  if (diff.otherFiles.length > 0) {
    lines.push("");
    lines.push(pc.bold("Other Repository Files:"));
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
