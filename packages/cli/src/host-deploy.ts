import { randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import pc from "picocolors";
import { probeHumaHost, resolveWranglerCommand, verifyHumaHostToken } from "@huma/storage";
import { openBrowserUrl } from "./browser.ts";
import { EMBEDDED_WORKER_BUNDLE } from "./embedded-worker.ts";

export interface CloudflareMountOptions {
  bucketName: string;
  relogin?: boolean;
  openBrowser?: boolean;
  quiet?: boolean;
  log?: (line: string) => void;
}

export interface CloudflareMountResult {
  bucketName: string;
  bucketCreated: boolean;
  authenticatedViaBrowser: boolean;
}

export interface CloudflareDeployOptions {
  workerName: string;
  bucketName: string;
  adminToken?: string;
  relogin?: boolean;
  openBrowser?: boolean;
  quiet?: boolean;
  log?: (line: string) => void;
}

export interface CloudflareDeployResult {
  workerName: string;
  bucketName: string;
  url: string;
  adminToken: string;
  healthVerified: boolean;
  authVerified: boolean;
}

interface ExecResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

async function execCapture(
  cmd: string[],
  options?: { cwd?: string; stdinText?: string },
): Promise<ExecResult> {
  const proc = Bun.spawn(cmd, {
    cwd: options?.cwd,
    stdin: options?.stdinText !== undefined ? new Response(options.stdinText) : "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);

  return { exitCode, stdout, stderr };
}

async function execInteractive(cmd: string[], cwd?: string, quiet?: boolean): Promise<number> {
  const proc = Bun.spawn(cmd, {
    cwd,
    stdin: "inherit",
    // Keep stdout clean for `--json` callers by routing wrangler login output to stderr
    stdout: quiet ? "ignore" : "pipe",
    stderr: quiet ? "ignore" : "inherit",
  });

  if (!quiet && proc.stdout) {
    const reader = proc.stdout.getReader();
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value) {
        process.stderr.write(value);
      }
    }
  }

  return proc.exited;
}

function findMonorepoWorkerEntry(): string | null {
  const candidates = [
    resolve(import.meta.dir, "../../server/src/worker.ts"),
    resolve(process.cwd(), "packages/server/src/worker.ts"),
    resolve(dirname(process.execPath), "../packages/server/src/worker.ts"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return null;
}

async function buildOrLoadWorkerBundle(): Promise<string> {
  if (EMBEDDED_WORKER_BUNDLE && EMBEDDED_WORKER_BUNDLE.length > 0) {
    return EMBEDDED_WORKER_BUNDLE;
  }

  const workerEntry = findMonorepoWorkerEntry();
  if (!workerEntry) {
    throw new Error(
      "Could not locate Huma Host Worker bundle. Reinstall huma from a release binary or run from the huma repository.",
    );
  }

  const built = await Bun.build({
    entrypoints: [workerEntry],
    target: "browser",
    format: "esm",
    minify: true,
  });

  if (!built.success || built.outputs.length === 0) {
    const logs = built.logs.map((l) => l.message).join("\n");
    throw new Error(`Failed to bundle Huma Host Cloudflare Worker:\n${logs}`);
  }

  return built.outputs[0]!.text();
}

function parseDeployedWorkerUrl(output: string): string | null {
  const workersDevMatch = /https:\/\/[a-zA-Z0-9._-]+\.workers\.dev\b/g;
  const matches = output.match(workersDevMatch);
  if (matches && matches.length > 0) {
    return matches[matches.length - 1]!;
  }
  const anyHttps = /https:\/\/[a-zA-Z0-9._-]+(?::\d+)?(?:\/[^\s"']*)?/g;
  const fallback = output.match(anyHttps);
  if (fallback) {
    for (const url of fallback) {
      if (!url.includes("developers.cloudflare.com") && !url.includes("dash.cloudflare.com")) {
        return url.replace(/\/+$/, "");
      }
    }
  }
  return null;
}

function generateAdminToken(): string {
  return `huma_adm_${randomBytes(24).toString("hex")}`;
}

export async function prepareCloudflareR2Bucket(
  options: CloudflareMountOptions,
): Promise<CloudflareMountResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const wrangler = resolveWranglerCommand();

  // Step 1: Check Cloudflare OAuth session; open browser login if needed
  let needsLogin = Boolean(options.relogin);
  if (!needsLogin) {
    log(pc.dim("Checking Cloudflare authentication…"));
    const who = await execCapture([...wrangler, "whoami"]);
    const combined = `${who.stdout}\n${who.stderr}`;
    if (
      who.exitCode !== 0 ||
      /not authenticated|please run.*login|no account|you are not logged in/i.test(combined)
    ) {
      needsLogin = true;
    }
  }

  let authenticatedViaBrowser = false;
  if (needsLogin) {
    log(pc.cyan("Opening your browser to authorize Cloudflare via OAuth (`wrangler login`)…"));
    const loginExit = await execInteractive([...wrangler, "login"], undefined, options.quiet);
    if (loginExit !== 0) {
      throw new Error("Cloudflare browser authorization (`wrangler login`) was cancelled or failed.");
    }
    authenticatedViaBrowser = true;
  }

  // Step 2: Ensure R2 storage bucket exists (creates on 1st device, reuses on 2nd+ devices)
  log(pc.dim(`Ensuring Cloudflare R2 bucket "${options.bucketName}" exists…`));
  const bucketRes = await execCapture([...wrangler, "r2", "bucket", "create", options.bucketName]);
  let bucketCreated = false;
  if (bucketRes.exitCode !== 0) {
    const combined = `${bucketRes.stdout}\n${bucketRes.stderr}`;
    if (/already exists|10004/i.test(combined)) {
      log(pc.dim(`Using existing R2 bucket "${options.bucketName}".`));
    } else if (/10042|enable r2|not enabled/i.test(combined)) {
      const r2DashUrl = "https://dash.cloudflare.com/?to=/:account/r2/overview";
      if (options.openBrowser !== false) {
        openBrowserUrl(r2DashUrl);
      }
      throw new Error(
        `Cloudflare R2 is not activated on your account yet.\nOpen ${r2DashUrl} (free tier includes 10 GB/month) to enable R2 with one click, then re-run.`,
      );
    } else {
      throw new Error(
        `Failed to create R2 bucket "${options.bucketName}":\n${bucketRes.stderr || bucketRes.stdout}`,
      );
    }
  } else {
    bucketCreated = true;
    log(pc.green(`Created R2 bucket "${options.bucketName}".`));
  }

  return {
    bucketName: options.bucketName,
    bucketCreated,
    authenticatedViaBrowser,
  };
}

export async function deployToCloudflareWorkers(
  options: CloudflareDeployOptions,
): Promise<CloudflareDeployResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const wrangler = resolveWranglerCommand();

  await prepareCloudflareR2Bucket({
    bucketName: options.bucketName,
    relogin: options.relogin,
    openBrowser: options.openBrowser,
    quiet: options.quiet,
    log,
  });

  // Step 3: Stage self-contained Worker JS + wrangler.jsonc in an isolated temp dir
  const stageDir = mkdtempSync(join(tmpdir(), "huma-cf-deploy-"));
  try {
    log(pc.dim("Preparing Huma Host Cloudflare Worker bundle…"));
    const workerCode = await buildOrLoadWorkerBundle();
    writeFileSync(join(stageDir, "worker.mjs"), workerCode, "utf-8");

    const wranglerConfig = {
      name: options.workerName,
      main: "worker.mjs",
      compatibility_date: "2026-12-01",
      observability: {
        enabled: true,
        traces: {
          enabled: true,
        },
      },
      r2_buckets: [
        {
          binding: "HUMA_BUCKET",
          bucket_name: options.bucketName,
        },
      ],
    };
    const configPath = join(stageDir, "wrangler.jsonc");
    writeFileSync(configPath, `${JSON.stringify(wranglerConfig, null, 2)}\n`, "utf-8");

    // Step 4: Deploy Worker
    log(pc.cyan(`Deploying Worker "${options.workerName}" to Cloudflare…`));
    const deployRes = await execCapture([...wrangler, "deploy", "--config", configPath], {
      cwd: stageDir,
    });
    if (deployRes.exitCode !== 0) {
      throw new Error(
        `Wrangler deploy failed:\n${deployRes.stderr || deployRes.stdout}`,
      );
    }

    const deployedUrl = parseDeployedWorkerUrl(`${deployRes.stdout}\n${deployRes.stderr}`);
    if (!deployedUrl) {
      throw new Error(
        `Worker deployed, but could not parse the *.workers.dev URL from Wrangler output:\n${deployRes.stdout}`,
      );
    }

    // Step 5: Configure HUMA_ADMIN_TOKEN secret securely via stdin
    const adminToken = options.adminToken?.trim() || generateAdminToken();
    log(pc.dim("Uploading HUMA_ADMIN_TOKEN secret to Cloudflare Workers…"));
    const secretRes = await execCapture(
      [...wrangler, "secret", "put", "HUMA_ADMIN_TOKEN", "--config", configPath],
      {
        cwd: stageDir,
        stdinText: `${adminToken}\n`,
      },
    );
    if (secretRes.exitCode !== 0) {
      throw new Error(
        `Worker deployed at ${deployedUrl}, but setting HUMA_ADMIN_TOKEN failed:\n${secretRes.stderr || secretRes.stdout}`,
      );
    }

    // Step 6: Verify live health & token authentication (allow short edge propagation)
    let healthVerified = false;
    let authVerified = false;
    for (let attempt = 0; attempt < 4; attempt += 1) {
      const health = await probeHumaHost(deployedUrl, 5_000);
      if (health?.ok) {
        healthVerified = true;
        const who = await verifyHumaHostToken(deployedUrl, adminToken);
        if (who.ok) {
          authVerified = true;
          break;
        }
      }
      await Bun.sleep(1_200);
    }

    if (options.openBrowser !== false) {
      openBrowserUrl(deployedUrl);
    }

    return {
      workerName: options.workerName,
      bucketName: options.bucketName,
      url: deployedUrl,
      adminToken,
      healthVerified,
      authVerified,
    };
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }
}
