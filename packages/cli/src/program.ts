import { readFileSync } from "node:fs";
import { basename, resolve } from "node:path";
import { createInterface } from "node:readline/promises";
import { Command } from "commander";
import pc from "picocolors";
import {
  type CheckoutActionResult,
  checkoutRefOrSession,
  createDefaultAdapterRegistry,
  discoverLiveSessions,
  ingestLiveSessions,
  type LiveSessionStatus,
  type RestoreSessionOptions,
} from "@huma/adapters";
import {
  DEFAULT_DAEMON_IDLE_SECONDS,
  deleteRemoteCredential,
  getResourceProfileTuning,
  GLOBAL_PROJECT_FINGERPRINT,
  type HarnessType,
  HarnessTypeSchema,
  HumaConfigSchema,
  reconcileBranches,
  RemoteQuotaOnExceedSchema,
  type RemoteQuotaPreset,
  RemoteQuotaPresetSchema,
  type ResourceProfile,
  ResourceProfileSchema,
  resolveProjectIdentity,
  HumaRepository,
  TurnRoleSchema,
} from "@huma/core";
import {
  addRemote,
  createStorageTransport,
  deleteRemoteEncryptionPassphrase,
  fetchMissingBlobsFromRemotes,
  formatQuotaBytes,
  getRemoteQuota,
  listConfiguredRemotes,
  parseGoogleDesktopClientJson,
  type RemoteQuotaReport,
  type RemoteRotateResult,
  removeRemote,
  type ResolvedRemoteQuotaPolicy,
  resolveRemoteName,
  rotateRemote,
  setRemoteQuota,
  setRemoteUrl,
  type StorageSyncResult,
  syncWithRemote,
} from "@huma/storage";
import {
  getLaunchAgentAutostartStatus,
  installLaunchAgentAutostart,
  uninstallLaunchAgentAutostart,
} from "./autostart.ts";
import { prepareCloudflareR2Bucket } from "./cf-mount.ts";
import { prepareGoogleDriveMount } from "./gdrive-mount.ts";
import {
  buildUninstallPlan,
  executeUninstall,
  type UninstallResult,
} from "./uninstall.ts";
import {
  getDaemonStatus,
  pauseDaemon,
  resumeDaemon,
  runDaemonForeground,
  runDaemonTick,
  startDetachedDaemon,
  stopDaemonProcess,
  triggerDaemonSyncNow,
} from "./daemon.ts";
import {
  formatAutostartStatusOutput,
  formatBidirectionalSyncOutput,
  formatBranchesOutput,
  formatCheckoutOutput,
  formatDaemonStatusOutput,
  formatDiffOutput,
  formatHarnessDetections,
  formatLogOutput,
  formatMergeOutput,
  formatRemotesOutput,
  formatSessionsOutput,
  formatStatusOutput,
  formatSyncResultOutput,
} from "./format.ts";
import {
  getLocale,
  type MessageKey,
  normalizeLocale,
  readConfigLanguage,
  resolveLocale,
  resolveLocaleWithSource,
  setLocale,
  SUPPORTED_LOCALES,
  t,
} from "./i18n.ts";
import { installAntigravitySkill, uninstallAntigravitySkill } from "./setup.ts";
import {
  CURRENT_VERSION,
  formatSelfUpdateOutput,
  maybeNotifyUpdate,
  performSelfUpdate,
} from "./update.ts";

export interface GlobalCliOptions {
  home?: string;
  harnessHome?: string;
  cwd?: string;
  lang?: string;
  json?: boolean;
}

function getGlobalOptions(cmd: Command): GlobalCliOptions {
  return cmd.optsWithGlobals<GlobalCliOptions>();
}

function getRepo(opts: GlobalCliOptions): HumaRepository {
  return new HumaRepository({ humaHome: opts.home });
}

function getRegistry(opts: GlobalCliOptions) {
  const harnessHome = opts.harnessHome ?? process.env.HUMA_HARNESS_HOME;
  return createDefaultAdapterRegistry({
    homeDir: harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : undefined,
  });
}

function getCwd(opts: GlobalCliOptions): string {
  return opts.cwd ? resolve(opts.cwd) : process.cwd();
}

function jsonSafeReplacer(_key: string, value: unknown): unknown {
  if (value instanceof Uint8Array) {
    return { type: "Uint8Array", byteLength: value.byteLength };
  }
  return value;
}

export function sanitizeCheckoutResultForJson(result: CheckoutActionResult): unknown {
  if (result.kind !== "session_restored") {
    return result;
  }
  return {
    ...result,
    snapshot: {
      ...result.snapshot,
      artifacts: result.snapshot.artifacts.map((art) => ({
        relativeName: art.relativeName,
        isBlobPointer: art.isBlobPointer,
        ...(art.pointer ? { pointer: art.pointer } : {}),
        missingBlob: Boolean(art.missingBlob),
        sizeBytes: art.content?.byteLength ?? art.pointer?.sizeBytes ?? 0,
      })),
    },
  };
}

function emitOutput(data: unknown, text: string, asJson?: boolean): void {
  const payload = asJson ? `${JSON.stringify(data, jsonSafeReplacer, 2)}\n` : `${text}\n`;
  process.stdout.write(payload);
}

function renderQuotaProgressBar(percent: number, width = 20): string {
  const clamped = Math.max(0, Math.min(100, percent));
  const filled = Math.round((clamped / 100) * width);
  const bar = `${"█".repeat(filled)}${"░".repeat(Math.max(0, width - filled))}`;
  return `[${bar}]`;
}

function formatOpsCount(count: number): string {
  if (count >= 1_000_000) {
    return `${(count / 1_000_000).toFixed(count % 1_000_000 === 0 ? 0 : 1)}M`;
  }
  if (count >= 1_000) {
    return `${(count / 1_000).toFixed(count % 1_000 === 0 ? 0 : 1)}K`;
  }
  return String(count);
}

function formatQuotaPolicyLines(policy: ResolvedRemoteQuotaPolicy): string[] {
  const capLabel = policy.maxBytes !== null ? formatQuotaBytes(policy.maxBytes) : "unlimited";
  const maxAge =
    policy.rotate.maxAgeDays !== undefined
      ? t("quota.maxAgeSuffix", { days: policy.rotate.maxAgeDays })
      : "";
  return [
    pc.bold(t("quota.policyHeading")),
    t("quota.policySummary", {
      preset: policy.preset,
      cap: capLabel,
      warnPercent: policy.warnPercent,
      onExceed: policy.onExceed,
    }),
    t("quota.rotateSummary", {
      compact: policy.rotate.compactBundles ? t("common.on") : t("common.off"),
      keep: policy.rotate.keepRecentBundles,
      pruneOrphans: policy.rotate.pruneOrphanBlobs ? t("common.on") : t("common.off"),
      evictOldest: policy.rotate.evictOldestBlobs ? t("common.on") : t("common.off"),
      targetPercent: policy.rotate.targetPercent,
      maxAge,
    }),
  ];
}

function formatRemoteQuotaOutput(report: RemoteQuotaReport): string {
  const lines: string[] = [
    pc.bold(
      t("quota.header", {
        remote: report.remoteName,
        kind: report.kind,
        url: report.remoteUrl,
      }),
    ),
  ];

  if (!report.supported) {
    lines.push(
      pc.yellow(
        t("quota.unsupported", {
          reason: report.reason ?? report.kind,
        }),
      ),
    );
    lines.push("", ...formatQuotaPolicyLines(report.policy));
    return lines.join("\n");
  }

  lines.push(
    t("quota.used", {
      used: pc.bold(formatQuotaBytes(report.totalUsedBytes)),
      gen: report.manifestGeneration,
    }),
  );

  if (report.freeTier) {
    const pct = report.freeTier.usagePercent;
    const bar = renderQuotaProgressBar(pct);
    const coloredBar = pct >= 95 ? pc.red(bar) : pct >= 80 ? pc.yellow(bar) : pc.green(bar);
    if (report.freeTier.provider === "google-drive") {
      lines.push(
        t("quota.freeTierGdrive", {
          bar: coloredBar,
          percent: pct.toFixed(2),
          used: formatQuotaBytes(report.totalUsedBytes),
          limit: formatQuotaBytes(report.freeTier.storageLimitBytes),
          safeCap: formatQuotaBytes(report.freeTier.safeRecommendedCapBytes),
        }),
      );
    } else {
      lines.push(
        t("quota.freeTierR2", {
          bar: coloredBar,
          percent: pct.toFixed(2),
          used: formatQuotaBytes(report.totalUsedBytes),
          limit: formatQuotaBytes(report.freeTier.storageLimitBytes),
          safeCap: formatQuotaBytes(report.freeTier.safeRecommendedCapBytes),
        }),
      );
      lines.push(
        pc.dim(
          t("quota.freeTierR2Ops", {
            classA: formatOpsCount(report.freeTier.classALimitMonthly),
            classB: formatOpsCount(report.freeTier.classBLimitMonthly),
          }),
        ),
      );
    }
  }

  if (report.policy.maxBytes !== null && report.capUsagePercent !== null) {
    const pct = report.capUsagePercent;
    const bar = renderQuotaProgressBar(pct);
    const coloredBar = report.overCap ? pc.red(bar) : report.overWarning ? pc.yellow(bar) : pc.cyan(bar);
    lines.push(
      t("quota.capUsage", {
        bar: coloredBar,
        percent: pct.toFixed(2),
        used: formatQuotaBytes(report.totalUsedBytes),
        limit: formatQuotaBytes(report.policy.maxBytes),
      }),
    );
  } else {
    lines.push(pc.dim(t("quota.capUnlimited")));
  }

  if (report.overCap) {
    lines.push(pc.red(pc.bold(t("quota.overCap"))));
  } else if (report.overWarning) {
    lines.push(pc.yellow(t("quota.overWarning", { warnPercent: report.policy.warnPercent })));
  }

  lines.push(
    "",
    pc.bold(t("quota.breakdownHeading")),
    t("quota.bundles", {
      total: formatQuotaBytes(report.bundlesBytes),
      count: report.bundleCount,
      active: formatQuotaBytes(report.activeBundlesBytes),
      superseded: formatQuotaBytes(report.supersededBundlesBytes),
      supersededCount: report.supersededBundleCount,
    }),
    t("quota.blobs", {
      total: formatQuotaBytes(report.blobsBytes),
      count: report.blobCount,
      referenced: formatQuotaBytes(report.referencedBlobsBytes),
      orphan: formatQuotaBytes(report.orphanBlobsBytes),
      orphanCount: report.orphanBlobCount,
    }),
    t("quota.manifest", {
      size: formatQuotaBytes(report.manifestBytes),
      refs: report.activeRefCount,
    }),
    t("quota.reclaimable", {
      size:
        report.reclaimableBytes > 0
          ? pc.green(formatQuotaBytes(report.reclaimableBytes))
          : pc.dim(formatQuotaBytes(0)),
    }),
  );

  if (report.unfetchedRefs.length > 0) {
    lines.push(
      pc.yellow(
        t("quota.unfetchedWarning", {
          count: report.unfetchedRefs.length,
          refs: report.unfetchedRefs.join(", "),
          remote: report.remoteName,
        }),
      ),
    );
  }

  lines.push("", ...formatQuotaPolicyLines(report.policy));
  return lines.join("\n");
}

function formatRemoteRotateOutput(result: RemoteRotateResult): string {
  if (!result.supported) {
    return pc.yellow(
      t("rotate.unsupported", {
        reason: result.reason ?? result.kind,
      }),
    );
  }

  const lines: string[] = [
    result.dryRun
      ? pc.cyan(pc.bold(t("rotate.dryRunHeader", { remote: result.remoteName })))
      : pc.green(pc.bold(t("rotate.appliedHeader", { remote: result.remoteName }))),
    t("rotate.usageDelta", {
      before: formatQuotaBytes(result.beforeBytes),
      after: formatQuotaBytes(result.afterBytes),
      freed:
        result.freedBytes > 0
          ? pc.green(formatQuotaBytes(result.freedBytes))
          : pc.dim(formatQuotaBytes(0)),
    }),
  ];

  const anyStageActed =
    result.bundlesRemoved > 0 ||
    Boolean(result.compactedBundleKey) ||
    result.orphanBlobsRemoved > 0 ||
    result.evictedBlobsRemoved > 0;

  if (!anyStageActed) {
    lines.push(pc.dim(t("rotate.nothingToReclaim")));
  } else {
    lines.push(
      t("rotate.bundlesStage", {
        count: result.bundlesRemoved,
        freed: formatQuotaBytes(result.bundlesFreedBytes),
        compacted: result.compactedBundleKey
          ? t("rotate.compactedSuffix", { key: result.compactedBundleKey })
          : "",
      }),
      t("rotate.orphansStage", {
        count: result.orphanBlobsRemoved,
        freed: formatQuotaBytes(result.orphanBlobsFreedBytes),
      }),
    );
    if (result.evictedBlobsRemoved > 0) {
      lines.push(
        pc.yellow(
          t("rotate.evictedStage", {
            count: result.evictedBlobsRemoved,
            freed: formatQuotaBytes(result.evictedBlobsFreedBytes),
          }),
        ),
      );
    }
  }

  if (result.skippedUnfetchedRefs.length > 0) {
    lines.push(
      pc.yellow(
        t("rotate.skippedUnfetched", {
          count: result.skippedUnfetchedRefs.length,
          refs: result.skippedUnfetchedRefs.join(", "),
        }),
      ),
    );
  }

  return lines.join("\n");
}

function formatSyncQuotaExtras(res: StorageSyncResult): string[] {
  const lines: string[] = [];
  if (res.rotation) {
    lines.push(
      pc.cyan(
        t("sync.autoRotated", {
          before: formatQuotaBytes(res.rotation.beforeBytes),
          after: formatQuotaBytes(res.rotation.afterBytes),
          freed: formatQuotaBytes(res.rotation.freedBytes),
          bundles: res.rotation.bundlesRemoved,
          orphans: res.rotation.orphanBlobsRemoved,
          evicted: res.rotation.evictedBlobsRemoved,
        }),
      ),
    );
  }
  if (res.quotaWarning) {
    lines.push(pc.yellow(`${t("common.warning")} ${res.quotaWarning}`));
  }
  return lines;
}

export function createProgram(): Command {
  const program = new Command();

  program
    .name("huma")
    .description(t("cli.description"))
    .version(CURRENT_VERSION, "-v, --version", "output the version number")
    .option("--home <path>", t("cli.opt.home"))
    .option("--harness-home <path>", t("cli.opt.harnessHome"))
    .option("--cwd <path>", t("cli.opt.cwd"))
    .option("--lang <locale>", t("cli.opt.lang"))
    .option("--json", t("cli.opt.json"));

  program.hook("preAction", (_thisCommand, actionCommand) => {
    const globals = getGlobalOptions(actionCommand);
    const configLang = readConfigLanguage(globals.home);
    if (globals.lang !== undefined) {
      const normalized = normalizeLocale(globals.lang);
      if (!normalized) {
        setLocale(resolveLocale({ configLang }));
        throw new Error(t("common.unsupportedLanguage", { value: globals.lang }));
      }
    }
    setLocale(resolveLocale({ flag: globals.lang, configLang }));
  });

  // huma init
  program
    .command("init")
    .description(t("cmd.init.desc"))
    .option("-b, --branch <name>", "Default branch name", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option("--blob-threshold <bytes>", "Large artifact blob pointer threshold in bytes")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const registry = getRegistry(globals);
      const { results, configEntries } = await registry.detectAll();

      const threshold = options.blobThreshold ? Number.parseInt(options.blobThreshold, 10) : undefined;
      if (threshold !== undefined && (!Number.isFinite(threshold) || threshold <= 0)) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "--blob-threshold",
            value: String(options.blobThreshold),
          }),
        );
      }

      const initResult = await repo.init({
        defaultBranch: options.branch,
        deviceId: options.deviceId,
        blobThresholdBytes: threshold,
        detectedHarnesses: configEntries,
      });

      const lines = [
        initResult.alreadyInitialized
          ? `${pc.yellow(t("init.alreadyInitialized"))} ${t("init.at")} ${pc.bold(initResult.paths.home)}`
          : `${pc.green(t("init.initialized"))} ${t("init.at")} ${pc.bold(initResult.paths.home)}`,
        t("init.repo", { path: initResult.paths.repoDir }),
        `${t("init.deviceId")}${pc.cyan(initResult.config.deviceId)}`,
        `${t("init.branch")}${pc.cyan(initResult.config.defaultBranch)}`,
        `${t("init.head")}${pc.yellow(initResult.headCommit?.slice(0, 7) ?? t("common.none"))}`,
        "",
        pc.bold(t("init.scannedHarnesses")),
        ...formatHarnessDetections(results),
      ];

      emitOutput({ ...initResult, scannedHarnesses: results }, lines.join("\n"), globals.json);
    });

  // huma mount (Zero-server 1-click browser OAuth cloud disk mount, e.g. `huma mount cloudflare`)
  program
    .command("mount")
    .alias("connect")
    .argument("[provider]", "Cloud provider to authorize via browser (default: cloudflare)", "cloudflare")
    .description(t("cmd.mount.desc"))
    .option("--bucket <name>", "Cloudflare R2 bucket name", "huma-storage")
    .option("--prefix <path>", "Optional object key prefix inside the bucket")
    .option("-r, --remote <name>", "Remote name to bind", "origin")
    .option("-b, --branch <name>", "Branch name to pull if sessions already exist", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (saved to 0600 credentials.json)",
    )
    .option("--relogin", "Force opening browser for a fresh Cloudflare OAuth login")
    .option("--no-pull", "Skip pulling existing sessions from the bucket after mounting")
    .option("--no-open", "Do not automatically open browser helper links")
    .action(async (provider, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const normalizedProvider = String(provider || "cloudflare").trim().toLowerCase();
      if (!["cloudflare", "cf", "r2", "cloudflare-r2"].includes(normalizedProvider)) {
        throw new Error(t("mount.unsupportedProvider", { provider: String(provider) }));
      }

      const repo = getRepo(globals);
      const registry = getRegistry(globals);
      const { results, configEntries } = await registry.detectAll();

      const initResult = await repo.init({
        defaultBranch: options.branch,
        deviceId: options.deviceId,
        detectedHarnesses: configEntries,
      });

      const prepared = await prepareCloudflareR2Bucket({
        bucketName: options.bucket,
        relogin: Boolean(options.relogin),
        openBrowser: options.open !== false && !globals.json,
        quiet: Boolean(globals.json),
        humaHome: repo.paths.home,
        log: globals.json ? () => {} : (line) => console.error(line),
      });

      const cleanPrefix = options.prefix ? String(options.prefix).replace(/^\/+|\/+$/g, "") : "";
      const cfUrl = cleanPrefix
        ? `cf-r2://${prepared.bucketName}/${cleanPrefix}`
        : `cf-r2://${prepared.bucketName}`;

      const remote = await setRemoteUrl(repo, options.remote, cfUrl, {
        passphrase: options.passphrase,
      });

      let pullResult = null;
      if (options.pull !== false) {
        const transport = createStorageTransport(repo, remote.name, undefined, undefined, {
          passphrase: options.passphrase,
        });
        pullResult = await transport.pull({
          branch: options.branch,
          passphrase: options.passphrase,
        });
      }

      const projects = repo.listProjects();
      const sessions = repo.listSessions({ all: true });
      const encSuffix = remote.hasEncryptionPassphrase ? pc.green(t("remotes.encrypted")) : "";

      const lines = [
        "",
        `${pc.green(pc.bold(t("mount.success")))}`,
        `${t("mount.remote")}${pc.bold(remote.name)} ${pc.yellow("[cf-r2]")} → ${remote.url}${encSuffix}`,
        `${t("mount.bucket")}${prepared.bucketName}${prepared.bucketCreated ? pc.green(t("mount.bucketNewlyCreated")) : pc.dim(t("mount.bucketExisting"))}`,
        `${t("mount.deviceId")}${pc.cyan(initResult.config.deviceId)}`,
        ...(pullResult
          ? [
              `${t("mount.pull")}${pullResult.updated ? pc.green(pullResult.message ?? t("mount.pullSynced")) : pc.dim(pullResult.message ?? t("mount.pullReady"))}`,
              t("mount.sessions", {
                projects: projects.length,
                sessions: sessions.length,
                blobs: pullResult.blobsDownloaded
                  ? t("mount.blobsFetched", { count: pullResult.blobsDownloaded })
                  : "",
              }),
            ]
          : []),
        "",
        pc.bold(t("common.nextSteps")),
        ...(sessions.length > 0
          ? [t("mount.next.list"), t("mount.next.checkout"), t("mount.next.daemon")]
          : [
              t("mount.next.sync"),
              t("mount.next.daemon"),
              remote.hasEncryptionPassphrase
                ? t("mount.next.otherDeviceEncrypted")
                : t("mount.next.otherDevice"),
            ]),
      ];

      emitOutput(
        {
          provider: "cloudflare",
          bucket: prepared.bucketName,
          bucketCreated: prepared.bucketCreated,
          authenticatedViaBrowser: prepared.authenticatedViaBrowser,
          remote,
          pull: pullResult,
          projectsCount: projects.length,
          sessionsCount: sessions.length,
          scannedHarnesses: results,
        },
        lines.join("\n"),
        globals.json,
      );
    });

  // huma logout
  program
    .command("logout")
    .argument("[remote]", "Remote name to clear stored credentials for")
    .description(t("cmd.logout.desc"))
    .action((remote, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const remoteName = resolveRemoteName(repo, remote);
      const removedCred = deleteRemoteCredential(repo.paths, remoteName);
      const removedPassphrase = deleteRemoteEncryptionPassphrase(repo.paths, remoteName);
      const removed = removedCred || removedPassphrase;
      emitOutput(
        {
          remote: remoteName,
          removed,
          removedCredentials: removedCred,
          removedPassphrase,
        },
        removed
          ? `${pc.green(t("logout.cleared"))} ${t("logout.forRemote")} ${pc.bold(remoteName)}`
          : pc.dim(t("logout.none", { remote: remoteName })),
        globals.json,
      );
    });

  // huma clone
  program
    .command("clone")
    .argument(
      "[url]",
      "Remote storage URL (omit if a remote is already configured)",
    )
    .description(t("cmd.clone.desc"))
    .option("-r, --remote <name>", "Remote name", "origin")
    .option("-b, --branch <name>", "Branch name to pull", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (saved when <url> is given)",
    )
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
    .option("--client-id <id>", "Google Drive OAuth 2.0 Client ID")
    .option("--client-secret <secret>", "Google Drive OAuth 2.0 Client Secret")
    .option("--refresh-token <token>", "Google Drive OAuth 2.0 Refresh Token")
    .option("--access-token <token>", "Google Drive OAuth 2.0 Access Token")
    .option("--client-json <path>", "Path to Google Cloud Desktop OAuth client JSON file")
    .action(async (url, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const registry = getRegistry(globals);
      const { results, configEntries } = await registry.detectAll();

      const initResult = await repo.init({
        defaultBranch: options.branch,
        deviceId: options.deviceId,
        detectedHarnesses: configEntries,
      });

      let remoteName: string;
      let remoteKind: string;
      let remoteUrlDisplay: string;
      let remoteObj = null;

      if (url) {
        let gdriveFromJson: { clientId: string; clientSecret?: string } | null = null;
        if (options.clientJson) {
          const rawJson = readFileSync(resolve(String(options.clientJson)), "utf-8");
          gdriveFromJson = parseGoogleDesktopClientJson(rawJson);
        }
        const effectivePassphrase =
          options.passphrase ?? process.env.HUMA_REMOTE_PASSPHRASE?.trim() ?? undefined;
        const configured = await setRemoteUrl(repo, options.remote, url.trim(), {
          username: options.username,
          password: options.password,
          bearerToken: options.token,
          accessKeyId: options.accessKey,
          secretAccessKey: options.secretKey,
          sessionToken: options.sessionToken,
          endpoint: options.endpoint,
          region: options.region,
          accountId: options.accountId,
          clientId: options.clientId ?? gdriveFromJson?.clientId,
          clientSecret: options.clientSecret ?? gdriveFromJson?.clientSecret,
          refreshToken: options.refreshToken,
          accessToken: options.accessToken,
          passphrase: effectivePassphrase,
        });
        remoteObj = configured;
        remoteName = configured.name;
        remoteKind = configured.kind;
        remoteUrlDisplay = configured.url;
      } else {
        remoteName = resolveRemoteName(repo, options.remote);
        const cfg = repo.loadConfig();
        const entry = cfg.remotes[remoteName]!;
        remoteKind = entry.kind;
        remoteUrlDisplay = entry.url;
      }

      const transport = createStorageTransport(repo, remoteName, undefined, undefined, {
        passphrase: options.passphrase,
      });
      const pullResult = await transport.pull({
        branch: options.branch,
        passphrase: options.passphrase,
      });
      const projects = repo.listProjects();
      const sessions = repo.listSessions({ all: true });

      const lines = [
        `${pc.green(t("clone.success"))} ${t("clone.into")} ${pc.bold(initResult.paths.home)}`,
        `${t("clone.remote")}${pc.bold(remoteName)} [${remoteKind}] → ${remoteUrlDisplay}`,
        `${t("clone.deviceId")}${pc.cyan(initResult.config.deviceId)}`,
        `${t("clone.pull")}${pullResult.diverged ? pc.yellow(pullResult.message ?? t("sync.status.diverged")) : pc.green(pullResult.message ?? t("clone.done"))}`,
        t("clone.synced", {
          projects: projects.length,
          sessions: sessions.length,
          blobs: pullResult.blobsDownloaded
            ? t("mount.blobsFetched", { count: pullResult.blobsDownloaded })
            : "",
        }),
        "",
        pc.bold(t("common.nextSteps")),
        t("mount.next.list"),
        t("clone.next.checkout"),
        t("mount.next.daemon"),
      ];

      emitOutput(
        {
          init: initResult,
          remote: remoteObj,
          pull: pullResult,
          projectsCount: projects.length,
          sessionsCount: sessions.length,
          scannedHarnesses: results,
        },
        lines.join("\n"),
        globals.json,
      );
    });

  // huma status
  program
    .command("status")
    .description(t("cmd.status.desc"))
    .option("-a, --all", "Show pending changes and live sessions across all projects")
    .option("--no-live", "Skip live harness session discovery")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const cwd = getCwd(globals);
      const status = await repo.status({ cwd, all: Boolean(options.all) });

      let liveSessions: LiveSessionStatus[] = [];
      if (options.live !== false) {
        const registry = getRegistry(globals);
        liveSessions = await discoverLiveSessions(registry, repo, {
          cwd,
          all: Boolean(options.all),
        });
      }

      emitOutput(
        { ...status, liveSessions },
        formatStatusOutput(status, Boolean(options.all), liveSessions),
        globals.json,
      );
    });

  // huma list
  program
    .command("list")
    .alias("ls")
    .description(t("cmd.list.desc"))
    .option("-a, --all", "List sessions across all projects")
    .option("-p, --project <fingerprint>", "Explicit project fingerprint")
    .option(
      "--harness <harness>",
      `Filter by harness (all 33 supported AI agents + manual: ${HarnessTypeSchema.options.join("|")})`,
    )
    .option("--live-only", "Show only live harness sessions")
    .option("--repo-only", "Show only sessions already recorded in ~/.huma/repo/")
    .option("--include-subagents", "Include child/subagent conversations from harnesses")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const cwd = getCwd(globals);
      const harnessFilter = options.harness ? HarnessTypeSchema.parse(options.harness) : undefined;

      let projectFingerprint: string | undefined = options.project;
      if (!projectFingerprint && !options.all) {
        const identity = await resolveProjectIdentity(cwd);
        projectFingerprint = identity.fingerprint;
      }

      let tracked = options.liveOnly
        ? []
        : repo.listSessions({
            projectFingerprint,
            all: Boolean(options.all),
          });
      if (harnessFilter) {
        tracked = tracked.filter((s) => s.meta.sourceHarness === harnessFilter);
      }

      const live = options.repoOnly
        ? []
        : await discoverLiveSessions(getRegistry(globals), repo, {
            cwd,
            projectFingerprint,
            all: Boolean(options.all),
            harness: harnessFilter,
            includeSubagents: Boolean(options.includeSubagents),
          });

      const liveByConvKey = new Map<string, LiveSessionStatus>();
      for (const item of live) {
        liveByConvKey.set(`${item.summary.harness}:${item.summary.conversationId}`, item);
      }

      const trackedConvKeys = new Set<string>(
        tracked
          .filter((s) => s.meta.sourceConversationId)
          .map((s) => `${s.meta.sourceHarness}:${s.meta.sourceConversationId}`),
      );
      const liveOnly = live.filter(
        (item) => !trackedConvKeys.has(`${item.summary.harness}:${item.summary.conversationId}`),
      );

      emitOutput(
        {
          projectFingerprint: projectFingerprint ?? null,
          sessions: tracked,
          liveSessions: live,
          untrackedLiveSessions: liveOnly,
        },
        formatSessionsOutput(tracked, liveOnly, liveByConvKey),
        globals.json,
      );
    });

  // huma commit
  program
    .command("commit")
    .description(t("cmd.commit.desc"))
    .option("-m, --message <message>", "Commit message")
    .option("-p, --project <fingerprint>", "Scope commit to a specific project fingerprint")
    .option("-s, --session <slug>", "Scope commit to a specific session slug")
    .option("--conversation <id>", "Ingest and commit a specific harness conversation ID (or prefix)")
    .option(
      "--harness <harness>",
      `Restrict live harness ingestion to a specific harness (all 33 supported AI agents + manual: ${HarnessTypeSchema.options.join("|")})`,
    )
    .option("--no-sync", "Do not ingest live harness sessions before committing")
    .option("--include-tool-results", "Include raw tool execution outputs when ingesting transcripts")
    .option("--include-full-transcript", "Include large raw transcript_full.jsonl mirrors (>512 KiB)")
    .option("--include-large-artifacts", "Include non-essential artifacts larger than 10 MiB")
    .option("--force-reingest", "Re-export and re-ingest live sessions even when unchanged")
    .option("--note <text>", "Append a manual user turn note before committing")
    .option("-a, --all", "Ingest and commit changes across all projects")
    .option("--allow-empty", "Allow creating an empty commit")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const cwd = getCwd(globals);
      const harnessFilter = options.harness ? HarnessTypeSchema.parse(options.harness) : undefined;

      let ingestion = null;
      const shouldIngest = options.sync !== false && !options.note;
      if (shouldIngest) {
        const registry = getRegistry(globals);
        ingestion = await ingestLiveSessions(registry, repo, {
          cwd: options.project || options.all ? undefined : cwd,
          projectFingerprint: options.project,
          all: Boolean(options.all),
          harness: harnessFilter,
          conversationId: options.conversation,
          includeToolResults: Boolean(options.includeToolResults),
          includeFullTranscript: options.includeFullTranscript ? true : undefined,
          includeLargeArtifacts: options.includeLargeArtifacts ? true : undefined,
          forceReingest: Boolean(options.forceReingest),
        });
      }

      // If ingesting a specific conversation across projects, stage that conversation's project
      const singleImported =
        options.conversation && ingestion && ingestion.imported.length === 1
          ? ingestion.imported[0]!
          : null;

      const result = await repo.commit({
        message: options.message,
        cwd: options.project || options.all || singleImported ? undefined : cwd,
        projectFingerprint: options.project ?? singleImported?.projectFingerprint,
        sessionSlug: options.session ?? singleImported?.session.slug,
        note: options.note,
        all: Boolean(options.all),
        allowEmpty: Boolean(options.allowEmpty),
      });

      const lines: string[] = [];
      if (ingestion && (ingestion.created > 0 || ingestion.updated > 0)) {
        lines.push(
          pc.cyan(
            t("commit.ingested", {
              created: ingestion.created,
              updated: ingestion.updated,
              turns: ingestion.totalTurnsAdded,
              artifacts: ingestion.totalArtifactsWritten,
            }),
          ),
        );
      }

      if (result.committed) {
        lines.push(
          `[${pc.cyan(result.branch ?? "HEAD")} ${pc.yellow(result.shortSha ?? "")}] ${result.message}`,
        );
        lines.push(`  ${pc.dim(t("commit.filesCommitted", { count: result.filesCommitted }))}`);
      } else {
        lines.push(pc.dim(t("commit.nothingToCommit")));
      }

      emitOutput({ ...result, ingestion }, lines.join("\n"), globals.json);
    });

  // huma setup
  const setupCmd = program
    .command("setup")
    .description(t("cmd.setup.desc"));

  setupCmd
    .command("antigravity")
    .description(t("cmd.setup.antigravity.desc"))
    .option("--uninstall", "Remove the installed huma Antigravity Skill")
    .action((options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const harnessHome = globals.harnessHome ?? process.env.HUMA_HARNESS_HOME;
      const res = options.uninstall
        ? uninstallAntigravitySkill(harnessHome)
        : installAntigravitySkill(harnessHome);

      const text =
        res.action === "installed"
          ? [
              `${pc.green(t("setup.antigravity.installed"))} ${t("setup.antigravity.at")} ${pc.bold(res.skillPath)}`,
              "",
              pc.bold(t("setup.antigravity.trySaying")),
              `  ${pc.cyan(t("setup.antigravity.example1"))}`,
              `  ${pc.cyan(t("setup.antigravity.example2"))}`,
            ].join("\n")
          : res.action === "uninstalled"
            ? `${pc.red(t("setup.antigravity.removed"))} (${res.skillPath})`
            : pc.dim(t("setup.antigravity.notInstalled", { path: res.skillPath }));

      emitOutput(res, text, globals.json);
    });

  // huma checkout
  program
    .command("checkout")
    .argument("<target>", "Session slug, <ref>:<slug>, conversation ID, branch, or checkpoint")
    .description(t("cmd.checkout.desc"))
    .option(
      "--to <harness>",
      `Target harness (any of the 33 supported AI agents or "handoff": ${HarnessTypeSchema.options.filter((h) => h !== "manual").join("|")}|handoff)`,
    )
    .option("-s, --session <slug>", "Session slug to restore when <target> is a Git ref")
    .option("-p, --project <fingerprint>", "Explicit project fingerprint")
    .option("--handoff-only", "Materialize portable HANDOFF.md bundle without calling live harness APIs")
    .option("--mode <mode>", "Restore mode (auto|native|conversation-service|handoff|agy-cli)")
    .option("--model <model>", "Model alias or ID when creating a new Antigravity conversation")
    .option("--project-id <id>", "Antigravity projectId override for ConversationService")
    .option("--out-dir <dir>", "Custom output directory for materialized handoff bundle")
    .option("--no-prompt", "Create empty conversation without submitting the initial handoff prompt")
    .option("-f, --force", "Overwrite existing native session files (.db / .pb / .jsonl / .sqlite) if present")
    .option("--exec", "Immediately execute the launch command in this terminal after checkout")
    .option("--dry-run", "Materialize handoff bundle locally without calling external APIs")
    .action(async (target, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const registry = getRegistry(globals);

      let toHarness: HarnessType | "handoff" | undefined;
      if (options.to) {
        toHarness =
          options.to === "handoff" ? "handoff" : HarnessTypeSchema.parse(options.to);
      }

      const mode: RestoreSessionOptions["mode"] = options.handoffOnly
        ? "handoff"
        : (options.mode as RestoreSessionOptions["mode"]);

      const result = await checkoutRefOrSession(registry, repo, {
        target,
        cwd: getCwd(globals),
        projectFingerprint: options.project,
        sessionSlug: options.session,
        to: toHarness,
        mode,
        model: options.model,
        projectId: options.projectId,
        outDir: options.outDir ? resolve(options.outDir) : undefined,
        dryRun: Boolean(options.dryRun),
        noPrompt: options.prompt === false,
        force: Boolean(options.force),
        fetchMissingBlobs: async (commitSha) => {
          if (listConfiguredRemotes(repo).length === 0) {
            return false;
          }
          const fetched = await fetchMissingBlobsFromRemotes(repo, commitSha);
          return fetched.downloaded > 0;
        },
      });

      emitOutput(sanitizeCheckoutResultForJson(result), formatCheckoutOutput(result), globals.json);

      if (
        options.exec &&
        !options.dryRun &&
        result.kind === "session_restored" &&
        result.restore.mode !== "conversation-service" &&
        result.restore.launchCommand
      ) {
        const proc = Bun.spawn(["sh", "-c", result.restore.launchCommand], {
          stdin: "inherit",
          stdout: "inherit",
          stderr: "inherit",
        });
        const exitCode = await proc.exited;
        if (exitCode !== 0) {
          process.exitCode = exitCode;
        }
      }
    });

  // huma checkpoint
  program
    .command("checkpoint")
    .argument("[name]", "Optional milestone name (creates tag checkpoint/<name>)")
    .description(t("cmd.checkpoint.desc"))
    .option("-m, --message <message>", "Milestone description")
    .option("-p, --project <fingerprint>", "Associate checkpoint with project fingerprint")
    .option("-s, --session <slug>", "Also record a checkpoint turn in this session")
    .action(async (name, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      const result = await repo.checkpoint({
        name,
        message: options.message,
        cwd: options.project ? undefined : getCwd(globals),
        projectFingerprint: options.project,
        sessionSlug: options.session,
      });

      const text = [
        `${pc.magenta(t("checkpoint.created"))} ${pc.bold(result.checkpointName)} ${pc.dim(`(${result.tagName})`)}`,
        `${t("checkpoint.commit")}${pc.yellow(result.shortSha)} ${t("checkpoint.on")} ${pc.cyan(result.branch ?? "HEAD")}`,
        t("checkpoint.message", { message: result.message }),
      ].join("\n");

      emitOutput(result, text, globals.json);
    });

  // huma branch
  program
    .command("branch")
    .argument("[name]", "New branch name to create")
    .argument("[fromRef]", "Starting commit, branch, or checkpoint name")
    .description(t("cmd.branch.desc"))
    .option("-c, --checkout", "Create branch and immediately switch to it")
    .option("-s, --switch <branch>", "Switch to an existing branch")
    .option("-d, --delete <branch>", "Delete a branch")
    .option("-D, --force-delete <branch>", "Force delete a branch")
    .action(async (name, fromRef, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      if (options.delete || options.forceDelete) {
        const target = (options.forceDelete ?? options.delete) as string;
        await repo.deleteBranch(target, Boolean(options.forceDelete));
        emitOutput(
          { action: "delete", branch: target, forced: Boolean(options.forceDelete) },
          `${pc.red(t("branch.deleted"))} ${pc.bold(target)}`,
          globals.json,
        );
        return;
      }

      if (options.switch) {
        const branch = await repo.switchBranch(options.switch);
        emitOutput(
          { action: "switch", branch },
          `${t("branch.switched")} ${pc.green(pc.bold(branch.name))} ${pc.dim(`(${branch.shortSha})`)}`,
          globals.json,
        );
        return;
      }

      if (name) {
        const branch = await repo.createBranch(name, {
          fromRef,
          checkout: Boolean(options.checkout),
        });
        const verb = options.checkout ? t("branch.createdAndSwitched") : t("branch.created");
        emitOutput(
          { action: "create", checkedOut: Boolean(options.checkout), branch },
          `${pc.green(verb)} ${pc.bold(branch.name)} ${pc.dim(`@ ${branch.shortSha}`)}`,
          globals.json,
        );
        return;
      }

      const branches = await repo.listBranches();
      emitOutput({ branches }, formatBranchesOutput(branches), globals.json);
    });

  // huma merge
  program
    .command("merge")
    .argument(
      "<ref>",
      "Branch, remote tracking ref (e.g. origin/main), commit SHA, or checkpoint to merge",
    )
    .description(t("cmd.merge.desc"))
    .option("-m, --message <message>", "Custom merge commit message")
    .option("--dry-run", "Preview structural 3-way merge and conflicts without modifying the repo")
    .action(async (ref, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const result = await reconcileBranches(repo, ref, {
        commitMessage: options.message,
        dryRun: Boolean(options.dryRun),
      });
      emitOutput(result, formatMergeOutput(result), globals.json);
      if (result.skippedDirty) {
        process.exitCode = 1;
      }
    });

  // huma log
  program
    .command("log")
    .description(t("cmd.log.desc"))
    .option("-n, --limit <count>", "Maximum number of commits to show", "20")
    .option("--all", "Show commits across all branches")
    .option("--project", "Filter commits touching only the current project")
    .option("--ref <ref>", "Start log from a specific ref or checkpoint")
    .option("--oneline", "Compact one-line commit summary")
    .option("--graph", "Render ASCII commit graph")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      const limit = Number.parseInt(options.limit, 10);
      if (!Number.isFinite(limit) || limit <= 0) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "--limit",
            value: String(options.limit),
          }),
        );
      }

      let projectFingerprint: string | undefined;
      if (options.project) {
        const identity = await resolveProjectIdentity(getCwd(globals));
        projectFingerprint = identity.fingerprint;
      }

      if (options.graph && !globals.json) {
        const graphText = await repo.logGraph({
          limit,
          all: Boolean(options.all),
          projectFingerprint,
        });
        console.log(graphText || pc.dim(t("log.empty")));
        return;
      }

      const entries = await repo.log({
        limit,
        ref: options.ref,
        all: Boolean(options.all),
        projectFingerprint,
      });

      emitOutput({ entries }, formatLogOutput(entries, Boolean(options.oneline)), globals.json);
    });

  // huma diff
  program
    .command("diff")
    .argument("[refA]", "Base ref / branch / checkpoint (defaults to HEAD)")
    .argument("[refB]", "Target ref / branch / checkpoint (defaults to working tree)")
    .description(t("cmd.diff.desc"))
    .option("--raw", "Show raw unified git diff instead of semantic IR diff")
    .option("--project", "Filter diff to the current project only")
    .action(async (refA, refB, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      let projectFingerprint: string | undefined;
      if (options.project) {
        const identity = await resolveProjectIdentity(getCwd(globals));
        projectFingerprint = identity.fingerprint;
      }

      const diff = await repo.diff({
        refA,
        refB,
        projectFingerprint,
        includeRaw: Boolean(options.raw || globals.json),
      });

      emitOutput(diff, formatDiffOutput(diff, Boolean(options.raw)), globals.json);
    });

  // huma remote
  const remoteCmd = program
    .command("remote")
    .description(t("cmd.remote.desc"));

  remoteCmd
    .command("list", { isDefault: true })
    .alias("ls")
    .description(t("cmd.remote.list.desc"))
    .action((_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const remotes = listConfiguredRemotes(repo);
      emitOutput({ remotes }, formatRemotesOutput(remotes), globals.json);
    });

  const readGdriveClientOptions = (options: {
    clientId?: string;
    clientSecret?: string;
    refreshToken?: string;
    accessToken?: string;
    clientJson?: string;
  }) => {
    let fromJson: { clientId: string; clientSecret?: string } | null = null;
    if (options.clientJson) {
      const rawJson = readFileSync(resolve(String(options.clientJson)), "utf-8");
      fromJson = parseGoogleDesktopClientJson(rawJson);
    }
    return {
      clientId: options.clientId ?? fromJson?.clientId,
      clientSecret: options.clientSecret ?? fromJson?.clientSecret,
      refreshToken: options.refreshToken,
      accessToken: options.accessToken,
    };
  };

  remoteCmd
    .command("add")
    .argument("<name>", "Remote name (e.g. origin)")
    .argument(
      "<url>",
      "Storage URL (cf-r2://..., gdrive://..., webdavs://..., s3://bucket/prefix, r2://bucket/prefix, git@..., rclone://...)",
    )
    .description(t("cmd.remote.add.desc"))
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region (defaults to 'auto' for R2, 'us-east-1' for S3)")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
    .option("--client-id <id>", "Google Drive OAuth 2.0 Client ID")
    .option("--client-secret <secret>", "Google Drive OAuth 2.0 Client Secret")
    .option("--refresh-token <token>", "Google Drive OAuth 2.0 Refresh Token")
    .option("--access-token <token>", "Google Drive OAuth 2.0 Access Token")
    .option("--client-json <path>", "Path to Google Cloud Desktop OAuth client JSON file")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (saved to 0600 credentials.json)",
    )
    .action(async (name, url, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const gdriveOpts = readGdriveClientOptions(options);
      const effectivePassphrase =
        options.passphrase ?? process.env.HUMA_REMOTE_PASSPHRASE?.trim() ?? undefined;
      const added = await addRemote(repo, name, url.trim(), {
        username: options.username,
        password: options.password,
        bearerToken: options.token,
        accessKeyId: options.accessKey,
        secretAccessKey: options.secretKey,
        sessionToken: options.sessionToken,
        endpoint: options.endpoint,
        region: options.region,
        accountId: options.accountId,
        ...gdriveOpts,
        passphrase: effectivePassphrase,
      });
      const encNote = added.hasEncryptionPassphrase ? pc.green(t("remotes.encrypted")) : "";
      const authNote = added.hasStoredCredentials
        ? pc.dim(t("remotes.credentialsSavedFull"))
        : "";
      emitOutput(
        added,
        `${pc.green(t("remotes.added"))} ${pc.bold(added.name)} [${added.kind}] → ${added.url}${encNote}${authNote}`,
        globals.json,
      );
    });

  remoteCmd
    .command("set-url")
    .argument("<name>", "Remote name")
    .argument("<url>", "New storage backend URL")
    .description(t("cmd.remote.setUrl.desc"))
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
    .option("--client-id <id>", "Google Drive OAuth 2.0 Client ID")
    .option("--client-secret <secret>", "Google Drive OAuth 2.0 Client Secret")
    .option("--refresh-token <token>", "Google Drive OAuth 2.0 Refresh Token")
    .option("--access-token <token>", "Google Drive OAuth 2.0 Access Token")
    .option("--client-json <path>", "Path to Google Cloud Desktop OAuth client JSON file")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (saved to 0600 credentials.json)",
    )
    .action(async (name, url, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const gdriveOpts = readGdriveClientOptions(options);
      const effectivePassphrase =
        options.passphrase ?? process.env.HUMA_REMOTE_PASSPHRASE?.trim() ?? undefined;
      const updated = await setRemoteUrl(repo, name, url.trim(), {
        username: options.username,
        password: options.password,
        bearerToken: options.token,
        accessKeyId: options.accessKey,
        secretAccessKey: options.secretKey,
        sessionToken: options.sessionToken,
        endpoint: options.endpoint,
        region: options.region,
        accountId: options.accountId,
        ...gdriveOpts,
        passphrase: effectivePassphrase,
      });
      const encNote = updated.hasEncryptionPassphrase ? pc.green(t("remotes.encrypted")) : "";
      const authNote = updated.hasStoredCredentials
        ? pc.dim(t("remotes.credentialsSaved"))
        : "";
      emitOutput(
        updated,
        `${pc.green(t("remotes.updated"))} ${pc.bold(updated.name)} [${updated.kind}] → ${updated.url}${encNote}${authNote}`,
        globals.json,
      );
    });

  // huma remote mount-gdrive [folder]
  remoteCmd
    .command("mount-gdrive")
    .argument(
      "[folder]",
      "Google Drive folder name/path (default: HumaSync, or appDataFolder with --app-data)",
    )
    .description(t("cmd.remote.mountGdrive.desc"))
    .option("--name <name>", "Remote name to bind", "origin")
    .option("--client-id <id>", "Google OAuth 2.0 Desktop Client ID")
    .option(
      "--client-secret <secret>",
      "Optional Google OAuth 2.0 Desktop Client Secret (or set HUMA_GDRIVE_CLIENT_SECRET)",
    )
    .option("--client-json <path>", "Path to Google Cloud Desktop OAuth client JSON file")
    .option(
      "--app-data",
      "Store backups in Google Drive hidden AppData folder (uses minimal drive.appdata scope)",
    )
    .option("--relogin", "Force browser OAuth sign-in even if credentials are already saved")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (or set HUMA_REMOTE_PASSPHRASE)",
    )
    .option("--preset <preset>", "Optional quota preset to apply (gdrive-free|custom|unlimited)")
    .option("--no-browser", "Print the Google OAuth URL instead of automatically opening a browser")
    .action(async (folder, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      let preset: RemoteQuotaPreset | undefined;
      if (options.preset !== undefined) {
        const parsedPreset = RemoteQuotaPresetSchema.safeParse(options.preset);
        if (!parsedPreset.success) {
          throw new Error(
            t("common.invalidOptionValue", {
              option: "--preset",
              value: String(options.preset),
            }),
          );
        }
        preset = parsedPreset.data;
      }

      if (!repo.isInitialized()) {
        await repo.init();
      }

      const openBrowser = options.browser !== false;
      const logFn =
        globals.json && openBrowser ? () => {} : (line: string) => console.error(line);

      const prepared = await prepareGoogleDriveMount({
        repo,
        remoteName: String(options.name || "origin").trim(),
        folder: folder !== undefined ? String(folder) : undefined,
        appData: Boolean(options.appData),
        clientId: options.clientId,
        clientSecret: options.clientSecret,
        clientJsonPath: options.clientJson,
        relogin: Boolean(options.relogin),
        openBrowser,
        quiet: Boolean(globals.json && openBrowser),
        log: logFn,
      });

      const effectivePassphrase =
        (typeof options.passphrase === "string" && options.passphrase.trim().length > 0
          ? options.passphrase.trim()
          : undefined) ??
        (process.env.HUMA_REMOTE_PASSPHRASE?.trim() || undefined);

      const cred = prepared.credential;
      let remote = await setRemoteUrl(repo, String(options.name || "origin"), prepared.remoteUrl, {
        ...(cred
          ? {
              clientId: cred.clientId,
              clientSecret: cred.clientSecret,
              refreshToken: cred.refreshToken,
              accessToken: cred.accessToken,
              accessTokenExpiresAt: cred.accessTokenExpiresAt,
              accountEmail: cred.accountEmail,
              rootFolderId: cred.rootFolderId,
            }
          : {}),
        passphrase: effectivePassphrase,
      });

      const effectivePreset: RemoteQuotaPreset | undefined =
        preset !== undefined
          ? preset
          : prepared.authMethod === "rclone-oauth"
            ? "gdrive-free"
            : undefined;

      let appliedQuotaCap: string | null = null;
      if (effectivePreset !== undefined) {
        const quotaRes = setRemoteQuota(repo, remote.name, { preset: effectivePreset });
        remote = {
          ...remote,
          quota: quotaRes.policy,
          updatedAt: quotaRes.updatedAt,
        };
        appliedQuotaCap =
          quotaRes.resolvedPolicy.maxBytes !== null
            ? formatQuotaBytes(quotaRes.resolvedPolicy.maxBytes)
            : "unlimited";
      }

      const encSuffix = remote.hasEncryptionPassphrase ? pc.green(t("remotes.encrypted")) : "";
      const summaryMessage =
        prepared.verifyMessage ?? `${t("mount.gdrive.success")} (${prepared.folder})`;
      const badge = prepared.authMethod === "rclone-oauth" ? "[gdrive/rclone]" : "[gdrive]";

      const lines = [
        "",
        pc.green(pc.bold(t("mount.gdrive.success"))),
        `${t("mount.remote")}${pc.bold(remote.name)} ${pc.green(badge)} → ${remote.url}${encSuffix}`,
        `${t("mount.gdrive.folder")}${prepared.folder}`,
        ...(prepared.accountEmail
          ? [`${t("mount.gdrive.account")}${pc.cyan(prepared.accountEmail)}`]
          : []),
        ...(effectivePreset && appliedQuotaCap
          ? [t("mount.gdrive.quotaPreset", { preset: effectivePreset, cap: appliedQuotaCap })]
          : []),
        "",
        pc.bold(t("common.nextSteps")),
        t("mount.gdrive.next.sync"),
        t("mount.next.daemon"),
      ];

      emitOutput(
        {
          provider: "gdrive",
          remote,
          url: remote.url,
          folder: prepared.folder,
          space: prepared.space,
          authMethod: prepared.authMethod,
          ...(prepared.accountEmail ? { accountEmail: prepared.accountEmail } : {}),
          authenticatedViaBrowser: prepared.authenticatedViaBrowser,
          message: summaryMessage,
        },
        lines.join("\n"),
        globals.json,
      );
    });

  remoteCmd
    .command("remove")
    .alias("rm")
    .argument("<name>", "Remote name to remove")
    .description(t("cmd.remote.remove.desc"))
    .action(async (name, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      await removeRemote(repo, name);
      emitOutput(
        { removed: name },
        `${pc.red(t("remotes.removed"))} ${pc.bold(name)}`,
        globals.json,
      );
    });

  remoteCmd
    .command("verify")
    .argument("[name]", "Remote name (defaults to default remote)")
    .description(t("cmd.remote.verify.desc"))
    .action(async (name, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, name);
      const result = await transport.verify();
      emitOutput(
        { remote: transport.remoteName, kind: transport.kind, url: transport.url, ...result },
        result.ok
          ? `${pc.green(t("common.ok"))} ${result.message ?? transport.url}`
          : `${pc.red(t("common.failed"))} ${result.message ?? transport.url}`,
        globals.json,
      );
      if (!result.ok) {
        process.exitCode = 1;
      }
    });

  const parseBoundedNumber = (
    raw: string,
    optionName: string,
    min: number,
    max: number,
    integerOnly = false,
  ): number => {
    const trimmed = String(raw).trim();
    const parsed = integerOnly ? Number.parseInt(trimmed, 10) : Number.parseFloat(trimmed);
    if (
      !Number.isFinite(parsed) ||
      parsed < min ||
      parsed > max ||
      (integerOnly && !/^-?\d+$/.test(trimmed))
    ) {
      throw new Error(
        t("common.invalidOptionValue", {
          option: optionName,
          value: String(raw),
        }),
      );
    }
    return parsed;
  };

  const parsePositiveSize = (raw: string, optionName: string): number => {
    const parsed = Number.parseFloat(String(raw).trim());
    if (!Number.isFinite(parsed) || parsed <= 0) {
      throw new Error(
        t("common.invalidOptionValue", {
          option: optionName,
          value: String(raw),
        }),
      );
    }
    return parsed;
  };

  // huma remote quota [remote] & huma remote quota set [remote]
  const remoteQuotaCmd = remoteCmd
    .command("quota")
    .description(t("cmd.remote.quota.desc"));

  remoteQuotaCmd
    .command("show", { isDefault: true })
    .argument("[remote]", "Remote name (defaults to default remote)")
    .description(t("cmd.remote.quota.show.desc"))
    .action(async (remote, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const report = await getRemoteQuota(repo, remote);
      emitOutput(report, formatRemoteQuotaOutput(report), globals.json);
    });

  remoteQuotaCmd
    .command("set")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .description(t("cmd.remote.quota.set.desc"))
    .option("--preset <preset>", "Quota preset (r2-free|gdrive-free|custom|unlimited)")
    .option("--max-gb <n>", "Maximum remote storage cap in decimal GB (1 GB = 1,000,000,000 B)")
    .option("--max-mb <n>", "Maximum remote storage cap in decimal MB (1 MB = 1,000,000 B)")
    .option("--warn-percent <n>", "Warning threshold percentage (10-99)")
    .option("--on-exceed <action>", "Action when upload exceeds cap (rotate|block|warn)")
    .option("--compact-bundles", "Compact superseded bundle chains during rotation")
    .option("--no-compact-bundles", "Disable bundle compaction during rotation")
    .option("--keep-bundles <n>", "Maximum bundle count before compaction triggers (1-50)")
    .option("--prune-orphans", "Prune unreferenced orphan blobs during rotation")
    .option("--no-prune-orphans", "Disable orphan blob pruning during rotation")
    .option("--evict-oldest-blobs", "Allow FIFO oldest-blob eviction when over target cap")
    .option("--no-evict-oldest-blobs", "Disable FIFO oldest-blob eviction (zero active data loss)")
    .option("--max-age-days <n>", "Optional max blob age in days for pruning/eviction (1-3650)")
    .option("--target-percent <n>", "Target usage percentage after rotation (20-95)")
    .action((remote, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      if (options.maxGb !== undefined && options.maxMb !== undefined) {
        throw new Error(
          t("quota.conflictOptions", { detail: "--max-gb and --max-mb cannot be combined" }),
        );
      }

      let preset: RemoteQuotaPreset | undefined;
      if (options.preset !== undefined) {
        const parsedPreset = RemoteQuotaPresetSchema.safeParse(options.preset);
        if (!parsedPreset.success) {
          throw new Error(
            t("common.invalidOptionValue", {
              option: "--preset",
              value: String(options.preset),
            }),
          );
        }
        preset = parsedPreset.data;
      }

      if (preset === "unlimited" && (options.maxGb !== undefined || options.maxMb !== undefined)) {
        throw new Error(
          t("quota.conflictOptions", {
            detail: "--preset unlimited cannot be combined with --max-gb or --max-mb",
          }),
        );
      }

      let maxBytes: number | undefined;
      if (options.maxGb !== undefined) {
        maxBytes = Math.round(parsePositiveSize(options.maxGb, "--max-gb") * 1_000_000_000);
      } else if (options.maxMb !== undefined) {
        maxBytes = Math.round(parsePositiveSize(options.maxMb, "--max-mb") * 1_000_000);
      }

      const warnPercent =
        options.warnPercent !== undefined
          ? parseBoundedNumber(options.warnPercent, "--warn-percent", 10, 99, true)
          : undefined;

      let onExceed: "rotate" | "block" | "warn" | undefined;
      if (options.onExceed !== undefined) {
        const parsedOnExceed = RemoteQuotaOnExceedSchema.safeParse(options.onExceed);
        if (!parsedOnExceed.success) {
          throw new Error(
            t("common.invalidOptionValue", {
              option: "--on-exceed",
              value: String(options.onExceed),
            }),
          );
        }
        onExceed = parsedOnExceed.data;
      }

      const keepRecentBundles =
        options.keepBundles !== undefined
          ? parseBoundedNumber(options.keepBundles, "--keep-bundles", 1, 50, true)
          : undefined;

      const maxAgeDays =
        options.maxAgeDays !== undefined
          ? parseBoundedNumber(options.maxAgeDays, "--max-age-days", 1, 3650, true)
          : undefined;

      const targetPercent =
        options.targetPercent !== undefined
          ? parseBoundedNumber(options.targetPercent, "--target-percent", 20, 95, true)
          : undefined;

      const rotatePatch: {
        compactBundles?: boolean;
        keepRecentBundles?: number;
        pruneOrphanBlobs?: boolean;
        evictOldestBlobs?: boolean;
        maxAgeDays?: number;
        targetPercent?: number;
      } = {};

      if (typeof options.compactBundles === "boolean") {
        rotatePatch.compactBundles = options.compactBundles;
      }
      if (keepRecentBundles !== undefined) {
        rotatePatch.keepRecentBundles = keepRecentBundles;
      }
      if (typeof options.pruneOrphans === "boolean") {
        rotatePatch.pruneOrphanBlobs = options.pruneOrphans;
      }
      if (typeof options.evictOldestBlobs === "boolean") {
        rotatePatch.evictOldestBlobs = options.evictOldestBlobs;
      }
      if (maxAgeDays !== undefined) {
        rotatePatch.maxAgeDays = maxAgeDays;
      }
      if (targetPercent !== undefined) {
        rotatePatch.targetPercent = targetPercent;
      }

      const result = setRemoteQuota(repo, remote, {
        ...(preset !== undefined ? { preset } : {}),
        ...(maxBytes !== undefined ? { maxBytes } : {}),
        ...(warnPercent !== undefined ? { warnPercent } : {}),
        ...(onExceed !== undefined ? { onExceed } : {}),
        ...(Object.keys(rotatePatch).length > 0 ? { rotate: rotatePatch } : {}),
      });

      const lines = [
        `${pc.green(t("quota.setSaved", { remote: pc.bold(result.remoteName) }))}`,
        ...formatQuotaPolicyLines(result.resolvedPolicy),
      ];
      emitOutput(result, lines.join("\n"), globals.json);
    });

  // huma remote rotate [remote]
  remoteCmd
    .command("rotate")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .description(t("cmd.remote.rotate.desc"))
    .option("--dry-run", "Preview reclaimable space without mutating remote objects or manifest")
    .option("--compact-bundles", "Compact superseded bundle chains into one full bundle")
    .option("--no-compact-bundles", "Skip bundle compaction (prune unreferenced dead bundles only)")
    .option("--prune-orphans", "Prune unreferenced orphan blobs")
    .option("--no-prune-orphans", "Skip orphan blob pruning")
    .option("--evict-oldest-blobs", "Opt-in FIFO eviction of oldest blobs down to target cap")
    .option("--no-evict-oldest-blobs", "Disable FIFO oldest-blob eviction (zero active data loss)")
    .option("--max-age-days <n>", "Age cutoff in days for orphan pruning / FIFO eviction (1-3650)")
    .option("--keep-bundles <n>", "Maximum bundle count before compaction triggers (1-50)")
    .option("--target-percent <n>", "Target cap usage percentage after rotation (20-95)")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (one-off override)",
    )
    .action(async (remote, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);

      const keepRecentBundles =
        options.keepBundles !== undefined
          ? parseBoundedNumber(options.keepBundles, "--keep-bundles", 1, 50, true)
          : undefined;
      const maxAgeDays =
        options.maxAgeDays !== undefined
          ? parseBoundedNumber(options.maxAgeDays, "--max-age-days", 1, 3650, true)
          : undefined;
      const targetPercent =
        options.targetPercent !== undefined
          ? parseBoundedNumber(options.targetPercent, "--target-percent", 20, 95, true)
          : undefined;

      const result = await rotateRemote(repo, remote, {
        dryRun: Boolean(options.dryRun),
        ...(typeof options.compactBundles === "boolean"
          ? { compactBundles: options.compactBundles }
          : {}),
        ...(typeof options.pruneOrphans === "boolean"
          ? { pruneOrphanBlobs: options.pruneOrphans }
          : {}),
        ...(typeof options.evictOldestBlobs === "boolean"
          ? { evictOldestBlobs: options.evictOldestBlobs }
          : {}),
        ...(keepRecentBundles !== undefined ? { keepRecentBundles } : {}),
        ...(maxAgeDays !== undefined ? { maxAgeDays } : {}),
        ...(targetPercent !== undefined ? { targetPercent } : {}),
        passphrase: options.passphrase,
      });

      emitOutput(result, formatRemoteRotateOutput(result), globals.json);
    });

  // huma push
  program
    .command("push")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .argument("[branch]", "Branch name (defaults to current branch)")
    .description(t("cmd.push.desc"))
    .option("-f, --force", "Force update remote branch")
    .option("--no-fork", "Fail instead of auto-forking to device/<id>/<branch> on divergence")
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (one-off override)",
    )
    .action(async (remote, branch, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, remote, undefined, undefined, {
        passphrase: options.passphrase,
      });
      const res = await transport.push({
        branch,
        force: Boolean(options.force),
        autoForkOnDiverge: options.fork !== false,
        passphrase: options.passphrase,
      });
      const extras = formatSyncQuotaExtras(res);
      const text = [formatSyncResultOutput("Push", res), ...extras].join("\n");
      emitOutput(res, text, globals.json);
    });

  // huma pull
  program
    .command("pull")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .argument("[branch]", "Branch name (defaults to current branch)")
    .description(t("cmd.pull.desc"))
    .option(
      "--no-auto-merge",
      "Disable automatic 3-way conflict merging (strict fast-forward only)",
    )
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (one-off override)",
    )
    .action(async (remote, branch, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, remote, undefined, undefined, {
        passphrase: options.passphrase,
      });
      const res = await transport.pull({
        branch,
        autoMerge: options.autoMerge !== false,
        passphrase: options.passphrase,
      });
      emitOutput(res, formatSyncResultOutput("Pull", res), globals.json);
    });

  // huma sync
  program
    .command("sync")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .description(t("cmd.sync.desc"))
    .option("-b, --branch <branch>", "Branch name")
    .option("--no-commit", "Skip ingesting and committing live harness sessions before syncing")
    .option("--no-fork", "Fail instead of auto-forking on divergence")
    .option(
      "--no-auto-merge",
      "Disable automatic 3-way conflict merging during pull (strict fast-forward only)",
    )
    .option(
      "--passphrase <secret>",
      "Client-side AES-256-GCM encryption passphrase or 32-byte key (one-off override)",
    )
    .action(async (remote, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      let commitSummary = null;

      if (options.commit !== false) {
        const registry = getRegistry(globals);
        const ingestion = await ingestLiveSessions(registry, repo, { all: true });
        const commitRes = await repo.commit({
          all: true,
          message:
            ingestion.created > 0 || ingestion.updated > 0
              ? `huma: sync snapshot (+${ingestion.totalTurnsAdded} turn(s), ${ingestion.totalArtifactsWritten} artifact(s))`
              : undefined,
        });
        commitSummary = { ingestion, commit: commitRes };
      }

      const syncRes = await syncWithRemote(repo, {
        remoteName: remote,
        branch: options.branch,
        autoForkOnDiverge: options.fork !== false,
        autoMerge: options.autoMerge !== false,
        passphrase: options.passphrase,
      });

      const lines: string[] = [];
      if (commitSummary?.commit.committed) {
        lines.push(
          `${pc.green(t("sync.committed"))} [${pc.cyan(commitSummary.commit.branch ?? "HEAD")} ${pc.yellow(commitSummary.commit.shortSha ?? "")}] ${commitSummary.commit.message}`,
        );
      }
      lines.push(formatBidirectionalSyncOutput(syncRes));
      lines.push(...formatSyncQuotaExtras(syncRes.push));

      emitOutput({ ...syncRes, localSnapshot: commitSummary }, lines.join("\n"), globals.json);
    });

  // huma daemon
  const parseIdleSecondsOption = (rawValue: string | undefined, intervalSec: number): number => {
    if (rawValue !== undefined) {
      const parsed = Number.parseFloat(rawValue);
      if (!Number.isFinite(parsed) || parsed < 0) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "--idle-seconds",
            value: String(rawValue),
          }),
        );
      }
      return parsed;
    }
    // Preserve backward-compatible immediate upload for sub-5s fast polling loops (e.g. --interval 1)
    // when --idle-seconds is not explicitly provided; normal runs default to 60s idle auto-upload.
    return intervalSec < 5 ? 0 : DEFAULT_DAEMON_IDLE_SECONDS;
  };

  const daemonCmd = program
    .command("daemon")
    .description(t("cmd.daemon.desc"));

  const parseResourceProfileOption = (rawValue: string | undefined): ResourceProfile | undefined => {
    if (rawValue === undefined) {
      return undefined;
    }
    const parsed = ResourceProfileSchema.safeParse(rawValue.trim());
    if (!parsed.success) {
      throw new Error(
        t("common.invalidOptionValue", {
          option: "--profile",
          value: String(rawValue),
        }),
      );
    }
    return parsed.data;
  };

  daemonCmd
    .command("start")
    .description(t("cmd.daemon.start.desc"))
    .option("-i, --interval <seconds>", "Polling interval in seconds")
    .option(
      "--idle-seconds <seconds>",
      "Idle wait threshold in seconds before auto-uploading to remote (default: 60; 0 disables idle deferral)",
    )
    .option("--profile <profile>", "Background resource profile (eco|balanced|fast)")
    .option("-r, --remote <name>", "Remote name to sync with automatically")
    .option("--no-push", "Only auto-snapshot locally without pushing to remote")
    .option("--foreground", "Run daemon in the foreground instead of detaching")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const explicitProfile = parseResourceProfileOption(options.profile);
      const effectiveProfile: ResourceProfile =
        explicitProfile ??
        (repo.isInitialized() ? (repo.loadConfig().resourceProfile ?? "balanced") : "balanced");
      const profileTuning = getResourceProfileTuning(effectiveProfile);

      let seconds: number;
      if (options.interval !== undefined) {
        seconds = Number.parseFloat(options.interval);
        if (!Number.isFinite(seconds) || seconds <= 0) {
          throw new Error(
            t("common.invalidOptionValue", {
              option: "--interval",
              value: String(options.interval),
            }),
          );
        }
      } else {
        const configInterval = repo.isInitialized() ? repo.loadConfig().intervalSeconds : undefined;
        seconds = configInterval ?? profileTuning.pollIntervalMs / 1000;
      }

      const intervalMs = Math.round(seconds * 1000);
      const idleSeconds = parseIdleSecondsOption(options.idleSeconds, seconds);
      const harnessHome = globals.harnessHome ?? process.env.HUMA_HARNESS_HOME;
      const resolvedHarnessHome =
        harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : undefined;

      if (options.foreground) {
        await runDaemonForeground(repo, getRegistry(globals), {
          intervalMs,
          idleSeconds,
          resourceProfile: explicitProfile,
          remoteName: options.remote,
          autoPush: options.push !== false,
        });
        return;
      }

      const report = await startDetachedDaemon(repo, {
        humaHome: repo.paths.home,
        harnessHome: resolvedHarnessHome,
        intervalMs,
        idleSeconds,
        resourceProfile: explicitProfile,
        remoteName: options.remote,
        autoPush: options.push !== false,
      });

      emitOutput(report, formatDaemonStatusOutput(report), globals.json);
    });

  daemonCmd
    .command("stop")
    .description(t("cmd.daemon.stop.desc"))
    .action(async (_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const res = await stopDaemonProcess(repo.paths);
      const text = res.wasRunning
        ? `${pc.green(t("daemon.stoppedOk"))} ${t("daemon.stoppedPid", { pid: String(res.pid ?? "") })}`
        : pc.dim(t("daemon.notRunning"));
      emitOutput(res, text, globals.json);
    });

  daemonCmd
    .command("status")
    .description(t("cmd.daemon.status.desc"))
    .action((_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const report = getDaemonStatus(repo.paths);
      emitOutput(report, formatDaemonStatusOutput(report), globals.json);
    });

  daemonCmd
    .command("pause")
    .description(t("cmd.daemon.pause.desc"))
    .action(async (_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const res = await pauseDaemon(repo.paths);
      const text = res.running
        ? `${pc.yellow(t("daemon.pausedOk"))} ${t("daemon.stoppedPid", { pid: String(res.pid ?? "") })}`
        : pc.yellow(t("daemon.pausedOk"));
      emitOutput(res, text, globals.json);
    });

  daemonCmd
    .command("resume")
    .description(t("cmd.daemon.resume.desc"))
    .action(async (_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const res = await resumeDaemon(repo.paths);
      const text = res.running
        ? `${pc.green(t("daemon.resumedOk"))} ${t("daemon.stoppedPid", { pid: String(res.pid ?? "") })}`
        : pc.green(t("daemon.resumedOk"));
      emitOutput(res, text, globals.json);
    });

  daemonCmd
    .command("sync-now")
    .description(t("cmd.daemon.syncNow.desc"))
    .option("-r, --remote <name>", "Remote name to sync with (when running direct tick)")
    .option("--no-push", "Only ingest and commit locally (when running direct tick)")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const res = await triggerDaemonSyncNow(repo, getRegistry(globals), {
        remoteName: options.remote,
        autoPush: options.push !== false,
      });

      const lines: string[] = [];
      if (res.mode === "daemon") {
        lines.push(
          res.completed
            ? pc.green(t("daemon.syncNowCompleted", { pid: String(res.pid ?? "") }))
            : pc.cyan(t("daemon.syncNowQueued", { pid: String(res.pid ?? "") })),
        );
      } else {
        lines.push(pc.green(t("daemon.syncNowDirect")));
      }

      if (res.summary) {
        lines.push(
          t("daemon.tickIngested", {
            created: res.summary.ingestedCreated,
            updated: res.summary.ingestedUpdated,
            turns: res.summary.turnsAdded,
            artifacts: res.summary.artifactsWritten,
          }),
        );
        lines.push(
          `${t("daemon.tickCommitLabel")}${res.summary.committed ? pc.green(res.summary.commitSha?.slice(0, 7) ?? "ok") : pc.dim(t("daemon.tickNoChanges"))}`,
        );
        lines.push(
          t("daemon.tickSync", {
            remote: res.summary.remoteName ?? t("common.none"),
            pulled: String(res.summary.pulled),
            pushed: String(res.summary.pushed),
            forked: res.summary.deviceBranchCreated
              ? t("daemon.tickForked", { branch: res.summary.deviceBranchCreated })
              : "",
          }),
        );
      }

      emitOutput(res, lines.join("\n"), globals.json);
    });

  daemonCmd
    .command("tick")
    .description(t("cmd.daemon.tick.desc"))
    .option("-r, --remote <name>", "Remote name to sync with")
    .option("--no-push", "Only ingest and commit locally")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const summary = await runDaemonTick(repo, getRegistry(globals), {
        remoteName: options.remote,
        autoPush: options.push !== false,
      });
      const text = [
        `${pc.bold(t("daemon.tickCompleted"))} (${summary.at})`,
        t("daemon.tickIngested", {
          created: summary.ingestedCreated,
          updated: summary.ingestedUpdated,
          turns: summary.turnsAdded,
          artifacts: summary.artifactsWritten,
        }),
        `${t("daemon.tickCommitLabel")}${summary.committed ? pc.green(summary.commitSha?.slice(0, 7) ?? "ok") : pc.dim(t("daemon.tickNoChanges"))}`,
        t("daemon.tickSync", {
          remote: summary.remoteName ?? t("common.none"),
          pulled: String(summary.pulled),
          pushed: String(summary.pushed),
          forked: summary.deviceBranchCreated
            ? t("daemon.tickForked", { branch: summary.deviceBranchCreated })
            : "",
        }),
      ].join("\n");
      emitOutput(summary, text, globals.json);
    });

  // huma daemon autostart
  const autostartCmd = daemonCmd
    .command("autostart")
    .description(t("cmd.daemon.autostart.desc"));

  autostartCmd
    .command("install")
    .description(t("cmd.daemon.autostart.install.desc"))
    .option("-i, --interval <seconds>", "Polling interval in seconds", "30")
    .option(
      "--idle-seconds <seconds>",
      "Idle wait threshold in seconds before auto-uploading to remote",
      String(DEFAULT_DAEMON_IDLE_SECONDS),
    )
    .option("-r, --remote <name>", "Remote name to sync with automatically")
    .option("--no-push", "Only auto-snapshot locally without pushing to remote")
    .option("--dry-run", "Generate plist XML without writing files or calling launchctl")
    .action((options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const seconds = Number.parseFloat(options.interval);
      if (!Number.isFinite(seconds) || seconds <= 0) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "--interval",
            value: String(options.interval),
          }),
        );
      }
      const idleSeconds = Number.parseFloat(options.idleSeconds);
      if (!Number.isFinite(idleSeconds) || idleSeconds < 0) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "--idle-seconds",
            value: String(options.idleSeconds),
          }),
        );
      }

      const harnessHome = globals.harnessHome ?? process.env.HUMA_HARNESS_HOME;
      const result = installLaunchAgentAutostart({
        humaHome: repo.paths.home,
        harnessHome: harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : undefined,
        intervalMs: Math.round(seconds * 1000),
        idleSeconds,
        remoteName: options.remote,
        autoPush: options.push !== false,
        dryRun: Boolean(options.dryRun),
      });

      const lines = [
        result.dryRun
          ? pc.cyan(pc.bold(t("autostart.dryRun")))
          : pc.green(pc.bold(t("autostart.installed"))),
        `${t("autostart.daemonLabel")}${result.daemon.plistPath}`,
      ];
      emitOutput(result, lines.join("\n"), globals.json);
    });

  autostartCmd
    .command("uninstall")
    .description(t("cmd.daemon.autostart.uninstall.desc"))
    .option("--dry-run", "Inspect what would be removed without touching files or launchctl")
    .action((options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const result = uninstallLaunchAgentAutostart({
        dryRun: Boolean(options.dryRun),
      });
      const lines: string[] = [];
      if (!result.daemon.existed) {
        lines.push(pc.dim(t("autostart.noneInstalled")));
      } else {
        lines.push(pc.green(t("autostart.uninstalled")));
        lines.push(`${t("autostart.daemonLabel")}${pc.dim(result.daemon.plistPath)}`);
      }
      emitOutput(result, lines.join("\n"), globals.json);
    });

  autostartCmd
    .command("status", { isDefault: true })
    .description(t("cmd.daemon.autostart.status.desc"))
    .action((_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const status = getLaunchAgentAutostartStatus();
      emitOutput(status, formatAutostartStatusOutput(status), globals.json);
    });

  // Hidden internal worker entrypoint for detached `huma daemon start` and LaunchAgent
  daemonCmd
    .command("_run", { hidden: true })
    .option("--interval-ms <ms>", "Polling interval in ms")
    .option("--idle-seconds <seconds>", "Idle wait threshold in seconds")
    .option("--profile <profile>", "Background resource profile (eco|balanced|fast)")
    .option("-r, --remote <name>", "Remote name")
    .option("--no-push", "Disable remote sync")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const explicitProfile = parseResourceProfileOption(options.profile);
      const effectiveProfile: ResourceProfile =
        explicitProfile ??
        (repo.isInitialized() ? (repo.loadConfig().resourceProfile ?? "balanced") : "balanced");
      const profileTuning = getResourceProfileTuning(effectiveProfile);
      const parsedIntervalMs =
        options.intervalMs !== undefined ? Number.parseInt(options.intervalMs, 10) : Number.NaN;
      const intervalMs =
        Number.isFinite(parsedIntervalMs) && parsedIntervalMs > 0
          ? parsedIntervalMs
          : profileTuning.pollIntervalMs;
      const parsedIdle =
        options.idleSeconds !== undefined ? Number.parseFloat(options.idleSeconds) : undefined;
      const idleSeconds =
        parsedIdle !== undefined && Number.isFinite(parsedIdle) && parsedIdle >= 0
          ? parsedIdle
          : DEFAULT_DAEMON_IDLE_SECONDS;
      await runDaemonForeground(repo, getRegistry(globals), {
        intervalMs,
        idleSeconds,
        resourceProfile: explicitProfile,
        remoteName: options.remote,
        autoPush: options.push !== false,
      });
    });

  // huma session (manual IR authoring/inspection utilities)
  const sessionCmd = program
    .command("session")
    .description(t("cmd.session.desc"));

  sessionCmd
    .command("new")
    .argument("<title>", "Session title")
    .description(t("cmd.session.new.desc"))
    .option("--slug <slug>", "Custom session directory slug")
    .option("--harness <harness>", "Source harness identifier", "manual")
    .option("--tag <tags...>", "Tags to attach to the session")
    .option("--global", "Store under _global instead of current project")
    .action(async (title, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const harness = HarnessTypeSchema.parse(options.harness);

      const meta = await repo.createSession({
        projectFingerprint: options.global ? GLOBAL_PROJECT_FINGERPRINT : undefined,
        cwd: options.global ? null : getCwd(globals),
        title,
        slug: options.slug,
        sourceHarness: harness,
        tags: options.tag ?? [],
      });

      const text = `${pc.green(t("session.created"))} ${pc.bold(meta.slug)} (${meta.title}) ${pc.dim(`[${meta.sourceHarness}]`)}`;
      emitOutput(meta, text, globals.json);
    });

  sessionCmd
    .command("turn")
    .argument("<sessionSlug>", "Session slug")
    .argument("<content>", "Turn content text")
    .description(t("cmd.session.turn.desc"))
    .option("--role <role>", "Turn role (user|assistant|system|tool)", "user")
    .option("--model <model>", "Model identifier")
    .option("--thinking <text>", "Optional reasoning/thinking trace")
    .option("--global", "Target session under _global")
    .action(async (sessionSlug, content, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const role = TurnRoleSchema.parse(options.role);

      const projectFingerprint = options.global
        ? GLOBAL_PROJECT_FINGERPRINT
        : (await resolveProjectIdentity(getCwd(globals))).fingerprint;

      const added = await repo.appendTurn(projectFingerprint, sessionSlug, {
        role,
        content,
        model: options.model ?? null,
        thinking: options.thinking ?? null,
      });

      const text = `${pc.green(t("session.appendedTurn"))} #${String(added.turn.sequence).padStart(4, "0")} [${added.turn.role}] → ${pc.dim(added.filename)}`;
      emitOutput(added, text, globals.json);
    });

  sessionCmd
    .command("artifact")
    .argument("<sessionSlug>", "Session slug")
    .argument("<filePath>", "Local file to attach as an artifact")
    .description(t("cmd.session.artifact.desc"))
    .option("--name <relativeName>", "Relative filename inside artifacts/")
    .option("--global", "Target session under _global")
    .action(async (sessionSlug, filePath, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const projectFingerprint = options.global
        ? GLOBAL_PROJECT_FINGERPRINT
        : (await resolveProjectIdentity(getCwd(globals))).fingerprint;

      const absSource = resolve(getCwd(globals), filePath);
      const content = new Uint8Array(readFileSync(absSource));
      const relativeName = options.name ?? basename(absSource);

      const res = await repo.writeArtifact(projectFingerprint, sessionSlug, relativeName, content);
      const modeLabel = res.storedAsBlobPointer
        ? pc.magenta(t("session.blobPointer"))
        : pc.green(t("session.inline"));
      const text = `${t("session.attachedArtifact")} ${pc.bold(res.relativeName)} (${modeLabel}, ${res.sizeBytes} B) → ${pc.dim(res.repoRelPath)}`;
      emitOutput(res, text, globals.json);
    });

  sessionCmd
    .command("show")
    .argument("<sessionSlug>", "Session slug")
    .description(t("cmd.session.show.desc"))
    .option("--global", "Look up session under _global")
    .action(async (sessionSlug, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const projectFingerprint = options.global
        ? GLOBAL_PROJECT_FINGERPRINT
        : (await resolveProjectIdentity(getCwd(globals))).fingerprint;

      const detail = repo.getSession(projectFingerprint, sessionSlug);
      if (!detail) {
        throw new Error(
          t("session.notFound", { slug: sessionSlug, project: projectFingerprint }),
        );
      }

      const lines = [
        `${pc.bold(detail.meta.title)} ${pc.dim(`[${detail.meta.slug}]`)}`,
        t("session.show.meta", {
          project: detail.projectFingerprint,
          harness: pc.cyan(detail.meta.sourceHarness),
          device: detail.meta.sourceDevice,
        }),
        t("session.show.counts", {
          turns: detail.turns.length,
          artifacts: detail.artifacts.length,
          merges: detail.merges.length,
        }),
      ];
      if (detail.turns.length > 0) {
        lines.push("", pc.bold(t("session.show.turnsHeading")));
        for (const turn of detail.turns) {
          lines.push(
            `  ${pc.cyan(`#${String(turn.sequence).padStart(4, "0")}`)} [${turn.role}/${turn.type}] ${turn.content}`,
          );
        }
      }
      if (detail.artifacts.length > 0) {
        lines.push("", pc.bold(t("session.show.artifactsHeading")));
        for (const a of detail.artifacts) {
          lines.push(`  - ${a}`);
        }
      }

      emitOutput(detail, lines.join("\n"), globals.json);
    });

  // huma lang & huma config lang
  const handleLangAction = (
    localeArg: string | undefined,
    options: { reset?: boolean },
    cmd: Command,
  ) => {
    const globals = getGlobalOptions(cmd);
    const repo = getRepo(globals);
    const isReset =
      Boolean(options.reset) ||
      (localeArg !== undefined &&
        ["auto", "reset", "unset", "default"].includes(localeArg.trim().toLowerCase()));

    if (isReset) {
      const config = repo.loadConfig();
      const { language: _removed, ...rest } = config;
      repo.saveConfig({
        ...rest,
        updatedAt: new Date().toISOString(),
      });
      const effective = resolveLocaleWithSource({ flag: globals.lang, configLang: undefined });
      setLocale(effective.locale);
      emitOutput(
        {
          action: "reset",
          locale: effective.locale,
          source: effective.source,
          savedLanguage: null,
          supported: [...SUPPORTED_LOCALES],
        },
        pc.green(t("lang.resetSuccess", { locale: effective.locale })),
        globals.json,
      );
      return;
    }

    if (localeArg !== undefined) {
      const normalized = normalizeLocale(localeArg);
      if (!normalized) {
        throw new Error(t("common.unsupportedLanguage", { value: localeArg }));
      }
      const config = repo.loadConfig();
      repo.saveConfig({
        ...config,
        language: normalized,
        updatedAt: new Date().toISOString(),
      });
      const effective = resolveLocaleWithSource({ flag: globals.lang, configLang: normalized });
      setLocale(effective.locale);
      emitOutput(
        {
          action: "set",
          locale: effective.locale,
          source: effective.source,
          savedLanguage: normalized,
          supported: [...SUPPORTED_LOCALES],
        },
        pc.green(t("lang.setSuccess", { locale: normalized })),
        globals.json,
      );
      return;
    }

    const savedLanguage = readConfigLanguage(globals.home) ?? null;
    const resolved = resolveLocaleWithSource({
      flag: globals.lang,
      configLang: savedLanguage,
    });
    const sourceKey = `lang.source.${resolved.source}` as MessageKey;
    const lines = [
      t("lang.current", {
        locale: pc.cyan(pc.bold(resolved.locale)),
        source: t(sourceKey),
      }),
      t("lang.savedConfig", {
        value: savedLanguage ? pc.bold(savedLanguage) : pc.dim(t("lang.savedConfigAuto")),
      }),
      t("lang.supported", { locales: SUPPORTED_LOCALES.join(", ") }),
    ];
    emitOutput(
      {
        locale: resolved.locale,
        source: resolved.source,
        savedLanguage,
        supported: [...SUPPORTED_LOCALES],
      },
      lines.join("\n"),
      globals.json,
    );
  };

  program
    .command("lang")
    .argument("[locale]", "Language to persist (en|zh-CN|auto)")
    .description(t("cmd.lang.desc"))
    .option("--reset", "Clear saved language preference and return to auto-detection")
    .action(handleLangAction);

  const configCmd = program
    .command("config")
    .description(t("cmd.config.desc"));

  configCmd
    .command("lang")
    .argument("[locale]", "Language to persist (en|zh-CN|auto)")
    .description(t("cmd.lang.desc"))
    .option("--reset", "Clear saved language preference and return to auto-detection")
    .action(handleLangAction);

  configCmd
    .command("profile")
    .argument("[profile]", "Background resource profile (eco|balanced|fast)")
    .description(t("cmd.config.profile.desc"))
    .action((rawProfile, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      repo.ensureInitialized();
      const config = repo.loadConfig();

      if (rawProfile === undefined) {
        const currentProfile: ResourceProfile = config.resourceProfile ?? "balanced";
        const tuning = getResourceProfileTuning(currentProfile);
        emitOutput(
          { resourceProfile: currentProfile, tuning },
          t("config.profile.current", {
            profile: currentProfile,
            pollSeconds: String(Math.round(tuning.pollIntervalMs / 1000)),
            harnessesPerPoll: String(tuning.harnessesPerPoll),
            concurrency: String(tuning.uploadConcurrency),
          }),
          globals.json,
        );
        return;
      }

      const parsed = ResourceProfileSchema.safeParse(String(rawProfile).trim());
      if (!parsed.success) {
        throw new Error(
          t("common.invalidOptionValue", {
            option: "profile",
            value: String(rawProfile),
          }),
        );
      }

      const nextProfile = parsed.data;
      const updated = HumaConfigSchema.parse({
        ...config,
        resourceProfile: nextProfile,
        updatedAt: new Date().toISOString(),
      });
      repo.saveConfig(updated);
      const tuning = getResourceProfileTuning(nextProfile);
      emitOutput(
        { resourceProfile: nextProfile, tuning },
        pc.green(t("config.profile.saved", { profile: nextProfile })),
        globals.json,
      );
    });

  // Support `-V` alongside `-v, --version` at the root level, AND allow
  // `huma update --version <tag>` (and `upgrade`) without root `--version` intercepting it,
  // while keeping `huma -v` / `-V` / `--version` and global flags after subcommands intact.
  const originalParseOptions = program.parseOptions.bind(program);
  program.parseOptions = (argv: string[]) => {
    let subcmdIndex = -1;
    const normalizedArgv = [...argv];
    for (let i = 0; i < normalizedArgv.length; i += 1) {
      const token = normalizedArgv[i]!;
      if (token === "--") break;
      if (token === "-V") {
        normalizedArgv[i] = "--version";
        continue;
      }
      if (token.startsWith("-") && token.length > 1) {
        if (!token.includes("=")) {
          const matched = program.options.find((opt) => opt.short === token || opt.long === token);
          if (matched && (matched.required || matched.optional)) {
            i += 1;
          }
        }
        continue;
      }
      subcmdIndex = i;
      break;
    }

    const subcmd = subcmdIndex >= 0 ? normalizedArgv[subcmdIndex] : undefined;
    if (subcmd !== "update" && subcmd !== "upgrade") {
      return originalParseOptions(normalizedArgv);
    }

    const SENTINEL = "--__huma_subcmd_version__";
    let rewrittenAny = false;
    let pastLiteral = false;
    const rewritten = normalizedArgv.map((token, idx) => {
      if (idx <= subcmdIndex || pastLiteral) return token;
      if (token === "--") {
        pastLiteral = true;
        return token;
      }
      if (token === "--version") {
        rewrittenAny = true;
        return SENTINEL;
      }
      if (token.startsWith("--version=")) {
        rewrittenAny = true;
        return `${SENTINEL}${token.slice("--version".length)}`;
      }
      return token;
    });

    if (!rewrittenAny) {
      return originalParseOptions(normalizedArgv);
    }

    const parsed = originalParseOptions(rewritten);
    return {
      operands: parsed.operands,
      unknown: parsed.unknown.map((token) => {
        if (token === SENTINEL) return "--version";
        if (token.startsWith(`${SENTINEL}=`)) return `--version${token.slice(SENTINEL.length)}`;
        return token;
      }),
    };
  };

  // huma update (alias: upgrade)
  program
    .command("update")
    .alias("upgrade")
    .description(t("cmd.update.desc"))
    .option("--check", "Check for updates and display What's New release notes without installing")
    .option("--version <tag>", "Install or inspect a specific release tag (e.g. v0.2.7)")
    .option("-f, --force", "Reinstall even if already on the latest version")
    .option("--dry-run", "Download and verify SHA-256 checksum without replacing the binary")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const locale = getLocale();

      const result = await performSelfUpdate({
        checkOnly: Boolean(options.check),
        version: options.version,
        force: Boolean(options.force),
        dryRun: Boolean(options.dryRun),
        humaHome: globals.home,
        locale,
      });

      emitOutput(result, formatSelfUpdateOutput(result, locale), globals.json);
    });

  // huma uninstall
  const formatUninstallOutput = (res: UninstallResult): string => {
    const lines: string[] = [];
    if (res.dryRun) {
      lines.push(pc.cyan(pc.bold(t("uninstall.dryRunHeader"))));
      const existing = res.planned.filter((item) => item.exists);
      if (existing.length === 0) {
        lines.push(`  ${pc.dim(t("uninstall.nothingFound"))}`);
      } else {
        for (const item of existing) {
          lines.push(`  [${item.kind}] ${item.path}`);
        }
      }
    } else {
      lines.push(pc.green(pc.bold(t("uninstall.completedHeader"))));
      if (res.removed.length === 0) {
        lines.push(`  ${pc.dim(t("uninstall.nothingFound"))}`);
      } else {
        for (const item of res.removed) {
          lines.push(`  - [${item.kind}] ${item.path}`);
        }
      }
      if (res.errors.length > 0) {
        lines.push("", pc.yellow(t("uninstall.errorsHeader")));
        for (const err of res.errors) {
          lines.push(`  ! ${err.path}: ${err.reason}`);
        }
      }
    }

    lines.push("");
    if (res.dataPreserved) {
      lines.push(pc.dim(t("uninstall.dataPreserved", { path: res.humaHome })));
    } else {
      lines.push(pc.yellow(t("uninstall.dataPurged", { path: res.humaHome })));
    }
    return lines.join("\n");
  };

  program
    .command("uninstall")
    .description(t("cmd.uninstall.desc"))
    .option("--cli-only", "Remove only the huma CLI binary and daemon autostart")
    .option("--desktop-only", "Remove only Huma Desktop app, caches, and desktop autostart")
    .option("--purge", "Also permanently delete local session repository and credentials (~/.huma/)")
    .option("--remove-data", "Alias for --purge")
    .option("--dry-run", "Preview what would be removed without modifying any files")
    .option("-y, --yes", "Skip interactive confirmation prompt (required in non-TTY mode)")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const cliOnly = Boolean(options.cliOnly);
      const desktopOnly = Boolean(options.desktopOnly);
      const purge = Boolean(options.purge || options.removeData);
      const dryRun = Boolean(options.dryRun);
      const yes = Boolean(options.yes);

      const plan = buildUninstallPlan({
        cliOnly,
        desktopOnly,
        purge,
        dryRun,
        humaHome: globals.home,
      });

      if (!dryRun && !yes) {
        if (!process.stdin.isTTY || globals.json) {
          throw new Error(t("uninstall.requireYes"));
        }

        const existingItems = plan.items.filter((i) => i.exists);
        for (const item of existingItems) {
          console.error(`  [${item.kind}] ${item.path}`);
        }
        if (purge) {
          console.error(pc.yellow(t("uninstall.confirmPurgeWarn", { path: plan.humaHome })));
        } else {
          console.error(pc.dim(t("uninstall.dataPreserved", { path: plan.humaHome })));
        }

        const rl = createInterface({ input: process.stdin, output: process.stderr });
        let answer = "";
        try {
          answer = (
            await rl.question(t("uninstall.confirmPrompt", { count: String(existingItems.length) }))
          ).trim();
        } finally {
          rl.close();
        }
        if (!/^(?:y|yes)$/i.test(answer)) {
          emitOutput(
            {
              cancelled: true,
              dryRun: false,
              purge,
              dataPreserved: true,
              humaHome: plan.humaHome,
            },
            pc.dim(t("uninstall.cancelled")),
            globals.json,
          );
          return;
        }
      }

      const result = await executeUninstall({
        cliOnly,
        desktopOnly,
        purge,
        dryRun,
        humaHome: globals.home,
      });

      emitOutput(result, formatUninstallOutput(result), globals.json);
    });

  // Non-intrusive cached update reminder after normal CLI commands
  program.hook("postAction", async (_thisCommand, actionCommand) => {
    try {
      const globals = getGlobalOptions(actionCommand);
      const fullCommandName =
        actionCommand.parent && actionCommand.parent !== program
          ? `${actionCommand.parent.name()} ${actionCommand.name()}`
          : actionCommand.name();

      if (fullCommandName === "daemon _run" || fullCommandName === "uninstall") {
        return;
      }

      await maybeNotifyUpdate({
        humaHome: globals.home,
        commandName: fullCommandName,
        json: Boolean(globals.json),
        locale: getLocale(),
      });
    } catch {
      // Update notifier must never interrupt or fail CLI commands
    }
  });

  return program;
}
