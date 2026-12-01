import { S3Client } from "bun";
import type { S3Credential, HumaRepository } from "@huma/core";
import {
  ObjectBundleTransport,
  type ObjectBundleTransportOptions,
} from "./object-bundle-transport.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  type RemoteObjectStore,
} from "./types.ts";

export interface S3StoreOptions {
  bucket: string;
  prefix?: string;
  accessKeyId: string;
  secretAccessKey: string;
  sessionToken?: string;
  endpoint?: string;
  region?: string;
}

function isNotFoundError(err: unknown): boolean {
  if (!err || typeof err !== "object") {
    return false;
  }
  const anyErr = err as { code?: string; status?: number; statusCode?: number; message?: string };
  if (anyErr.status === 404 || anyErr.statusCode === 404) {
    return true;
  }
  if (
    anyErr.code === "NoSuchKey" ||
    anyErr.code === "ERR_S3_NOT_FOUND" ||
    anyErr.code === "NotFound"
  ) {
    return true;
  }
  const msg = anyErr.message ?? "";
  return /\b404\b|NoSuchKey|NotFound/i.test(msg);
}

export class S3ObjectStore implements RemoteObjectStore {
  readonly transportKind = "s3" as const;
  readonly supportsConditionalWrite = false;

  readonly bucket: string;
  readonly prefix: string;
  readonly endpoint?: string;
  private readonly client: S3Client;

  constructor(options: S3StoreOptions) {
    this.bucket = options.bucket;
    this.prefix = (options.prefix ?? "").replace(/^\/+|\/+$/g, "");
    this.endpoint = options.endpoint;
    this.client = new S3Client({
      bucket: options.bucket,
      accessKeyId: options.accessKeyId,
      secretAccessKey: options.secretAccessKey,
      sessionToken: options.sessionToken,
      endpoint: options.endpoint,
      region: options.region ?? "auto",
    });
  }

  private fullKey(key: string): string {
    const clean = key.replace(/^\/+/, "");
    return this.prefix ? `${this.prefix}/${clean}` : clean;
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    try {
      await this.client.list({
        prefix: this.prefix ? `${this.prefix}/` : undefined,
        maxKeys: 1,
      });
      const epInfo = this.endpoint ? ` via ${this.endpoint}` : "";
      return {
        ok: true,
        message: `S3 bucket "${this.bucket}"${epInfo} is reachable.`,
      };
    } catch (err: unknown) {
      return {
        ok: false,
        message: `S3 verification failed for bucket "${this.bucket}": ${err instanceof Error ? err.message : String(err)}`,
      };
    }
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const file = this.client.file(this.fullKey(key));
    try {
      const bytes = await file.bytes();
      return { bytes };
    } catch (err: unknown) {
      if (isNotFoundError(err)) {
        return null;
      }
      throw err;
    }
  }

  async write(
    key: string,
    bytes: Uint8Array,
    options?: ObjectWriteOptions,
  ): Promise<{ etag?: string }> {
    const file = this.client.file(this.fullKey(key));
    await file.write(bytes, {
      type: options?.contentType ?? "application/octet-stream",
    });
    return {};
  }

  async exists(key: string): Promise<boolean> {
    const file = this.client.file(this.fullKey(key));
    try {
      return await file.exists();
    } catch (err: unknown) {
      if (isNotFoundError(err)) {
        return false;
      }
      throw err;
    }
  }

  async delete(key: string): Promise<void> {
    const file = this.client.file(this.fullKey(key));
    try {
      await file.delete();
    } catch (err: unknown) {
      if (isNotFoundError(err)) {
        return;
      }
      throw err;
    }
  }
}

export interface S3TransportConfigHints {
  endpoint?: string;
  region?: string;
  accountId?: string;
}

export type S3TransportOptions = ObjectBundleTransportOptions;

export class S3StorageTransport extends ObjectBundleTransport {
  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    credential?: S3Credential | null,
    hints?: S3TransportConfigHints,
    options?: S3TransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "s3") {
      throw new Error(`Expected s3:// or r2:// URL, got "${url}".`);
    }

    const isR2 = parsed.provider === "r2";
    const accountId =
      credential?.accountId ??
      hints?.accountId ??
      parsed.accountId ??
      (isR2 ? process.env.R2_ACCOUNT_ID ?? process.env.CLOUDFLARE_ACCOUNT_ID : undefined);

    const endpoint =
      credential?.endpoint ??
      hints?.endpoint ??
      parsed.endpoint ??
      (isR2 && accountId
        ? `https://${accountId}.r2.cloudflarestorage.com`
        : isR2
          ? process.env.R2_ENDPOINT
          : process.env.AWS_ENDPOINT_URL ?? process.env.S3_ENDPOINT);

    const region =
      credential?.region ??
      hints?.region ??
      parsed.region ??
      (isR2 ? "auto" : process.env.AWS_REGION ?? process.env.S3_REGION ?? "us-east-1");

    const accessKeyId =
      credential?.accessKeyId ??
      (isR2 ? process.env.R2_ACCESS_KEY_ID : undefined) ??
      process.env.AWS_ACCESS_KEY_ID ??
      process.env.S3_ACCESS_KEY_ID;

    const secretAccessKey =
      credential?.secretAccessKey ??
      (isR2 ? process.env.R2_SECRET_ACCESS_KEY : undefined) ??
      process.env.AWS_SECRET_ACCESS_KEY ??
      process.env.S3_SECRET_ACCESS_KEY;

    const sessionToken = credential?.sessionToken ?? process.env.AWS_SESSION_TOKEN;

    if (!accessKeyId || !secretAccessKey) {
      const envHint = isR2
        ? "R2_ACCESS_KEY_ID / R2_SECRET_ACCESS_KEY (and R2_ACCOUNT_ID)"
        : "AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY";
      throw new Error(
        `Missing S3 credentials for remote "${remoteName}". Pass --access-key / --secret-key when adding the remote, or set ${envHint}.`,
      );
    }

    if (isR2 && !endpoint) {
      throw new Error(
        `Cloudflare R2 remote "${remoteName}" requires --account-id <id> or --endpoint <url> (or R2_ACCOUNT_ID env var).`,
      );
    }

    const store = new S3ObjectStore({
      bucket: parsed.bucket,
      prefix: parsed.prefix,
      accessKeyId,
      secretAccessKey,
      sessionToken,
      endpoint,
      region,
    });

    super(repo, remoteName, parsed.sanitizedUrl, store, {
      ...options,
      encryptionPassphrase:
        options?.encryptionPassphrase ?? options?.passphrase ?? credential?.encryptionPassphrase,
    });
  }
}
