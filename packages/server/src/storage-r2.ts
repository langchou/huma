import {
  type HostObjectMeta,
  type HostObjectResult,
  HostPreconditionError,
  type HostPutOptions,
  type HostStorageBackend,
  normalizeEtag,
  sanitizeStorageKey,
} from "./storage.ts";

/**
 * Minimal structural type for Cloudflare Workers R2Bucket binding so this module
 * typechecks cleanly in both Bun workspace and Cloudflare Wrangler environments.
 */
export interface CloudflareR2Object {
  readonly key: string;
  readonly size: number;
  readonly etag: string;
  readonly httpEtag: string;
  readonly httpMetadata?: { contentType?: string };
}

export interface CloudflareR2ObjectBody extends CloudflareR2Object {
  readonly body: ReadableStream<Uint8Array>;
}

export interface CloudflareR2Bucket {
  get(key: string): Promise<CloudflareR2ObjectBody | null>;
  head(key: string): Promise<CloudflareR2Object | null>;
  put(
    key: string,
    value: ReadableStream<Uint8Array> | ArrayBuffer | ArrayBufferView | string | null,
    options?: {
      httpMetadata?: { contentType?: string };
      onlyIf?: {
        etagMatches?: string;
        etagDoesNotMatch?: string;
      };
    },
  ): Promise<CloudflareR2Object | null>;
  delete(key: string): Promise<void>;
}

/**
 * Cloudflare R2 HostStorageBackend with native atomic `onlyIf` ETag CAS
 * and zero-buffering streaming for large Git bundles and artifact blobs.
 */
export class R2HostStorage implements HostStorageBackend {
  readonly kind = "r2" as const;
  private readonly bucket: CloudflareR2Bucket;

  constructor(bucket: CloudflareR2Bucket) {
    this.bucket = bucket;
  }

  async get(key: string): Promise<HostObjectResult | null> {
    const safe = sanitizeStorageKey(key);
    const obj = await this.bucket.get(safe);
    if (!obj) return null;
    return {
      body: obj.body,
      size: obj.size,
      etag: obj.httpEtag || `"${obj.etag}"`,
      contentType: obj.httpMetadata?.contentType,
    };
  }

  async head(key: string): Promise<HostObjectMeta | null> {
    const safe = sanitizeStorageKey(key);
    const obj = await this.bucket.head(safe);
    if (!obj) return null;
    return {
      size: obj.size,
      etag: obj.httpEtag || `"${obj.etag}"`,
      contentType: obj.httpMetadata?.contentType,
    };
  }

  async put(
    key: string,
    body: ReadableStream<Uint8Array> | Uint8Array | ArrayBuffer,
    options?: HostPutOptions,
  ): Promise<{ etag: string; size: number }> {
    const safe = sanitizeStorageKey(key);

    const onlyIf: { etagMatches?: string; etagDoesNotMatch?: string } = {};
    if (options?.ifMatch) {
      const cleaned = normalizeEtag(options.ifMatch);
      if (cleaned) {
        onlyIf.etagMatches = cleaned.replace(/^"|"$/g, "");
      }
    }
    if (options?.ifNoneMatch === "*") {
      onlyIf.etagDoesNotMatch = "*";
    }

    const result = await this.bucket.put(safe, body, {
      httpMetadata: options?.contentType ? { contentType: options.contentType } : undefined,
      ...(Object.keys(onlyIf).length > 0 ? { onlyIf } : {}),
    });

    // R2 returns null when conditional `onlyIf` precondition fails
    if (!result) {
      throw new HostPreconditionError(`R2 precondition failed for "${safe}".`);
    }

    return {
      etag: result.httpEtag || `"${result.etag}"`,
      size: result.size,
    };
  }

  async delete(key: string): Promise<void> {
    const safe = sanitizeStorageKey(key);
    await this.bucket.delete(safe);
  }
}
