import { existsSync, readFileSync, statSync } from "node:fs";
import { posix } from "node:path";
import {
  BlobPointerSchema,
  getSessionArtifactsRelDir,
  HostCatalogSchema,
  type HostSessionArtifactInfo,
  HostSessionDocumentSchema,
  type HumaHostCredential,
  type HumaRepository,
  toRepoAbsPath,
} from "@huma/core";
import { ObjectBundleTransport, type ObjectBundleTransportOptions } from "./object-bundle-transport.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  PreconditionFailedError,
  type RemoteObjectStore,
  type StorageSyncOptions,
  type StorageSyncResult,
} from "./types.ts";

export interface HumaHostHealth {
  ok: boolean;
  service: string;
  version: string;
  runtime: string;
  storage: string;
}

export interface HumaHostWhoami {
  ok: boolean;
  role?: "admin" | "device";
  tokenId?: string;
  label?: string;
  error?: string;
}

export interface BrowserDeviceLoginStart {
  id: string;
  pollSecret: string;
  userCode: string;
  expiresAt: string;
  approveUrl: string;
}

export interface BrowserDeviceLoginPoll {
  status: "pending" | "approved" | "denied" | "expired" | "invalid";
  token?: string;
  tokenId?: string;
  label?: string;
}

function normalizeBaseUrl(url: string): string {
  return url.trim().replace(/\/+$/, "");
}

function encodeObjectKeyPath(key: string): string {
  return key
    .replace(/^\/+/, "")
    .split("/")
    .filter((seg) => seg.length > 0)
    .map((seg) => encodeURIComponent(seg))
    .join("/");
}

export async function probeHumaHost(
  httpBaseUrl: string,
  timeoutMs = 5_000,
): Promise<HumaHostHealth | null> {
  const base = normalizeBaseUrl(httpBaseUrl);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(`${base}/api/v1/health`, {
      method: "GET",
      headers: { Accept: "application/json" },
      signal: controller.signal,
    });
    if (!res.ok) return null;
    const data = (await res.json().catch(() => null)) as Partial<HumaHostHealth> | null;
    if (!data || data.ok !== true || data.service !== "huma-host") {
      return null;
    }
    return {
      ok: true,
      service: data.service,
      version: String(data.version ?? "unknown"),
      runtime: String(data.runtime ?? "unknown"),
      storage: String(data.storage ?? "unknown"),
    };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export async function verifyHumaHostToken(
  httpBaseUrl: string,
  token: string,
): Promise<HumaHostWhoami> {
  const base = normalizeBaseUrl(httpBaseUrl);
  const res = await fetch(`${base}/api/v1/auth/whoami`, {
    method: "GET",
    headers: {
      Authorization: `Bearer ${token}`,
      Accept: "application/json",
    },
  });
  const data = (await res.json().catch(() => ({}))) as HumaHostWhoami;
  if (!res.ok) {
    return { ok: false, error: data.error ?? `HTTP ${res.status}` };
  }
  return { ok: true, role: data.role, tokenId: data.tokenId, label: data.label };
}

export async function startBrowserDeviceLogin(
  httpBaseUrl: string,
  deviceName: string,
): Promise<BrowserDeviceLoginStart> {
  const base = normalizeBaseUrl(httpBaseUrl);
  const res = await fetch(`${base}/api/v1/auth/device-flow/start`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify({ deviceName }),
  });
  if (!res.ok) {
    const body = await res.text().catch(() => "");
    throw new Error(`Failed to initiate Huma browser login at ${base} (HTTP ${res.status}): ${body}`);
  }
  const data = (await res.json()) as BrowserDeviceLoginStart;
  return {
    ...data,
    // Always construct approveUrl against the caller's reachable base URL
    approveUrl: `${base}/approve?id=${encodeURIComponent(data.id)}`,
  };
}

export async function pollBrowserDeviceLogin(
  httpBaseUrl: string,
  id: string,
  pollSecret: string,
): Promise<BrowserDeviceLoginPoll> {
  const base = normalizeBaseUrl(httpBaseUrl);
  const res = await fetch(`${base}/api/v1/auth/device-flow/poll`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify({ id, pollSecret }),
  });
  const data = (await res.json().catch(() => ({ status: "invalid" }))) as BrowserDeviceLoginPoll;
  return data;
}

export class HumaHttpObjectStore implements RemoteObjectStore {
  readonly transportKind = "huma" as const;
  readonly supportsConditionalWrite = true;
  readonly httpBaseUrl: string;
  private readonly token?: string;

  constructor(httpBaseUrl: string, credential?: HumaHostCredential | null) {
    this.httpBaseUrl = normalizeBaseUrl(httpBaseUrl);
    this.token = credential?.token ?? process.env.HUMA_TOKEN;
  }

  private authHeaders(extra?: Record<string, string>): Record<string, string> {
    if (!this.token) {
      throw new Error(
        `Missing Huma Host token for "${this.httpBaseUrl}". Run "huma login ${this.httpBaseUrl}" or set HUMA_TOKEN.`,
      );
    }
    return {
      Authorization: `Bearer ${this.token}`,
      ...(extra ?? {}),
    };
  }

  private objectUrl(key: string): string {
    return `${this.httpBaseUrl}/api/v1/objects/${encodeObjectKeyPath(key)}`;
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    const health = await probeHumaHost(this.httpBaseUrl);
    if (!health) {
      return {
        ok: false,
        message: `Could not reach Huma Host at ${this.httpBaseUrl}/api/v1/health.`,
      };
    }
    if (!this.token) {
      return {
        ok: false,
        message: `Huma Host reachable (${health.runtime}/${health.storage}), but not signed in. Run "huma login ${this.httpBaseUrl}".`,
      };
    }
    const who = await verifyHumaHostToken(this.httpBaseUrl, this.token);
    if (!who.ok) {
      return {
        ok: false,
        message: `Huma Host authentication failed (${who.error ?? "Unauthorized"}). Run "huma login ${this.httpBaseUrl}".`,
      };
    }
    const label = who.role === "admin" ? "admin" : `device:${who.label ?? who.tokenId ?? "token"}`;
    return {
      ok: true,
      message: `Huma Host ${this.httpBaseUrl} (${health.runtime}/${health.storage}, v${health.version}) authenticated as ${label}.`,
    };
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const res = await fetch(this.objectUrl(key), {
      method: "GET",
      headers: this.authHeaders(),
    });
    if (res.status === 404) {
      return null;
    }
    if (res.status === 401 || res.status === 403) {
      throw new Error(
        `Huma Host unauthorized reading "${key}" (HTTP ${res.status}). Run "huma login ${this.httpBaseUrl}".`,
      );
    }
    if (!res.ok) {
      throw new Error(`Huma Host GET "${key}" failed (HTTP ${res.status}).`);
    }
    const bytes = new Uint8Array(await res.arrayBuffer());
    const etag = res.headers.get("etag") ?? undefined;
    return { bytes, etag };
  }

  async write(
    key: string,
    bytes: Uint8Array,
    options?: ObjectWriteOptions,
  ): Promise<{ etag?: string }> {
    const headers = this.authHeaders({
      "Content-Type": options?.contentType ?? "application/octet-stream",
    });
    if (options?.ifMatch) {
      headers["If-Match"] = options.ifMatch;
    }
    if (options?.ifNoneMatch) {
      headers["If-None-Match"] = options.ifNoneMatch;
    }

    const res = await fetch(this.objectUrl(key), {
      method: "PUT",
      headers,
      body: new Uint8Array(bytes),
    });

    if (res.status === 412) {
      throw new PreconditionFailedError(`ETag precondition failed on Huma Host for "${key}".`);
    }
    if (res.status === 401 || res.status === 403) {
      throw new Error(
        `Huma Host unauthorized writing "${key}" (HTTP ${res.status}). Run "huma login ${this.httpBaseUrl}".`,
      );
    }
    if (!res.ok) {
      const detail = await res.text().catch(() => "");
      throw new Error(`Huma Host PUT "${key}" failed (HTTP ${res.status}): ${detail}`);
    }
    const etag = res.headers.get("etag") ?? undefined;
    return { etag };
  }

  async exists(key: string): Promise<boolean> {
    const res = await fetch(this.objectUrl(key), {
      method: "HEAD",
      headers: this.authHeaders(),
    });
    if (res.status === 404) {
      return false;
    }
    if (res.status === 401 || res.status === 403) {
      throw new Error(
        `Huma Host unauthorized checking "${key}" (HTTP ${res.status}). Run "huma login ${this.httpBaseUrl}".`,
      );
    }
    return res.ok;
  }

  async delete(key: string): Promise<void> {
    const res = await fetch(this.objectUrl(key), {
      method: "DELETE",
      headers: this.authHeaders(),
    });
    if (res.status === 404 || res.status === 204 || res.ok) {
      return;
    }
    throw new Error(`Huma Host DELETE "${key}" failed (HTTP ${res.status}).`);
  }

  async putJson(apiPath: string, payload: unknown): Promise<void> {
    const path = apiPath.startsWith("/") ? apiPath : `/${apiPath}`;
    const res = await fetch(`${this.httpBaseUrl}${path}`, {
      method: "PUT",
      headers: this.authHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify(payload),
    });
    if (!res.ok) {
      const detail = await res.text().catch(() => "");
      throw new Error(`Huma Host PUT ${path} failed (HTTP ${res.status}): ${detail}`);
    }
  }
}

const TEXT_ARTIFACT_EXTS = new Set([
  ".md",
  ".markdown",
  ".txt",
  ".json",
  ".yaml",
  ".yml",
  ".toml",
  ".ts",
  ".tsx",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".py",
  ".go",
  ".rs",
  ".sh",
  ".zsh",
  ".bash",
  ".css",
  ".html",
  ".xml",
  ".sql",
  ".csv",
  ".log",
  ".diff",
  ".patch",
]);

function isLikelyTextArtifact(relativeName: string, bytes: Uint8Array): boolean {
  const lower = relativeName.toLowerCase();
  const dotIdx = lower.lastIndexOf(".");
  if (dotIdx !== -1 && TEXT_ARTIFACT_EXTS.has(lower.slice(dotIdx))) {
    return true;
  }
  const sampleLen = Math.min(bytes.byteLength, 1024);
  for (let i = 0; i < sampleLen; i += 1) {
    if (bytes[i] === 0) return false;
  }
  return sampleLen > 0;
}

function inspectSessionArtifacts(
  repo: HumaRepository,
  projectFingerprint: string,
  sessionSlug: string,
  artifactPaths: string[],
): HostSessionArtifactInfo[] {
  const artifactsRelDir = getSessionArtifactsRelDir(projectFingerprint, sessionSlug);
  const items: HostSessionArtifactInfo[] = [];

  for (const relPath of artifactPaths) {
    if (relPath === ".huma-native" || relPath.startsWith(".huma-native/")) continue;
    const absPath = toRepoAbsPath(repo.paths, posix.join(artifactsRelDir, relPath));
    if (!existsSync(absPath)) continue;

    if (relPath.endsWith(".huma-blob.json") || relPath.endsWith(".sgit-blob.json")) {
      try {
        const ptr = BlobPointerSchema.parse(JSON.parse(readFileSync(absPath, "utf-8")));
        items.push({
          relativeName: ptr.originalFilename,
          sizeBytes: ptr.sizeBytes,
          isBlobPointer: true,
          sha256: ptr.sha256,
          mimeType: ptr.mimeType,
          inlinePreview: null,
        });
        continue;
      } catch {
        // Fall through to plain file info
      }
    }

    const stat = statSync(absPath);
    let inlinePreview: string | null = null;
    if (stat.size <= 32 * 1024) {
      const bytes = new Uint8Array(readFileSync(absPath));
      if (isLikelyTextArtifact(relPath, bytes)) {
        const text = new TextDecoder("utf-8", { fatal: false }).decode(bytes);
        inlinePreview = text.length > 16_000 ? `${text.slice(0, 16_000)}\n… [truncated]` : text;
      }
    }

    items.push({
      relativeName: relPath,
      sizeBytes: stat.size,
      isBlobPointer: false,
      inlinePreview,
    });
  }

  return items;
}

/**
 * Huma Host HTTP transport: combines lossless Git-bundle + blob sync over `/api/v1/objects/*`
 * with automatic Web Portal read-index publishing (`/api/v1/catalog` & `/api/v1/sessions/...`).
 */
export class HumaHttpStorageTransport extends ObjectBundleTransport {
  readonly humaStore: HumaHttpObjectStore;

  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    credential?: HumaHostCredential | null,
    options?: ObjectBundleTransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "huma") {
      throw new Error(`Expected huma:// or huma+http:// URL, got "${url}".`);
    }
    const store = new HumaHttpObjectStore(parsed.httpBaseUrl, credential);
    super(repo, remoteName, parsed.sanitizedUrl, store, options);
    this.humaStore = store;
  }

  override async push(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    const result = await super.push(options);
    if (!result.diverged && result.localCommit) {
      await this.publishHostIndex(result.branch, result.localCommit);
    }
    return result;
  }

  async publishHostIndex(branch: string, headCommit: string | null): Promise<void> {
    const config = this.repo.loadConfig();
    const projects = this.repo.listProjects();
    const sessions = this.repo.listSessions({ all: true });
    const branches = await this.repo.listBranches();
    const checkpoints = await this.repo.git.listTags("checkpoint/*");

    const projectNameByFp = new Map<string, string>();
    for (const p of projects) {
      projectNameByFp.set(p.meta.fingerprint, p.meta.name);
    }

    // Upload individual session documents in bounded batches of 4
    const batchSize = 4;
    for (let i = 0; i < sessions.length; i += batchSize) {
      const batch = sessions.slice(i, i + batchSize);
      await Promise.all(
        batch.map(async (summary) => {
          const detail = this.repo.getSession(summary.projectFingerprint, summary.meta.slug);
          if (!detail) return;
          const doc = HostSessionDocumentSchema.parse({
            projectFingerprint: summary.projectFingerprint,
            projectName: projectNameByFp.get(summary.projectFingerprint) ?? summary.projectName,
            meta: detail.meta,
            turns: detail.turns,
            artifacts: inspectSessionArtifacts(
              this.repo,
              summary.projectFingerprint,
              summary.meta.slug,
              detail.artifacts,
            ),
            contextMarkdown: detail.context,
            merges: detail.merges,
          });
          await this.humaStore.putJson(
            `/api/v1/sessions/${encodeURIComponent(summary.projectFingerprint)}/${encodeURIComponent(summary.meta.slug)}`,
            doc,
          );
        }),
      );
    }

    const catalog = HostCatalogSchema.parse({
      updatedAt: new Date().toISOString(),
      updatedByDevice: config.deviceId,
      branch,
      headCommit,
      projects: projects.map((p) => ({
        fingerprint: p.meta.fingerprint,
        name: p.meta.name,
        kind: p.meta.kind,
        gitRemoteUrl: p.meta.gitRemoteUrl,
        harnesses: p.meta.harnesses,
        sessionCount: p.sessionCount,
        updatedAt: p.meta.updatedAt,
      })),
      sessions: sessions.map((s) => ({
        projectFingerprint: s.projectFingerprint,
        projectName: s.projectName,
        slug: s.meta.slug,
        title: s.meta.title,
        sourceHarness: s.meta.sourceHarness,
        sourceDevice: s.meta.sourceDevice,
        codeBranch: s.meta.codeBranch,
        codeCommitSha: s.meta.codeCommitSha,
        turnCount: s.turnCount,
        artifactCount: s.artifactCount,
        tags: s.meta.tags,
        createdAt: s.meta.createdAt,
        updatedAt: s.meta.updatedAt,
      })),
      branches: branches.map((b) => ({
        name: b.name,
        commitSha: b.commitSha,
        shortSha: b.shortSha,
        subject: b.subject,
        committedAt: b.committedAt,
        isDeviceBranch: b.name.startsWith("device/"),
      })),
      checkpoints: checkpoints.map((t) => ({
        name: t.name.replace(/^checkpoint\//, ""),
        commitSha: t.commitSha,
        shortSha: t.shortSha,
        subject: t.subject,
        createdAt: t.createdAt,
      })),
    });

    await this.humaStore.putJson("/api/v1/catalog", catalog);
  }
}
