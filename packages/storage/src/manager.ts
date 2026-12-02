import {
  deleteRemoteCredential,
  getRemoteCredential,
  HumaConfigSchema,
  type HumaRepository,
  type RemoteConfigEntry,
  type RemoteKind,
  setRemoteCredential,
} from "@huma/core";
import { CfR2StorageTransport, type CfR2TransportOptions } from "./cf-r2-store.ts";
import {
  deleteRemoteEncryptionPassphrase,
  getRemoteEncryptionPassphrase,
  setRemoteEncryptionPassphrase,
} from "./crypto-codec.ts";
import { GitStorageTransport } from "./git-transport.ts";
import type { ObjectBundleTransportOptions } from "./object-bundle-transport.ts";
import { RcloneStorageTransport, type RcloneTransportOptions } from "./rclone-transport.ts";
import { S3StorageTransport } from "./s3-store.ts";
import {
  type ParsedRemoteUrl,
  parseRemoteUrl,
  type StorageSyncOptions,
  type StorageSyncResult,
  type StorageTransport,
} from "./types.ts";
import { WebdavStorageTransport } from "./webdav-store.ts";

export interface ConfiguredRemote {
  name: string;
  url: string;
  kind: RemoteKind;
  endpoint?: string;
  region?: string;
  accountId?: string;
  hasStoredCredentials: boolean;
  hasEncryptionPassphrase?: boolean;
  isDefault: boolean;
  updatedAt: string;
}

export interface RemoteConfigureOptions {
  // WebDAV auth
  username?: string;
  password?: string;
  bearerToken?: string;
  // S3 / R2 / MinIO auth & routing
  accessKeyId?: string;
  secretAccessKey?: string;
  sessionToken?: string;
  endpoint?: string;
  region?: string;
  accountId?: string;
  // End-to-end client-side encryption (supported on any remote kind)
  passphrase?: string;
  encryptionPassphrase?: string;
}

export interface BidirectionalSyncResult {
  remoteName: string;
  transportKind: RemoteKind;
  branch: string;
  pull: StorageSyncResult;
  push: StorageSyncResult;
  diverged: boolean;
  deviceBranchCreated?: string;
  merged?: boolean;
  mergedRefs?: string[];
  conflictsAutoResolved?: number;
}

function validateRemoteName(name: string): string {
  const trimmed = name.trim();
  if (!/^[a-zA-Z0-9._-]+$/.test(trimmed)) {
    throw new Error(`Invalid remote name "${name}". Use alphanumeric, '.', '_', or '-'.`);
  }
  return trimmed;
}

function mapParsedKind(parsed: ParsedRemoteUrl): RemoteKind {
  if (parsed.kind === "cf-r2") return "cf-r2";
  if (parsed.kind === "rclone") return "rclone";
  if (parsed.kind === "webdav") return "webdav";
  if (parsed.kind === "s3") return "s3";
  return "git";
}

function persistCredentialsIfProvided(
  repo: HumaRepository,
  name: string,
  parsed: ParsedRemoteUrl,
  options?: RemoteConfigureOptions,
): boolean {
  let saved = false;
  const encPassphrase = (options?.encryptionPassphrase ?? options?.passphrase)?.trim();

  if (parsed.kind === "webdav") {
    const username = options?.username ?? parsed.username;
    const password = options?.password ?? parsed.password;
    const bearerToken = options?.bearerToken;
    if (username !== undefined || password !== undefined || bearerToken !== undefined) {
      setRemoteCredential(repo.paths, name, {
        kind: "webdav",
        username,
        password,
        bearerToken,
      });
      saved = true;
    }
  } else if (parsed.kind === "s3") {
    const accessKeyId = options?.accessKeyId;
    const secretAccessKey = options?.secretAccessKey;
    if (accessKeyId && secretAccessKey) {
      setRemoteCredential(repo.paths, name, {
        kind: "s3",
        accessKeyId,
        secretAccessKey,
        sessionToken: options?.sessionToken,
        endpoint: options?.endpoint ?? parsed.endpoint,
        region: options?.region ?? parsed.region,
        accountId: options?.accountId ?? parsed.accountId,
      });
      saved = true;
    }
  }

  if (encPassphrase) {
    setRemoteEncryptionPassphrase(repo.paths, name, encPassphrase);
    saved = true;
  }

  return saved;
}

export async function addRemote(
  repo: HumaRepository,
  rawName: string,
  rawUrl: string,
  options?: RemoteConfigureOptions,
): Promise<ConfiguredRemote> {
  repo.ensureInitialized();
  const name = validateRemoteName(rawName);
  const parsed = parseRemoteUrl(rawUrl);
  const config = repo.loadConfig();

  if (config.remotes[name]) {
    throw new Error(
      `Remote "${name}" already exists (${config.remotes[name]!.url}). Use "huma remote set-url ${name} <url>" to switch backends.`,
    );
  }

  const kind = mapParsedKind(parsed);
  const now = new Date().toISOString();

  if (kind === "git") {
    const existingGit = (await repo.git.listRemotes()).find((r) => r.name === name);
    if (existingGit) {
      await repo.git.setRemoteUrl(name, parsed.sanitizedUrl);
    } else {
      await repo.git.addRemote(name, parsed.sanitizedUrl);
    }
  }

  const savedCreds = persistCredentialsIfProvided(repo, name, parsed, options);
  const hasEnc = getRemoteEncryptionPassphrase(repo.paths, name) !== null;

  const entry: RemoteConfigEntry = {
    url: parsed.sanitizedUrl,
    kind,
    ...(parsed.kind === "s3"
      ? {
          endpoint: options?.endpoint ?? parsed.endpoint,
          region: options?.region ?? parsed.region,
          accountId: options?.accountId ?? parsed.accountId,
        }
      : {}),
    updatedAt: now,
  };

  const nextDefault = config.defaultRemote ?? name;
  const updated = HumaConfigSchema.parse({
    ...config,
    defaultRemote: nextDefault,
    remotes: {
      ...config.remotes,
      [name]: entry,
    },
    updatedAt: now,
  });
  repo.saveConfig(updated);

  return {
    name,
    url: entry.url,
    kind: entry.kind,
    endpoint: entry.endpoint,
    region: entry.region,
    accountId: entry.accountId,
    hasStoredCredentials:
      savedCreds || hasEnc || getRemoteCredential(repo.paths, name) !== null,
    hasEncryptionPassphrase: hasEnc,
    isDefault: nextDefault === name,
    updatedAt: now,
  };
}

export async function setRemoteUrl(
  repo: HumaRepository,
  rawName: string,
  rawUrl: string,
  options?: RemoteConfigureOptions,
): Promise<ConfiguredRemote> {
  repo.ensureInitialized();
  const name = validateRemoteName(rawName);
  const parsed = parseRemoteUrl(rawUrl);
  const config = repo.loadConfig();

  if (!config.remotes[name]) {
    return addRemote(repo, name, rawUrl, options);
  }

  const prevKind = config.remotes[name]!.kind;
  const kind = mapParsedKind(parsed);
  const now = new Date().toISOString();
  const existingGit = (await repo.git.listRemotes()).find((r) => r.name === name);

  if (kind === "git") {
    if (existingGit) {
      await repo.git.setRemoteUrl(name, parsed.sanitizedUrl);
    } else {
      await repo.git.addRemote(name, parsed.sanitizedUrl);
    }
  } else if (existingGit) {
    await repo.git.removeRemote(name);
  }

  // Clear old mismatched credentials when switching transport kinds
  if (prevKind !== kind) {
    deleteRemoteCredential(repo.paths, name);
    deleteRemoteEncryptionPassphrase(repo.paths, name);
  }
  const savedCreds = persistCredentialsIfProvided(repo, name, parsed, options);
  const hasEnc = getRemoteEncryptionPassphrase(repo.paths, name) !== null;

  const entry: RemoteConfigEntry = {
    url: parsed.sanitizedUrl,
    kind,
    ...(parsed.kind === "s3"
      ? {
          endpoint: options?.endpoint ?? parsed.endpoint,
          region: options?.region ?? parsed.region,
          accountId: options?.accountId ?? parsed.accountId,
        }
      : {}),
    updatedAt: now,
  };

  const updated = HumaConfigSchema.parse({
    ...config,
    remotes: {
      ...config.remotes,
      [name]: entry,
    },
    updatedAt: now,
  });
  repo.saveConfig(updated);

  return {
    name,
    url: entry.url,
    kind: entry.kind,
    endpoint: entry.endpoint,
    region: entry.region,
    accountId: entry.accountId,
    hasStoredCredentials:
      savedCreds || hasEnc || getRemoteCredential(repo.paths, name) !== null,
    hasEncryptionPassphrase: hasEnc,
    isDefault: updated.defaultRemote === name,
    updatedAt: now,
  };
}

export async function removeRemote(repo: HumaRepository, rawName: string): Promise<void> {
  repo.ensureInitialized();
  const name = validateRemoteName(rawName);
  const config = repo.loadConfig();

  if (!config.remotes[name]) {
    throw new Error(`Remote "${name}" is not configured.`);
  }

  const existingGit = (await repo.git.listRemotes()).find((r) => r.name === name);
  if (existingGit) {
    await repo.git.removeRemote(name);
  }
  deleteRemoteCredential(repo.paths, name);
  deleteRemoteEncryptionPassphrase(repo.paths, name);

  const nextRemotes = { ...config.remotes };
  delete nextRemotes[name];
  const remainingNames = Object.keys(nextRemotes).sort();
  const nextDefault =
    config.defaultRemote === name ? (remainingNames[0] ?? null) : config.defaultRemote;

  const updated = HumaConfigSchema.parse({
    ...config,
    defaultRemote: nextDefault,
    remotes: nextRemotes,
    updatedAt: new Date().toISOString(),
  });
  repo.saveConfig(updated);
}

export function listConfiguredRemotes(repo: HumaRepository): ConfiguredRemote[] {
  repo.ensureInitialized();
  const config = repo.loadConfig();
  return Object.entries(config.remotes)
    .map(([name, entry]) => {
      const hasEnc = getRemoteEncryptionPassphrase(repo.paths, name) !== null;
      return {
        name,
        url: entry.url,
        kind: entry.kind,
        endpoint: entry.endpoint,
        region: entry.region,
        accountId: entry.accountId,
        hasStoredCredentials: hasEnc || getRemoteCredential(repo.paths, name) !== null,
        hasEncryptionPassphrase: hasEnc,
        isDefault: config.defaultRemote === name,
        updatedAt: entry.updatedAt,
      };
    })
    .sort((a, b) => a.name.localeCompare(b.name));
}

export function resolveRemoteName(repo: HumaRepository, explicitName?: string): string {
  repo.ensureInitialized();
  const config = repo.loadConfig();
  if (explicitName) {
    if (!config.remotes[explicitName]) {
      throw new Error(
        `Remote "${explicitName}" not found. Configure one with "huma remote add ${explicitName} <url>".`,
      );
    }
    return explicitName;
  }
  if (config.defaultRemote && config.remotes[config.defaultRemote]) {
    return config.defaultRemote;
  }
  if (config.remotes.origin) {
    return "origin";
  }
  const names = Object.keys(config.remotes).sort();
  if (names[0]) {
    return names[0];
  }
  throw new Error(
    `No storage remote configured. Run "huma mount cloudflare" or "huma remote add origin <url>" (supports cf-r2://, webdavs://, s3://, r2://, git@..., or rclone://).`,
  );
}

export function createStorageTransport(
  repo: HumaRepository,
  explicitRemoteName?: string,
  rcloneOptions?: RcloneTransportOptions,
  cfR2Options?: CfR2TransportOptions,
  transportOptions?: ObjectBundleTransportOptions,
): StorageTransport {
  const remoteName = resolveRemoteName(repo, explicitRemoteName);
  const config = repo.loadConfig();
  const entry = config.remotes[remoteName]!;
  const cred = getRemoteCredential(repo.paths, remoteName);

  if (entry.kind === "cf-r2") {
    return new CfR2StorageTransport(repo, remoteName, entry.url, {
      ...transportOptions,
      ...cfR2Options,
    });
  }

  if (entry.kind === "webdav") {
    return new WebdavStorageTransport(
      repo,
      remoteName,
      entry.url,
      cred?.kind === "webdav" ? cred : null,
      transportOptions,
    );
  }

  if (entry.kind === "s3") {
    return new S3StorageTransport(
      repo,
      remoteName,
      entry.url,
      cred?.kind === "s3" ? cred : null,
      {
        endpoint: entry.endpoint,
        region: entry.region,
        accountId: entry.accountId,
      },
      transportOptions,
    );
  }

  if (entry.kind === "rclone") {
    return new RcloneStorageTransport(repo, remoteName, entry.url, {
      ...transportOptions,
      ...rcloneOptions,
    });
  }

  return new GitStorageTransport(repo, remoteName, entry.url);
}

export async function syncWithRemote(
  repo: HumaRepository,
  options?: StorageSyncOptions & {
    remoteName?: string;
    rcloneOptions?: RcloneTransportOptions;
    cfR2Options?: CfR2TransportOptions;
  },
): Promise<BidirectionalSyncResult> {
  const transport = createStorageTransport(
    repo,
    options?.remoteName,
    options?.rcloneOptions,
    options?.cfR2Options,
    {
      passphrase: options?.passphrase,
      encryptionPassphrase: options?.encryptionPassphrase,
      encryptionKey: options?.encryptionKey,
    },
  );

  const pull = await transport.pull({
    branch: options?.branch,
    autoMerge: options?.autoMerge,
    passphrase: options?.passphrase,
    encryptionPassphrase: options?.encryptionPassphrase,
    encryptionKey: options?.encryptionKey,
    concurrency: options?.concurrency,
  });

  const push = await transport.push({
    branch: options?.branch,
    force: options?.force,
    autoForkOnDiverge: options?.autoForkOnDiverge ?? true,
    passphrase: options?.passphrase,
    encryptionPassphrase: options?.encryptionPassphrase,
    encryptionKey: options?.encryptionKey,
    concurrency: options?.concurrency,
  });

  return {
    remoteName: transport.remoteName,
    transportKind: transport.kind,
    branch: push.branch,
    pull,
    push,
    diverged: pull.diverged || push.diverged,
    deviceBranchCreated: push.deviceBranchCreated,
    ...(pull.merged
      ? {
          merged: true,
          mergedRefs: pull.mergedRefs,
          conflictsAutoResolved: pull.conflictsAutoResolved,
        }
      : {}),
  };
}

/**
 * Attempts to on-demand download any missing `.huma-blob.json` payloads referenced at `ref`
 * from configured remotes (default remote first). Used by `huma checkout` so sessions on
 * diverged `device/*` branches or after cache pruning restore seamlessly.
 */
export async function fetchMissingBlobsFromRemotes(
  repo: HumaRepository,
  ref: string,
  options?: StorageSyncOptions & {
    remoteName?: string;
    rcloneOptions?: RcloneTransportOptions;
    cfR2Options?: CfR2TransportOptions;
  },
): Promise<{ downloaded: number; skippedLocal: number; missingRemote: string[] }> {
  const remotes = listConfiguredRemotes(repo);
  if (remotes.length === 0) {
    return { downloaded: 0, skippedLocal: 0, missingRemote: [] };
  }

  const ordered = options?.remoteName
    ? remotes.filter((r) => r.name === options.remoteName)
    : [...remotes].sort((a, b) => Number(b.isDefault) - Number(a.isDefault));

  let totalDownloaded = 0;
  let totalSkipped = 0;
  let lastMissing: string[] = [];

  for (const remote of ordered) {
    try {
      const transport = createStorageTransport(
        repo,
        remote.name,
        options?.rcloneOptions,
        options?.cfR2Options,
        {
          passphrase: options?.passphrase,
          encryptionPassphrase: options?.encryptionPassphrase,
          encryptionKey: options?.encryptionKey,
          concurrency: options?.concurrency,
        },
      );
      if (!transport.fetchBlobsForRef) {
        continue;
      }
      const res = await transport.fetchBlobsForRef(ref, options);
      totalDownloaded += res.downloaded;
      totalSkipped += res.skippedLocal;
      lastMissing = res.missingRemote;
      if (res.missingRemote.length === 0) {
        break;
      }
    } catch {
      // Try next remote if one fails or is temporarily unreachable
    }
  }

  return {
    downloaded: totalDownloaded,
    skippedLocal: totalSkipped,
    missingRemote: lastMissing,
  };
}
