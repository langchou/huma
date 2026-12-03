import { afterEach, describe, expect, test } from "bun:test";
import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  GdriveCredentialSchema,
  getRemoteCredential,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  HumaRepository,
  RemoteCredentialSchema,
  RemoteKindSchema,
  RemoteQuotaPresetSchema,
  setRemoteCredential,
} from "@huma/core";
import {
  addRemote,
  buildGoogleOAuthUrl,
  createGdriveFreeQuotaPolicy,
  createStorageTransport,
  escapeDriveQueryValue,
  exchangeGoogleOAuthCode,
  generatePkcePair,
  getRemoteEncryptionPassphrase,
  getRemoteQuota,
  GOOGLE_DRIVE_FOLDER_MIME_TYPE,
  GOOGLE_DRIVE_SCOPE_APPDATA,
  GOOGLE_DRIVE_SCOPE_FILE,
  GoogleDriveObjectStore,
  GoogleDriveStorageTransport,
  parseGoogleDesktopClientJson,
  parseRemoteUrl,
  PreconditionFailedError,
  refreshGoogleAccessToken,
  resolveGoogleDriveScope,
  rotateRemote,
  setRemoteQuota,
  setRemoteUrl,
} from "../src/index.ts";

const tempDirs: string[] = [];
const activeServers: Array<ReturnType<typeof Bun.serve>> = [];

// Prevent Bun's global 127.0.0.1 HTTP keep-alive pool from retaining closed loopback test sockets
const closeFetch = ((input: Parameters<typeof fetch>[0], init?: RequestInit) => {
  const headers = new Headers(init?.headers);
  headers.set("Connection", "close");
  return fetch(input, { ...init, headers });
}) as typeof fetch;

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (activeServers.length > 0) {
    try {
      activeServers.pop()!.stop(true);
    } catch {
      // ignore
    }
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

interface MockDriveItem {
  id: string;
  name: string;
  mimeType: string;
  parents: string[];
  space: "drive" | "appDataFolder";
  trashed: boolean;
  version: number;
  bytes: Uint8Array;
  md5Checksum: string;
  modifiedTime: string;
}

interface ResumableSession {
  id: string;
  existingFileId: string | null;
  name: string;
  parents: string[];
  contentType: string;
  expectedLength: number;
  space: "drive" | "appDataFolder";
  chunks: Uint8Array[];
  receivedBytes: number;
}

interface MockDriveServerOptions {
  validAccessTokens?: string[];
  validRefreshToken?: string;
  expectedClientId?: string;
  expectedClientSecret?: string;
  accountEmail?: string;
  storageLimitBytes?: number;
  storageUsageBytes?: number;
  forbidAboutForAppData?: boolean;
  /** Optional hook executed before handling a request; return a Response to intercept. */
  beforeRequest?: (
    req: Request,
    url: URL,
    state: MockDriveState,
  ) => Response | null | undefined | Promise<Response | null | undefined>;
}

interface MockDriveState {
  items: Map<string, MockDriveItem>;
  validAccessTokens: Set<string>;
  refreshCalls: number;
  exchangeCalls: number;
  folderCreateCalls: Array<{ parentId: string; name: string }>;
  resumableInitCalls: number;
  resumablePutCalls: number;
  multipartUploadCalls: number;
  mediaPatchCalls: number;
  seenQueries: string[];
  forbidAboutForAppData: boolean;
  addFolder(id: string, name: string, parentId: string, space?: "drive" | "appDataFolder"): MockDriveItem;
}

function md5Hex(bytes: Uint8Array): string {
  return createHash("md5").update(bytes).digest("hex");
}

function unescapeDriveQueryLiteral(escaped: string): string {
  let out = "";
  for (let i = 0; i < escaped.length; i += 1) {
    const ch = escaped[i]!;
    if (ch === "\\" && i + 1 < escaped.length) {
      out += escaped[i + 1]!;
      i += 1;
    } else {
      out += ch;
    }
  }
  return out;
}

function parseDriveQuery(q: string): {
  name?: string;
  parent?: string;
  mimeTypeEq?: string;
  mimeTypeNeq?: string;
  trashedFalse: boolean;
} {
  const result: {
    name?: string;
    parent?: string;
    mimeTypeEq?: string;
    mimeTypeNeq?: string;
    trashedFalse: boolean;
  } = { trashedFalse: false };

  // Match single-quoted literals respecting backslash escaping (e.g. 'Bob\'s \\Dir')
  const nameMatch = /name\s*=\s*'((?:\\.|[^'\\])*)'/.exec(q);
  if (nameMatch) {
    result.name = unescapeDriveQueryLiteral(nameMatch[1]!);
  }
  const parentMatch = /'((?:\\.|[^'\\])*)'\s+in\s+parents/.exec(q);
  if (parentMatch) {
    result.parent = unescapeDriveQueryLiteral(parentMatch[1]!);
  }
  const mimeEqMatch = /mimeType\s*=\s*'((?:\\.|[^'\\])*)'/.exec(q);
  if (mimeEqMatch) {
    result.mimeTypeEq = unescapeDriveQueryLiteral(mimeEqMatch[1]!);
  }
  const mimeNeqMatch = /mimeType\s*!=\s*'((?:\\.|[^'\\])*)'/.exec(q);
  if (mimeNeqMatch) {
    result.mimeTypeNeq = unescapeDriveQueryLiteral(mimeNeqMatch[1]!);
  }
  if (/trashed\s*=\s*false/.test(q)) {
    result.trashedFalse = true;
  }
  return result;
}

function indexOfSubarray(haystack: Uint8Array, needle: Uint8Array, start = 0): number {
  outer: for (let i = start; i <= haystack.length - needle.length; i += 1) {
    for (let j = 0; j < needle.length; j += 1) {
      if (haystack[i + j] !== needle[j]) {
        continue outer;
      }
    }
    return i;
  }
  return -1;
}

function parseMultipartRelated(
  body: Uint8Array,
  contentTypeHeader: string,
): { metadata: Record<string, unknown>; media: Uint8Array } {
  const boundaryMatch = /boundary=([^\s;]+)/i.exec(contentTypeHeader);
  if (!boundaryMatch) {
    throw new Error(`Missing multipart boundary in "${contentTypeHeader}"`);
  }
  const boundary = boundaryMatch[1]!.replace(/^"|"$/g, "");
  const enc = new TextEncoder();
  const delim = enc.encode(`--${boundary}`);
  const headerSep = enc.encode("\r\n\r\n");

  const firstIdx = indexOfSubarray(body, delim, 0);
  if (firstIdx === -1) throw new Error("Missing first multipart boundary");
  const part1HeadersEnd = indexOfSubarray(body, headerSep, firstIdx + delim.length);
  if (part1HeadersEnd === -1) throw new Error("Missing part 1 header separator");
  const secondIdx = indexOfSubarray(body, delim, part1HeadersEnd + headerSep.length);
  if (secondIdx === -1) throw new Error("Missing second multipart boundary");

  // Strip trailing \r\n before second boundary
  const metaBytes = body.subarray(part1HeadersEnd + headerSep.length, secondIdx - 2);
  const metadata = JSON.parse(new TextDecoder().decode(metaBytes)) as Record<string, unknown>;

  const part2HeadersEnd = indexOfSubarray(body, headerSep, secondIdx + delim.length);
  if (part2HeadersEnd === -1) throw new Error("Missing part 2 header separator");
  const closeDelim = enc.encode(`\r\n--${boundary}--`);
  const closeIdx = indexOfSubarray(body, closeDelim, part2HeadersEnd + headerSep.length);
  if (closeIdx === -1) throw new Error("Missing closing multipart boundary");

  const media = new Uint8Array(body.subarray(part2HeadersEnd + headerSep.length, closeIdx));
  return { metadata, media };
}

function startMockGoogleDriveServer(options?: MockDriveServerOptions) {
  let idSeq = 1;
  let tokenSeq = 1;
  let timeSeq = Date.parse("2026-12-03T10:00:00.000Z");

  const nextTime = () => {
    timeSeq += 1000;
    return new Date(timeSeq).toISOString();
  };

  const items = new Map<string, MockDriveItem>();
  const sessions = new Map<string, ResumableSession>();
  const validAccessTokens = new Set<string>(options?.validAccessTokens ?? ["access-token-initial"]);
  const validRefreshToken = options?.validRefreshToken ?? "refresh-token-valid";
  const expectedClientId = options?.expectedClientId ?? "test-client-id.apps.googleusercontent.com";
  const expectedClientSecret = options?.expectedClientSecret;
  const accountEmail = options?.accountEmail ?? "tester@example.com";
  const storageLimitBytes = options?.storageLimitBytes ?? GOOGLE_DRIVE_FREE_STORAGE_BYTES;
  const storageUsageBytes = options?.storageUsageBytes ?? 1_234_567_890;

  const state: MockDriveState = {
    items,
    validAccessTokens,
    refreshCalls: 0,
    exchangeCalls: 0,
    folderCreateCalls: [],
    resumableInitCalls: 0,
    resumablePutCalls: 0,
    multipartUploadCalls: 0,
    mediaPatchCalls: 0,
    seenQueries: [],
    forbidAboutForAppData: Boolean(options?.forbidAboutForAppData),
    addFolder(id, name, parentId, space = "drive") {
      const folder: MockDriveItem = {
        id,
        name,
        mimeType: GOOGLE_DRIVE_FOLDER_MIME_TYPE,
        parents: [parentId],
        space,
        trashed: false,
        version: 1,
        bytes: new Uint8Array(0),
        md5Checksum: md5Hex(new Uint8Array(0)),
        modifiedTime: nextTime(),
      };
      items.set(id, folder);
      return folder;
    },
  };

  const inferSpace = (parents: string[]): "drive" | "appDataFolder" => {
    for (const p of parents) {
      if (p === "appDataFolder") return "appDataFolder";
      const parentItem = items.get(p);
      if (parentItem?.space === "appDataFolder") return "appDataFolder";
    }
    return "drive";
  };

  const serializeFileMeta = (item: MockDriveItem) => ({
    id: item.id,
    name: item.name,
    mimeType: item.mimeType,
    trashed: item.trashed,
    version: String(item.version),
    md5Checksum: item.md5Checksum,
    size: String(item.bytes.byteLength),
    modifiedTime: item.modifiedTime,
  });

  const requireAuth = (req: Request): Response | null => {
    const auth = req.headers.get("authorization") ?? "";
    const match = /^Bearer\s+(.+)$/i.exec(auth);
    const token = match?.[1]?.trim();
    if (!token || !state.validAccessTokens.has(token)) {
      return Response.json(
        { error: { code: 401, message: "Invalid Credentials" } },
        { status: 401 },
      );
    }
    return null;
  };

  const withClose = (res: Response): Response => {
    const headers = new Headers(res.headers);
    headers.set("Connection", "close");
    return new Response(res.body, {
      status: res.status,
      statusText: res.statusText,
      headers,
    });
  };

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      return withClose(await handleRequest(req));
    },
  });

  async function handleRequest(req: Request): Promise<Response> {
      const url = new URL(req.url);

      if (options?.beforeRequest) {
        const intercepted = await options.beforeRequest(req, url, state);
        if (intercepted) {
          return intercepted;
        }
      }

      // OAuth 2.0 token endpoint
      if (url.pathname === "/oauth/token" && req.method === "POST") {
        const rawForm = await req.text();
        const form = new URLSearchParams(rawForm);
        const grantType = form.get("grant_type");
        const clientId = form.get("client_id");
        const clientSecret = form.get("client_secret");

        if (clientId !== expectedClientId) {
          return Response.json(
            {
              error: "invalid_client",
              error_description: "\x1b[31mUnknown client_id\x1b[0m",
            },
            { status: 401 },
          );
        }
        if (expectedClientSecret && clientSecret !== expectedClientSecret) {
          return Response.json(
            { error: "invalid_client", error_description: "Mismatched client_secret" },
            { status: 401 },
          );
        }

        if (grantType === "authorization_code") {
          state.exchangeCalls += 1;
          const code = form.get("code");
          const verifier = form.get("code_verifier");
          if (!code || !verifier) {
            return Response.json(
              { error: "invalid_grant", error_description: "Missing code or verifier" },
              { status: 400 },
            );
          }
          tokenSeq += 1;
          const newAccess = `access-token-exchanged-${tokenSeq}`;
          state.validAccessTokens.add(newAccess);
          return Response.json({
            access_token: newAccess,
            refresh_token: validRefreshToken,
            expires_in: 3600,
            token_type: "Bearer",
          });
        }

        if (grantType === "refresh_token") {
          state.refreshCalls += 1;
          const rt = form.get("refresh_token");
          if (rt !== validRefreshToken) {
            return Response.json(
              { error: "invalid_grant", error_description: "Refresh token revoked" },
              { status: 400 },
            );
          }
          tokenSeq += 1;
          const newAccess = `access-token-refreshed-${tokenSeq}`;
          state.validAccessTokens.add(newAccess);
          return Response.json({
            access_token: newAccess,
            expires_in: 3600,
            token_type: "Bearer",
          });
        }

        return Response.json({ error: "unsupported_grant_type" }, { status: 400 });
      }

      // All Drive API endpoints require Bearer auth
      const authFailure = requireAuth(req);
      if (authFailure) {
        return authFailure;
      }

      // GET /drive/v3/about
      if (url.pathname === "/drive/v3/about" && req.method === "GET") {
        if (state.forbidAboutForAppData) {
          return Response.json(
            {
              error: {
                code: 403,
                message: "Insufficient Permission for drive.appdata scope",
              },
            },
            { status: 403 },
          );
        }
        return Response.json({
          user: {
            emailAddress: accountEmail,
            displayName: "Huma Tester",
          },
          storageQuota: {
            limit: String(storageLimitBytes),
            usage: String(storageUsageBytes),
            usageInDrive: String(storageUsageBytes),
          },
        });
      }

      // GET /drive/v3/files (list)
      if (url.pathname === "/drive/v3/files" && req.method === "GET") {
        const space = (url.searchParams.get("spaces") ?? "drive") as "drive" | "appDataFolder";
        const q = url.searchParams.get("q") ?? "";
        state.seenQueries.push(q);
        const parsedQ = parseDriveQuery(q);

        const matched = Array.from(items.values())
          .filter((item) => item.space === space)
          .filter((item) => (!parsedQ.trashedFalse ? true : !item.trashed))
          .filter((item) => (parsedQ.name !== undefined ? item.name === parsedQ.name : true))
          .filter((item) =>
            parsedQ.parent !== undefined ? item.parents.includes(parsedQ.parent) : true,
          )
          .filter((item) =>
            parsedQ.mimeTypeEq !== undefined ? item.mimeType === parsedQ.mimeTypeEq : true,
          )
          .filter((item) =>
            parsedQ.mimeTypeNeq !== undefined ? item.mimeType !== parsedQ.mimeTypeNeq : true,
          )
          .sort((a, b) => Date.parse(b.modifiedTime) - Date.parse(a.modifiedTime));

        const pageSize = Number.parseInt(url.searchParams.get("pageSize") ?? "100", 10);
        return Response.json({
          files: matched.slice(0, pageSize).map(serializeFileMeta),
        });
      }

      // POST /drive/v3/files (folder creation)
      if (url.pathname === "/drive/v3/files" && req.method === "POST") {
        const meta = (await req.json()) as {
          name: string;
          mimeType?: string;
          parents?: string[];
        };
        const parents = meta.parents ?? ["root"];
        const id = `file-${idSeq++}`;
        const space = inferSpace(parents);
        if (meta.mimeType === GOOGLE_DRIVE_FOLDER_MIME_TYPE) {
          state.folderCreateCalls.push({ parentId: parents[0] ?? "root", name: meta.name });
        }
        const created: MockDriveItem = {
          id,
          name: meta.name,
          mimeType: meta.mimeType ?? "application/octet-stream",
          parents,
          space,
          trashed: false,
          version: 1,
          bytes: new Uint8Array(0),
          md5Checksum: md5Hex(new Uint8Array(0)),
          modifiedTime: nextTime(),
        };
        items.set(id, created);
        return Response.json(serializeFileMeta(created), { status: 200 });
      }

      // GET /drive/v3/files/:id (metadata or alt=media)
      const fileIdMatch = /^\/drive\/v3\/files\/([^/]+)$/.exec(url.pathname);
      if (fileIdMatch && req.method === "GET") {
        const id = decodeURIComponent(fileIdMatch[1]!);
        const item = items.get(id);
        if (!item) {
          return Response.json({ error: { code: 404, message: "File not found" } }, { status: 404 });
        }
        if (url.searchParams.get("alt") === "media") {
          return new Response(item.bytes, {
            status: 200,
            headers: { "Content-Type": item.mimeType },
          });
        }
        return Response.json(serializeFileMeta(item));
      }

      // DELETE /drive/v3/files/:id
      if (fileIdMatch && req.method === "DELETE") {
        const id = decodeURIComponent(fileIdMatch[1]!);
        if (!items.has(id)) {
          return Response.json({ error: { code: 404, message: "File not found" } }, { status: 404 });
        }
        items.delete(id);
        return new Response(null, { status: 204 });
      }

      // POST /upload/drive/v3/files (multipart or resumable init for new file)
      if (url.pathname === "/upload/drive/v3/files" && req.method === "POST") {
        const uploadType = url.searchParams.get("uploadType");
        if (uploadType === "multipart") {
          state.multipartUploadCalls += 1;
          const bodyBytes = new Uint8Array(await req.arrayBuffer());
          const { metadata, media } = parseMultipartRelated(
            bodyBytes,
            req.headers.get("content-type") ?? "",
          );
          const parents = Array.isArray(metadata.parents)
            ? (metadata.parents as string[])
            : ["root"];
          const id = `file-${idSeq++}`;
          const item: MockDriveItem = {
            id,
            name: String(metadata.name),
            mimeType: "application/octet-stream",
            parents,
            space: inferSpace(parents),
            trashed: false,
            version: 1,
            bytes: media,
            md5Checksum: md5Hex(media),
            modifiedTime: nextTime(),
          };
          items.set(id, item);
          return Response.json(serializeFileMeta(item), { status: 200 });
        }

        if (uploadType === "resumable") {
          state.resumableInitCalls += 1;
          const metadata = (await req.json()) as { name: string; parents?: string[] };
          const parents = metadata.parents ?? ["root"];
          const sessionId = `sess-${idSeq++}`;
          const expectedLength = Number.parseInt(
            req.headers.get("x-upload-content-length") ?? "0",
            10,
          );
          sessions.set(sessionId, {
            id: sessionId,
            existingFileId: null,
            name: metadata.name,
            parents,
            contentType: req.headers.get("x-upload-content-type") ?? "application/octet-stream",
            expectedLength,
            space: inferSpace(parents),
            chunks: [],
            receivedBytes: 0,
          });
          return new Response(null, {
            status: 200,
            headers: {
              Location: `${url.origin}/upload/session/${sessionId}`,
            },
          });
        }
      }

      // PATCH /upload/drive/v3/files/:id (media or resumable init for existing file)
      const uploadIdMatch = /^\/upload\/drive\/v3\/files\/([^/]+)$/.exec(url.pathname);
      if (uploadIdMatch && req.method === "PATCH") {
        const id = decodeURIComponent(uploadIdMatch[1]!);
        const existing = items.get(id);
        if (!existing) {
          return Response.json({ error: { code: 404, message: "File not found" } }, { status: 404 });
        }
        const uploadType = url.searchParams.get("uploadType");
        if (uploadType === "media") {
          state.mediaPatchCalls += 1;
          const bytes = new Uint8Array(await req.arrayBuffer());
          existing.bytes = bytes;
          existing.version += 1;
          existing.md5Checksum = md5Hex(bytes);
          existing.modifiedTime = nextTime();
          return Response.json(serializeFileMeta(existing), { status: 200 });
        }

        if (uploadType === "resumable") {
          state.resumableInitCalls += 1;
          const metadata = (await req.json().catch(() => ({}))) as { name?: string };
          const sessionId = `sess-${idSeq++}`;
          const expectedLength = Number.parseInt(
            req.headers.get("x-upload-content-length") ?? "0",
            10,
          );
          sessions.set(sessionId, {
            id: sessionId,
            existingFileId: existing.id,
            name: metadata.name ?? existing.name,
            parents: existing.parents,
            contentType: req.headers.get("x-upload-content-type") ?? "application/octet-stream",
            expectedLength,
            space: existing.space,
            chunks: [],
            receivedBytes: 0,
          });
          return new Response(null, {
            status: 200,
            headers: {
              Location: `${url.origin}/upload/session/${sessionId}`,
            },
          });
        }
      }

      // PUT /upload/session/:sessionId (resumable upload chunk / full PUT)
      const sessionMatch = /^\/upload\/session\/([^/]+)$/.exec(url.pathname);
      if (sessionMatch && req.method === "PUT") {
        state.resumablePutCalls += 1;
        const sessionId = sessionMatch[1]!;
        const session = sessions.get(sessionId);
        if (!session) {
          return Response.json({ error: { code: 404, message: "Upload session not found" } }, { status: 404 });
        }
        const chunk = new Uint8Array(await req.arrayBuffer());
        session.chunks.push(chunk);
        session.receivedBytes += chunk.byteLength;

        if (session.receivedBytes < session.expectedLength) {
          return new Response(null, {
            status: 308,
            headers: {
              Range: `bytes=0-${session.receivedBytes - 1}`,
            },
          });
        }

        const combined = new Uint8Array(session.receivedBytes);
        let offset = 0;
        for (const c of session.chunks) {
          combined.set(c, offset);
          offset += c.byteLength;
        }
        sessions.delete(sessionId);

        if (session.existingFileId) {
          const existing = items.get(session.existingFileId)!;
          existing.bytes = combined;
          existing.version += 1;
          existing.md5Checksum = md5Hex(combined);
          existing.modifiedTime = nextTime();
          return Response.json(serializeFileMeta(existing), { status: 200 });
        }

        const id = `file-${idSeq++}`;
        const created: MockDriveItem = {
          id,
          name: session.name,
          mimeType: session.contentType,
          parents: session.parents,
          space: session.space,
          trashed: false,
          version: 1,
          bytes: combined,
          md5Checksum: md5Hex(combined),
          modifiedTime: nextTime(),
        };
        items.set(id, created);
        return Response.json(serializeFileMeta(created), { status: 200 });
      }

      return Response.json(
        { error: { code: 404, message: `Unhandled mock route: ${req.method} ${url.pathname}` } },
        { status: 404 },
      );
    }

  activeServers.push(server);
  const origin = `http://127.0.0.1:${server.port}`;

  return {
    server,
    state,
    origin,
    apiBaseUrl: `${origin}/drive/v3`,
    uploadBaseUrl: `${origin}/upload/drive/v3`,
    tokenUrl: `${origin}/oauth/token`,
    fetchImpl: closeFetch,
  };
}

describe("Google Drive Core Schema, URL Parsing, PKCE & OAuth Helpers", () => {
  test("schema constants, RemoteKind, RemoteQuotaPreset, and GdriveCredential round-trip in 0600 credentials.json", async () => {
    expect(GOOGLE_DRIVE_FREE_STORAGE_BYTES).toBe(15_000_000_000);
    expect(GOOGLE_DRIVE_SAFE_CAP_BYTES).toBe(14_000_000_000);
    expect(RemoteKindSchema.parse("gdrive")).toBe("gdrive");
    expect(RemoteQuotaPresetSchema.parse("gdrive-free")).toBe("gdrive-free");

    const parsedCred = GdriveCredentialSchema.parse({
      kind: "gdrive",
      clientId: "cid.apps.googleusercontent.com",
      clientSecret: "csecret",
      refreshToken: "rt-123",
      accessToken: "at-456",
      accessTokenExpiresAt: "2026-12-03T12:00:00.000Z",
      accountEmail: "alice@example.com",
      rootFolderId: "1abcXYZ",
      encryptionPassphrase: "my-secret-passphrase",
    });
    expect(RemoteCredentialSchema.parse(parsedCred)).toEqual(parsedCred);

    const home = createTempDir("huma-gdrive-creds-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });
    setRemoteCredential(repo.paths, "origin", parsedCred);

    const loaded = getRemoteCredential(repo.paths, "origin");
    expect(loaded).toEqual(parsedCred);
    const mode = statSync(repo.paths.credentialsPath).mode & 0o777;
    expect(mode).toBe(0o600);
  });

  test("parseRemoteUrl supports all gdrive:// forms and rejects empty, traversal, and control chars", () => {
    expect(parseRemoteUrl("gdrive://appDataFolder")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://appDataFolder",
      sanitizedUrl: "gdrive://appDataFolder",
      space: "appDataFolder",
      folderPath: "",
      rootFolderId: undefined,
    });

    expect(parseRemoteUrl("gdrive://appDataFolder/team/prod/")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://appDataFolder/team/prod/",
      sanitizedUrl: "gdrive://appDataFolder/team/prod",
      space: "appDataFolder",
      folderPath: "team/prod",
      rootFolderId: undefined,
    });

    expect(parseRemoteUrl("gdrive://folder/1AbC_xYz-99")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://folder/1AbC_xYz-99",
      sanitizedUrl: "gdrive://folder/1AbC_xYz-99",
      space: "drive",
      rootFolderId: "1AbC_xYz-99",
      folderPath: "",
    });

    expect(parseRemoteUrl("gdrive://folder/1AbC_xYz-99/Huma/Sub/")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://folder/1AbC_xYz-99/Huma/Sub/",
      sanitizedUrl: "gdrive://folder/1AbC_xYz-99/Huma/Sub",
      space: "drive",
      rootFolderId: "1AbC_xYz-99",
      folderPath: "Huma/Sub",
    });

    // Preserves case and spaces/quotes in named folders
    expect(parseRemoteUrl("gdrive://HumaSync")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://HumaSync",
      sanitizedUrl: "gdrive://HumaSync",
      space: "drive",
      folderPath: "HumaSync",
      rootFolderId: undefined,
    });

    expect(parseRemoteUrl("gdrive://Backups/Alice's Huma/")).toEqual({
      kind: "gdrive",
      rawUrl: "gdrive://Backups/Alice's Huma/",
      sanitizedUrl: "gdrive://Backups/Alice's Huma",
      space: "drive",
      folderPath: "Backups/Alice's Huma",
      rootFolderId: undefined,
    });

    // Reject invalid / unsafe URLs
    const invalidUrls = [
      "gdrive://",
      "gdrive:///",
      "gdrive:///HumaSync",
      "gdrive://folder",
      "gdrive://folder/",
      "gdrive://folder/has space",
      "gdrive://..",
      "gdrive://.",
      "gdrive://HumaSync/../Secret",
      "gdrive://HumaSync/./Sub",
      "gdrive://appDataFolder/../escape",
      "gdrive://folder/1abc/../escape",
      "gdrive://HumaSync/%2e%2e/escape",
      "gdrive://HumaSync//Sub",
      "gdrive://HumaSync\nInjected",
      "gdrive://HumaSync\r\nInjected",
      "gdrive://HumaSync\x00Null",
    ];
    for (const bad of invalidUrls) {
      expect(() => parseRemoteUrl(bad)).toThrow();
    }
  });

  test("escapeDriveQueryValue escapes backslashes and single quotes safely", () => {
    expect(escapeDriveQueryValue("HumaSync")).toBe("HumaSync");
    expect(escapeDriveQueryValue("Alice's Backup")).toBe("Alice\\'s Backup");
    expect(escapeDriveQueryValue("C:\\Backups\\Huma")).toBe("C:\\\\Backups\\\\Huma");
    expect(escapeDriveQueryValue("Bob\\'s 'quoted' \\folder")).toBe(
      "Bob\\\\\\'s \\'quoted\\' \\\\folder",
    );
  });

  test("PKCE S256 generation, OAuth URL builder, Desktop Client JSON parsing, and ANSI-safe OAuth errors", async () => {
    const pkce = generatePkcePair();
    expect(pkce.method).toBe("S256");
    expect(pkce.verifier).toHaveLength(43); // 32 bytes base64url = 43 chars
    const expectedChallenge = createHash("sha256").update(pkce.verifier, "ascii").digest("base64url");
    expect(pkce.challenge).toBe(expectedChallenge);

    expect(resolveGoogleDriveScope("drive")).toBe(GOOGLE_DRIVE_SCOPE_FILE);
    expect(resolveGoogleDriveScope("appDataFolder")).toBe(GOOGLE_DRIVE_SCOPE_APPDATA);

    const authUrl = new URL(
      buildGoogleOAuthUrl({
        clientId: "cid-123",
        redirectUri: "http://127.0.0.1:45678/oauth2/callback",
        state: "state-xyz",
        codeChallenge: pkce.challenge,
        scope: GOOGLE_DRIVE_SCOPE_APPDATA,
      }),
    );
    expect(authUrl.origin + authUrl.pathname).toBe("https://accounts.google.com/o/oauth2/v2/auth");
    expect(authUrl.searchParams.get("client_id")).toBe("cid-123");
    expect(authUrl.searchParams.get("response_type")).toBe("code");
    expect(authUrl.searchParams.get("access_type")).toBe("offline");
    expect(authUrl.searchParams.get("prompt")).toBe("consent");
    expect(authUrl.searchParams.get("code_challenge_method")).toBe("S256");
    expect(authUrl.searchParams.get("code_challenge")).toBe(pkce.challenge);
    expect(authUrl.searchParams.get("scope")).toBe(GOOGLE_DRIVE_SCOPE_APPDATA);
    expect(authUrl.searchParams.get("state")).toBe("state-xyz");

    // Google Desktop JSON variants
    expect(
      parseGoogleDesktopClientJson(
        JSON.stringify({ installed: { client_id: "inst-id", client_secret: "inst-sec" } }),
      ),
    ).toEqual({ clientId: "inst-id", clientSecret: "inst-sec" });

    expect(
      parseGoogleDesktopClientJson(
        JSON.stringify({ web: { client_id: "web-id", client_secret: "web-sec" } }),
      ),
    ).toEqual({ clientId: "web-id", clientSecret: "web-sec" });

    expect(parseGoogleDesktopClientJson(JSON.stringify({ client_id: "flat-id" }))).toEqual({
      clientId: "flat-id",
    });

    expect(() => parseGoogleDesktopClientJson("not-json")).toThrow();
    expect(() => parseGoogleDesktopClientJson(JSON.stringify({ installed: {} }))).toThrow();
    expect(() =>
      parseGoogleDesktopClientJson(JSON.stringify({ client_id: "bad\nid" })),
    ).toThrow();

    // Token exchange & refresh + ANSI stripping on error
    const mock = startMockGoogleDriveServer({
      expectedClientId: "test-cid",
      expectedClientSecret: "test-csec",
    });

    const exchanged = await exchangeGoogleOAuthCode({
      clientId: "test-cid",
      clientSecret: "test-csec",
      code: "auth-code-1",
      codeVerifier: pkce.verifier,
      redirectUri: "http://127.0.0.1:9999/oauth2/callback",
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    expect(exchanged.accessToken).toContain("access-token-exchanged");
    expect(exchanged.refreshToken).toBe("refresh-token-valid");
    expect(exchanged.accessTokenExpiresAt).toBeDefined();

    const refreshed = await refreshGoogleAccessToken({
      clientId: "test-cid",
      clientSecret: "test-csec",
      refreshToken: "refresh-token-valid",
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    expect(refreshed.accessToken).toContain("access-token-refreshed");

    // Verify ANSI codes in OAuth errors are stripped
    let caughtError = "";
    try {
      await refreshGoogleAccessToken({
        clientId: "wrong-cid",
        refreshToken: "refresh-token-valid",
        tokenUrl: mock.tokenUrl,
        fetchImpl: mock.fetchImpl,
      });
    } catch (err) {
      caughtError = err instanceof Error ? err.message : String(err);
    }
    expect(caughtError).toContain("Unknown client_id");
    expect(caughtError).not.toContain("\x1b[");
  });
});

describe("GoogleDriveObjectStore & GoogleDriveStorageTransport Integration", () => {
  test("full push -> pull -> incremental delta -> blob transfer -> verify across named folder, appDataFolder, and folder ID", async () => {
    const mock = startMockGoogleDriveServer({
      expectedClientId: "cid-1",
      accountEmail: "sync@example.com",
    });

    // 1. Named folder with special characters (tests q= escaping end-to-end!)
    const folderUrl = "gdrive://Backups/Alice's Huma";
    const homeA = createTempDir("huma-gdrive-a-");
    const repoA = new HumaRepository({ humaHome: homeA });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    await addRemote(repoA, "origin", folderUrl, {
      clientId: "cid-1",
      refreshToken: "refresh-token-valid",
      accessToken: "access-token-initial",
    });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Google Drive Sync Test",
      slug: "gdrive-sync-test",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "First turn synced natively over Google Drive REST v3",
    });
    const blobBytes = new Uint8Array(randomBytes(4096));
    const art = await repoA.writeArtifact("_global", sess.slug, "snapshot.bin", blobBytes);
    expect(art.storedAsBlobPointer).toBe(true);
    await repoA.commit({ all: true, message: "Initial commit with blob" });

    const transportA = createStorageTransport(repoA, "origin", undefined, undefined, undefined, {
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });

    const verified = await transportA.verify();
    expect(verified.ok).toBe(true);
    expect(verified.message).toContain("sync@example.com");
    expect(verified.message).toContain("15.00 GB");

    const push1 = await transportA.push();
    expect(push1.updated).toBe(true);
    expect(push1.blobsUploaded).toBe(1);
    expect(push1.manifestGeneration).toBe(1);
    expect(mock.state.seenQueries.some((q) => q.includes("Alice\\'s Huma"))).toBe(true);

    // 2. Machine B pulls everything cleanly
    const homeB = createTempDir("huma-gdrive-b-");
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });
    await addRemote(repoB, "origin", folderUrl, {
      clientId: "cid-1",
      refreshToken: "refresh-token-valid",
      accessToken: "access-token-initial",
    });

    const transportB = createStorageTransport(repoB, "origin", undefined, undefined, undefined, {
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    const pull1 = await transportB.pull();
    expect(pull1.updated).toBe(true);
    expect(pull1.blobsDownloaded).toBe(1);

    const detailB = repoB.getSession("_global", sess.slug);
    expect(detailB?.turns).toHaveLength(1);
    expect(detailB?.turns[0]?.content).toContain("Google Drive REST v3");

    // 3. Incremental delta push from Machine A -> pull on Machine B
    await repoA.appendTurn("_global", sess.slug, {
      role: "assistant",
      content: "Second incremental delta turn",
    });
    await repoA.commit({ all: true, message: "Incremental turn" });
    const push2 = await transportA.push();
    expect(push2.updated).toBe(true);
    expect(push2.manifestGeneration).toBe(2);

    const pull2 = await transportB.pull();
    expect(pull2.updated).toBe(true);
    expect(repoB.getSession("_global", sess.slug)?.turns).toHaveLength(2);

    // 4. Hidden appDataFolder space with restricted /about fallback
    mock.state.forbidAboutForAppData = true;
    const appDataStore = new GoogleDriveObjectStore({
      space: "appDataFolder",
      folderPath: "huma-v1",
      accessToken: "access-token-initial",
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    const appVerify = await appDataStore.verify();
    expect(appVerify.ok).toBe(true);
    expect(appVerify.message).toContain("appDataFolder/huma-v1");

    const samplePayload = new TextEncoder().encode("hidden appData payload");
    await appDataStore.write("manifest.json", samplePayload, {
      contentType: "application/json",
      ifNoneMatch: "*",
    });
    const readBack = await appDataStore.read("manifest.json");
    expect(readBack).not.toBeNull();
    expect(Buffer.from(readBack!.bytes).toString("utf8")).toBe("hidden appData payload");
    expect(readBack!.etag).toBe("1");

    // 5. Explicit folder ID (`gdrive://folder/<id>/sub`)
    mock.state.forbidAboutForAppData = false;
    mock.state.addFolder("1ExplicitFolderId", "SharedHuma", "root", "drive");
    const folderIdStore = new GoogleDriveObjectStore({
      space: "drive",
      rootFolderId: "1ExplicitFolderId",
      folderPath: "prod",
      accessToken: "access-token-initial",
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    expect((await folderIdStore.verify()).ok).toBe(true);
    await folderIdStore.write("check.txt", new TextEncoder().encode("ok"));
    expect(await folderIdStore.exists("check.txt")).toBe(true);
    await folderIdStore.delete("check.txt");
    expect(await folderIdStore.exists("check.txt")).toBe(false);
    // Idempotent delete on missing key
    await folderIdStore.delete("check.txt");
  });

  test("end-to-end encryption (HUMAENC1) over Google Drive encrypts blobs/bundles and rejects wrong passphrase", async () => {
    const mock = startMockGoogleDriveServer({ expectedClientId: "cid-enc" });
    const url = "gdrive://EncryptedVault";

    const homeA = createTempDir("huma-gdrive-enc-a-");
    const repoA = new HumaRepository({ humaHome: homeA });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await addRemote(repoA, "origin", url, {
      clientId: "cid-enc",
      accessToken: "access-token-initial",
      passphrase: "top-secret-gdrive-passphrase",
    });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Secret Architecture",
      slug: "secret-arch",
      sourceHarness: "claude-code",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "PLAINTEXT_MARKER_SHOULD_NOT_APPEAR_ON_DRIVE",
    });
    await repoA.writeArtifact(
      "_global",
      sess.slug,
      "secret.bin",
      new TextEncoder().encode("SECRET_BLOB_PAYLOAD_".repeat(16)),
    );
    await repoA.commit({ all: true, message: "Secret session" });

    const transportA = createStorageTransport(repoA, "origin", undefined, undefined, undefined, {
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    const pushed = await transportA.push();
    expect(pushed.updated).toBe(true);
    expect(pushed.encrypted).toBe(true);

    // Ensure no stored bundle or blob on Drive contains plaintext markers
    for (const item of mock.state.items.values()) {
      if (item.mimeType === GOOGLE_DRIVE_FOLDER_MIME_TYPE || item.name === "manifest.json") {
        continue;
      }
      const asText = Buffer.from(item.bytes).toString("utf8");
      expect(asText).not.toContain("PLAINTEXT_MARKER_SHOULD_NOT_APPEAR_ON_DRIVE");
      expect(asText).not.toContain("SECRET_BLOB_PAYLOAD_");
      expect(Buffer.from(item.bytes.subarray(0, 8)).toString("ascii")).toBe("HUMAENC1");
    }

    // Machine B with wrong passphrase fails cleanly
    const homeWrong = createTempDir("huma-gdrive-enc-wrong-");
    const repoWrong = new HumaRepository({ humaHome: homeWrong });
    await repoWrong.init({ deviceId: "mac-wrong" });
    await addRemote(repoWrong, "origin", url, {
      clientId: "cid-enc",
      accessToken: "access-token-initial",
      passphrase: "wrong-passphrase",
    });
    const wrongTransport = createStorageTransport(
      repoWrong,
      "origin",
      undefined,
      undefined,
      undefined,
      {
        apiBaseUrl: mock.apiBaseUrl,
        uploadBaseUrl: mock.uploadBaseUrl,
        tokenUrl: mock.tokenUrl,
      },
    );
    await expect(wrongTransport.pull()).rejects.toThrow();

    // Machine C with matching passphrase decrypts cleanly
    const homeC = createTempDir("huma-gdrive-enc-c-");
    const repoC = new HumaRepository({ humaHome: homeC });
    await repoC.init({ deviceId: "mac-c" });
    await addRemote(repoC, "origin", url, {
      clientId: "cid-enc",
      accessToken: "access-token-initial",
      passphrase: "top-secret-gdrive-passphrase",
    });
    const transportC = createStorageTransport(repoC, "origin", undefined, undefined, undefined, {
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    const pulled = await transportC.pull();
    expect(pulled.updated).toBe(true);
    expect(pulled.encrypted).toBe(true);
    expect(repoC.getSession("_global", sess.slug)?.turns[0]?.content).toBe(
      "PLAINTEXT_MARKER_SHOULD_NOT_APPEAR_ON_DRIVE",
    );
  });

  test("401 automatic token refresh + single in-flight mutex across parallel writes + atomic 0600 credentials persistence + folder dedup mutex", async () => {
    const mock = startMockGoogleDriveServer({
      expectedClientId: "cid-mutex",
      expectedClientSecret: "csec-mutex",
      validAccessTokens: [], // Initial token is rejected with HTTP 401!
      validRefreshToken: "refresh-token-valid",
    });

    const home = createTempDir("huma-gdrive-mutex-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-mutex" });

    setRemoteCredential(repo.paths, "origin", {
      kind: "gdrive",
      clientId: "cid-mutex",
      clientSecret: "csec-mutex",
      refreshToken: "refresh-token-valid",
      accessToken: "expired-access-token",
      accountEmail: "keep-me@example.com",
    });

    const store = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "HumaMutex",
      paths: repo.paths,
      remoteName: "origin",
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });

    // Launch 8 parallel blob writes simultaneously under the same nested folder tree!
    await Promise.all(
      Array.from({ length: 8 }, (_, idx) =>
        store.write(
          `blobs/sha256/aa/blob-${idx}.bin`,
          new TextEncoder().encode(`payload-${idx}`),
        ),
      ),
    );

    // Mutex check 1: ONLY ONE token refresh HTTP call across all 8 parallel 401 responses!
    expect(mock.state.refreshCalls).toBe(1);

    // Mutex check 2: ZERO duplicate folders created for HumaMutex, blobs, sha256, aa!
    const createdNames = mock.state.folderCreateCalls.map((c) => c.name);
    expect(createdNames.filter((n) => n === "HumaMutex")).toHaveLength(1);
    expect(createdNames.filter((n) => n === "blobs")).toHaveLength(1);
    expect(createdNames.filter((n) => n === "sha256")).toHaveLength(1);
    expect(createdNames.filter((n) => n === "aa")).toHaveLength(1);

    // Persisted refreshed token & expiry back to 0600 credentials.json without losing existing fields
    const updatedCred = getRemoteCredential(repo.paths, "origin");
    expect(updatedCred?.kind).toBe("gdrive");
    if (updatedCred?.kind === "gdrive") {
      expect(updatedCred.accessToken).toContain("access-token-refreshed-");
      expect(updatedCred.accessTokenExpiresAt).toBeDefined();
      expect(updatedCred.accountEmail).toBe("keep-me@example.com");
      expect(updatedCred.refreshToken).toBe("refresh-token-valid");
    }
    expect(statSync(repo.paths.credentialsPath).mode & 0o777).toBe(0o600);

    // Proactive refresh when accessTokenExpiresAt is within 120s
    const expiringSoonIso = new Date(Date.now() + 60_000).toISOString();
    const proactiveStore = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "HumaMutex",
      clientId: "cid-mutex",
      clientSecret: "csec-mutex",
      refreshToken: "refresh-token-valid",
      accessToken: "still-valid-but-expiring",
      accessTokenExpiresAt: expiringSoonIso,
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    });
    expect(await proactiveStore.exists("blobs/sha256/aa/blob-0.bin")).toBe(true);
    expect(mock.state.refreshCalls).toBe(2);
  });

  test("CAS conditional writes (ifNoneMatch, ifMatch), conflict retry, and transient 429/503 retry backoff", async () => {
    let transientCounter = 0;
    const mock = startMockGoogleDriveServer({
      beforeRequest(_req, url) {
        if (url.pathname === "/drive/v3/files" && transientCounter < 2) {
          transientCounter += 1;
          if (transientCounter === 1) {
            return new Response(JSON.stringify({ error: { code: 429, message: "Rate Limited" } }), {
              status: 429,
              headers: { "Retry-After": "0" },
            });
          }
          return new Response(JSON.stringify({ error: { code: 503, message: "Backend Error" } }), {
            status: 503,
          });
        }
        return null;
      },
    });

    const store = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "CasVault",
      accessToken: "access-token-initial",
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
      retryBaseDelayMs: 5,
    });

    // Transient 429 + 503 are retried transparently
    const w1 = await store.write("locks/sync.lock.json", new TextEncoder().encode('{"v":1}'), {
      contentType: "application/json",
      ifNoneMatch: "*",
    });
    expect(w1.etag).toBe("1");
    expect(transientCounter).toBe(2);

    // Conditional lock conflict: ifNoneMatch: "*" fails when file already exists
    await expect(
      store.write("locks/sync.lock.json", new TextEncoder().encode('{"v":2}'), {
        contentType: "application/json",
        ifNoneMatch: "*",
      }),
    ).rejects.toThrow(PreconditionFailedError);

    // Conditional CAS: matching ifMatch succeeds and bumps version to "2"
    const w2 = await store.write("locks/sync.lock.json", new TextEncoder().encode('{"v":2}'), {
      contentType: "application/json",
      ifMatch: "1",
    });
    expect(w2.etag).toBe("2");

    // Stale ifMatch "1" fails with PreconditionFailedError
    await expect(
      store.write("locks/sync.lock.json", new TextEncoder().encode('{"v":3}'), {
        contentType: "application/json",
        ifMatch: "1",
      }),
    ).rejects.toThrow(PreconditionFailedError);

    // End-to-end CAS conflict retry across two repos racing on the same Google Drive folder
    const homeA = createTempDir("huma-gdrive-cas-a-");
    const homeB = createTempDir("huma-gdrive-cas-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a" });
    await repoB.init({ deviceId: "mac-b" });

    const sessA = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Shared Session",
      slug: "shared-cas",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sessA.slug, { role: "user", content: "Base turn" });
    await repoA.commit({ all: true, message: "Base" });

    const transportA = new GoogleDriveStorageTransport(
      repoA,
      "origin",
      "gdrive://CasSyncVault",
      { kind: "gdrive", accessToken: "access-token-initial" },
      {
        apiBaseUrl: mock.apiBaseUrl,
        uploadBaseUrl: mock.uploadBaseUrl,
        tokenUrl: mock.tokenUrl,
        retryBaseDelayMs: 5,
      },
    );
    const transportB = new GoogleDriveStorageTransport(
      repoB,
      "origin",
      "gdrive://CasSyncVault",
      { kind: "gdrive", accessToken: "access-token-initial" },
      {
        apiBaseUrl: mock.apiBaseUrl,
        uploadBaseUrl: mock.uploadBaseUrl,
        tokenUrl: mock.tokenUrl,
        retryBaseDelayMs: 5,
      },
    );

    await transportA.push();
    await transportB.pull();

    // Both devices commit concurrently and push — CAS detects conflict and safely forks without clobbering
    await repoA.appendTurn("_global", sessA.slug, { role: "user", content: "From Mac A" });
    await repoA.commit({ all: true, message: "Mac A commit" });

    await repoB.appendTurn("_global", sessA.slug, { role: "user", content: "From Mac B" });
    await repoB.commit({ all: true, message: "Mac B commit" });

    const resA = await transportA.push();
    expect(resA.updated).toBe(true);
    const resB = await transportB.push({ autoForkOnDiverge: true });
    expect(resB.diverged).toBe(true);
    expect(resB.deviceBranchCreated).toBe("device/mac-b/main");
  });

  test("large payload (> 5 MiB) uses uploadType=resumable (create + update) with exact byte integrity", async () => {
    const mock = startMockGoogleDriveServer();
    const store = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "LargeVault",
      accessToken: "access-token-initial",
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
      // Use 2 MiB chunks on a 5.5 MiB payload so we exercise multi-chunk 308 Resume Incomplete too!
      resumableChunkBytes: 2 * 1024 * 1024,
    });

    // 5.5 MiB payload (> 5 MiB default GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES!)
    const largeBytes = new Uint8Array(5 * 1024 * 1024 + 512 * 1024);
    for (let i = 0; i < largeBytes.length; i += 4096) {
      largeBytes[i] = (i / 4096) & 0xff;
      largeBytes[i + 1] = ((i / 4096) >> 8) & 0xff;
    }
    const expectedSha = createHash("sha256").update(largeBytes).digest("hex");

    const created = await store.write("blobs/sha256/ff/big-artifact.bin", largeBytes, {
      contentType: "application/octet-stream",
    });
    expect(created.etag).toBe("1");
    expect(mock.state.resumableInitCalls).toBe(1);
    expect(mock.state.resumablePutCalls).toBe(3); // 2 MiB + 2 MiB + 1.5 MiB
    expect(mock.state.multipartUploadCalls).toBe(0);

    const readBack = await store.read("blobs/sha256/ff/big-artifact.bin");
    expect(readBack).not.toBeNull();
    expect(readBack!.bytes.byteLength).toBe(largeBytes.byteLength);
    expect(createHash("sha256").update(readBack!.bytes).digest("hex")).toBe(expectedSha);

    // Resumable update on existing large file bumps version to "2"
    largeBytes[0] = (largeBytes[0] ?? 0) ^ 0xff;
    const expectedSha2 = createHash("sha256").update(largeBytes).digest("hex");
    const updated = await store.write("blobs/sha256/ff/big-artifact.bin", largeBytes, {
      ifMatch: "1",
    });
    expect(updated.etag).toBe("2");
    expect(mock.state.resumableInitCalls).toBe(2);

    const readBack2 = await store.read("blobs/sha256/ff/big-artifact.bin");
    expect(createHash("sha256").update(readBack2!.bytes).digest("hex")).toBe(expectedSha2);
  });

  test("measureQuota 15 GB Google Drive free tier, gdrive-free preset (14 GB cap), and crash-safe 3-stage rotateStorage", async () => {
    const mock = startMockGoogleDriveServer();
    const homeA = createTempDir("huma-gdrive-quota-a-");
    const repoA = new HumaRepository({ humaHome: homeA });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    await addRemote(repoA, "origin", "gdrive://QuotaVault", {
      accessToken: "access-token-initial",
    });
    const quotaSet = setRemoteQuota(repoA, "origin", { preset: "gdrive-free" });
    expect(quotaSet.policy.preset).toBe("gdrive-free");
    expect(quotaSet.resolvedPolicy.maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);
    expect(createGdriveFreeQuotaPolicy().maxBytes).toBe(14_000_000_000);

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Quota & Rotate Test",
      slug: "quota-rotate-gdrive",
      sourceHarness: "antigravity",
    });

    // Commit 1: blob A (will become orphan)
    const artA = await repoA.writeArtifact(
      "_global",
      sess.slug,
      "orphan.bin",
      new Uint8Array(randomBytes(6 * 1024)),
    );
    await repoA.commit({ all: true, message: "Commit 1 with blob A" });
    const gdriveOpts = {
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: mock.fetchImpl,
    };
    const transportA = createStorageTransport(repoA, "origin", undefined, undefined, undefined, gdriveOpts);
    const p1 = await transportA.push();
    expect(p1.quotaStatus?.freeTierBytes).toBe(15_000_000_000);
    expect(p1.quotaStatus?.maxBytes).toBe(14_000_000_000);

    // Commit 2: remove orphan.bin, add active.bin
    rmSync(join(repoA.paths.repoDir, artA.repoRelPath), { force: true });
    await repoA.writeArtifact(
      "_global",
      sess.slug,
      "active.bin",
      new Uint8Array(randomBytes(4 * 1024)),
    );
    await repoA.commit({ all: true, message: "Commit 2 swaps blobs" });
    await transportA.push();

    // Commit 3: text turn creates 3rd bundle
    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Turn 3" });
    await repoA.commit({ all: true, message: "Commit 3 turn" });
    await transportA.push();

    // Measure quota via manager API
    const report = await getRemoteQuota(repoA, "origin", { gdriveOptions: gdriveOpts });
    expect(report.supported).toBe(true);
    expect(report.kind).toBe("gdrive");
    expect(report.freeTier).not.toBeNull();
    expect(report.freeTier?.provider).toBe("google-drive");
    expect(report.freeTier?.storageLimitBytes).toBe(15_000_000_000);
    expect(report.freeTier?.safeRecommendedCapBytes).toBe(14_000_000_000);
    expect(report.freeTier?.classALimitMonthly).toBeUndefined();
    expect(report.freeTier?.classBLimitMonthly).toBeUndefined();
    expect(report.bundleCount).toBe(3);
    expect(report.orphanBlobCount).toBe(1);
    expect(report.reclaimableBytes).toBeGreaterThan(0);

    // Crash-safe 3-stage rotation via manager API
    const rot = await rotateRemote(repoA, "origin", {
      compactBundles: true,
      keepRecentBundles: 1,
      pruneOrphanBlobs: true,
      gdriveOptions: gdriveOpts,
    });
    expect(rot.supported).toBe(true);
    expect(rot.bundlesRemoved).toBeGreaterThanOrEqual(2);
    expect(rot.orphanBlobsRemoved).toBe(1);
    expect(rot.freedBytes).toBeGreaterThan(0);
    expect(rot.afterBytes).toBeLessThan(rot.beforeBytes);

    // Verify a brand-new Machine B can still pull the full session & active blob cleanly after rotation!
    const homeB = createTempDir("huma-gdrive-quota-b-");
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoB.init({ deviceId: "mac-b" });
    await setRemoteUrl(repoB, "origin", "gdrive://QuotaVault", {
      accessToken: "access-token-initial",
    });
    const transportB = createStorageTransport(repoB, "origin", undefined, undefined, undefined, gdriveOpts);
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.blobsDownloaded).toBe(1);
    const sessB = repoB.getSession("_global", sess.slug);
    expect(sessB?.turns).toHaveLength(1);
    expect(sessB?.artifacts).toContain("active.bin.huma-blob.json");
  });

  test("supportsConditionalWrite is false so ObjectBundleTransport enforces Path B advisory locking while write() keeps best-effort checks", async () => {
    const writtenNames: string[] = [];
    const mock = startMockGoogleDriveServer({
      beforeRequest(req, url) {
        if (req.method === "POST" && url.pathname === "/upload/drive/v3/files") {
          writtenNames.push("upload-post");
        }
        return null;
      },
    });
    const home = createTempDir("huma-gdrive-lock-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-lock" });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Lock Test",
      slug: "lock-test",
      sourceHarness: "claude-code",
    });
    await repo.appendTurn("_global", sess.slug, { role: "user", content: "lock check" });
    await repo.commit({ all: true, message: "lock test commit" });

    const transport = new GoogleDriveStorageTransport(
      repo,
      "origin",
      "gdrive://LockVault",
      { kind: "gdrive", accessToken: "access-token-initial" },
      {
        apiBaseUrl: mock.apiBaseUrl,
        uploadBaseUrl: mock.uploadBaseUrl,
        tokenUrl: mock.tokenUrl,
        fetchImpl: mock.fetchImpl,
      },
    );

    expect(transport.driveStore.supportsConditionalWrite).toBe(false);

    // Spy on store.write & store.delete to verify Path B advisory lock ("locks/sync.lock.json") is acquired & released
    const touchedKeys: string[] = [];
    const origWrite = transport.driveStore.write.bind(transport.driveStore);
    const origDelete = transport.driveStore.delete.bind(transport.driveStore);
    transport.driveStore.write = async (key, bytes, options) => {
      touchedKeys.push(`write:${key}`);
      return origWrite(key, bytes, options);
    };
    transport.driveStore.delete = async (key) => {
      touchedKeys.push(`delete:${key}`);
      return origDelete(key);
    };

    const res = await transport.push();
    expect(res.updated).toBe(true);
    expect(touchedKeys).toContain("write:locks/sync.lock.json");
    expect(touchedKeys).toContain("delete:locks/sync.lock.json");
    expect(writtenNames.length).toBeGreaterThan(0);
  });

  test("resumable upload parses partial 308 Range headers on intermediate and final chunks with exact byte integrity", async () => {
    const totalLen = 768 * 1024; // 768 KiB (3 x 256 KiB chunks)
    const payload = new Uint8Array(totalLen);
    for (let i = 0; i < totalLen; i += 1) {
      payload[i] = (i * 31 + 17) & 0xff;
    }
    const expectedSha = createHash("sha256").update(payload).digest("hex");

    const receivedBuffer = new Uint8Array(totalLen);
    let committedBytes = 0;
    let putCount = 0;
    let finalChunkPartialTriggered = false;
    const seenContentRanges: string[] = [];

    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const url = new URL(req.url);
        if (url.pathname === "/drive/v3/files" && req.method === "GET") {
          return Response.json({ files: [] });
        }
        if (url.pathname === "/drive/v3/files" && req.method === "POST") {
          const meta = (await req.json()) as { name: string };
          return Response.json({ id: `folder-${meta.name}`, name: meta.name });
        }
        if (url.pathname === "/upload/drive/v3/files" && req.method === "POST") {
          return new Response(null, {
            status: 200,
            headers: { Location: `${url.origin}/upload/session/partial-308` },
          });
        }
        if (url.pathname === "/upload/session/partial-308" && req.method === "PUT") {
          putCount += 1;
          const cr = req.headers.get("content-range") ?? "";
          seenContentRanges.push(cr);
          const m = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(cr);
          if (!m) {
            return Response.json({ error: { message: "bad Content-Range" } }, { status: 400 });
          }
          const start = Number.parseInt(m[1]!, 10);
          const endIncl = Number.parseInt(m[2]!, 10);
          const chunk = new Uint8Array(await req.arrayBuffer());
          expect(start).toBe(committedBytes);
          expect(endIncl - start + 1).toBe(chunk.byteLength);

          // 1st PUT: accept only half (128 KiB) of the 256 KiB chunk and return 308 Range: bytes=0-131071
          if (putCount === 1) {
            const acceptLen = 128 * 1024;
            receivedBuffer.set(chunk.subarray(0, acceptLen), start);
            committedBytes = start + acceptLen;
            return new Response(null, {
              status: 308,
              headers: { Range: `bytes=0-${committedBytes - 1}` },
            });
          }

          // Final chunk: on first attempt, accept only half and return 308 with partial Range!
          if (endIncl + 1 === totalLen && !finalChunkPartialTriggered) {
            finalChunkPartialTriggered = true;
            const acceptLen = Math.floor(chunk.byteLength / 2);
            receivedBuffer.set(chunk.subarray(0, acceptLen), start);
            committedBytes = start + acceptLen;
            return new Response(null, {
              status: 308,
              headers: { Range: `bytes=0-${committedBytes - 1}` },
            });
          }

          receivedBuffer.set(chunk, start);
          committedBytes = start + chunk.byteLength;
          if (committedBytes < totalLen) {
            return new Response(null, {
              status: 308,
              headers: { Range: `bytes=0-${committedBytes - 1}` },
            });
          }

          return Response.json({
            id: "uploaded-partial-id",
            name: "partial.bin",
            version: "1",
            size: String(totalLen),
          });
        }
        return Response.json({ error: { message: "unhandled" } }, { status: 404 });
      },
    });
    activeServers.push(server);
    const origin = `http://127.0.0.1:${server.port}`;

    const store = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "PartialVault",
      accessToken: "access-token-initial",
      apiBaseUrl: `${origin}/drive/v3`,
      uploadBaseUrl: `${origin}/upload/drive/v3`,
      tokenUrl: `${origin}/oauth/token`,
      fetchImpl: closeFetch,
      resumableThresholdBytes: 1024,
      resumableChunkBytes: 256 * 1024,
    });

    const res = await store.write("partial.bin", payload);
    expect(res.etag).toBe("1");
    expect(finalChunkPartialTriggered).toBe(true);
    expect(committedBytes).toBe(totalLen);
    expect(createHash("sha256").update(receivedBuffer).digest("hex")).toBe(expectedSha);
    // Second PUT must resume from byte 131072 (not 262144!)
    expect(seenContentRanges[1]).toMatch(/^bytes 131072-/);
  });

  test("delete() follows nextPageToken pagination to remove >10 duplicate files in a folder", async () => {
    const duplicateIds = Array.from({ length: 15 }, (_, idx) => `dup-file-${idx + 1}`);
    const deletedIds: string[] = [];
    const listPageTokensSeen: Array<string | null> = [];

    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        const url = new URL(req.url);
        if (url.pathname === "/drive/v3/files" && req.method === "GET") {
          const q = url.searchParams.get("q") ?? "";
          if (q.includes(GOOGLE_DRIVE_FOLDER_MIME_TYPE) && !q.includes("!=")) {
            return Response.json({ files: [{ id: "folder-dup", name: "DupVault" }] });
          }
          const pageToken = url.searchParams.get("pageToken");
          listPageTokensSeen.push(pageToken);
          const remaining = duplicateIds.filter((id) => !deletedIds.includes(id));
          if (!pageToken) {
            return Response.json({
              nextPageToken: "page-2",
              files: remaining.slice(0, 6).map((id) => ({ id, name: "dup.bin", version: "1" })),
            });
          }
          if (pageToken === "page-2") {
            return Response.json({
              nextPageToken: "page-3",
              files: remaining.slice(6, 12).map((id) => ({ id, name: "dup.bin", version: "1" })),
            });
          }
          return Response.json({
            files: remaining.slice(12).map((id) => ({ id, name: "dup.bin", version: "1" })),
          });
        }
        const delMatch = /^\/drive\/v3\/files\/([^/]+)$/.exec(url.pathname);
        if (delMatch && req.method === "DELETE") {
          deletedIds.push(decodeURIComponent(delMatch[1]!));
          return new Response(null, { status: 204 });
        }
        return Response.json({ error: { message: "unhandled" } }, { status: 404 });
      },
    });
    activeServers.push(server);
    const origin = `http://127.0.0.1:${server.port}`;

    const store = new GoogleDriveObjectStore({
      space: "drive",
      folderPath: "DupVault",
      accessToken: "access-token-initial",
      apiBaseUrl: `${origin}/drive/v3`,
      uploadBaseUrl: `${origin}/upload/drive/v3`,
      tokenUrl: `${origin}/oauth/token`,
      fetchImpl: closeFetch,
    });

    await store.delete("dup.bin");
    expect(listPageTokensSeen).toEqual([null, "page-2", "page-3"]);
    expect(deletedIds).toEqual(duplicateIds);
  });

  test("manager.ts clears mismatched clientSecret/refreshToken/accessToken when clientId changes and clears stale accessToken when refreshToken changes", async () => {
    const home = createTempDir("huma-gdrive-manager-reclient-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-mgr" });

    await addRemote(repo, "origin", "gdrive://HumaSync", {
      clientId: "cid-v1.apps.googleusercontent.com",
      clientSecret: "secret-v1",
      refreshToken: "refresh-v1",
      accessToken: "access-v1",
      accessTokenExpiresAt: "2026-12-03T18:00:00.000Z",
      passphrase: "keep-my-passphrase",
    });

    // Updating refreshToken without accessToken clears stale accessToken & expiry while keeping clientSecret
    await setRemoteUrl(repo, "origin", "gdrive://HumaSync", {
      refreshToken: "refresh-v2",
    });
    const afterRefresh = getRemoteCredential(repo.paths, "origin");
    expect(afterRefresh?.kind).toBe("gdrive");
    if (afterRefresh?.kind === "gdrive") {
      expect(afterRefresh.clientId).toBe("cid-v1.apps.googleusercontent.com");
      expect(afterRefresh.clientSecret).toBe("secret-v1");
      expect(afterRefresh.refreshToken).toBe("refresh-v2");
      expect(afterRefresh.accessToken).toBeUndefined();
      expect(afterRefresh.accessTokenExpiresAt).toBeUndefined();
    }
    expect(getRemoteEncryptionPassphrase(repo.paths, "origin")).toBe("keep-my-passphrase");

    // Switching clientId clears mismatched clientSecret, refreshToken, accessToken & expiry
    await setRemoteUrl(repo, "origin", "gdrive://HumaSync", {
      clientId: "cid-v2.apps.googleusercontent.com",
    });
    const afterClientSwitch = getRemoteCredential(repo.paths, "origin");
    expect(afterClientSwitch?.kind).toBe("gdrive");
    if (afterClientSwitch?.kind === "gdrive") {
      expect(afterClientSwitch.clientId).toBe("cid-v2.apps.googleusercontent.com");
      expect(afterClientSwitch.clientSecret).toBeUndefined();
      expect(afterClientSwitch.refreshToken).toBeUndefined();
      expect(afterClientSwitch.accessToken).toBeUndefined();
      expect(afterClientSwitch.accessTokenExpiresAt).toBeUndefined();
    }
    expect(getRemoteEncryptionPassphrase(repo.paths, "origin")).toBe("keep-my-passphrase");
  });
});
