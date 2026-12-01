import pc from "picocolors";
import { resolveWranglerCommand } from "@huma/storage";
import { openBrowserUrl } from "./browser.ts";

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
