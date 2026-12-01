import type { RemoteKind } from "@huma/core";

export type ParsedRemoteUrl =
  | {
      kind: "huma";
      rawUrl: string;
      sanitizedUrl: string;
      httpBaseUrl: string;
    }
  | {
      kind: "cf-r2";
      rawUrl: string;
      sanitizedUrl: string;
      bucket: string;
      prefix: string;
    }
  | {
      kind: "rclone";
      rawUrl: string;
      sanitizedUrl: string;
      remoteName: string;
      remotePath: string;
    }
  | {
      kind: "webdav";
      rawUrl: string;
      sanitizedUrl: string;
      httpBaseUrl: string;
      username?: string;
      password?: string;
    }
  | {
      kind: "s3";
      provider: "s3" | "r2";
      rawUrl: string;
      sanitizedUrl: string;
      bucket: string;
      prefix: string;
      endpoint?: string;
      region?: string;
      accountId?: string;
    }
  | {
      kind: "git-ssh";
      rawUrl: string;
      sanitizedUrl: string;
    }
  | {
      kind: "git-https";
      rawUrl: string;
      sanitizedUrl: string;
    }
  | {
      kind: "git-local";
      rawUrl: string;
      sanitizedUrl: string;
      localPath: string;
    };

export function toHumaRemoteUrl(input: string): { remoteUrl: string; httpBaseUrl: string } {
  const trimmed = input.trim();
  if (!trimmed) {
    throw new Error("Huma Host URL cannot be empty.");
  }

  let scheme: "https" | "http";
  let rest: string;
  if (trimmed.startsWith("huma://")) {
    scheme = "https";
    rest = trimmed.slice("huma://".length);
  } else if (trimmed.startsWith("huma+http://")) {
    scheme = "http";
    rest = trimmed.slice("huma+http://".length);
  } else if (trimmed.startsWith("https://")) {
    scheme = "https";
    rest = trimmed.slice("https://".length);
  } else if (trimmed.startsWith("http://")) {
    scheme = "http";
    rest = trimmed.slice("http://".length);
  } else {
    // Allow shorthand like "my-huma.workers.dev" or "127.0.0.1:8787"
    const looksLocal =
      trimmed.startsWith("localhost") ||
      trimmed.startsWith("127.0.0.1") ||
      trimmed.startsWith("[::1]");
    scheme = looksLocal ? "http" : "https";
    rest = trimmed;
  }

  if (!rest || rest.startsWith("/")) {
    throw new Error(`Invalid Huma Host URL "${input}": missing hostname.`);
  }

  let parsed: URL;
  try {
    parsed = new URL(`${scheme}://${rest}`);
  } catch {
    throw new Error(`Invalid Huma Host URL "${input}".`);
  }
  if (!parsed.hostname) {
    throw new Error(`Invalid Huma Host URL "${input}": missing hostname.`);
  }

  const cleanPath = parsed.pathname.replace(/\/+$/, "");
  const hostPort = `${parsed.hostname}${parsed.port ? `:${parsed.port}` : ""}`;
  const httpBaseUrl = `${scheme}://${hostPort}${cleanPath}`;
  const remoteUrl = `${scheme === "https" ? "huma" : "huma+http"}://${hostPort}${cleanPath}`;
  return { remoteUrl, httpBaseUrl };
}

export function parseRemoteUrl(rawUrl: string): ParsedRemoteUrl {
  const trimmed = rawUrl.trim();
  if (trimmed.length === 0) {
    throw new Error("Remote URL cannot be empty.");
  }

  // huma:// or huma+http:// (Huma Host Server / Cloudflare Workers)
  if (trimmed.startsWith("huma://") || trimmed.startsWith("huma+http://")) {
    const { remoteUrl, httpBaseUrl } = toHumaRemoteUrl(trimmed);
    return {
      kind: "huma",
      rawUrl: trimmed,
      sanitizedUrl: remoteUrl,
      httpBaseUrl,
    };
  }

  // cf-r2://<bucket>[/<prefix>] (Zero-server Cloudflare R2 via browser OAuth / Wrangler)
  if (trimmed.startsWith("cf-r2://")) {
    const afterScheme = trimmed.slice("cf-r2://".length);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}": missing bucket name.`);
    }
    let parsed: URL;
    try {
      parsed = new URL(`https://${afterScheme}`);
    } catch {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}".`);
    }
    const bucket = parsed.hostname.trim();
    if (!bucket) {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}": missing bucket name.`);
    }
    const prefix = parsed.pathname.replace(/^\/+|\/+$/g, "");
    const sanitizedUrl = prefix ? `cf-r2://${bucket}/${prefix}` : `cf-r2://${bucket}`;
    return {
      kind: "cf-r2",
      rawUrl: trimmed,
      sanitizedUrl,
      bucket,
      prefix,
    };
  }

  // rclone://<remote>[/<path>]
  if (trimmed.startsWith("rclone://")) {
    const rest = trimmed.slice("rclone://".length).replace(/^\/+/, "");
    const slashIdx = rest.indexOf("/");
    const remoteName = (slashIdx === -1 ? rest : rest.slice(0, slashIdx)).replace(/:$/, "");
    const remotePath = slashIdx === -1 ? "" : rest.slice(slashIdx + 1).replace(/^\/+|\/+$/g, "");
    if (!remoteName) {
      throw new Error(`Invalid rclone remote URL "${rawUrl}": missing remote name.`);
    }
    return {
      kind: "rclone",
      rawUrl: trimmed,
      sanitizedUrl: trimmed,
      remoteName,
      remotePath,
    };
  }

  // webdav:// or webdavs://
  if (trimmed.startsWith("webdav://") || trimmed.startsWith("webdavs://")) {
    const isTls = trimmed.startsWith("webdavs://");
    const afterScheme = trimmed.slice(isTls ? "webdavs://".length : "webdav://".length);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid WebDAV URL "${rawUrl}": missing hostname.`);
    }
    const httpEquivalent = `${isTls ? "https://" : "http://"}${afterScheme}`;
    let parsed: URL;
    try {
      parsed = new URL(httpEquivalent);
    } catch {
      throw new Error(`Invalid WebDAV URL "${rawUrl}".`);
    }
    if (!parsed.hostname) {
      throw new Error(`Invalid WebDAV URL "${rawUrl}": missing hostname.`);
    }

    const username = parsed.username ? decodeURIComponent(parsed.username) : undefined;
    const password = parsed.password ? decodeURIComponent(parsed.password) : undefined;

    const cleanPath = parsed.pathname.replace(/\/+$/, "");
    const portPart = parsed.port ? `:${parsed.port}` : "";
    const hostPart = `${parsed.hostname}${portPart}`;
    const httpBaseUrl = `${isTls ? "https" : "http"}://${hostPart}${cleanPath}`;
    const sanitizedUrl = `${isTls ? "webdavs" : "webdav"}://${hostPart}${cleanPath}`;

    return {
      kind: "webdav",
      rawUrl: trimmed,
      sanitizedUrl,
      httpBaseUrl,
      username,
      password,
    };
  }

  // s3://<bucket>[/<prefix>] or r2://<bucket>[/<prefix>]
  if (trimmed.startsWith("s3://") || trimmed.startsWith("r2://")) {
    const provider: "s3" | "r2" = trimmed.startsWith("r2://") ? "r2" : "s3";
    const afterScheme = trimmed.slice(5);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid ${provider} URL "${rawUrl}": missing bucket name.`);
    }
    const httpEquivalent = `https://${afterScheme}`;
    let parsed: URL;
    try {
      parsed = new URL(httpEquivalent);
    } catch {
      throw new Error(`Invalid ${provider} URL "${rawUrl}".`);
    }
    const bucket = parsed.hostname.trim();
    if (!bucket) {
      throw new Error(`Invalid ${provider} URL "${rawUrl}": missing bucket name.`);
    }
    const prefix = parsed.pathname.replace(/^\/+|\/+$/g, "");
    const endpoint = parsed.searchParams.get("endpoint") ?? undefined;
    const region = parsed.searchParams.get("region") ?? undefined;
    const accountId = parsed.searchParams.get("accountId") ?? undefined;
    const sanitizedUrl = prefix ? `${provider}://${bucket}/${prefix}` : `${provider}://${bucket}`;

    return {
      kind: "s3",
      provider,
      rawUrl: trimmed,
      sanitizedUrl,
      bucket,
      prefix,
      endpoint,
      region,
      accountId,
    };
  }

  if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
    return { kind: "git-https", rawUrl: trimmed, sanitizedUrl: trimmed };
  }

  if (trimmed.startsWith("ssh://") || /^[^@/\s]+@[^:\s]+:.+$/.test(trimmed)) {
    return { kind: "git-ssh", rawUrl: trimmed, sanitizedUrl: trimmed };
  }

  if (trimmed.startsWith("file://")) {
    return {
      kind: "git-local",
      rawUrl: trimmed,
      sanitizedUrl: trimmed,
      localPath: trimmed.slice("file://".length),
    };
  }

  return {
    kind: "git-local",
    rawUrl: trimmed,
    sanitizedUrl: trimmed,
    localPath: trimmed,
  };
}

export class OptimisticLockConflictError extends Error {
  readonly expectedGeneration: number;
  readonly actualGeneration: number;

  constructor(message: string, expectedGeneration: number, actualGeneration: number) {
    super(message);
    this.name = "OptimisticLockConflictError";
    this.expectedGeneration = expectedGeneration;
    this.actualGeneration = actualGeneration;
  }
}

export class PreconditionFailedError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PreconditionFailedError";
  }
}

export interface ObjectReadResult {
  bytes: Uint8Array;
  etag?: string;
}

export interface ObjectWriteOptions {
  ifMatch?: string;
  ifNoneMatch?: string;
  contentType?: string;
}

export interface RemoteObjectStore {
  readonly transportKind: Exclude<RemoteKind, "git">;
  readonly supportsConditionalWrite?: boolean;
  verify(): Promise<{ ok: boolean; message?: string }>;
  read(key: string): Promise<ObjectReadResult | null>;
  write(key: string, bytes: Uint8Array, options?: ObjectWriteOptions): Promise<{ etag?: string }>;
  exists(key: string): Promise<boolean>;
  delete(key: string): Promise<void>;
}

export interface StorageSyncOptions {
  branch?: string;
  force?: boolean;
  autoForkOnDiverge?: boolean;
}

export interface StorageSyncResult {
  remoteName: string;
  transportKind: RemoteKind;
  branch: string;
  updated: boolean;
  localCommit: string | null;
  remoteCommit: string | null;
  diverged: boolean;
  deviceBranchCreated?: string;
  blobsUploaded?: number;
  blobsDownloaded?: number;
  manifestGeneration?: number;
  message?: string;
}

export interface StorageTransport {
  readonly kind: RemoteKind;
  readonly remoteName: string;
  readonly url: string;
  verify(): Promise<{ ok: boolean; message?: string }>;
  lsRemote(): Promise<Record<string, string>>;
  push(options?: StorageSyncOptions): Promise<StorageSyncResult>;
  pull(options?: StorageSyncOptions): Promise<StorageSyncResult>;
}

export interface BlobStore {
  put(sha256: string, content: Uint8Array): Promise<void>;
  get(sha256: string): Promise<Uint8Array | null>;
  has(sha256: string): Promise<boolean>;
  delete(sha256: string): Promise<void>;
}
