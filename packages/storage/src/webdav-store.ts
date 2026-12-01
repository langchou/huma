import type { HumaRepository, WebdavCredential } from "@huma/core";
import {
  ObjectBundleTransport,
  type ObjectBundleTransportOptions,
} from "./object-bundle-transport.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  PreconditionFailedError,
  type RemoteObjectStore,
} from "./types.ts";

export interface WebdavStoreOptions {
  baseUrl: string;
  username?: string;
  password?: string;
  bearerToken?: string;
  fetchImpl?: typeof fetch;
}

export class WebdavObjectStore implements RemoteObjectStore {
  readonly transportKind = "webdav" as const;
  readonly supportsConditionalWrite = true;

  private readonly baseUrl: string;
  private readonly authHeader: string | null;
  private readonly fetchImpl: typeof fetch;
  private readonly createdDirs = new Set<string>();

  constructor(options: WebdavStoreOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.fetchImpl = options.fetchImpl ?? fetch;

    if (options.bearerToken) {
      this.authHeader = `Bearer ${options.bearerToken}`;
    } else if (options.username !== undefined || options.password !== undefined) {
      const encoded = Buffer.from(`${options.username ?? ""}:${options.password ?? ""}`).toString(
        "base64",
      );
      this.authHeader = `Basic ${encoded}`;
    } else {
      this.authHeader = null;
    }
  }

  private headers(extra?: Record<string, string>): Record<string, string> {
    const h: Record<string, string> = { ...extra };
    if (this.authHeader) {
      h.Authorization = this.authHeader;
    }
    return h;
  }

  private objectUrl(key: string): string {
    const cleanKey = key
      .replace(/^\/+/, "")
      .split("/")
      .filter(Boolean)
      .map((seg) => encodeURIComponent(seg))
      .join("/");
    return cleanKey ? `${this.baseUrl}/${cleanKey}` : this.baseUrl;
  }

  private async ensureParentDirs(key: string): Promise<void> {
    const segments = key.replace(/^\/+/, "").split("/").filter(Boolean);
    // Ensure base directory first, then intermediate parent directories of key
    const dirUrls: string[] = [this.baseUrl];
    let acc = this.baseUrl;
    for (let i = 0; i < segments.length - 1; i += 1) {
      acc = `${acc}/${encodeURIComponent(segments[i]!)}`;
      dirUrls.push(acc);
    }

    for (const dirUrl of dirUrls) {
      if (this.createdDirs.has(dirUrl)) {
        continue;
      }
      const res = await this.fetchImpl(dirUrl, {
        method: "MKCOL",
        headers: this.headers(),
      });
      // 201 Created, 200/204 OK, 405 Method Not Allowed (already exists), 301/302 (dir exists)
      if (
        res.status === 201 ||
        res.status === 200 ||
        res.status === 204 ||
        res.status === 405 ||
        res.status === 301 ||
        res.status === 302
      ) {
        this.createdDirs.add(dirUrl);
        continue;
      }
      if (res.status === 401 || res.status === 403) {
        throw new Error(`WebDAV authentication failed on MKCOL ${dirUrl} (HTTP ${res.status}).`);
      }
      // If baseUrl itself had missing parent (409), let higher-level call report or try next
      if (res.status !== 409) {
        const body = await res.text().catch(() => "");
        throw new Error(
          `WebDAV MKCOL ${dirUrl} failed (HTTP ${res.status}): ${body.slice(0, 200)}`,
        );
      }
    }
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    try {
      const res = await this.fetchImpl(this.baseUrl, {
        method: "PROPFIND",
        headers: this.headers({ Depth: "0" }),
      });

      if (res.status === 401 || res.status === 403) {
        return {
          ok: false,
          message: `WebDAV authentication failed at ${this.baseUrl} (HTTP ${res.status}). Check username/password or token.`,
        };
      }

      if (res.status === 207 || (res.status >= 200 && res.status < 300)) {
        return { ok: true, message: `WebDAV endpoint reachable (${this.baseUrl}).` };
      }

      if (res.status === 404) {
        // Folder doesn't exist yet; try MKCOL to verify write permission
        const mk = await this.fetchImpl(this.baseUrl, {
          method: "MKCOL",
          headers: this.headers(),
        });
        if (mk.status === 201 || mk.status === 405 || (mk.status >= 200 && mk.status < 300)) {
          this.createdDirs.add(this.baseUrl);
          return {
            ok: true,
            message: `WebDAV endpoint reachable and directory initialized (${this.baseUrl}).`,
          };
        }
        return {
          ok: false,
          message: `WebDAV directory "${this.baseUrl}" does not exist and MKCOL returned HTTP ${mk.status}.`,
        };
      }

      // Fallback OPTIONS check for servers disallowing PROPFIND on root
      const opt = await this.fetchImpl(this.baseUrl, {
        method: "OPTIONS",
        headers: this.headers(),
      });
      if (opt.ok) {
        return { ok: true, message: `WebDAV endpoint reachable (${this.baseUrl}).` };
      }

      return {
        ok: false,
        message: `WebDAV endpoint ${this.baseUrl} returned HTTP ${res.status}.`,
      };
    } catch (err: unknown) {
      return {
        ok: false,
        message: `WebDAV connection error for ${this.baseUrl}: ${err instanceof Error ? err.message : String(err)}`,
      };
    }
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const res = await this.fetchImpl(this.objectUrl(key), {
      method: "GET",
      headers: this.headers(),
    });

    if (res.status === 404) {
      return null;
    }
    if (!res.ok) {
      const body = await res.text().catch(() => "");
      throw new Error(`WebDAV GET ${key} failed (HTTP ${res.status}): ${body.slice(0, 200)}`);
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
    const url = this.objectUrl(key);
    const reqHeaders = this.headers({
      "Content-Type": options?.contentType ?? "application/octet-stream",
      ...(options?.ifMatch ? { "If-Match": options.ifMatch } : {}),
      ...(options?.ifNoneMatch ? { "If-None-Match": options.ifNoneMatch } : {}),
    });

    const sendPut = () =>
      this.fetchImpl(url, {
        method: "PUT",
        headers: reqHeaders,
        body: bytes,
      });

    let res = await sendPut();
    if (res.status === 409 || res.status === 404) {
      // Create missing parent directories via MKCOL and retry PUT
      await this.ensureParentDirs(key);
      res = await sendPut();
    }

    if (res.status === 412) {
      throw new PreconditionFailedError(`WebDAV precondition failed (HTTP 412) for "${key}".`);
    }

    if (!res.ok) {
      const body = await res.text().catch(() => "");
      throw new Error(`WebDAV PUT ${key} failed (HTTP ${res.status}): ${body.slice(0, 200)}`);
    }

    return { etag: res.headers.get("etag") ?? undefined };
  }

  async exists(key: string): Promise<boolean> {
    const res = await this.fetchImpl(this.objectUrl(key), {
      method: "HEAD",
      headers: this.headers(),
    });
    if (res.status === 404) {
      return false;
    }
    if (res.ok) {
      return true;
    }
    if (res.status === 405) {
      // Some minimalist WebDAV servers reject HEAD; fall back to GET
      const getRes = await this.read(key);
      return getRes !== null;
    }
    throw new Error(`WebDAV HEAD ${key} failed (HTTP ${res.status}).`);
  }

  async delete(key: string): Promise<void> {
    const res = await this.fetchImpl(this.objectUrl(key), {
      method: "DELETE",
      headers: this.headers(),
    });
    if (res.status === 404 || res.ok) {
      return;
    }
    throw new Error(`WebDAV DELETE ${key} failed (HTTP ${res.status}).`);
  }
}

export interface WebdavTransportOptions extends ObjectBundleTransportOptions {
  fetchImpl?: typeof fetch;
}

export class WebdavStorageTransport extends ObjectBundleTransport {
  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    credential?: WebdavCredential | null,
    options?: WebdavTransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "webdav") {
      throw new Error(`Expected webdav:// or webdavs:// URL, got "${url}".`);
    }

    const username = credential?.username ?? parsed.username ?? process.env.HUMA_WEBDAV_USER;
    const password = credential?.password ?? parsed.password ?? process.env.HUMA_WEBDAV_PASS;
    const bearerToken = credential?.bearerToken ?? process.env.HUMA_WEBDAV_TOKEN;

    const store = new WebdavObjectStore({
      baseUrl: parsed.httpBaseUrl,
      username,
      password,
      bearerToken,
      fetchImpl: options?.fetchImpl,
    });

    super(repo, remoteName, parsed.sanitizedUrl, store, {
      ...options,
      encryptionPassphrase:
        options?.encryptionPassphrase ?? options?.passphrase ?? credential?.encryptionPassphrase,
    });
  }
}
