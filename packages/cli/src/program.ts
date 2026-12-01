import { readFileSync } from "node:fs";
import { hostname } from "node:os";
import { basename, resolve } from "node:path";
import { Command } from "commander";
import pc from "picocolors";
import {
  checkoutRefOrSession,
  createDefaultAdapterRegistry,
  discoverLiveSessions,
  ingestLiveSessions,
  type LiveSessionStatus,
  type RestoreSessionOptions,
} from "@huma/adapters";
import {
  deleteRemoteCredential,
  getRemoteCredential,
  GLOBAL_PROJECT_FINGERPRINT,
  type HarnessType,
  HarnessTypeSchema,
  resolveProjectIdentity,
  HumaRepository,
  TurnRoleSchema,
} from "@huma/core";
import { startBunHumaServer } from "@huma/server";
import {
  addRemote,
  createStorageTransport,
  listConfiguredRemotes,
  pollBrowserDeviceLogin,
  probeHumaHost,
  removeRemote,
  resolveRemoteName,
  setRemoteUrl,
  startBrowserDeviceLogin,
  syncWithRemote,
  toHumaRemoteUrl,
  verifyHumaHostToken,
} from "@huma/storage";
import { openBrowserUrl } from "./browser.ts";
import {
  getDaemonStatus,
  runDaemonForeground,
  runDaemonTick,
  startDetachedDaemon,
  stopDaemonProcess,
} from "./daemon.ts";
import {
  formatBidirectionalSyncOutput,
  formatBranchesOutput,
  formatCheckoutOutput,
  formatDaemonStatusOutput,
  formatDiffOutput,
  formatHarnessDetections,
  formatLogOutput,
  formatRemotesOutput,
  formatSessionsOutput,
  formatStatusOutput,
  formatSyncResultOutput,
} from "./format.ts";
import { deployToCloudflareWorkers, prepareCloudflareR2Bucket } from "./host-deploy.ts";
import { installAntigravitySkill, uninstallAntigravitySkill } from "./setup.ts";

export interface GlobalCliOptions {
  home?: string;
  harnessHome?: string;
  cwd?: string;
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

function emitOutput(data: unknown, text: string, asJson?: boolean): void {
  if (asJson) {
    console.log(JSON.stringify(data, null, 2));
  } else {
    console.log(text);
  }
}

async function authenticateWithHumaHost(options: {
  httpBaseUrl: string;
  deviceName: string;
  explicitToken?: string;
  openBrowser: boolean;
  timeoutSeconds?: number;
  quiet?: boolean;
}): Promise<{ token: string; tokenId?: string; label?: string; role: "admin" | "device" }> {
  const health = await probeHumaHost(options.httpBaseUrl);
  if (!health) {
    throw new Error(
      `Could not reach Huma Host at ${options.httpBaseUrl}/api/v1/health. Verify the URL and ensure the server is running.`,
    );
  }

  if (options.explicitToken && options.explicitToken.trim().length > 0) {
    const token = options.explicitToken.trim();
    const who = await verifyHumaHostToken(options.httpBaseUrl, token);
    if (!who.ok) {
      throw new Error(`Authentication failed at ${options.httpBaseUrl}: ${who.error ?? "Invalid token"}`);
    }
    return {
      token,
      tokenId: who.tokenId,
      label: who.label ?? options.deviceName,
      role: who.role ?? "device",
    };
  }

  // Browser 1-click Device Approval Flow
  const started = await startBrowserDeviceLogin(options.httpBaseUrl, options.deviceName);
  const opened = options.openBrowser ? openBrowserUrl(started.approveUrl) : false;

  if (!options.quiet) {
    console.error("");
    console.error(pc.bold("Authorize this device in your browser:"));
    console.error(`  URL:  ${pc.cyan(started.approveUrl)}`);
    console.error(`  Code: ${pc.yellow(pc.bold(started.userCode))}`);
    console.error(
      pc.dim(
        opened
          ? "  Browser opened automatically. Click 'Approve Device' to finish login…"
          : "  Open the URL above in your browser and click 'Approve Device'…",
      ),
    );
  }

  const deadlineMs = Date.now() + (options.timeoutSeconds ?? 300) * 1000;
  while (Date.now() < deadlineMs) {
    await Bun.sleep(1500);
    const poll = await pollBrowserDeviceLogin(options.httpBaseUrl, started.id, started.pollSecret);
    if (poll.status === "approved" && poll.token) {
      return {
        token: poll.token,
        tokenId: poll.tokenId,
        label: poll.label ?? options.deviceName,
        role: "device",
      };
    }
    if (poll.status === "denied") {
      throw new Error("Device authorization was denied in the browser.");
    }
    if (poll.status === "expired") {
      throw new Error("Device authorization request expired. Run `huma login` again.");
    }
    if (poll.status === "invalid") {
      throw new Error("Device authorization request became invalid.");
    }
  }

  throw new Error("Timed out waiting for browser device approval. Run `huma login` again.");
}

async function resolveRemoteInputUrl(rawUrl: string, forceHuma?: boolean): Promise<{
  effectiveUrl: string;
  detectedHumaBaseUrl: string | null;
}> {
  const trimmed = rawUrl.trim();
  if (forceHuma || trimmed.startsWith("huma://") || trimmed.startsWith("huma+http://")) {
    const normalized = toHumaRemoteUrl(trimmed);
    return {
      effectiveUrl: normalized.remoteUrl,
      detectedHumaBaseUrl: normalized.httpBaseUrl,
    };
  }

  // Auto-detect plain http(s):// Huma Host URLs (skip obvious .git URLs)
  if (
    (trimmed.startsWith("https://") || trimmed.startsWith("http://")) &&
    !trimmed.endsWith(".git")
  ) {
    const health = await probeHumaHost(trimmed, 3_000);
    if (health?.ok) {
      const normalized = toHumaRemoteUrl(trimmed);
      return {
        effectiveUrl: normalized.remoteUrl,
        detectedHumaBaseUrl: normalized.httpBaseUrl,
      };
    }
  }

  return {
    effectiveUrl: trimmed,
    detectedHumaBaseUrl: null,
  };
}

export function createProgram(): Command {
  const program = new Command();

  program
    .name("huma")
    .description("Git-Native Multi-Harness AI Coding Session Version Control & Self-Hostable Hub")
    .version("0.2.0")
    .option("--home <path>", "Override ~/.huma home directory (or set HUMA_HOME)")
    .option("--harness-home <path>", "Override user home for harness discovery (or set HUMA_HARNESS_HOME)")
    .option("--cwd <path>", "Run as if invoked inside the given project directory")
    .option("--json", "Output machine-readable JSON");

  // huma init
  program
    .command("init")
    .description("Initialize ~/.huma/ session repository and scan installed harnesses")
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
        throw new Error(`Invalid --blob-threshold value: "${options.blobThreshold}"`);
      }

      const initResult = await repo.init({
        defaultBranch: options.branch,
        deviceId: options.deviceId,
        blobThresholdBytes: threshold,
        detectedHarnesses: configEntries,
      });

      const lines = [
        initResult.alreadyInitialized
          ? `${pc.yellow("huma already initialized")} at ${pc.bold(initResult.paths.home)}`
          : `${pc.green("Initialized huma session repository")} at ${pc.bold(initResult.paths.home)}`,
        `  Repo:      ${initResult.paths.repoDir}`,
        `  Device ID: ${pc.cyan(initResult.config.deviceId)}`,
        `  Branch:    ${pc.cyan(initResult.config.defaultBranch)}`,
        `  HEAD:      ${pc.yellow(initResult.headCommit?.slice(0, 7) ?? "(none)")}`,
        "",
        pc.bold("Scanned Harnesses:"),
        ...formatHarnessDetections(results),
      ];

      emitOutput({ ...initResult, scannedHarnesses: results }, lines.join("\n"), globals.json);
    });

  // huma mount (Zero-server 1-click browser OAuth cloud disk mount, e.g. `huma mount cloudflare`)
  program
    .command("mount")
    .alias("connect")
    .argument("[provider]", "Cloud provider to authorize via browser (default: cloudflare)", "cloudflare")
    .description("Mount Cloudflare R2 directly via browser OAuth (zero server, zero manual API keys)")
    .option("--bucket <name>", "Cloudflare R2 bucket name", "huma-storage")
    .option("--prefix <path>", "Optional object key prefix inside the bucket")
    .option("-r, --remote <name>", "Remote name to bind", "origin")
    .option("-b, --branch <name>", "Branch name to pull if sessions already exist", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option("--relogin", "Force opening browser for a fresh Cloudflare OAuth login")
    .option("--no-pull", "Skip pulling existing sessions from the bucket after mounting")
    .option("--no-open", "Do not automatically open browser helper links")
    .action(async (provider, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const normalizedProvider = String(provider || "cloudflare").trim().toLowerCase();
      if (!["cloudflare", "cf", "r2", "cloudflare-r2"].includes(normalizedProvider)) {
        throw new Error(
          `Unsupported browser-mount provider "${provider}". Currently supported: cloudflare (alias: r2). For WebDAV/S3/Git, use \`huma remote add origin <url>\`.`,
        );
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
        log: globals.json ? () => {} : (line) => console.error(line),
      });

      const cleanPrefix = options.prefix ? String(options.prefix).replace(/^\/+|\/+$/g, "") : "";
      const cfUrl = cleanPrefix
        ? `cf-r2://${prepared.bucketName}/${cleanPrefix}`
        : `cf-r2://${prepared.bucketName}`;

      const remote = await setRemoteUrl(repo, options.remote, cfUrl);

      let pullResult = null;
      if (options.pull !== false) {
        const transport = createStorageTransport(repo, remote.name);
        pullResult = await transport.pull({ branch: options.branch });
      }

      const projects = repo.listProjects();
      const sessions = repo.listSessions({ all: true });

      const lines = [
        "",
        `${pc.green(pc.bold("Mounted Cloudflare R2 via browser OAuth!"))}`,
        `  Remote:    ${pc.bold(remote.name)} ${pc.yellow("[cf-r2]")} → ${remote.url}`,
        `  Bucket:    ${prepared.bucketName}${prepared.bucketCreated ? pc.green(" (newly created)") : pc.dim(" (existing)")}`,
        `  Device ID: ${pc.cyan(initResult.config.deviceId)}`,
        ...(pullResult
          ? [
              `  Pull:      ${pullResult.updated ? pc.green(pullResult.message ?? "Synced") : pc.dim(pullResult.message ?? "Ready")}`,
              `  Sessions:  ${projects.length} project(s), ${sessions.length} session(s)${pullResult.blobsDownloaded ? `, ${pullResult.blobsDownloaded} blob(s) fetched` : ""}`,
            ]
          : []),
        "",
        pc.bold("Next steps:"),
        ...(sessions.length > 0
          ? [
              "  huma list --all                  # Inspect synced sessions",
              "  huma checkout <session-slug>     # Resume any session locally",
              "  huma daemon start                # Enable automatic background sync",
            ]
          : [
              "  huma sync                        # Push local sessions to Cloudflare R2",
              "  huma daemon start                # Enable automatic background sync",
              "  # On any other computer, simply run: `huma mount cloudflare`",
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

  // huma login
  program
    .command("login")
    .argument("<hostUrl>", "Huma Host URL (e.g. https://my-huma.workers.dev or http://127.0.0.1:8787)")
    .description("Authenticate this machine with a Huma Host (opens browser for 1-click approval)")
    .option("-r, --remote <name>", "Remote name to configure", "origin")
    .option("-t, --token <token>", "Authenticate directly using an Admin or Device API token (headless/SSH)")
    .option("--clone", "Immediately pull all synced sessions after logging in")
    .option("-b, --branch <name>", "Branch name to pull when using --clone", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option("--device-name <name>", "Friendly device label shown in Huma Hub")
    .option("--no-browser", "Do not automatically open the browser")
    .option("--timeout <seconds>", "Max seconds to wait for browser approval", "300")
    .action(async (hostUrl, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const registry = getRegistry(globals);
      const { results, configEntries } = await registry.detectAll();

      const initResult = await repo.init({
        defaultBranch: options.branch,
        deviceId: options.deviceId,
        detectedHarnesses: configEntries,
      });

      const { remoteUrl, httpBaseUrl } = toHumaRemoteUrl(hostUrl);
      const deviceName = options.deviceName?.trim() || initResult.config.deviceName || hostname();
      const timeoutSeconds = Number.parseInt(options.timeout, 10) || 300;

      const auth = await authenticateWithHumaHost({
        httpBaseUrl,
        deviceName,
        explicitToken: options.token,
        openBrowser: options.browser !== false,
        timeoutSeconds,
        quiet: Boolean(globals.json),
      });

      const remote = await setRemoteUrl(repo, options.remote, remoteUrl, {
        humaToken: auth.token,
        humaTokenId: auth.tokenId,
        humaLabel: auth.label,
      });

      let pullResult = null;
      if (options.clone) {
        const transport = createStorageTransport(repo, remote.name);
        pullResult = await transport.pull({ branch: options.branch });
      }

      const projects = repo.listProjects();
      const sessions = repo.listSessions({ all: true });

      const lines = [
        `${pc.green("Signed in to Huma Host")} ${pc.bold(httpBaseUrl)}`,
        `  Remote:    ${pc.bold(remote.name)} ${pc.green("[huma]")} → ${remote.url}`,
        `  Role:      ${pc.cyan(auth.role)}${auth.label ? pc.dim(` (${auth.label})`) : ""}`,
        `  Device ID: ${pc.cyan(initResult.config.deviceId)}`,
      ];
      if (pullResult) {
        lines.push(
          `  Pull:      ${pullResult.diverged ? pc.yellow(pullResult.message ?? "Diverged") : pc.green(pullResult.message ?? "Done")}`,
          `  Synced:    ${projects.length} project(s), ${sessions.length} session(s)${pullResult.blobsDownloaded ? `, ${pullResult.blobsDownloaded} blob(s) fetched` : ""}`,
        );
      }
      lines.push(
        "",
        pc.bold("Next steps:"),
        ...(pullResult
          ? [
              "  huma list --all                  # Inspect synced sessions",
              "  huma checkout <session-slug>     # Resume any session locally",
              "  huma daemon start                # Enable automatic background sync",
            ]
          : [
              "  huma sync                        # Pull & push sessions with your Huma Host",
              "  huma clone                       # Pull all sessions onto this machine",
              "  huma daemon start                # Enable automatic background sync",
            ]),
      );

      emitOutput(
        {
          hostUrl: httpBaseUrl,
          remote,
          role: auth.role,
          tokenId: auth.tokenId ?? null,
          label: auth.label ?? null,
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
    .description("Remove stored Huma Host or storage credentials for a remote")
    .action((remote, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const remoteName = resolveRemoteName(repo, remote);
      const removed = deleteRemoteCredential(repo.paths, remoteName);
      emitOutput(
        { remote: remoteName, removed },
        removed
          ? `${pc.green("Cleared saved credentials")} for remote ${pc.bold(remoteName)}`
          : pc.dim(`No saved credentials found for remote "${remoteName}".`),
        globals.json,
      );
    });

  // huma serve
  program
    .command("serve")
    .description("Start a self-hosted Huma Host server + Web Portal on this machine")
    .option("-p, --port <port>", "Port to listen on", process.env.PORT ?? "8787")
    .option("-H, --host <hostname>", "Bind hostname (use 0.0.0.0 for LAN/Docker)", process.env.HOST ?? "127.0.0.1")
    .option("-d, --data-dir <path>", "Directory for persisted bundles, blobs, index, and tokens")
    .option("--admin-token <token>", "Explicit HUMA_ADMIN_TOKEN (auto-generated & saved if omitted)")
    .option("--open", "Open the Huma Hub Web Portal in your browser")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const port = Number.parseInt(options.port, 10);
      if (!Number.isFinite(port) || port < 0 || port > 65535) {
        throw new Error(`Invalid --port value: "${options.port}"`);
      }

      const dataDir = options.dataDir ? resolve(options.dataDir) : repo.paths.serverDataDir;
      const running = startBunHumaServer({
        port,
        host: options.host,
        dataDir,
        adminToken: options.adminToken ?? process.env.HUMA_ADMIN_TOKEN,
      });

      const displayUrl =
        options.host === "0.0.0.0" ? `http://127.0.0.1:${running.port}` : running.url;

      if (options.open) {
        openBrowserUrl(displayUrl);
      }

      console.log(`${pc.green(pc.bold("Huma Host listening"))} at ${pc.cyan(running.url)}`);
      console.log(`  Web Portal:  ${pc.cyan(displayUrl)}`);
      console.log(`  Data Dir:    ${pc.dim(running.dataDir)}`);
      if (running.adminTokenGenerated) {
        console.log(`  Admin Token: ${pc.yellow(pc.bold(running.adminToken))} ${pc.dim("(generated & saved with 0600)")}`);
      } else {
        console.log(`  Admin Token: ${pc.dim("(loaded from existing .admin-token or HUMA_ADMIN_TOKEN)")}`);
      }
      console.log("");
      console.log(pc.bold("Connect any computer:"));
      console.log(`  ${pc.cyan(`huma login ${displayUrl} --clone`)}`);
      console.log("");
      console.log(pc.dim("Press Ctrl+C to stop."));

      await new Promise<void>((resolveStop) => {
        const stop = () => {
          running.stop();
          resolveStop();
        };
        process.once("SIGINT", stop);
        process.once("SIGTERM", stop);
      });
    });

  // huma host
  const hostCmd = program
    .command("host")
    .description("Deploy or manage your personal Huma Host (Cloudflare Workers + R2 or local server)");

  hostCmd
    .command("deploy")
    .description("1-command deploy Huma Host to Cloudflare Workers + R2 (opens browser for Cloudflare OAuth)")
    .option("-n, --name <workerName>", "Cloudflare Worker name", "huma-host")
    .option("--bucket <bucketName>", "Cloudflare R2 bucket name", "huma-storage")
    .option("--admin-token <token>", "Use an explicit HUMA_ADMIN_TOKEN instead of generating one")
    .option("--relogin", "Force fresh Cloudflare OAuth login in your browser")
    .option("-r, --remote <name>", "Local remote name to bind automatically", "origin")
    .option("--no-bind", "Do not automatically bind local ~/.huma/ remote")
    .option("--no-open", "Do not open the deployed Web Portal in your browser")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const deployed = await deployToCloudflareWorkers({
        workerName: options.name,
        bucketName: options.bucket,
        adminToken: options.adminToken,
        relogin: Boolean(options.relogin),
        openBrowser: options.open !== false && !globals.json,
        quiet: Boolean(globals.json),
        log: globals.json ? () => {} : (line) => console.error(line),
      });

      let boundRemote = null;
      if (options.bind !== false) {
        const repo = getRepo(globals);
        const registry = getRegistry(globals);
        const { configEntries } = await registry.detectAll();
        await repo.init({ detectedHarnesses: configEntries });
        const { remoteUrl } = toHumaRemoteUrl(deployed.url);
        boundRemote = await setRemoteUrl(repo, options.remote, remoteUrl, {
          humaToken: deployed.adminToken,
          humaLabel: "cloudflare-host-admin",
        });
      }

      const lines = [
        "",
        `${pc.green(pc.bold("Huma Host deployed to Cloudflare Workers + R2!"))}`,
        `  Web Portal:  ${pc.cyan(pc.bold(deployed.url))}`,
        `  Worker:      ${deployed.workerName}`,
        `  R2 Bucket:   ${deployed.bucketName}`,
        `  Admin Token: ${pc.yellow(pc.bold(deployed.adminToken))}`,
        `  Health:      ${deployed.healthVerified ? pc.green("verified") : pc.yellow("propagating")} · Auth: ${deployed.authVerified ? pc.green("verified") : pc.yellow("propagating")}`,
        ...(boundRemote
          ? [`  Local CLI:   bound remote ${pc.bold(boundRemote.name)} → ${boundRemote.url}`]
          : []),
        "",
        pc.bold("Save your Admin Token (needed to sign in to the Web Portal), then:"),
        `  ${pc.cyan("huma sync")}                                       # Push sessions from this machine`,
        `  ${pc.cyan(`huma login ${deployed.url} --clone`)}   # Connect any other laptop via browser 1-click approval`,
      ];

      emitOutput(
        {
          ...deployed,
          remote: boundRemote,
        },
        lines.join("\n"),
        globals.json,
      );
    });

  // huma clone
  program
    .command("clone")
    .argument(
      "[url]",
      "Huma Host URL or remote storage URL (omit if already logged in via `huma login`)",
    )
    .description("Initialize ~/.huma/ on a new machine and pull existing sessions from a Huma Host or storage remote")
    .option("-r, --remote <name>", "Remote name", "origin")
    .option("-b, --branch <name>", "Branch name to pull", "main")
    .option("--device-id <id>", "Explicit device identifier")
    .option("--huma", "Force treating <url> as a Huma Host server")
    .option("--no-browser", "Do not automatically open the browser if Huma Host login is required")
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "Huma Host API token or WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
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
        const resolved = await resolveRemoteInputUrl(url, Boolean(options.huma));
        let humaToken = options.token as string | undefined;
        let humaTokenId: string | undefined;
        let humaLabel: string | undefined;

        if (resolved.detectedHumaBaseUrl) {
          const existingCred = getRemoteCredential(repo.paths, options.remote);
          const hasExistingHumaToken = existingCred?.kind === "huma" && Boolean(existingCred.token);
          if (!humaToken && !hasExistingHumaToken && !process.env.HUMA_TOKEN) {
            const auth = await authenticateWithHumaHost({
              httpBaseUrl: resolved.detectedHumaBaseUrl,
              deviceName: initResult.config.deviceName || hostname(),
              openBrowser: options.browser !== false,
              quiet: Boolean(globals.json),
            });
            humaToken = auth.token;
            humaTokenId = auth.tokenId;
            humaLabel = auth.label;
          }
        }

        const configured = await setRemoteUrl(repo, options.remote, resolved.effectiveUrl, {
          humaToken,
          humaTokenId,
          humaLabel,
          username: options.username,
          password: options.password,
          bearerToken: options.token,
          accessKeyId: options.accessKey,
          secretAccessKey: options.secretKey,
          sessionToken: options.sessionToken,
          endpoint: options.endpoint,
          region: options.region,
          accountId: options.accountId,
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

      const transport = createStorageTransport(repo, remoteName);
      const pullResult = await transport.pull({ branch: options.branch });
      const projects = repo.listProjects();
      const sessions = repo.listSessions({ all: true });

      const lines = [
        `${pc.green("Cloned huma sessions")} into ${pc.bold(initResult.paths.home)}`,
        `  Remote:    ${pc.bold(remoteName)} [${remoteKind}] → ${remoteUrlDisplay}`,
        `  Device ID: ${pc.cyan(initResult.config.deviceId)}`,
        `  Pull:      ${pullResult.diverged ? pc.yellow(pullResult.message ?? "Diverged") : pc.green(pullResult.message ?? "Done")}`,
        `  Synced:    ${projects.length} project(s), ${sessions.length} session(s)${pullResult.blobsDownloaded ? `, ${pullResult.blobsDownloaded} blob(s) fetched` : ""}`,
        "",
        pc.bold("Next steps:"),
        "  huma list --all                  # Inspect synced sessions",
        "  huma checkout <session-slug>     # Resume any session on this machine",
        "  huma daemon start                # Enable automatic background sync",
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
    .description("Show current project fingerprint, branch, pending changes, and live harness deltas")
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
    .description("List sessions aggregated across tracked repo and live harnesses")
    .option("-a, --all", "List sessions across all projects")
    .option("-p, --project <fingerprint>", "Explicit project fingerprint")
    .option("--harness <harness>", "Filter by harness (antigravity|claude-code|codex|gemini-cli|manual)")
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
    .description("Ingest live harness deltas and commit session snapshots to ~/.huma/repo/")
    .option("-m, --message <message>", "Commit message")
    .option("-p, --project <fingerprint>", "Scope commit to a specific project fingerprint")
    .option("-s, --session <slug>", "Scope commit to a specific session slug")
    .option("--conversation <id>", "Ingest and commit a specific harness conversation ID (or prefix)")
    .option("--harness <harness>", "Restrict live harness ingestion to a specific harness")
    .option("--no-sync", "Do not ingest live harness sessions before committing")
    .option("--include-tool-results", "Include raw tool execution outputs when ingesting transcripts")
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
            `Ingested live sessions: ${ingestion.created} new, ${ingestion.updated} updated (+${ingestion.totalTurnsAdded} turn(s), ${ingestion.totalArtifactsWritten} artifact(s))`,
          ),
        );
      }

      if (result.committed) {
        lines.push(
          `[${pc.cyan(result.branch ?? "HEAD")} ${pc.yellow(result.shortSha ?? "")}] ${result.message}`,
        );
        lines.push(`  ${pc.dim(`${result.filesCommitted} file(s) committed`)}`);
      } else {
        lines.push(pc.dim("Nothing to commit (working tree and live harness sessions up to date)."));
      }

      emitOutput({ ...result, ingestion }, lines.join("\n"), globals.json);
    });

  // huma setup
  const setupCmd = program
    .command("setup")
    .description("Install local AI harness integrations (e.g. Antigravity sidebar restore skill)");

  setupCmd
    .command("antigravity")
    .description(
      "Install the huma Skill into ~/.gemini/config/skills/huma/ so Antigravity can pull and restore sessions straight into your sidebar",
    )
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
              `${pc.green("Installed huma Antigravity Skill")} at ${pc.bold(res.skillPath)}`,
              "",
              pc.bold("Now inside Antigravity you can simply say:"),
              `  ${pc.cyan('"Pull and restore my latest huma session into the sidebar"')}`,
              `  ${pc.cyan('"Run huma checkout <slug>"')}`,
            ].join("\n")
          : res.action === "uninstalled"
            ? `${pc.red("Removed huma Antigravity Skill")} (${res.skillPath})`
            : pc.dim(`huma Antigravity Skill is not installed at ${res.skillPath}.`);

      emitOutput(res, text, globals.json);
    });

  // huma checkout
  program
    .command("checkout")
    .argument("<target>", "Session slug, <ref>:<slug>, conversation ID, branch, or checkpoint")
    .description("Restore a session into a target harness (or switch session branches)")
    .option("--to <harness>", "Target harness (antigravity|claude-code|codex|gemini-cli|handoff)")
    .option("-s, --session <slug>", "Session slug to restore when <target> is a Git ref")
    .option("-p, --project <fingerprint>", "Explicit project fingerprint")
    .option("--handoff-only", "Materialize portable HANDOFF.md bundle without calling live harness APIs")
    .option("--mode <mode>", "Restore mode (auto|native|conversation-service|handoff|agy-cli)")
    .option("--model <model>", "Model alias or ID when creating a new Antigravity conversation")
    .option("--project-id <id>", "Antigravity projectId override for ConversationService")
    .option("--out-dir <dir>", "Custom output directory for materialized handoff bundle")
    .option("--no-prompt", "Create empty conversation without submitting the initial handoff prompt")
    .option("-f, --force", "Overwrite existing native session files (.pb / .jsonl) if present")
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
      });

      emitOutput(result, formatCheckoutOutput(result), globals.json);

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
    .description("Create a named milestone commit and annotated tag")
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
        `${pc.magenta("Checkpoint created:")} ${pc.bold(result.checkpointName)} ${pc.dim(`(${result.tagName})`)}`,
        `  Commit:  ${pc.yellow(result.shortSha)} on ${pc.cyan(result.branch ?? "HEAD")}`,
        `  Message: ${result.message}`,
      ].join("\n");

      emitOutput(result, text, globals.json);
    });

  // huma branch
  program
    .command("branch")
    .argument("[name]", "New branch name to create")
    .argument("[fromRef]", "Starting commit, branch, or checkpoint name")
    .description("List, create, switch, or delete session branches")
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
          `${pc.red("Deleted branch")} ${pc.bold(target)}`,
          globals.json,
        );
        return;
      }

      if (options.switch) {
        const branch = await repo.switchBranch(options.switch);
        emitOutput(
          { action: "switch", branch },
          `Switched to branch ${pc.green(pc.bold(branch.name))} ${pc.dim(`(${branch.shortSha})`)}`,
          globals.json,
        );
        return;
      }

      if (name) {
        const branch = await repo.createBranch(name, {
          fromRef,
          checkout: Boolean(options.checkout),
        });
        const verb = options.checkout ? "Created and switched to branch" : "Created branch";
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

  // huma log
  program
    .command("log")
    .description("Inspect session commit history, branches, and checkpoints")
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
        throw new Error(`Invalid --limit value: "${options.limit}"`);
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
        console.log(graphText || pc.dim("No commits found."));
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
    .description("Show semantic diff of sessions, turns, artifacts, and context")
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
    .description("Manage switchable storage backends (Huma Host, Native Git, WebDAV, S3/R2, or rclone://)");

  remoteCmd
    .command("list", { isDefault: true })
    .alias("ls")
    .description("List configured storage remotes")
    .action((_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const remotes = listConfiguredRemotes(repo);
      emitOutput({ remotes }, formatRemotesOutput(remotes), globals.json);
    });

  remoteCmd
    .command("add")
    .argument("<name>", "Remote name (e.g. origin)")
    .argument(
      "<url>",
      "Storage URL (huma://..., webdavs://..., s3://bucket/prefix, r2://bucket/prefix, git@..., rclone://...)",
    )
    .description("Add a new storage remote (credentials stored securely in ~/.huma/credentials.json)")
    .option("--huma", "Force treating <url> as a Huma Host server")
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "Huma Host API token or WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region (defaults to 'auto' for R2, 'us-east-1' for S3)")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
    .action(async (name, url, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const resolved = await resolveRemoteInputUrl(url, Boolean(options.huma));
      const added = await addRemote(repo, name, resolved.effectiveUrl, {
        humaToken: options.token,
        username: options.username,
        password: options.password,
        bearerToken: options.token,
        accessKeyId: options.accessKey,
        secretAccessKey: options.secretKey,
        sessionToken: options.sessionToken,
        endpoint: options.endpoint,
        region: options.region,
        accountId: options.accountId,
      });
      const authNote = added.hasStoredCredentials ? pc.dim(" (credentials saved to credentials.json)") : "";
      emitOutput(
        added,
        `${pc.green("Added remote")} ${pc.bold(added.name)} [${added.kind}] → ${added.url}${authNote}`,
        globals.json,
      );
    });

  remoteCmd
    .command("set-url")
    .argument("<name>", "Remote name")
    .argument("<url>", "New storage backend URL")
    .description("Switch an existing remote to another Huma Host, Git, WebDAV, S3/R2, or rclone backend")
    .option("--huma", "Force treating <url> as a Huma Host server")
    .option("--username <user>", "WebDAV Basic Auth username")
    .option("--password <pass>", "WebDAV Basic Auth password / app password")
    .option("--token <bearer>", "Huma Host API token or WebDAV Bearer token")
    .option("--access-key <id>", "S3 / R2 Access Key ID")
    .option("--secret-key <secret>", "S3 / R2 Secret Access Key")
    .option("--session-token <token>", "Optional temporary S3 session token")
    .option("--endpoint <url>", "Custom S3-compatible endpoint (MinIO, OSS, R2, B2)")
    .option("--region <region>", "S3 region")
    .option("--account-id <id>", "Cloudflare Account ID for r2:// remotes")
    .action(async (name, url, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const resolved = await resolveRemoteInputUrl(url, Boolean(options.huma));
      const updated = await setRemoteUrl(repo, name, resolved.effectiveUrl, {
        humaToken: options.token,
        username: options.username,
        password: options.password,
        bearerToken: options.token,
        accessKeyId: options.accessKey,
        secretAccessKey: options.secretKey,
        sessionToken: options.sessionToken,
        endpoint: options.endpoint,
        region: options.region,
        accountId: options.accountId,
      });
      const authNote = updated.hasStoredCredentials ? pc.dim(" (credentials saved)") : "";
      emitOutput(
        updated,
        `${pc.green("Updated remote")} ${pc.bold(updated.name)} [${updated.kind}] → ${updated.url}${authNote}`,
        globals.json,
      );
    });

  remoteCmd
    .command("remove")
    .alias("rm")
    .argument("<name>", "Remote name to remove")
    .description("Remove a configured storage remote")
    .action(async (name, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      await removeRemote(repo, name);
      emitOutput({ removed: name }, `${pc.red("Removed remote")} ${pc.bold(name)}`, globals.json);
    });

  remoteCmd
    .command("verify")
    .argument("[name]", "Remote name (defaults to default remote)")
    .description("Verify connectivity to the configured Git or rclone remote")
    .action(async (name, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, name);
      const result = await transport.verify();
      emitOutput(
        { remote: transport.remoteName, kind: transport.kind, url: transport.url, ...result },
        result.ok
          ? `${pc.green("OK:")} ${result.message ?? transport.url}`
          : `${pc.red("FAILED:")} ${result.message ?? transport.url}`,
        globals.json,
      );
      if (!result.ok) {
        process.exitCode = 1;
      }
    });

  // huma push
  program
    .command("push")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .argument("[branch]", "Branch name (defaults to current branch)")
    .description("Push session commits, tags, and large blobs to the configured storage backend")
    .option("-f, --force", "Force update remote branch")
    .option("--no-fork", "Fail instead of auto-forking to device/<id>/<branch> on divergence")
    .action(async (remote, branch, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, remote);
      const res = await transport.push({
        branch,
        force: Boolean(options.force),
        autoForkOnDiverge: options.fork !== false,
      });
      emitOutput(res, formatSyncResultOutput("Push", res), globals.json);
    });

  // huma pull
  program
    .command("pull")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .argument("[branch]", "Branch name (defaults to current branch)")
    .description("Pull session commits, tags, and blobs from the configured storage backend")
    .action(async (remote, branch, _options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const transport = createStorageTransport(repo, remote);
      const res = await transport.pull({ branch });
      emitOutput(res, formatSyncResultOutput("Pull", res), globals.json);
    });

  // huma sync
  program
    .command("sync")
    .argument("[remote]", "Remote name (defaults to default remote)")
    .description("Ingest live harness deltas, commit, pull, and push bidirectionally")
    .option("-b, --branch <branch>", "Branch name")
    .option("--no-commit", "Skip ingesting and committing live harness sessions before syncing")
    .option("--no-fork", "Fail instead of auto-forking on divergence")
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
      });

      const lines: string[] = [];
      if (commitSummary?.commit.committed) {
        lines.push(
          `${pc.green("Committed")} [${pc.cyan(commitSummary.commit.branch ?? "HEAD")} ${pc.yellow(commitSummary.commit.shortSha ?? "")}] ${commitSummary.commit.message}`,
        );
      }
      lines.push(formatBidirectionalSyncOutput(syncRes));

      emitOutput({ ...syncRes, localSnapshot: commitSummary }, lines.join("\n"), globals.json);
    });

  // huma daemon
  const daemonCmd = program
    .command("daemon")
    .description("Manage the background auto-snapshot and auto-sync daemon");

  daemonCmd
    .command("start")
    .description("Start the background huma daemon")
    .option("-i, --interval <seconds>", "Polling interval in seconds", "30")
    .option("-r, --remote <name>", "Remote name to sync with automatically")
    .option("--no-push", "Only auto-snapshot locally without pushing to remote")
    .option("--foreground", "Run daemon in the foreground instead of detaching")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const seconds = Number.parseFloat(options.interval);
      if (!Number.isFinite(seconds) || seconds <= 0) {
        throw new Error(`Invalid --interval value: "${options.interval}"`);
      }
      const intervalMs = Math.round(seconds * 1000);

      if (options.foreground) {
        await runDaemonForeground(repo, getRegistry(globals), {
          intervalMs,
          remoteName: options.remote,
          autoPush: options.push !== false,
        });
        return;
      }

      const harnessHome = globals.harnessHome ?? process.env.HUMA_HARNESS_HOME;
      const report = await startDetachedDaemon(repo, {
        humaHome: repo.paths.home,
        harnessHome: harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : undefined,
        intervalMs,
        remoteName: options.remote,
        autoPush: options.push !== false,
      });

      emitOutput(report, formatDaemonStatusOutput(report), globals.json);
    });

  daemonCmd
    .command("stop")
    .description("Stop the running background huma daemon")
    .action(async (_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const res = await stopDaemonProcess(repo.paths);
      const text = res.wasRunning
        ? `${pc.green("Stopped huma daemon")} (PID ${res.pid})`
        : pc.dim("huma daemon is not running.");
      emitOutput(res, text, globals.json);
    });

  daemonCmd
    .command("status")
    .description("Show background huma daemon status, PID, and recent sync stats")
    .action((_options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const report = getDaemonStatus(repo.paths);
      emitOutput(report, formatDaemonStatusOutput(report), globals.json);
    });

  daemonCmd
    .command("tick")
    .description("Execute a single auto-snapshot and sync cycle immediately (useful for hooks/cron)")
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
        `${pc.bold("Daemon tick completed")} (${summary.at})`,
        `  Ingested: ${summary.ingestedCreated} new, ${summary.ingestedUpdated} updated (+${summary.turnsAdded} turn(s), ${summary.artifactsWritten} artifact(s))`,
        `  Commit:   ${summary.committed ? pc.green(summary.commitSha?.slice(0, 7) ?? "ok") : pc.dim("no changes")}`,
        `  Sync:     remote=${summary.remoteName ?? "(none)"} pulled=${summary.pulled} pushed=${summary.pushed}${summary.deviceBranchCreated ? ` forked=${summary.deviceBranchCreated}` : ""}`,
      ].join("\n");
      emitOutput(summary, text, globals.json);
    });

  // Hidden internal worker entrypoint for detached `huma daemon start`
  daemonCmd
    .command("_run", { hidden: true })
    .option("--interval-ms <ms>", "Polling interval in ms", "30000")
    .option("-r, --remote <name>", "Remote name")
    .option("--no-push", "Disable remote sync")
    .action(async (options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const intervalMs = Number.parseInt(options.intervalMs, 10) || 30_000;
      await runDaemonForeground(repo, getRegistry(globals), {
        intervalMs,
        remoteName: options.remote,
        autoPush: options.push !== false,
      });
    });

  // huma session (manual IR authoring/inspection utilities)
  const sessionCmd = program
    .command("session")
    .description("Create and inspect Canonical IR sessions directly");

  sessionCmd
    .command("new")
    .argument("<title>", "Session title")
    .description("Create a new Canonical IR session for the current project")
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

      const text = `${pc.green("Created session")} ${pc.bold(meta.slug)} (${meta.title}) ${pc.dim(`[${meta.sourceHarness}]`)}`;
      emitOutput(meta, text, globals.json);
    });

  sessionCmd
    .command("turn")
    .argument("<sessionSlug>", "Session slug")
    .argument("<content>", "Turn content text")
    .description("Append a turn to a session")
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

      const text = `${pc.green("Appended turn")} #${String(added.turn.sequence).padStart(4, "0")} [${added.turn.role}] → ${pc.dim(added.filename)}`;
      emitOutput(added, text, globals.json);
    });

  sessionCmd
    .command("artifact")
    .argument("<sessionSlug>", "Session slug")
    .argument("<filePath>", "Local file to attach as an artifact")
    .description("Attach a file to a session (large files automatically become blob pointers)")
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
      const modeLabel = res.storedAsBlobPointer ? pc.magenta("blob pointer") : pc.green("inline");
      const text = `Attached artifact ${pc.bold(res.relativeName)} (${modeLabel}, ${res.sizeBytes} B) → ${pc.dim(res.repoRelPath)}`;
      emitOutput(res, text, globals.json);
    });

  sessionCmd
    .command("show")
    .argument("<sessionSlug>", "Session slug")
    .description("Show detailed session metadata, turns, and artifacts")
    .option("--global", "Look up session under _global")
    .action(async (sessionSlug, options, cmd) => {
      const globals = getGlobalOptions(cmd);
      const repo = getRepo(globals);
      const projectFingerprint = options.global
        ? GLOBAL_PROJECT_FINGERPRINT
        : (await resolveProjectIdentity(getCwd(globals))).fingerprint;

      const detail = repo.getSession(projectFingerprint, sessionSlug);
      if (!detail) {
        throw new Error(`Session "${sessionSlug}" not found in project "${projectFingerprint}".`);
      }

      const lines = [
        `${pc.bold(detail.meta.title)} ${pc.dim(`[${detail.meta.slug}]`)}`,
        `  Project: ${detail.projectFingerprint} · Harness: ${pc.cyan(detail.meta.sourceHarness)} · Device: ${detail.meta.sourceDevice}`,
        `  Turns: ${detail.turns.length} · Artifacts: ${detail.artifacts.length} · Merges: ${detail.merges.length}`,
      ];
      if (detail.turns.length > 0) {
        lines.push("", pc.bold("Turns:"));
        for (const t of detail.turns) {
          lines.push(
            `  ${pc.cyan(`#${String(t.sequence).padStart(4, "0")}`)} [${t.role}/${t.type}] ${t.content}`,
          );
        }
      }
      if (detail.artifacts.length > 0) {
        lines.push("", pc.bold("Artifacts:"));
        for (const a of detail.artifacts) {
          lines.push(`  - ${a}`);
        }
      }

      emitOutput(detail, lines.join("\n"), globals.json);
    });

  return program;
}
