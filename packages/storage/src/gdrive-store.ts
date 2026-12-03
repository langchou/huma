import { createHash, randomBytes } from "node:crypto";
import {
  type GdriveCredential,
  getRemoteCredential,
  type HumaPaths,
  type HumaRepository,
  setRemoteCredential,
} from "@huma/core";
import { stripAnsi } from "./cf-r2-store.ts";
import {
  ObjectBundleTransport,
  type ObjectBundleTransportOptions,
} from "./object-bundle-transport.ts";
import { formatQuotaBytes } from "./quota.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  PreconditionFailedError,
  type RemoteObjectStore,
} from "./types.ts";

export const GOOGLE_OAUTH_AUTH_URL = "https://accounts.google.com/o/oauth2/v2/auth";
export const GOOGLE_OAUTH_TOKEN_URL = "https://oauth2.googleapis.com/token";
export const GOOGLE_DRIVE_API_BASE_URL = "https://www.googleapis.com/drive/v3";
export const GOOGLE_DRIVE_UPLOAD_BASE_URL = "https://www.googleapis.com/upload/drive/v3";

export const GOOGLE_DRIVE_SCOPE_FILE = "https://www.googleapis.com/auth/drive.file";
export const GOOGLE_DRIVE_SCOPE_APPDATA = "https://www.googleapis.com/auth/drive.appdata";
export const GOOGLE_DRIVE_FOLDER_MIME_TYPE = "application/vnd.google-apps.folder";

export const GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES = 5 * 1024 * 1024; // 5 MiB
const GOOGLE_DRIVE_RESUMABLE_CHUNK_BYTES = 8 * 1024 * 1024; // 8 MiB (multiple of 256 KiB)
const ACCESS_TOKEN_REFRESH_MARGIN_MS = 120_000; // Refresh proactively within 120s of expiry
const DRIVE_FILE_FIELDS = "id,name,version,md5Checksum,size,modifiedTime";
const TRANSIENT_HTTP_STATUSES = new Set([429, 500, 502, 503, 504]);

export interface PkcePair {
  verifier: string;
  challenge: string;
  method: "S256";
}

export interface BuildGoogleOAuthUrlOptions {
  clientId: string;
  redirectUri: string;
  state: string;
  codeChallenge: string;
  scope?: string;
  authBaseUrl?: string;
}

export interface ParsedGoogleDesktopClient {
  clientId: string;
  clientSecret?: string;
}

export interface GoogleOAuthTokenResponse {
  accessToken: string;
  refreshToken?: string;
  expiresIn?: number;
  accessTokenExpiresAt?: string;
  scope?: string;
  tokenType?: string;
}

export interface ExchangeGoogleOAuthCodeOptions {
  clientId: string;
  clientSecret?: string;
  code: string;
  codeVerifier: string;
  redirectUri: string;
  tokenUrl?: string;
  fetchImpl?: typeof fetch;
}

export interface RefreshGoogleAccessTokenOptions {
  clientId: string;
  clientSecret?: string;
  refreshToken: string;
  tokenUrl?: string;
  fetchImpl?: typeof fetch;
}

export interface GoogleDriveVerifyResult {
  ok: boolean;
  message?: string;
  accountEmail?: string;
  displayName?: string;
  storageQuota?: {
    limit?: number;
    usage?: number;
    usageInDrive?: number;
  };
}

export interface GoogleDriveStoreOptions {
  space: "drive" | "appDataFolder";
  folderPath?: string;
  rootFolderId?: string;
  clientId?: string;
  clientSecret?: string;
  refreshToken?: string;
  accessToken?: string;
  accessTokenExpiresAt?: string;
  accountEmail?: string;
  paths?: HumaPaths;
  remoteName?: string;
  onTokenRefreshed?: (updated: {
    accessToken: string;
    accessTokenExpiresAt?: string;
    refreshToken?: string;
  }) => void | Promise<void>;
  apiBaseUrl?: string;
  uploadBaseUrl?: string;
  tokenUrl?: string;
  fetchImpl?: typeof fetch;
  resumableThresholdBytes?: number;
  resumableChunkBytes?: number;
  retryBaseDelayMs?: number;
  maxRetries?: number;
}

export interface GoogleDriveTransportOptions extends ObjectBundleTransportOptions {
  apiBaseUrl?: string;
  uploadBaseUrl?: string;
  tokenUrl?: string;
  fetchImpl?: typeof fetch;
  resumableThresholdBytes?: number;
  resumableChunkBytes?: number;
  retryBaseDelayMs?: number;
  maxRetries?: number;
  clientId?: string;
  clientSecret?: string;
  refreshToken?: string;
  accessToken?: string;
  accessTokenExpiresAt?: string;
  accountEmail?: string;
}

interface DriveFileMeta {
  id: string;
  name: string;
  version?: string | number;
  md5Checksum?: string;
  size?: string | number;
  modifiedTime?: string;
  mimeType?: string;
  trashed?: boolean;
}

interface DriveAboutResponse {
  user?: {
    emailAddress?: string;
    displayName?: string;
  };
  storageQuota?: {
    limit?: string | number;
    usage?: string | number;
    usageInDrive?: string | number;
  };
}

/**
 * Escapes a string literal for Google Drive API v3 `q=` search queries.
 * Backslashes MUST be escaped before single quotes to prevent query injection.
 */
export function escapeDriveQueryValue(value: string): string {
  return value.replace(/\\/g, "\\\\").replace(/'/g, "\\'");
}

/**
 * Resolves the least-privilege Google Drive OAuth 2.0 scope for the given storage space.
 */
export function resolveGoogleDriveScope(space: "drive" | "appDataFolder"): string {
  return space === "appDataFolder" ? GOOGLE_DRIVE_SCOPE_APPDATA : GOOGLE_DRIVE_SCOPE_FILE;
}

/**
 * Generates an RFC 7636 OAuth 2.0 PKCE S256 verifier (32 random bytes, base64url) and challenge.
 */
export function generatePkcePair(): PkcePair {
  const verifier = randomBytes(32).toString("base64url");
  const challenge = createHash("sha256").update(verifier, "ascii").digest("base64url");
  return {
    verifier,
    challenge,
    method: "S256",
  };
}

/**
 * Constructs a Google OAuth 2.0 authorization URL with PKCE S256 and offline refresh token request.
 */
export function buildGoogleOAuthUrl(options: BuildGoogleOAuthUrlOptions): string {
  const clientId = options.clientId.trim();
  if (!clientId) {
    throw new Error("Google OAuth clientId cannot be empty.");
  }
  const baseUrl =
    options.authBaseUrl?.trim() ||
    process.env.HUMA_GDRIVE_AUTH_BASE_URL?.trim() ||
    GOOGLE_OAUTH_AUTH_URL;
  const url = new URL(baseUrl);
  url.searchParams.set("client_id", clientId);
  url.searchParams.set("redirect_uri", options.redirectUri);
  url.searchParams.set("response_type", "code");
  url.searchParams.set("scope", options.scope?.trim() || GOOGLE_DRIVE_SCOPE_FILE);
  url.searchParams.set("access_type", "offline");
  url.searchParams.set("prompt", "consent");
  url.searchParams.set("state", options.state);
  url.searchParams.set("code_challenge", options.codeChallenge);
  url.searchParams.set("code_challenge_method", "S256");
  return url.toString();
}

/**
 * Parses Google Cloud Console OAuth Desktop/Web client JSON (`{ installed: { client_id, client_secret } }`,
 * `{ web: ... }`, or flat `{ client_id, client_secret }`).
 */
export function parseGoogleDesktopClientJson(raw: string): ParsedGoogleDesktopClient {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    throw new Error(
      `Invalid Google OAuth client JSON: ${stripAnsi(err instanceof Error ? err.message : String(err))}`,
    );
  }

  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Invalid Google OAuth client JSON: expected a JSON object.");
  }

  const root = parsed as Record<string, unknown>;
  const candidate =
    (root.installed && typeof root.installed === "object" && !Array.isArray(root.installed)
      ? (root.installed as Record<string, unknown>)
      : null) ??
    (root.web && typeof root.web === "object" && !Array.isArray(root.web)
      ? (root.web as Record<string, unknown>)
      : null) ??
    root;

  const rawClientId = candidate.client_id ?? candidate.clientId;
  if (typeof rawClientId !== "string" || rawClientId.trim().length === 0) {
    throw new Error(
      'Invalid Google OAuth client JSON: missing non-empty "client_id" (expected under "installed", "web", or root).',
    );
  }
  const clientId = rawClientId.trim();
  // biome-ignore lint/suspicious/noControlCharactersInRegex: reject control chars in OAuth client IDs
  if (/[\x00-\x1f\x7f]/.test(clientId)) {
    throw new Error("Invalid Google OAuth client JSON: client_id contains control characters.");
  }

  const rawSecret = candidate.client_secret ?? candidate.clientSecret;
  let clientSecret: string | undefined;
  if (typeof rawSecret === "string" && rawSecret.trim().length > 0) {
    clientSecret = rawSecret.trim();
    // biome-ignore lint/suspicious/noControlCharactersInRegex: reject control chars in OAuth client secrets
    if (/[\x00-\x1f\x7f]/.test(clientSecret)) {
      throw new Error(
        "Invalid Google OAuth client JSON: client_secret contains control characters.",
      );
    }
  }

  return clientSecret ? { clientId, clientSecret } : { clientId };
}

function sanitizeErrorBody(text: string): string {
  return stripAnsi(text)
    // biome-ignore lint/suspicious/noControlCharactersInRegex: strip non-printable control chars in remote error responses
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 300);
}

async function readGoogleErrorDetail(res: Response): Promise<string> {
  const raw = await res.text().catch(() => "");
  if (!raw.trim()) {
    return res.statusText || `HTTP ${res.status}`;
  }
  try {
    const parsed = JSON.parse(raw) as {
      error?: string | { code?: number; message?: string; status?: string };
      error_description?: string;
    };
    if (typeof parsed.error === "string") {
      const desc = parsed.error_description ? `: ${parsed.error_description}` : "";
      return sanitizeErrorBody(`${parsed.error}${desc}`);
    }
    if (parsed.error && typeof parsed.error === "object") {
      const msg = parsed.error.message || parsed.error.status || raw;
      return sanitizeErrorBody(String(msg));
    }
  } catch {
    // Non-JSON response
  }
  return sanitizeErrorBody(raw);
}

function parseTokenResponseBody(data: Record<string, unknown>): GoogleOAuthTokenResponse {
  const accessToken = typeof data.access_token === "string" ? data.access_token.trim() : "";
  if (!accessToken) {
    throw new Error("Google OAuth token response did not include an access_token.");
  }
  const refreshToken =
    typeof data.refresh_token === "string" && data.refresh_token.trim().length > 0
      ? data.refresh_token.trim()
      : undefined;
  const rawExpiresIn = data.expires_in;
  const expiresIn =
    typeof rawExpiresIn === "number" && Number.isFinite(rawExpiresIn) && rawExpiresIn > 0
      ? rawExpiresIn
      : typeof rawExpiresIn === "string" && Number.isFinite(Number(rawExpiresIn)) && Number(rawExpiresIn) > 0
        ? Number(rawExpiresIn)
        : undefined;
  const accessTokenExpiresAt =
    expiresIn !== undefined ? new Date(Date.now() + expiresIn * 1000).toISOString() : undefined;

  return {
    accessToken,
    ...(refreshToken ? { refreshToken } : {}),
    ...(expiresIn !== undefined ? { expiresIn } : {}),
    ...(accessTokenExpiresAt ? { accessTokenExpiresAt } : {}),
    ...(typeof data.scope === "string" ? { scope: data.scope } : {}),
    ...(typeof data.token_type === "string" ? { tokenType: data.token_type } : {}),
  };
}

/**
 * Exchanges an OAuth 2.0 PKCE authorization code for Google access & refresh tokens.
 */
export async function exchangeGoogleOAuthCode(
  options: ExchangeGoogleOAuthCodeOptions,
): Promise<GoogleOAuthTokenResponse> {
  const fetchImpl = options.fetchImpl ?? fetch;
  const tokenUrl =
    options.tokenUrl?.trim() ||
    process.env.HUMA_GDRIVE_TOKEN_URL?.trim() ||
    GOOGLE_OAUTH_TOKEN_URL;

  const form = new URLSearchParams();
  form.set("grant_type", "authorization_code");
  form.set("code", options.code);
  form.set("client_id", options.clientId);
  form.set("redirect_uri", options.redirectUri);
  form.set("code_verifier", options.codeVerifier);
  if (options.clientSecret && options.clientSecret.trim().length > 0) {
    form.set("client_secret", options.clientSecret.trim());
  }

  const res = await fetchImpl(tokenUrl, {
    method: "POST",
    headers: {
      "Content-Type": "application/x-www-form-urlencoded",
      Accept: "application/json",
    },
    body: form.toString(),
  });

  if (!res.ok) {
    const detail = await readGoogleErrorDetail(res);
    throw new Error(`Google OAuth token exchange failed (HTTP ${res.status}): ${detail}`);
  }

  const json = (await res.json()) as Record<string, unknown>;
  return parseTokenResponseBody(json);
}

/**
 * Refreshes a Google OAuth 2.0 access token using a stored refresh token.
 */
export async function refreshGoogleAccessToken(
  options: RefreshGoogleAccessTokenOptions,
): Promise<GoogleOAuthTokenResponse> {
  const fetchImpl = options.fetchImpl ?? fetch;
  const tokenUrl =
    options.tokenUrl?.trim() ||
    process.env.HUMA_GDRIVE_TOKEN_URL?.trim() ||
    GOOGLE_OAUTH_TOKEN_URL;

  const form = new URLSearchParams();
  form.set("grant_type", "refresh_token");
  form.set("refresh_token", options.refreshToken);
  form.set("client_id", options.clientId);
  if (options.clientSecret && options.clientSecret.trim().length > 0) {
    form.set("client_secret", options.clientSecret.trim());
  }

  const res = await fetchImpl(tokenUrl, {
    method: "POST",
    headers: {
      "Content-Type": "application/x-www-form-urlencoded",
      Accept: "application/json",
    },
    body: form.toString(),
  });

  if (!res.ok) {
    const detail = await readGoogleErrorDetail(res);
    throw new Error(`Google OAuth token refresh failed (HTTP ${res.status}): ${detail}`);
  }

  const json = (await res.json()) as Record<string, unknown>;
  return parseTokenResponseBody(json);
}

function parseRetryAfterMs(headerValue: string | null): number | null {
  if (!headerValue) {
    return null;
  }
  const trimmed = headerValue.trim();
  if (!trimmed) {
    return null;
  }
  if (/^\d+(\.\d+)?$/.test(trimmed)) {
    return Math.max(0, Math.round(Number.parseFloat(trimmed) * 1000));
  }
  const dateMs = Date.parse(trimmed);
  if (!Number.isNaN(dateMs)) {
    return Math.max(0, dateMs - Date.now());
  }
  return null;
}

function extractFileEtag(file: DriveFileMeta): string | undefined {
  if (file.version !== undefined && file.version !== null) {
    const ver = String(file.version).trim();
    if (ver.length > 0) {
      return ver;
    }
  }
  if (typeof file.md5Checksum === "string" && file.md5Checksum.trim().length > 0) {
    return file.md5Checksum.trim();
  }
  return undefined;
}

function buildMultipartRelatedBody(
  boundary: string,
  metadata: Record<string, unknown>,
  mediaBytes: Uint8Array,
  contentType: string,
): Uint8Array {
  const encoder = new TextEncoder();
  const preamble = encoder.encode(
    `--${boundary}\r\n` +
      `Content-Type: application/json; charset=UTF-8\r\n\r\n` +
      `${JSON.stringify(metadata)}\r\n` +
      `--${boundary}\r\n` +
      `Content-Type: ${contentType}\r\n\r\n`,
  );
  const epilogue = encoder.encode(`\r\n--${boundary}--`);
  const body = new Uint8Array(preamble.byteLength + mediaBytes.byteLength + epilogue.byteLength);
  body.set(preamble, 0);
  body.set(mediaBytes, preamble.byteLength);
  body.set(epilogue, preamble.byteLength + mediaBytes.byteLength);
  return body;
}

function splitObjectKey(key: string): { dirSegments: string[]; fileName: string } {
  // biome-ignore lint/suspicious/noControlCharactersInRegex: reject control chars in object keys
  if (/[\x00-\x1f\x7f]/.test(key)) {
    throw new Error(`Invalid Google Drive object key "${key}": contains control characters.`);
  }
  const cleaned = key.replace(/^\/+|\/+$/g, "");
  if (!cleaned) {
    throw new Error("Google Drive object key cannot be empty.");
  }
  const parts = cleaned.split("/").filter(Boolean);
  for (const seg of parts) {
    if (seg === "." || seg === "..") {
      throw new Error(`Invalid Google Drive object key "${key}": path traversal is not allowed.`);
    }
  }
  const fileName = parts[parts.length - 1]!;
  const dirSegments = parts.slice(0, -1);
  return { dirSegments, fileName };
}

function parseOptionalInt(val: string | number | undefined): number | undefined {
  if (typeof val === "number" && Number.isFinite(val)) {
    return val;
  }
  if (typeof val === "string" && val.trim().length > 0) {
    const parsed = Number.parseInt(val, 10);
    if (Number.isFinite(parsed)) {
      return parsed;
    }
  }
  return undefined;
}

function parseGoogleResumableRangeEnd(rangeHeader: string | null): number | null {
  if (!rangeHeader) {
    return null;
  }
  const match = /^bytes=0-(\d+)$/i.exec(rangeHeader.trim());
  if (!match) {
    return null;
  }
  const endByte = Number.parseInt(match[1]!, 10);
  return Number.isSafeInteger(endByte) && endByte >= 0 ? endByte : null;
}

/**
 * Native Google Drive REST API v3 `RemoteObjectStore` (zero external binaries).
 *
 * Supports:
 * - Both `drive` (My Drive folders / folder IDs) and hidden `appDataFolder` spaces
 * - OAuth 2.0 automatic token refresh (proactive 120s margin + HTTP 401 single retry) with in-flight mutex
 * - Atomic token persistence back to `0600` `~/.huma/credentials.json`
 * - Query-injection-safe `q=` escaping, deduplicated concurrent folder creation, best-effort
 *   conditional write checks paired with advisory locking in ObjectBundleTransport,
 *   multipart uploads (<= 5 MiB), resumable uploads (> 5 MiB), and Retry-After backoff on 429/5xx.
 */
export class GoogleDriveObjectStore implements RemoteObjectStore {
  readonly transportKind = "gdrive" as const;
  readonly supportsConditionalWrite = false;

  readonly space: "drive" | "appDataFolder";
  readonly folderPathSegments: string[];
  readonly rootFolderId?: string;

  private readonly apiBaseUrl: string;
  private readonly uploadBaseUrl: string;
  private readonly tokenUrl: string;
  private readonly fetchImpl: typeof fetch;
  private readonly resumableThresholdBytes: number;
  private readonly resumableChunkBytes: number;
  private readonly retryBaseDelayMs: number;
  private readonly maxRetries: number;
  private readonly paths?: HumaPaths;
  private readonly remoteName?: string;
  private readonly onTokenRefreshed?: GoogleDriveStoreOptions["onTokenRefreshed"];

  private clientId?: string;
  private clientSecret?: string;
  private refreshToken?: string;
  private accessToken?: string;
  private accessTokenExpiresAt?: string;
  private accountEmail?: string;

  private refreshInFlight: Promise<string> | null = null;
  private readonly folderIdCache = new Map<string, string>();
  private readonly folderCreateInFlight = new Map<string, Promise<string>>();

  constructor(options: GoogleDriveStoreOptions) {
    this.space = options.space;
    this.folderPathSegments = (options.folderPath ?? "")
      .replace(/^\/+|\/+$/g, "")
      .split("/")
      .filter(Boolean);

    this.paths = options.paths;
    this.remoteName = options.remoteName;
    this.onTokenRefreshed = options.onTokenRefreshed;

    const stored =
      options.paths && options.remoteName
        ? getRemoteCredential(options.paths, options.remoteName)
        : null;
    const storedGdrive: GdriveCredential | null = stored?.kind === "gdrive" ? stored : null;

    this.rootFolderId =
      options.rootFolderId ??
      (this.space === "drive" && this.folderPathSegments.length === 0
        ? storedGdrive?.rootFolderId
        : undefined);

    // Token resolution priority: explicit option > 0600 credentials.json > environment variables
    this.clientId =
      options.clientId?.trim() ||
      storedGdrive?.clientId?.trim() ||
      process.env.HUMA_GDRIVE_CLIENT_ID?.trim() ||
      undefined;
    this.clientSecret =
      options.clientSecret?.trim() ||
      storedGdrive?.clientSecret?.trim() ||
      process.env.HUMA_GDRIVE_CLIENT_SECRET?.trim() ||
      undefined;
    this.refreshToken =
      options.refreshToken?.trim() ||
      storedGdrive?.refreshToken?.trim() ||
      process.env.HUMA_GDRIVE_REFRESH_TOKEN?.trim() ||
      undefined;
    this.accessToken =
      options.accessToken?.trim() ||
      storedGdrive?.accessToken?.trim() ||
      process.env.HUMA_GDRIVE_ACCESS_TOKEN?.trim() ||
      undefined;
    this.accessTokenExpiresAt =
      options.accessTokenExpiresAt?.trim() || storedGdrive?.accessTokenExpiresAt?.trim() || undefined;
    this.accountEmail =
      options.accountEmail?.trim() || storedGdrive?.accountEmail?.trim() || undefined;

    this.apiBaseUrl = (
      options.apiBaseUrl?.trim() ||
      process.env.HUMA_GDRIVE_API_BASE_URL?.trim() ||
      GOOGLE_DRIVE_API_BASE_URL
    ).replace(/\/+$/, "");
    this.uploadBaseUrl = (
      options.uploadBaseUrl?.trim() ||
      process.env.HUMA_GDRIVE_UPLOAD_BASE_URL?.trim() ||
      GOOGLE_DRIVE_UPLOAD_BASE_URL
    ).replace(/\/+$/, "");
    this.tokenUrl =
      options.tokenUrl?.trim() ||
      process.env.HUMA_GDRIVE_TOKEN_URL?.trim() ||
      GOOGLE_OAUTH_TOKEN_URL;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.resumableThresholdBytes =
      options.resumableThresholdBytes ?? GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES;
    this.resumableChunkBytes = options.resumableChunkBytes ?? GOOGLE_DRIVE_RESUMABLE_CHUNK_BYTES;
    this.retryBaseDelayMs = options.retryBaseDelayMs ?? 200;
    this.maxRetries = options.maxRetries ?? 4;
  }

  private isTokenExpiringSoon(): boolean {
    if (!this.accessToken) {
      return true;
    }
    if (!this.accessTokenExpiresAt) {
      return false;
    }
    const expiresMs = Date.parse(this.accessTokenExpiresAt);
    if (Number.isNaN(expiresMs)) {
      return false;
    }
    return expiresMs - Date.now() <= ACCESS_TOKEN_REFRESH_MARGIN_MS;
  }

  private async performSerializedRefresh(staleToken?: string): Promise<string> {
    // If another concurrent request already refreshed away from `staleToken`, reuse the fresh token!
    if (
      staleToken !== undefined &&
      this.accessToken &&
      this.accessToken !== staleToken &&
      !this.isTokenExpiringSoon()
    ) {
      return this.accessToken;
    }

    if (this.refreshInFlight) {
      return this.refreshInFlight;
    }

    if (!this.refreshToken) {
      throw new Error(
        'Google Drive access token is missing or expired and no refresh token is available. Run "huma remote mount-gdrive --relogin" to sign in again.',
      );
    }
    if (!this.clientId) {
      throw new Error(
        'Google Drive token refresh requires a clientId. Run "huma remote mount-gdrive --relogin" or set HUMA_GDRIVE_CLIENT_ID.',
      );
    }

    const clientId = this.clientId;
    const clientSecret = this.clientSecret;
    const refreshToken = this.refreshToken;

    const task = (async (): Promise<string> => {
      const refreshed = await refreshGoogleAccessToken({
        clientId,
        clientSecret,
        refreshToken,
        tokenUrl: this.tokenUrl,
        fetchImpl: this.fetchImpl,
      });

      this.accessToken = refreshed.accessToken;
      this.accessTokenExpiresAt = refreshed.accessTokenExpiresAt;
      if (refreshed.refreshToken) {
        this.refreshToken = refreshed.refreshToken;
      }

      if (this.paths && this.remoteName) {
        const existing = getRemoteCredential(this.paths, this.remoteName);
        const prevGdrive = existing?.kind === "gdrive" ? existing : null;
        const merged: GdriveCredential = {
          kind: "gdrive",
          ...(prevGdrive ?? {}),
          clientId: this.clientId,
          ...(this.clientSecret !== undefined ? { clientSecret: this.clientSecret } : {}),
          ...(this.refreshToken ? { refreshToken: this.refreshToken } : {}),
          accessToken: this.accessToken,
          ...(this.accessTokenExpiresAt
            ? { accessTokenExpiresAt: this.accessTokenExpiresAt }
            : {}),
          ...(this.accountEmail ? { accountEmail: this.accountEmail } : {}),
          ...(this.rootFolderId ? { rootFolderId: this.rootFolderId } : {}),
        };
        setRemoteCredential(this.paths, this.remoteName, merged);
      }

      if (this.onTokenRefreshed) {
        await this.onTokenRefreshed({
          accessToken: this.accessToken,
          accessTokenExpiresAt: this.accessTokenExpiresAt,
          refreshToken: refreshed.refreshToken,
        });
      }

      return this.accessToken;
    })().finally(() => {
      this.refreshInFlight = null;
    });

    this.refreshInFlight = task;
    return task;
  }

  private async ensureAccessToken(): Promise<string> {
    if (this.accessToken && !this.isTokenExpiringSoon()) {
      return this.accessToken;
    }
    if (this.refreshToken && this.clientId) {
      return this.performSerializedRefresh();
    }
    if (this.accessToken) {
      // Manual access token without refresh capability: attempt to use it as-is
      return this.accessToken;
    }
    throw new Error(
      'Missing Google Drive credentials. Run "huma remote mount-gdrive" or configure HUMA_GDRIVE_ACCESS_TOKEN / HUMA_GDRIVE_REFRESH_TOKEN.',
    );
  }

  private computeBackoffMs(attempt: number, retryAfterHeader: string | null): number {
    const parsedRetryAfter = parseRetryAfterMs(retryAfterHeader);
    if (parsedRetryAfter !== null) {
      return Math.min(parsedRetryAfter, 30_000);
    }
    const base = this.retryBaseDelayMs * 2 ** attempt;
    const jitter = Math.floor(Math.random() * Math.max(1, this.retryBaseDelayMs));
    return Math.min(base + jitter, 30_000);
  }

  private async driveFetch(
    requestFactory: (token: string) => Promise<Response>,
  ): Promise<Response> {
    let token = await this.ensureAccessToken();
    let retriedAuth = false;

    for (let attempt = 0; attempt <= this.maxRetries; attempt += 1) {
      let res: Response;
      try {
        res = await requestFactory(token);
      } catch (err) {
        if (attempt < this.maxRetries) {
          const delayMs = this.computeBackoffMs(attempt, null);
          if (delayMs > 0) {
            await Bun.sleep(delayMs);
          }
          continue;
        }
        throw err;
      }

      if (res.status === 401 && !retriedAuth && this.refreshToken && this.clientId) {
        retriedAuth = true;
        await res.arrayBuffer().catch(() => {});
        token = await this.performSerializedRefresh(token);
        attempt -= 1; // Do not consume a transient retry slot on single 401 token refresh
        continue;
      }

      if (TRANSIENT_HTTP_STATUSES.has(res.status) && attempt < this.maxRetries) {
        const retryAfter = res.headers.get("retry-after");
        await res.arrayBuffer().catch(() => {});
        const delayMs = this.computeBackoffMs(attempt, retryAfter);
        if (delayMs > 0) {
          await Bun.sleep(delayMs);
        }
        continue;
      }

      return res;
    }

    throw new Error("Google Drive request exceeded maximum retry attempts.");
  }

  private async listFilesByQuery(
    q: string,
    pageSize = 10,
    fields = DRIVE_FILE_FIELDS,
    followPagination = false,
  ): Promise<DriveFileMeta[]> {
    const collected: DriveFileMeta[] = [];
    let pageToken: string | undefined;
    const seenPageTokens = new Set<string>();

    while (true) {
      const url = new URL(`${this.apiBaseUrl}/files`);
      url.searchParams.set("spaces", this.space);
      url.searchParams.set("q", q);
      url.searchParams.set("orderBy", "modifiedTime desc");
      url.searchParams.set("pageSize", String(pageSize));
      url.searchParams.set(
        "fields",
        followPagination ? `nextPageToken,files(${fields})` : `files(${fields})`,
      );
      if (pageToken) {
        url.searchParams.set("pageToken", pageToken);
      }

      const res = await this.driveFetch((token) =>
        this.fetchImpl(url.toString(), {
          method: "GET",
          headers: {
            Authorization: `Bearer ${token}`,
            Accept: "application/json",
          },
        }),
      );

      if (!res.ok) {
        const detail = await readGoogleErrorDetail(res);
        throw new Error(`Google Drive files.list failed (HTTP ${res.status}): ${detail}`);
      }

      const data = (await res.json()) as { files?: DriveFileMeta[]; nextPageToken?: string };
      if (Array.isArray(data.files)) {
        collected.push(...data.files);
      }

      if (!followPagination || !data.nextPageToken) {
        break;
      }
      if (seenPageTokens.has(data.nextPageToken)) {
        break;
      }
      seenPageTokens.add(data.nextPageToken);
      pageToken = data.nextPageToken;
    }

    return collected;
  }

  private async findFolder(parentId: string, name: string): Promise<string | null> {
    const q =
      `name = '${escapeDriveQueryValue(name)}' and ` +
      `'${escapeDriveQueryValue(parentId)}' in parents and ` +
      `mimeType = '${GOOGLE_DRIVE_FOLDER_MIME_TYPE}' and ` +
      `trashed = false`;
    const files = await this.listFilesByQuery(q, 1, "id,name");
    return files[0]?.id ?? null;
  }

  private async createFolder(parentId: string, name: string): Promise<string> {
    const url = `${this.apiBaseUrl}/files?fields=id,name`;
    const payload = JSON.stringify({
      name,
      mimeType: GOOGLE_DRIVE_FOLDER_MIME_TYPE,
      parents: [parentId],
    });

    const res = await this.driveFetch((token) =>
      this.fetchImpl(url, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json; charset=UTF-8",
          Accept: "application/json",
        },
        body: payload,
      }),
    );

    if (!res.ok) {
      const detail = await readGoogleErrorDetail(res);
      throw new Error(
        `Google Drive folder creation for "${name}" failed (HTTP ${res.status}): ${detail}`,
      );
    }

    const created = (await res.json()) as { id?: string };
    if (!created.id) {
      throw new Error(`Google Drive folder creation for "${name}" did not return a folder ID.`);
    }
    return created.id;
  }

  private async ensureSingleFolder(parentId: string, name: string): Promise<string> {
    const cacheKey = `${parentId}\0${name}`;
    const cached = this.folderIdCache.get(cacheKey);
    if (cached) {
      return cached;
    }

    const inFlight = this.folderCreateInFlight.get(cacheKey);
    if (inFlight) {
      return inFlight;
    }

    const task = (async (): Promise<string> => {
      const existingId = await this.findFolder(parentId, name);
      if (existingId) {
        this.folderIdCache.set(cacheKey, existingId);
        return existingId;
      }
      const createdId = await this.createFolder(parentId, name);
      this.folderIdCache.set(cacheKey, createdId);
      return createdId;
    })().finally(() => {
      this.folderCreateInFlight.delete(cacheKey);
    });

    this.folderCreateInFlight.set(cacheKey, task);
    return task;
  }

  private getBaseParentId(): string {
    if (this.space === "appDataFolder") {
      return "appDataFolder";
    }
    return this.rootFolderId ?? "root";
  }

  private async resolveFolderPath(
    extraSegments: string[],
    createIfMissing: boolean,
  ): Promise<string | null> {
    const allSegments = [...this.folderPathSegments, ...extraSegments];
    let currentParentId = this.getBaseParentId();

    for (const seg of allSegments) {
      const cacheKey = `${currentParentId}\0${seg}`;
      const cached = this.folderIdCache.get(cacheKey);
      if (cached) {
        currentParentId = cached;
        continue;
      }

      if (createIfMissing) {
        currentParentId = await this.ensureSingleFolder(currentParentId, seg);
      } else {
        const found = await this.findFolder(currentParentId, seg);
        if (!found) {
          return null;
        }
        this.folderIdCache.set(cacheKey, found);
        currentParentId = found;
      }
    }

    return currentParentId;
  }

  private async findFilesInFolder(
    parentId: string,
    fileName: string,
    options?: { allPages?: boolean },
  ): Promise<DriveFileMeta[]> {
    const q =
      `name = '${escapeDriveQueryValue(fileName)}' and ` +
      `'${escapeDriveQueryValue(parentId)}' in parents and ` +
      `mimeType != '${GOOGLE_DRIVE_FOLDER_MIME_TYPE}' and ` +
      `trashed = false`;
    const allPages = options?.allPages === true;
    return this.listFilesByQuery(q, allPages ? 100 : 10, DRIVE_FILE_FIELDS, allPages);
  }

  private async uploadSmall(
    parentId: string,
    fileName: string,
    existingId: string | null,
    bytes: Uint8Array,
    contentType: string,
  ): Promise<DriveFileMeta> {
    if (existingId === null) {
      const boundary = `huma_gdrive_${randomBytes(12).toString("hex")}`;
      const body = buildMultipartRelatedBody(
        boundary,
        { name: fileName, parents: [parentId] },
        bytes,
        contentType,
      );
      const url = `${this.uploadBaseUrl}/files?uploadType=multipart&fields=${encodeURIComponent(DRIVE_FILE_FIELDS)}`;
      const res = await this.driveFetch((token) =>
        this.fetchImpl(url, {
          method: "POST",
          headers: {
            Authorization: `Bearer ${token}`,
            "Content-Type": `multipart/related; boundary=${boundary}`,
            Accept: "application/json",
          },
          body,
        }),
      );
      if (res.status === 412) {
        throw new PreconditionFailedError(`Google Drive precondition failed (HTTP 412) for "${fileName}".`);
      }
      if (!res.ok) {
        const detail = await readGoogleErrorDetail(res);
        throw new Error(`Google Drive multipart upload for "${fileName}" failed (HTTP ${res.status}): ${detail}`);
      }
      return (await res.json()) as DriveFileMeta;
    }

    const url = `${this.uploadBaseUrl}/files/${encodeURIComponent(existingId)}?uploadType=media&fields=${encodeURIComponent(DRIVE_FILE_FIELDS)}`;
    const res = await this.driveFetch((token) =>
      this.fetchImpl(url, {
        method: "PATCH",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": contentType,
          Accept: "application/json",
        },
        body: bytes,
      }),
    );
    if (res.status === 412) {
      throw new PreconditionFailedError(`Google Drive precondition failed (HTTP 412) for "${fileName}".`);
    }
    if (!res.ok) {
      const detail = await readGoogleErrorDetail(res);
      throw new Error(`Google Drive media update for "${fileName}" failed (HTTP ${res.status}): ${detail}`);
    }
    return (await res.json()) as DriveFileMeta;
  }

  private async uploadResumable(
    parentId: string,
    fileName: string,
    existingId: string | null,
    bytes: Uint8Array,
    contentType: string,
  ): Promise<DriveFileMeta> {
    const initUrl =
      existingId === null
        ? `${this.uploadBaseUrl}/files?uploadType=resumable&fields=${encodeURIComponent(DRIVE_FILE_FIELDS)}`
        : `${this.uploadBaseUrl}/files/${encodeURIComponent(existingId)}?uploadType=resumable&fields=${encodeURIComponent(DRIVE_FILE_FIELDS)}`;
    const initMethod = existingId === null ? "POST" : "PATCH";
    const initMetadata =
      existingId === null ? { name: fileName, parents: [parentId] } : { name: fileName };
    const initPayload = JSON.stringify(initMetadata);

    const initRes = await this.driveFetch((token) =>
      this.fetchImpl(initUrl, {
        method: initMethod,
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json; charset=UTF-8",
          "X-Upload-Content-Type": contentType,
          "X-Upload-Content-Length": String(bytes.byteLength),
          Accept: "application/json",
        },
        body: initPayload,
      }),
    );

    if (initRes.status === 412) {
      throw new PreconditionFailedError(`Google Drive precondition failed (HTTP 412) for "${fileName}".`);
    }
    if (!initRes.ok) {
      const detail = await readGoogleErrorDetail(initRes);
      throw new Error(
        `Google Drive resumable upload init for "${fileName}" failed (HTTP ${initRes.status}): ${detail}`,
      );
    }

    const rawLocation = initRes.headers.get("location");
    await initRes.arrayBuffer().catch(() => {});
    if (!rawLocation) {
      throw new Error(
        `Google Drive resumable upload init for "${fileName}" did not return a Location header.`,
      );
    }
    const sessionUrl = new URL(rawLocation, this.uploadBaseUrl).toString();

    const total = bytes.byteLength;
    const chunkSize = Math.max(256 * 1024, this.resumableChunkBytes);
    let offset = 0;

    while (offset < total) {
      const end = Math.min(offset + chunkSize, total);
      const chunk = bytes.subarray(offset, end);
      const isFinalChunk = end === total;

      const chunkRes = await this.driveFetch((token) =>
        this.fetchImpl(sessionUrl, {
          method: "PUT",
          headers: {
            Authorization: `Bearer ${token}`,
            "Content-Type": contentType,
            "Content-Length": String(chunk.byteLength),
            "Content-Range": `bytes ${offset}-${end - 1}/${total}`,
            Accept: "application/json",
          },
          body: chunk,
        }),
      );

      if (chunkRes.status === 412) {
        throw new PreconditionFailedError(`Google Drive precondition failed (HTTP 412) for "${fileName}".`);
      }

      if (chunkRes.status === 308) {
        await chunkRes.arrayBuffer().catch(() => {});
        const rangeHeader = chunkRes.headers.get("range");
        const rangeEnd = parseGoogleResumableRangeEnd(rangeHeader);
        if (rangeEnd !== null) {
          const nextOffset = rangeEnd + 1;
          if (nextOffset <= offset || nextOffset > total) {
            throw new Error(
              `Google Drive resumable upload for "${fileName}" returned invalid Range "${rangeHeader}" at offset ${offset}/${total}.`,
            );
          }
          if (nextOffset === total) {
            throw new Error(
              `Google Drive resumable upload for "${fileName}" returned HTTP 308 after all ${total} bytes were acknowledged.`,
            );
          }
          offset = nextOffset;
          continue;
        }
        if (!isFinalChunk) {
          offset = end;
          continue;
        }
        throw new Error(
          `Google Drive resumable upload final chunk for "${fileName}" returned HTTP 308 without a valid Range header.`,
        );
      }

      if (chunkRes.ok) {
        return (await chunkRes.json()) as DriveFileMeta;
      }

      const detail = await readGoogleErrorDetail(chunkRes);
      throw new Error(
        `Google Drive resumable upload chunk for "${fileName}" (${offset}-${end - 1}/${total}) failed (HTTP ${chunkRes.status}): ${detail}`,
      );
    }

    throw new Error(`Google Drive resumable upload for "${fileName}" ended without completion response.`);
  }

  async verify(): Promise<GoogleDriveVerifyResult> {
    try {
      await this.ensureAccessToken();

      let accountEmail = this.accountEmail;
      let displayName: string | undefined;
      let storageQuota: GoogleDriveVerifyResult["storageQuota"];

      const aboutUrl = `${this.apiBaseUrl}/about?fields=${encodeURIComponent(
        "user(emailAddress,displayName),storageQuota(limit,usage,usageInDrive)",
      )}`;
      const aboutRes = await this.driveFetch((token) =>
        this.fetchImpl(aboutUrl, {
          method: "GET",
          headers: {
            Authorization: `Bearer ${token}`,
            Accept: "application/json",
          },
        }),
      );

      if (aboutRes.ok) {
        const about = (await aboutRes.json()) as DriveAboutResponse;
        if (about.user?.emailAddress) {
          accountEmail = about.user.emailAddress;
          this.accountEmail = accountEmail;
        }
        if (about.user?.displayName) {
          displayName = about.user.displayName;
        }
        if (about.storageQuota) {
          storageQuota = {
            limit: parseOptionalInt(about.storageQuota.limit),
            usage: parseOptionalInt(about.storageQuota.usage),
            usageInDrive: parseOptionalInt(about.storageQuota.usageInDrive),
          };
        }
      } else if (aboutRes.status === 401) {
        const detail = await readGoogleErrorDetail(aboutRes);
        return {
          ok: false,
          message: `Google Drive authentication failed (HTTP 401): ${detail}. Run "huma remote mount-gdrive --relogin" to sign in again.`,
        };
      } else if (
        this.space === "appDataFolder" &&
        (aboutRes.status === 403 || aboutRes.status === 404)
      ) {
        // drive.appdata scope may restrict Drive about fields; fall through to space accessibility check
        await aboutRes.arrayBuffer().catch(() => {});
      } else if (aboutRes.status === 403) {
        const detail = await readGoogleErrorDetail(aboutRes);
        // Some limited drive.file configurations may still allow file operations even if about is restricted
        if (!/insufficient|scope/i.test(detail)) {
          return {
            ok: false,
            message: `Google Drive access denied (HTTP 403): ${detail}`,
          };
        }
      } else {
        const detail = await readGoogleErrorDetail(aboutRes);
        return {
          ok: false,
          message: `Google Drive verification failed (HTTP ${aboutRes.status}): ${detail}`,
        };
      }

      // Ensure target folder / space is reachable
      if (this.rootFolderId && this.space === "drive") {
        const folderUrl = `${this.apiBaseUrl}/files/${encodeURIComponent(this.rootFolderId)}?fields=id,name,mimeType,trashed`;
        const folderRes = await this.driveFetch((token) =>
          this.fetchImpl(folderUrl, {
            method: "GET",
            headers: {
              Authorization: `Bearer ${token}`,
              Accept: "application/json",
            },
          }),
        );
        if (!folderRes.ok) {
          const detail = await readGoogleErrorDetail(folderRes);
          return {
            ok: false,
            message: `Google Drive folder "${this.rootFolderId}" is not accessible (HTTP ${folderRes.status}): ${detail}`,
          };
        }
        const meta = (await folderRes.json()) as DriveFileMeta;
        if (meta.trashed) {
          return {
            ok: false,
            message: `Google Drive folder "${this.rootFolderId}" is in the trash.`,
          };
        }
        if (meta.mimeType && meta.mimeType !== GOOGLE_DRIVE_FOLDER_MIME_TYPE) {
          return {
            ok: false,
            message: `Google Drive ID "${this.rootFolderId}" is not a folder (${meta.mimeType}).`,
          };
        }
      } else {
        await this.listFilesByQuery("trashed = false", 1, "id");
      }

      const who = accountEmail ? ` (${accountEmail})` : "";
      const targetLabel =
        this.space === "appDataFolder"
          ? this.folderPathSegments.length > 0
            ? `appDataFolder/${this.folderPathSegments.join("/")}`
            : "appDataFolder"
          : this.rootFolderId
            ? `folder/${this.rootFolderId}${this.folderPathSegments.length > 0 ? `/${this.folderPathSegments.join("/")}` : ""}`
            : this.folderPathSegments.join("/") || "My Drive";

      let quotaNote = "";
      if (storageQuota?.usage !== undefined && storageQuota?.limit !== undefined) {
        quotaNote = ` (${formatQuotaBytes(storageQuota.usage)} / ${formatQuotaBytes(storageQuota.limit)} used)`;
      } else if (storageQuota?.usage !== undefined) {
        quotaNote = ` (${formatQuotaBytes(storageQuota.usage)} used)`;
      }

      return {
        ok: true,
        message: `Google Drive${who} "${targetLabel}" is reachable${quotaNote}.`,
        ...(accountEmail ? { accountEmail } : {}),
        ...(displayName ? { displayName } : {}),
        ...(storageQuota ? { storageQuota } : {}),
      };
    } catch (err: unknown) {
      return {
        ok: false,
        message: `Google Drive verification failed: ${stripAnsi(
          err instanceof Error ? err.message : String(err),
        )}`,
      };
    }
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const { dirSegments, fileName } = splitObjectKey(key);
    const parentId = await this.resolveFolderPath(dirSegments, false);
    if (!parentId) {
      return null;
    }

    const files = await this.findFilesInFolder(parentId, fileName);
    const target = files[0];
    if (!target) {
      return null;
    }

    const url = `${this.apiBaseUrl}/files/${encodeURIComponent(target.id)}?alt=media`;
    const res = await this.driveFetch((token) =>
      this.fetchImpl(url, {
        method: "GET",
        headers: {
          Authorization: `Bearer ${token}`,
        },
      }),
    );

    if (res.status === 404) {
      return null;
    }
    if (!res.ok) {
      const detail = await readGoogleErrorDetail(res);
      throw new Error(`Google Drive GET "${key}" failed (HTTP ${res.status}): ${detail}`);
    }

    const bytes = new Uint8Array(await res.arrayBuffer());
    return {
      bytes,
      etag: extractFileEtag(target),
    };
  }

  async exists(key: string): Promise<boolean> {
    const { dirSegments, fileName } = splitObjectKey(key);
    const parentId = await this.resolveFolderPath(dirSegments, false);
    if (!parentId) {
      return false;
    }
    const files = await this.findFilesInFolder(parentId, fileName);
    return files.length > 0;
  }

  async write(
    key: string,
    bytes: Uint8Array,
    options?: ObjectWriteOptions,
  ): Promise<{ etag?: string }> {
    const { dirSegments, fileName } = splitObjectKey(key);
    const parentId = await this.resolveFolderPath(dirSegments, true);
    if (!parentId) {
      throw new Error(`Failed to resolve Google Drive parent folder for "${key}".`);
    }

    const existingFiles = await this.findFilesInFolder(parentId, fileName);
    const existing = existingFiles[0] ?? null;

    if (options?.ifNoneMatch === "*" && existing !== null) {
      throw new PreconditionFailedError(
        `Google Drive object "${key}" already exists (If-None-Match: *).`,
      );
    }

    if (options?.ifMatch) {
      if (existing === null) {
        throw new PreconditionFailedError(
          `Google Drive object "${key}" does not exist (If-Match: ${options.ifMatch}).`,
        );
      }
      const currentEtag = extractFileEtag(existing);
      if (currentEtag !== options.ifMatch) {
        throw new PreconditionFailedError(
          `Google Drive ETag mismatch for "${key}": expected "${options.ifMatch}", found "${currentEtag ?? "(none)"}".`,
        );
      }
    }

    const contentType = options?.contentType ?? "application/octet-stream";
    const saved =
      bytes.byteLength > this.resumableThresholdBytes
        ? await this.uploadResumable(parentId, fileName, existing?.id ?? null, bytes, contentType)
        : await this.uploadSmall(parentId, fileName, existing?.id ?? null, bytes, contentType);

    return { etag: extractFileEtag(saved) };
  }

  async delete(key: string): Promise<void> {
    const { dirSegments, fileName } = splitObjectKey(key);
    const parentId = await this.resolveFolderPath(dirSegments, false);
    if (!parentId) {
      return;
    }

    const files = await this.findFilesInFolder(parentId, fileName, { allPages: true });
    for (const file of files) {
      const url = `${this.apiBaseUrl}/files/${encodeURIComponent(file.id)}`;
      const res = await this.driveFetch((token) =>
        this.fetchImpl(url, {
          method: "DELETE",
          headers: {
            Authorization: `Bearer ${token}`,
          },
        }),
      );
      if (res.status === 404 || res.ok) {
        continue;
      }
      const detail = await readGoogleErrorDetail(res);
      throw new Error(`Google Drive DELETE "${key}" failed (HTTP ${res.status}): ${detail}`);
    }
  }
}

export class GoogleDriveStorageTransport extends ObjectBundleTransport {
  readonly driveStore: GoogleDriveObjectStore;

  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    credential?: GdriveCredential | null,
    options?: GoogleDriveTransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "gdrive") {
      throw new Error(`Expected gdrive:// URL, got "${url}".`);
    }

    const store = new GoogleDriveObjectStore({
      space: parsed.space,
      folderPath: parsed.folderPath,
      rootFolderId: parsed.rootFolderId,
      clientId: options?.clientId ?? credential?.clientId,
      clientSecret: options?.clientSecret ?? credential?.clientSecret,
      refreshToken: options?.refreshToken ?? credential?.refreshToken,
      accessToken: options?.accessToken ?? credential?.accessToken,
      accessTokenExpiresAt: options?.accessTokenExpiresAt ?? credential?.accessTokenExpiresAt,
      accountEmail: options?.accountEmail ?? credential?.accountEmail,
      paths: repo.paths,
      remoteName,
      apiBaseUrl: options?.apiBaseUrl,
      uploadBaseUrl: options?.uploadBaseUrl,
      tokenUrl: options?.tokenUrl,
      fetchImpl: options?.fetchImpl,
      resumableThresholdBytes: options?.resumableThresholdBytes,
      resumableChunkBytes: options?.resumableChunkBytes,
      retryBaseDelayMs: options?.retryBaseDelayMs,
      maxRetries: options?.maxRetries,
    });

    super(repo, remoteName, parsed.sanitizedUrl, store, {
      ...options,
      encryptionPassphrase:
        options?.encryptionPassphrase ?? options?.passphrase ?? credential?.encryptionPassphrase,
    });
    this.driveStore = store;
  }
}
