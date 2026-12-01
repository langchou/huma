import {
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import {
  type HostObjectMeta,
  type HostObjectResult,
  HostPreconditionError,
  type HostPutOptions,
  type HostStorageBackend,
  normalizeEtag,
  sanitizeStorageKey,
  sha256HexWeb,
  streamOrBytesToUint8Array,
} from "./storage.ts";

interface DiskMetaSidecar {
  etag: string;
  size: number;
  contentType?: string;
}

/**
 * Local filesystem HostStorageBackend for `huma serve` and self-hosted Docker deployments.
 * Uses atomic temp-file rename and SHA-256 ETag sidecars with strict CAS verification.
 */
export class DiskHostStorage implements HostStorageBackend {
  readonly kind = "disk" as const;
  readonly rootDir: string;

  constructor(rootDir: string) {
    this.rootDir = resolve(rootDir);
    mkdirSync(this.rootDir, { recursive: true });
  }

  private resolvePaths(key: string): { dataPath: string; metaPath: string; safeKey: string } {
    const safeKey = sanitizeStorageKey(key);
    const dataPath = resolve(this.rootDir, "objects", ...safeKey.split("/"));
    const objectsRoot = resolve(this.rootDir, "objects");
    if (!dataPath.startsWith(`${objectsRoot}/`) && dataPath !== objectsRoot) {
      throw new Error(`Path traversal rejected for key "${key}"`);
    }
    const metaPath = resolve(this.rootDir, "meta", ...safeKey.split("/")) + ".json";
    return { dataPath, metaPath, safeKey };
  }

  private readMeta(dataPath: string, metaPath: string): DiskMetaSidecar | null {
    if (!existsSync(dataPath)) {
      return null;
    }
    if (existsSync(metaPath)) {
      try {
        return JSON.parse(readFileSync(metaPath, "utf-8")) as DiskMetaSidecar;
      } catch {
        // fall back to stat
      }
    }
    const st = statSync(dataPath);
    return {
      etag: `"${st.size}-${Math.trunc(st.mtimeMs)}"`,
      size: st.size,
    };
  }

  async get(key: string): Promise<HostObjectResult | null> {
    const { dataPath, metaPath } = this.resolvePaths(key);
    const meta = this.readMeta(dataPath, metaPath);
    if (!meta) return null;
    const bytes = new Uint8Array(readFileSync(dataPath));
    return {
      body: bytes,
      size: bytes.byteLength,
      etag: meta.etag,
      contentType: meta.contentType,
    };
  }

  async head(key: string): Promise<HostObjectMeta | null> {
    const { dataPath, metaPath } = this.resolvePaths(key);
    const meta = this.readMeta(dataPath, metaPath);
    if (!meta) return null;
    return {
      size: meta.size,
      etag: meta.etag,
      contentType: meta.contentType,
    };
  }

  async put(
    key: string,
    body: ReadableStream<Uint8Array> | Uint8Array | ArrayBuffer,
    options?: HostPutOptions,
  ): Promise<{ etag: string; size: number }> {
    const { dataPath, metaPath, safeKey } = this.resolvePaths(key);
    const existing = this.readMeta(dataPath, metaPath);

    if (options?.ifNoneMatch === "*" && existing) {
      throw new HostPreconditionError(`Object "${safeKey}" already exists.`);
    }
    if (options?.ifMatch) {
      const want = normalizeEtag(options.ifMatch);
      const have = normalizeEtag(existing?.etag);
      if (!existing || want !== have) {
        throw new HostPreconditionError(`ETag mismatch for "${safeKey}".`);
      }
    }

    const bytes = await streamOrBytesToUint8Array(body);
    const hash = await sha256HexWeb(bytes);
    const etag = `"${hash.slice(0, 32)}"`;

    mkdirSync(dirname(dataPath), { recursive: true });
    mkdirSync(dirname(metaPath), { recursive: true });

    const tmpData = `${dataPath}.tmp.${crypto.randomUUID()}`;
    const tmpMeta = `${metaPath}.tmp.${crypto.randomUUID()}`;
    writeFileSync(tmpData, bytes);
    renameSync(tmpData, dataPath);

    const sidecar: DiskMetaSidecar = {
      etag,
      size: bytes.byteLength,
      contentType: options?.contentType,
    };
    writeFileSync(tmpMeta, `${JSON.stringify(sidecar)}\n`, "utf-8");
    renameSync(tmpMeta, metaPath);

    return { etag, size: bytes.byteLength };
  }

  async delete(key: string): Promise<void> {
    const { dataPath, metaPath } = this.resolvePaths(key);
    if (existsSync(dataPath)) rmSync(dataPath, { force: true });
    if (existsSync(metaPath)) rmSync(metaPath, { force: true });
  }
}
