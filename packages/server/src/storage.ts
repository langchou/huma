export class HostPreconditionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "HostPreconditionError";
  }
}

export interface HostObjectMeta {
  size: number;
  etag: string;
  contentType?: string;
}

export interface HostObjectResult {
  body: ReadableStream<Uint8Array> | Uint8Array;
  size: number;
  etag: string;
  contentType?: string;
}

export interface HostPutOptions {
  contentType?: string;
  ifMatch?: string;
  ifNoneMatch?: string;
}

export interface HostStorageBackend {
  readonly kind: "disk" | "r2" | "memory";
  get(key: string): Promise<HostObjectResult | null>;
  head(key: string): Promise<HostObjectMeta | null>;
  put(
    key: string,
    body: ReadableStream<Uint8Array> | Uint8Array | ArrayBuffer,
    options?: HostPutOptions,
  ): Promise<{ etag: string; size: number }>;
  delete(key: string): Promise<void>;
}

export function normalizeEtag(etag: string | null | undefined): string | null {
  if (!etag) return null;
  return etag.trim().replace(/^W\//, "");
}

export function sanitizeStorageKey(rawKey: string): string {
  const cleaned = rawKey.replace(/\\/g, "/").replace(/^\/+/, "");
  if (!cleaned || cleaned.includes("\0")) {
    throw new Error(`Invalid object key: "${rawKey}"`);
  }
  const segments = cleaned.split("/");
  for (const seg of segments) {
    if (!seg || seg === "." || seg === "..") {
      throw new Error(`Invalid object key segment in "${rawKey}"`);
    }
  }
  return segments.join("/");
}

export async function sha256HexWeb(bytes: Uint8Array): Promise<string> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", copy);
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

export async function streamOrBytesToUint8Array(
  body: ReadableStream<Uint8Array> | Uint8Array | ArrayBuffer,
): Promise<Uint8Array> {
  if (body instanceof Uint8Array) {
    return body;
  }
  if (body instanceof ArrayBuffer) {
    return new Uint8Array(body);
  }
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (value) {
      chunks.push(value);
      total += value.byteLength;
    }
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

/**
 * Pure in-memory backend for unit tests (100% Web-standard, zero node:fs).
 */
export class MemoryHostStorage implements HostStorageBackend {
  readonly kind = "memory" as const;
  private readonly store = new Map<
    string,
    { bytes: Uint8Array; etag: string; contentType?: string }
  >();

  async get(key: string): Promise<HostObjectResult | null> {
    const safe = sanitizeStorageKey(key);
    const entry = this.store.get(safe);
    if (!entry) return null;
    return {
      body: entry.bytes,
      size: entry.bytes.byteLength,
      etag: entry.etag,
      contentType: entry.contentType,
    };
  }

  async head(key: string): Promise<HostObjectMeta | null> {
    const safe = sanitizeStorageKey(key);
    const entry = this.store.get(safe);
    if (!entry) return null;
    return {
      size: entry.bytes.byteLength,
      etag: entry.etag,
      contentType: entry.contentType,
    };
  }

  async put(
    key: string,
    body: ReadableStream<Uint8Array> | Uint8Array | ArrayBuffer,
    options?: HostPutOptions,
  ): Promise<{ etag: string; size: number }> {
    const safe = sanitizeStorageKey(key);
    const existing = this.store.get(safe);

    if (options?.ifNoneMatch === "*" && existing) {
      throw new HostPreconditionError(`Object "${safe}" already exists.`);
    }
    if (options?.ifMatch) {
      const want = normalizeEtag(options.ifMatch);
      const have = normalizeEtag(existing?.etag);
      if (!existing || want !== have) {
        throw new HostPreconditionError(`ETag mismatch for "${safe}".`);
      }
    }

    const bytes = await streamOrBytesToUint8Array(body);
    const hash = await sha256HexWeb(bytes);
    const etag = `"${hash.slice(0, 32)}"`;
    this.store.set(safe, {
      bytes,
      etag,
      contentType: options?.contentType,
    });
    return { etag, size: bytes.byteLength };
  }

  async delete(key: string): Promise<void> {
    const safe = sanitizeStorageKey(key);
    this.store.delete(safe);
  }
}
