import { randomBytes, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import pc from "picocolors";
import {
  type GdriveCredential,
  getRemoteCredential,
  type HumaRepository,
  setRemoteCredential,
} from "@huma/core";
import {
  buildGoogleOAuthUrl,
  buildRcloneEnv,
  exchangeGoogleOAuthCode,
  findRcloneBinary,
  generatePkcePair,
  GoogleDriveObjectStore,
  parseGoogleDesktopClientJson,
  parseRemoteUrl,
  RcloneRunner,
  resolveGoogleDriveScope,
  resolveRcloneWorkDir,
  stripAnsi,
} from "@huma/storage";
import { openBrowserUrl } from "./browser.ts";
import { t } from "./i18n.ts";

const DEFAULT_OAUTH_TIMEOUT_MS = 180_000;
const OAUTH_CALLBACK_PATH = "/oauth2/callback";
export const HUMA_RCLONE_GDRIVE_REMOTE = "huma-gdrive";

export type GoogleDriveAuthMethod = "native-oauth" | "rclone-oauth";

export interface GoogleDriveMountOptions {
  repo: HumaRepository;
  remoteName: string;
  folder?: string;
  appData?: boolean;
  clientId?: string;
  clientSecret?: string;
  clientJsonPath?: string;
  relogin?: boolean;
  openBrowser?: boolean;
  quiet?: boolean;
  timeoutMs?: number;
  rcloneBin?: string;
  /** Optional env override (primarily for tests). */
  env?: Record<string, string | undefined>;
  /** Restrict rclone binary lookup strictly to `env.PATH` (primarily for tests). */
  searchOnlyEnvPath?: boolean;
  authBaseUrl?: string;
  tokenUrl?: string;
  apiBaseUrl?: string;
  uploadBaseUrl?: string;
  fetchImpl?: typeof fetch;
  log?: (line: string) => void;
  /** Optional hook invoked once the loopback OAuth authorization URL is ready (useful for tests). */
  onAuthUrl?: (authUrl: string) => void | Promise<void>;
}

export interface GoogleDriveMountResult {
  remoteUrl: string;
  folder: string;
  space: "drive" | "appDataFolder";
  authMethod: GoogleDriveAuthMethod;
  accountEmail?: string;
  authenticatedViaBrowser: boolean;
  verifyMessage?: string;
  credential?: GdriveCredential;
}

/**
 * Resolves optional build-time default Google Drive OAuth Client credentials
 * (injected via `scripts/build-binary.ts` when `HUMA_DEFAULT_GDRIVE_CLIENT_ID` is configured).
 */
export function resolveDefaultGdriveOauthClient(
  envOverride?: Record<string, string | undefined>,
): { clientId?: string; clientSecret?: string } {
  const rawId =
    envOverride !== undefined
      ? envOverride.HUMA_DEFAULT_GDRIVE_CLIENT_ID
      : process.env.HUMA_DEFAULT_GDRIVE_CLIENT_ID;
  const rawSecret =
    envOverride !== undefined
      ? envOverride.HUMA_DEFAULT_GDRIVE_CLIENT_SECRET
      : process.env.HUMA_DEFAULT_GDRIVE_CLIENT_SECRET;
  const clientId = rawId?.trim() || undefined;
  const clientSecret = rawSecret?.trim() || undefined;
  return {
    ...(clientId ? { clientId } : {}),
    ...(clientId && clientSecret ? { clientSecret } : {}),
  };
}

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function constantTimeStringEqual(a: string, b: string): boolean {
  const bufA = Buffer.from(a, "utf8");
  const bufB = Buffer.from(b, "utf8");
  if (bufA.byteLength !== bufB.byteLength) {
    return false;
  }
  return timingSafeEqual(bufA, bufB);
}

function renderCallbackHtml(input: {
  ok: boolean;
  title: string;
  detail: string;
}): string {
  const accent = input.ok ? "#4d8b6f" : "#c94a4a";
  const badge = input.ok ? "Connected" : "Authorization Failed";
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Huma — ${escapeHtml(input.title)}</title>
<style>
  :root { color-scheme: light dark; }
  body {
    margin: 0;
    min-height: 100vh;
    display: grid;
    place-items: center;
    background: #f3f4f6;
    color: #111214;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    padding: 24px;
  }
  @media (prefers-color-scheme: dark) {
    body { background: #111214; color: #f3f4f6; }
    .card { background: #1a1b1f; border-color: rgba(255,255,255,0.08); }
    .detail { color: #a1a1aa; }
  }
  .card {
    max-width: 440px;
    width: 100%;
    background: #ffffff;
    border: 1px solid rgba(15,23,42,0.08);
    border-radius: 18px;
    padding: 28px 30px;
    box-shadow: 0 4px 16px rgba(15,23,42,0.05);
  }
  .badge {
    display: inline-block;
    font-size: 12px;
    font-weight: 600;
    letter-spacing: 0.02em;
    color: #ffffff;
    background: ${accent};
    border-radius: 999px;
    padding: 4px 12px;
    margin-bottom: 14px;
  }
  h1 {
    margin: 0 0 10px 0;
    font-size: 20px;
    line-height: 1.3;
    font-weight: 600;
  }
  .detail {
    margin: 0;
    font-size: 14px;
    line-height: 1.55;
    color: #52525b;
  }
</style>
</head>
<body>
  <main class="card">
    <div class="badge">${escapeHtml(badge)}</div>
    <h1>${escapeHtml(input.title)}</h1>
    <p class="detail">${escapeHtml(input.detail)}</p>
  </main>
</body>
</html>`;
}

function buildTargetGdriveUrl(folder?: string, appData?: boolean): {
  remoteUrl: string;
  folderLabel: string;
  space: "drive" | "appDataFolder";
  folderPath: string;
  rootFolderId?: string;
} {
  const rawFolder = folder?.trim() ?? "";
  let candidateUrl: string;

  if (appData) {
    if (!rawFolder || rawFolder === "appDataFolder" || rawFolder === "gdrive://appDataFolder") {
      candidateUrl = "gdrive://appDataFolder";
    } else if (rawFolder.startsWith("gdrive://")) {
      candidateUrl = rawFolder;
    } else {
      const cleaned = rawFolder.replace(/^\/+|\/+$/g, "");
      const subpath = cleaned.startsWith("appDataFolder/")
        ? cleaned.slice("appDataFolder/".length)
        : cleaned;
      candidateUrl = subpath ? `gdrive://appDataFolder/${subpath}` : "gdrive://appDataFolder";
    }
  } else if (!rawFolder) {
    candidateUrl = "gdrive://HumaSync";
  } else if (rawFolder.startsWith("gdrive://")) {
    candidateUrl = rawFolder;
  } else {
    candidateUrl = `gdrive://${rawFolder.replace(/^\/+|\/+$/g, "")}`;
  }

  const parsed = parseRemoteUrl(candidateUrl);
  if (parsed.kind !== "gdrive") {
    throw new Error(`Expected a Google Drive folder or gdrive:// URL, got "${candidateUrl}".`);
  }
  if (appData && parsed.space !== "appDataFolder") {
    throw new Error(
      `Conflicting options: --app-data requires gdrive://appDataFolder, got "${parsed.sanitizedUrl}".`,
    );
  }

  const folderLabel =
    parsed.space === "appDataFolder"
      ? parsed.folderPath
        ? `appDataFolder/${parsed.folderPath}`
        : "appDataFolder"
      : parsed.rootFolderId
        ? parsed.folderPath
          ? `folder/${parsed.rootFolderId}/${parsed.folderPath}`
          : `folder/${parsed.rootFolderId}`
        : parsed.folderPath || "HumaSync";

  return {
    remoteUrl: parsed.sanitizedUrl,
    folderLabel,
    space: parsed.space,
    folderPath: parsed.folderPath,
    rootFolderId: parsed.rootFolderId,
  };
}

const OAUTH_CALLBACK_SECURITY_HEADERS: Record<string, string> = {
  Connection: "close",
  "Cache-Control": "no-store",
  "Referrer-Policy": "no-referrer",
  "X-Content-Type-Options": "nosniff",
  "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'",
};

function waitForOAuthCallback(options: {
  clientId: string;
  scope: string;
  timeoutMs: number;
  openBrowser: boolean;
  authBaseUrl?: string;
  log: (line: string) => void;
  onAuthUrl?: (authUrl: string) => void | Promise<void>;
}): Promise<{ code: string; codeVerifier: string; redirectUri: string }> {
  const pkce = generatePkcePair();
  const expectedState = randomBytes(32).toString("base64url");

  return new Promise((resolvePromise, rejectPromise) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let server: ReturnType<typeof Bun.serve> | null = null;

    const cleanup = (forceClose: boolean) => {
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      if (server) {
        const activeServer = server;
        server = null;
        try {
          activeServer.unref();
        } catch {
          // ignore
        }
        if (forceClose) {
          try {
            activeServer.stop(true);
          } catch {
            // ignore
          }
        } else {
          // Stop accepting new connections immediately and allow the HTTP response to flush cleanly,
          // then force-close any lingering browser keep-alive sockets via an unref'd timer.
          try {
            activeServer.stop(false);
          } catch {
            // ignore
          }
          const forceStopTimer = setTimeout(() => {
            try {
              activeServer.stop(true);
            } catch {
              // ignore
            }
          }, 150);
          if (typeof (forceStopTimer as { unref?: () => void }).unref === "function") {
            (forceStopTimer as { unref: () => void }).unref();
          }
        }
      }
    };

    const finishOk = (result: { code: string; codeVerifier: string; redirectUri: string }) => {
      if (settled) return;
      settled = true;
      // Allow the HTTP 200 HTML response to flush to the browser, close the server, then resolve
      setTimeout(() => {
        cleanup(false);
        resolvePromise(result);
      }, 10);
    };

    const finishErr = (err: Error, immediate = false) => {
      if (settled) return;
      settled = true;
      if (immediate) {
        cleanup(true);
        rejectPromise(err);
      } else {
        setTimeout(() => {
          cleanup(false);
          rejectPromise(err);
        }, 10);
      }
    };

    try {
      server = Bun.serve({
        hostname: "127.0.0.1",
        port: 0,
        fetch(req) {
          const reqUrl = new URL(req.url);
          if (req.method !== "GET" || reqUrl.pathname !== OAUTH_CALLBACK_PATH) {
            return new Response("Not Found", {
              status: 404,
              headers: {
                "Content-Type": "text/plain; charset=utf-8",
                ...OAUTH_CALLBACK_SECURITY_HEADERS,
              },
            });
          }

          if (settled) {
            return new Response(
              renderCallbackHtml({
                ok: true,
                title: "Authorization Already Processed",
                detail: "You can safely close this browser window and return to Huma.",
              }),
              {
                status: 200,
                headers: {
                  "Content-Type": "text/html; charset=utf-8",
                  ...OAUTH_CALLBACK_SECURITY_HEADERS,
                },
              },
            );
          }

          const receivedState = reqUrl.searchParams.get("state") ?? "";
          const oauthError = reqUrl.searchParams.get("error");
          const oauthErrorDesc = reqUrl.searchParams.get("error_description");
          const code = reqUrl.searchParams.get("code")?.trim() ?? "";

          if (!receivedState || !constantTimeStringEqual(receivedState, expectedState)) {
            const msg = t("mount.gdrive.stateMismatch");
            finishErr(new Error(msg));
            return new Response(
              renderCallbackHtml({
                ok: false,
                title: "Invalid OAuth State",
                detail: msg,
              }),
              {
                status: 400,
                headers: {
                  "Content-Type": "text/html; charset=utf-8",
                  ...OAUTH_CALLBACK_SECURITY_HEADERS,
                },
              },
            );
          }

          if (oauthError) {
            const cleanDetail = stripAnsi(
              oauthErrorDesc ? `${oauthError}: ${oauthErrorDesc}` : oauthError,
            );
            const msg = t("mount.gdrive.oauthDenied", { detail: cleanDetail });
            finishErr(new Error(msg));
            return new Response(
              renderCallbackHtml({
                ok: false,
                title: "Google Sign-In Cancelled",
                detail: cleanDetail,
              }),
              {
                status: 400,
                headers: {
                  "Content-Type": "text/html; charset=utf-8",
                  ...OAUTH_CALLBACK_SECURITY_HEADERS,
                },
              },
            );
          }

          if (!code) {
            const msg = t("mount.gdrive.missingCode");
            finishErr(new Error(msg));
            return new Response(
              renderCallbackHtml({
                ok: false,
                title: "Missing Authorization Code",
                detail: msg,
              }),
              {
                status: 400,
                headers: {
                  "Content-Type": "text/html; charset=utf-8",
                  ...OAUTH_CALLBACK_SECURITY_HEADERS,
                },
              },
            );
          }

          const port = server?.port ?? Number(reqUrl.port);
          const redirectUri = `http://127.0.0.1:${port}${OAUTH_CALLBACK_PATH}`;
          finishOk({ code, codeVerifier: pkce.verifier, redirectUri });

          return new Response(
            renderCallbackHtml({
              ok: true,
              title: "Google Drive Connected",
              detail:
                "Huma received your Google OAuth authorization. You can close this tab and return to Huma.",
            }),
            {
              status: 200,
              headers: {
                "Content-Type": "text/html; charset=utf-8",
                ...OAUTH_CALLBACK_SECURITY_HEADERS,
              },
            },
          );
        },
      });
    } catch (err) {
      rejectPromise(
        new Error(
          `Failed to start local Google OAuth callback server on 127.0.0.1: ${stripAnsi(
            err instanceof Error ? err.message : String(err),
          )}`,
        ),
      );
      return;
    }

    const redirectUri = `http://127.0.0.1:${server.port}${OAUTH_CALLBACK_PATH}`;
    const authUrl = buildGoogleOAuthUrl({
      clientId: options.clientId,
      redirectUri,
      state: expectedState,
      codeChallenge: pkce.challenge,
      scope: options.scope,
      authBaseUrl: options.authBaseUrl,
    });

    timer = setTimeout(() => {
      finishErr(
        new Error(
          t("mount.gdrive.timeout", { seconds: Math.round(options.timeoutMs / 1000) }),
        ),
        true,
      );
    }, options.timeoutMs);

    void (async () => {
      try {
        if (options.openBrowser) {
          options.log(pc.cyan(t("mount.gdrive.openingBrowser")));
          options.log(pc.dim(t("mount.gdrive.manualUrlHint", { url: authUrl })));
          openBrowserUrl(authUrl);
        } else {
          options.log(pc.cyan(t("mount.gdrive.openUrlPrompt")));
          options.log(authUrl);
        }
        if (options.onAuthUrl) {
          await options.onAuthUrl(authUrl);
        }
      } catch (err) {
        finishErr(err instanceof Error ? err : new Error(String(err)), true);
      }
    })();
  });
}

async function runRcloneInteractiveCreate(input: {
  rcloneBin: string;
  remoteName: string;
  scope: "drive.file" | "drive.appfolder";
  workDir: string;
  env: Record<string, string | undefined>;
  timeoutMs: number;
  quiet?: boolean;
}): Promise<{ exitCode: number; output: string }> {
  const args = [
    input.rcloneBin,
    "config",
    "create",
    input.remoteName,
    "drive",
    "scope",
    input.scope,
  ];
  if (input.scope === "drive.appfolder") {
    args.push("root_folder_id", "appDataFolder");
  }

  const proc = Bun.spawn(args, {
    cwd: input.workDir,
    env: input.env,
    stdin: "ignore",
    // Route all rclone stdout/stderr to stderr so `--json` stdout stays pure!
    stdout: "pipe",
    stderr: "pipe",
  });

  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    try {
      proc.kill();
    } catch {
      // ignore
    }
  }, input.timeoutMs);

  const chunks: string[] = [];
  const decoder = new TextDecoder();
  const drainToStderr = async (stream: ReadableStream<Uint8Array> | null) => {
    if (!stream) return;
    const reader = stream.getReader();
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value) {
        const text = decoder.decode(value, { stream: true });
        chunks.push(text);
        if (!input.quiet) {
          process.stderr.write(value);
        }
      }
    }
  };

  let exitCode: number;
  try {
    const [, , code] = await Promise.all([
      drainToStderr(proc.stdout as ReadableStream<Uint8Array>),
      drainToStderr(proc.stderr as ReadableStream<Uint8Array>),
      proc.exited,
    ]);
    exitCode = code;
  } finally {
    clearTimeout(timer);
  }

  if (timedOut) {
    throw new Error(
      t("mount.gdrive.timeout", { seconds: Math.round(input.timeoutMs / 1000) }),
    );
  }

  return {
    exitCode,
    output: stripAnsi(chunks.join("")).trim(),
  };
}

function buildTargetRcloneGdriveUrl(target: {
  space: "drive" | "appDataFolder";
  folderPath: string;
}): string {
  if (target.space === "appDataFolder") {
    return target.folderPath
      ? `rclone://${HUMA_RCLONE_GDRIVE_REMOTE}/${target.folderPath}`
      : `rclone://${HUMA_RCLONE_GDRIVE_REMOTE}`;
  }
  const folder = target.folderPath || "HumaSync";
  return `rclone://${HUMA_RCLONE_GDRIVE_REMOTE}/${folder}`;
}

async function prepareRcloneGoogleDriveMount(options: {
  rcloneBin: string;
  humaHome: string;
  target: ReturnType<typeof buildTargetGdriveUrl>;
  relogin?: boolean;
  quiet?: boolean;
  timeoutMs: number;
  env: Record<string, string | undefined>;
  log: (line: string) => void;
}): Promise<GoogleDriveMountResult> {
  const rcloneScope: "drive.file" | "drive.appfolder" =
    options.target.space === "appDataFolder" ? "drive.appfolder" : "drive.file";
  const rcloneUrl = buildTargetRcloneGdriveUrl(options.target);
  const workDir = resolveRcloneWorkDir(options.humaHome);
  const runner = new RcloneRunner(options.rcloneBin, {
    workDir,
    humaHome: options.humaHome,
  });

  let alreadyAuthorized = false;
  if (!options.relogin) {
    options.log(pc.dim(t("mount.gdrive.rcloneCheckingAuth")));
    const listRes = await runner.exec(["listremotes"], {
      allowFailure: true,
      env: options.env,
      timeoutMs: 15_000,
    });
    const remotes = listRes.stdout
      .split(/\r?\n/)
      .map((line) => line.trim().replace(/:$/, ""))
      .filter(Boolean);

    if (listRes.exitCode === 0 && remotes.includes(HUMA_RCLONE_GDRIVE_REMOTE)) {
      // Confirm existing rclone scope & root_folder_id match requested mode
      let scopeMatches = true;
      const showRes = await runner.exec(["config", "show", HUMA_RCLONE_GDRIVE_REMOTE], {
        allowFailure: true,
        env: options.env,
        timeoutMs: 10_000,
      });
      if (showRes.exitCode === 0) {
        const scopeMatch = /^\s*scope\s*=\s*(\S+)/im.exec(showRes.stdout);
        if (scopeMatch?.[1] && scopeMatch[1].trim() !== rcloneScope) {
          scopeMatches = false;
        }
        const rootFolderMatch = /^\s*root_folder_id\s*=\s*(\S+)/im.exec(showRes.stdout);
        const existingRootFolderId = rootFolderMatch?.[1]?.trim() ?? "";
        if (rcloneScope === "drive.appfolder") {
          if (existingRootFolderId !== "appDataFolder") {
            scopeMatches = false;
          }
        } else if (existingRootFolderId.toLowerCase() === "appdatafolder") {
          scopeMatches = false;
        }
      }

      if (scopeMatches) {
        const aboutRes = await runner.exec(
          ["about", `${HUMA_RCLONE_GDRIVE_REMOTE}:`, "--json"],
          {
            allowFailure: true,
            env: options.env,
            timeoutMs: 20_000,
          },
        );
        if (aboutRes.exitCode === 0) {
          alreadyAuthorized = true;
        }
      }
    }
  }

  let authenticatedViaBrowser = false;
  if (!alreadyAuthorized) {
    options.log(pc.cyan(t("mount.gdrive.rcloneOpeningBrowser")));
    const createRes = await runRcloneInteractiveCreate({
      rcloneBin: options.rcloneBin,
      remoteName: HUMA_RCLONE_GDRIVE_REMOTE,
      scope: rcloneScope,
      workDir,
      env: buildRcloneEnv(options.env),
      timeoutMs: options.timeoutMs,
      quiet: options.quiet,
    });
    if (createRes.exitCode !== 0) {
      throw new Error(
        t("mount.gdrive.rcloneAuthFailed", {
          detail: createRes.output || `exit code ${createRes.exitCode}`,
        }),
      );
    }

    // Verify the newly created rclone remote works cleanly
    const verifyRes = await runner.exec(
      ["about", `${HUMA_RCLONE_GDRIVE_REMOTE}:`, "--json"],
      {
        allowFailure: true,
        env: options.env,
        timeoutMs: 20_000,
      },
    );
    if (verifyRes.exitCode !== 0) {
      const detail = stripAnsi(verifyRes.stderr.trim() || verifyRes.stdout.trim());
      throw new Error(
        t("mount.gdrive.rcloneAuthFailed", {
          detail: detail || `rclone about exited with code ${verifyRes.exitCode}`,
        }),
      );
    }

    authenticatedViaBrowser = true;
  }

  return {
    remoteUrl: rcloneUrl,
    folder: options.target.folderLabel,
    space: options.target.space,
    authMethod: "rclone-oauth",
    authenticatedViaBrowser,
    verifyMessage: t("mount.gdrive.rcloneVerified", {
      folder: options.target.folderLabel,
    }),
  };
}

/**
 * Authenticates with Google Drive:
 * - Priority 1: Native OAuth 2.0 PKCE loopback server (`127.0.0.1:0`) whenever a Client ID is
 *   supplied (CLI flag, Desktop JSON, `HUMA_GDRIVE_CLIENT_ID`, stored cred, or build-time default).
 * - Priority 2: 1-click zero-form browser sign-in via `rclone` (`rclone://huma-gdrive/...`)
 *   requiring ZERO Client ID, ZERO Secret, and ZERO manual forms.
 */
export async function prepareGoogleDriveMount(
  options: GoogleDriveMountOptions,
): Promise<GoogleDriveMountResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const target = buildTargetGdriveUrl(options.folder, options.appData);
  const scope = resolveGoogleDriveScope(target.space);
  const effectiveEnv = options.env ?? process.env;
  const timeoutMs = options.timeoutMs ?? DEFAULT_OAUTH_TIMEOUT_MS;

  const stored = getRemoteCredential(options.repo.paths, options.remoteName);
  const existingGdrive: GdriveCredential | null = stored?.kind === "gdrive" ? stored : null;

  let jsonClient: { clientId: string; clientSecret?: string } | null = null;
  if (options.clientJsonPath && options.clientJsonPath.trim().length > 0) {
    const absPath = resolve(options.clientJsonPath.trim());
    const raw = readFileSync(absPath, "utf-8");
    jsonClient = parseGoogleDesktopClientJson(raw);
  }

  const builtInClient = resolveDefaultGdriveOauthClient(options.env);

  // Resolution priority: explicit flags > --client-json > env vars > stored credentials.json > build-time default
  const explicitClientId = options.clientId?.trim() || jsonClient?.clientId;
  const resolvedInputClientId =
    explicitClientId || effectiveEnv.HUMA_GDRIVE_CLIENT_ID?.trim() || undefined;
  const clientId =
    resolvedInputClientId ||
    existingGdrive?.clientId?.trim() ||
    builtInClient.clientId ||
    undefined;

  // Reuse existing verified credentials only when not forcing `--relogin` and clientId did not change
  const clientIdChanged =
    Boolean(resolvedInputClientId) &&
    Boolean(existingGdrive?.clientId) &&
    resolvedInputClientId !== existingGdrive?.clientId;

  const usingBuiltInClient =
    Boolean(builtInClient.clientId) &&
    clientId === builtInClient.clientId &&
    !resolvedInputClientId &&
    !existingGdrive?.clientId;

  const clientSecret =
    options.clientSecret?.trim() ||
    jsonClient?.clientSecret ||
    effectiveEnv.HUMA_GDRIVE_CLIENT_SECRET?.trim() ||
    (clientIdChanged ? undefined : existingGdrive?.clientSecret?.trim()) ||
    (usingBuiltInClient ? builtInClient.clientSecret : undefined) ||
    undefined;

  if (
    !options.relogin &&
    !clientIdChanged &&
    existingGdrive &&
    (existingGdrive.refreshToken || existingGdrive.accessToken)
  ) {
    log(pc.dim(t("mount.gdrive.checkingAuth")));
    const existingStore = new GoogleDriveObjectStore({
      space: target.space,
      folderPath: target.folderPath,
      rootFolderId: target.rootFolderId,
      clientId,
      clientSecret,
      refreshToken: existingGdrive.refreshToken,
      accessToken: existingGdrive.accessToken,
      accessTokenExpiresAt: existingGdrive.accessTokenExpiresAt,
      accountEmail: existingGdrive.accountEmail,
      paths: options.repo.paths,
      remoteName: options.remoteName,
      apiBaseUrl: options.apiBaseUrl,
      uploadBaseUrl: options.uploadBaseUrl,
      tokenUrl: options.tokenUrl,
      fetchImpl: options.fetchImpl,
    });
    const verified = await existingStore.verify();
    if (verified.ok) {
      const latestStored = getRemoteCredential(options.repo.paths, options.remoteName);
      const latestGdrive = latestStored?.kind === "gdrive" ? latestStored : existingGdrive;
      const mergedCred: GdriveCredential = {
        ...latestGdrive,
        kind: "gdrive",
        ...(clientId ? { clientId } : {}),
        ...(clientSecret ? { clientSecret } : {}),
        ...(verified.accountEmail ? { accountEmail: verified.accountEmail } : {}),
        ...(target.rootFolderId ? { rootFolderId: target.rootFolderId } : {}),
      };
      setRemoteCredential(options.repo.paths, options.remoteName, mergedCred);
      return {
        remoteUrl: target.remoteUrl,
        folder: target.folderLabel,
        space: target.space,
        authMethod: "native-oauth",
        accountEmail: mergedCred.accountEmail,
        authenticatedViaBrowser: false,
        verifyMessage: verified.message,
        credential: mergedCred,
      };
    }
  }

  // Priority 2: When no OAuth Client ID is available, fall back seamlessly to 1-click zero-form rclone Google OAuth!
  if (!clientId) {
    const rcloneBin = findRcloneBinary({
      explicitBin: options.rcloneBin,
      env: effectiveEnv,
      searchOnlyEnvPath: options.searchOnlyEnvPath,
    });
    if (rcloneBin) {
      return prepareRcloneGoogleDriveMount({
        rcloneBin,
        humaHome: options.repo.paths.home,
        target,
        relogin: options.relogin,
        quiet: options.quiet,
        timeoutMs,
        env: effectiveEnv,
        log,
      });
    }
    throw new Error(t("mount.gdrive.missingClientId"));
  }

  const callback = await waitForOAuthCallback({
    clientId,
    scope,
    timeoutMs,
    openBrowser: options.openBrowser !== false,
    authBaseUrl: options.authBaseUrl,
    log,
    onAuthUrl: options.onAuthUrl,
  });

  log(pc.dim(t("mount.gdrive.exchangingCode")));
  const tokens = await exchangeGoogleOAuthCode({
    clientId,
    clientSecret,
    code: callback.code,
    codeVerifier: callback.codeVerifier,
    redirectUri: callback.redirectUri,
    tokenUrl: options.tokenUrl,
    fetchImpl: options.fetchImpl,
  });

  const nextCred: GdriveCredential = {
    kind: "gdrive",
    clientId,
    ...(clientSecret ? { clientSecret } : {}),
    ...(tokens.refreshToken
      ? { refreshToken: tokens.refreshToken }
      : !clientIdChanged && existingGdrive?.refreshToken
        ? { refreshToken: existingGdrive.refreshToken }
        : {}),
    accessToken: tokens.accessToken,
    ...(tokens.accessTokenExpiresAt
      ? { accessTokenExpiresAt: tokens.accessTokenExpiresAt }
      : {}),
    ...(target.rootFolderId ? { rootFolderId: target.rootFolderId } : {}),
    ...(existingGdrive?.encryptionPassphrase
      ? { encryptionPassphrase: existingGdrive.encryptionPassphrase }
      : {}),
  };

  log(pc.dim(t("mount.gdrive.verifyingAccess")));
  const verifyStore = new GoogleDriveObjectStore({
    space: target.space,
    folderPath: target.folderPath,
    rootFolderId: target.rootFolderId,
    clientId: nextCred.clientId,
    clientSecret: nextCred.clientSecret,
    refreshToken: nextCred.refreshToken,
    accessToken: nextCred.accessToken,
    accessTokenExpiresAt: nextCred.accessTokenExpiresAt,
    apiBaseUrl: options.apiBaseUrl,
    uploadBaseUrl: options.uploadBaseUrl,
    tokenUrl: options.tokenUrl,
    fetchImpl: options.fetchImpl,
  });

  const verifyRes = await verifyStore.verify();
  if (!verifyRes.ok) {
    throw new Error(
      stripAnsi(verifyRes.message ?? "Google Drive verification failed after OAuth sign-in."),
    );
  }

  const finalCred: GdriveCredential = {
    ...nextCred,
    ...(verifyRes.accountEmail ? { accountEmail: verifyRes.accountEmail } : {}),
  };

  setRemoteCredential(options.repo.paths, options.remoteName, finalCred);

  return {
    remoteUrl: target.remoteUrl,
    folder: target.folderLabel,
    space: target.space,
    authMethod: "native-oauth",
    accountEmail: finalCred.accountEmail,
    authenticatedViaBrowser: true,
    verifyMessage: verifyRes.message,
    credential: finalCred,
  };
}
