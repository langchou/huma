import pc from "picocolors";
import {
  buildWranglerEnv,
  resolveWranglerCommand,
  resolveWranglerWorkDir,
  stripAnsi,
} from "@huma/storage";
import { openBrowserUrl } from "./browser.ts";
import { t } from "./i18n.ts";

export interface CloudflareMountOptions {
  bucketName: string;
  relogin?: boolean;
  openBrowser?: boolean;
  quiet?: boolean;
  humaHome?: string;
  log?: (line: string) => void;
}

export interface CloudflareMountResult {
  bucketName: string;
  bucketCreated: boolean;
  authenticatedViaBrowser: boolean;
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
  const cwd = options?.cwd && options.cwd !== "/" ? options.cwd : resolveWranglerWorkDir();
  const proc = Bun.spawn(cmd, {
    cwd,
    env: buildWranglerEnv(),
    stdin: options?.stdinText !== undefined ? new Response(options.stdinText) : "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });

  const [rawStdout, rawStderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);

  return {
    exitCode,
    stdout: stripAnsi(rawStdout),
    stderr: stripAnsi(rawStderr),
  };
}

async function execInteractive(cmd: string[], cwd?: string, quiet?: boolean): Promise<number> {
  const effectiveCwd = cwd && cwd !== "/" ? cwd : resolveWranglerWorkDir();
  const proc = Bun.spawn(cmd, {
    cwd: effectiveCwd,
    env: buildWranglerEnv(),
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

export async function prepareCloudflareR2Bucket(
  options: CloudflareMountOptions,
): Promise<CloudflareMountResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const wrangler = resolveWranglerCommand();
  const workDir = resolveWranglerWorkDir(options.humaHome);

  // Step 1: Check Cloudflare OAuth session; open browser login if needed
  let needsLogin = Boolean(options.relogin);
  if (!needsLogin) {
    log(pc.dim(t("mount.cf.checkingAuth")));
    const who = await execCapture([...wrangler, "whoami"], { cwd: workDir });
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
    log(pc.cyan(t("mount.cf.openingBrowser")));
    const loginExit = await execInteractive([...wrangler, "login"], workDir, options.quiet);
    if (loginExit !== 0) {
      throw new Error(t("mount.cf.loginFailed"));
    }
    authenticatedViaBrowser = true;
  }

  // Step 2: Ensure R2 storage bucket exists (creates on 1st device, reuses on 2nd+ devices)
  log(pc.dim(t("mount.cf.ensuringBucket", { bucket: options.bucketName })));
  const bucketRes = await execCapture([...wrangler, "r2", "bucket", "create", options.bucketName], {
    cwd: workDir,
  });
  let bucketCreated = false;
  if (bucketRes.exitCode !== 0) {
    const combined = `${bucketRes.stdout}\n${bucketRes.stderr}`;
    if (/already exists|10004/i.test(combined)) {
      log(pc.dim(t("mount.cf.usingExistingBucket", { bucket: options.bucketName })));
    } else if (/10042|enable r2|not enabled/i.test(combined)) {
      const r2DashUrl = "https://dash.cloudflare.com/?to=/:account/r2/overview";
      if (options.openBrowser !== false) {
        openBrowserUrl(r2DashUrl);
      }
      throw new Error(t("mount.cf.r2NotEnabled", { url: r2DashUrl }));
    } else {
      throw new Error(
        t("mount.cf.createBucketFailed", {
          bucket: options.bucketName,
          details: stripAnsi(bucketRes.stderr || bucketRes.stdout).trim(),
        }),
      );
    }
  } else {
    bucketCreated = true;
    log(pc.green(t("mount.cf.createdBucket", { bucket: options.bucketName })));
  }

  return {
    bucketName: options.bucketName,
    bucketCreated,
    authenticatedViaBrowser,
  };
}
