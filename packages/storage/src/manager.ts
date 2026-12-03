import {
  deleteRemoteCredential,
  type GdriveCredential,
  getRemoteCredential,
  HumaConfigSchema,
  type HumaRepository,
  type RemoteConfigEntry,
  type RemoteKind,
  type RemoteQuotaOnExceed,
  type RemoteQuotaPolicy,
  type RemoteQuotaPolicyInput,
  RemoteQuotaPolicySchema,
  type RemoteQuotaPreset,
  type RemoteRotatePolicyInput,
  RemoteRotatePolicySchema,
  setRemoteCredential,
} from "@huma/core";
import { CfR2StorageTransport, type CfR2TransportOptions } from "./cf-r2-store.ts";
import {
  deleteRemoteEncryptionPassphrase,
  getRemoteEncryptionPassphrase,
  setRemoteEncryptionPassphrase,
} from "./crypto-codec.ts";
import {
  GoogleDriveStorageTransport,
  type GoogleDriveTransportOptions,
} from "./gdrive-store.ts";
import { GitStorageTransport } from "./git-transport.ts";
import type { ObjectBundleTransportOptions } from "./object-bundle-transport.ts";
import {
  buildUnsupportedQuotaReport,
  buildUnsupportedRotateResult,
  createGdriveFreeQuotaPolicy,
  createR2FreeQuotaPolicy,
  resolveRemoteQuotaPolicy,
} from "./quota.ts";
import { RcloneStorageTransport, type RcloneTransportOptions } from "./rclone-transport.ts";
import { S3StorageTransport } from "./s3-store.ts";
import {
  type MeasureQuotaOptions,
  type ParsedRemoteUrl,
  parseRemoteUrl,
  type RemoteQuotaReport,
  type RemoteRotateOptions,
  type RemoteRotateResult,
  type ResolvedRemoteQuotaPolicy,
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
  quota?: RemoteQuotaPolicy;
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
  // Google Drive OAuth / token auth
  clientId?: string;
  clientSecret?: string;
  refreshToken?: string;
  accessToken?: string;
  accessTokenExpiresAt?: string;
  accountEmail?: string;
  rootFolderId?: string;
  // End-to-end client-side encryption (supported on any remote kind)
  passphrase?: string;
  encryptionPassphrase?: string;
  // Per-remote storage quota & rotation policy
  quota?: RemoteQuotaPolicyInput;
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
  if (parsed.kind === "gdrive") return "gdrive";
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
  } else if (parsed.kind === "gdrive") {
    const clientId = options?.clientId?.trim() || undefined;
    const clientSecret = options?.clientSecret?.trim() || undefined;
    const refreshToken = options?.refreshToken?.trim() || undefined;
    const accessToken = options?.accessToken?.trim() || undefined;
    const accessTokenExpiresAt = options?.accessTokenExpiresAt?.trim() || undefined;
    const accountEmail = options?.accountEmail?.trim() || undefined;
    const rootFolderId = options?.rootFolderId?.trim() || undefined;

    const hasExplicitGdriveFields =
      clientId !== undefined ||
      clientSecret !== undefined ||
      refreshToken !== undefined ||
      accessToken !== undefined ||
      accessTokenExpiresAt !== undefined ||
      accountEmail !== undefined ||
      rootFolderId !== undefined;

    if (hasExplicitGdriveFields) {
      const existing = getRemoteCredential(repo.paths, name);
      const prevGdrive = existing?.kind === "gdrive" ? existing : null;
      const clientIdChanged =
        Boolean(clientId) &&
        Boolean(prevGdrive?.clientId) &&
        clientId !== prevGdrive?.clientId;
      const tokenReplaced =
        accessToken !== undefined || refreshToken !== undefined || clientIdChanged;

      const baseGdrive: Partial<GdriveCredential> = prevGdrive ? { ...prevGdrive } : {};
      if (clientIdChanged) {
        delete baseGdrive.clientSecret;
        delete baseGdrive.refreshToken;
        delete baseGdrive.accessToken;
        delete baseGdrive.accessTokenExpiresAt;
      } else if (refreshToken !== undefined && accessToken === undefined) {
        delete baseGdrive.accessToken;
        delete baseGdrive.accessTokenExpiresAt;
      } else if (tokenReplaced && accessTokenExpiresAt === undefined) {
        delete baseGdrive.accessTokenExpiresAt;
      }

      setRemoteCredential(repo.paths, name, {
        ...baseGdrive,
        kind: "gdrive",
        ...(clientId !== undefined ? { clientId } : {}),
        ...(clientSecret !== undefined ? { clientSecret } : {}),
        ...(refreshToken !== undefined ? { refreshToken } : {}),
        ...(accessToken !== undefined ? { accessToken } : {}),
        ...(accessTokenExpiresAt !== undefined ? { accessTokenExpiresAt } : {}),
        ...(accountEmail !== undefined ? { accountEmail } : {}),
        ...(rootFolderId !== undefined
          ? { rootFolderId }
          : parsed.rootFolderId !== undefined
            ? { rootFolderId: parsed.rootFolderId }
            : {}),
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

  const parsedQuota =
    options?.quota !== undefined ? RemoteQuotaPolicySchema.parse(options.quota) : undefined;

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
    ...(parsedQuota ? { quota: parsedQuota } : {}),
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
    quota: entry.quota,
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

  const preservedQuota =
    options?.quota !== undefined
      ? RemoteQuotaPolicySchema.parse(options.quota)
      : config.remotes[name]?.quota;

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
    ...(preservedQuota ? { quota: preservedQuota } : {}),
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
    quota: entry.quota,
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
        quota: entry.quota,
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
    `No storage remote configured. Run "huma mount cloudflare", "huma remote mount-gdrive", or "huma remote add origin <url>" (supports cf-r2://, gdrive://, webdavs://, s3://, r2://, git@..., or rclone://).`,
  );
}

export function createStorageTransport(
  repo: HumaRepository,
  explicitRemoteName?: string,
  rcloneOptions?: RcloneTransportOptions,
  cfR2Options?: CfR2TransportOptions,
  transportOptions?: ObjectBundleTransportOptions,
  gdriveOptions?: GoogleDriveTransportOptions,
): StorageTransport {
  const remoteName = resolveRemoteName(repo, explicitRemoteName);
  const config = repo.loadConfig();
  const entry = config.remotes[remoteName]!;
  const cred = getRemoteCredential(repo.paths, remoteName);
  const mergedTransportOptions: ObjectBundleTransportOptions = {
    ...(entry.quota ? { quotaPolicy: entry.quota } : {}),
    ...transportOptions,
  };

  if (entry.kind === "cf-r2") {
    return new CfR2StorageTransport(repo, remoteName, entry.url, {
      ...mergedTransportOptions,
      ...cfR2Options,
    });
  }

  if (entry.kind === "gdrive") {
    return new GoogleDriveStorageTransport(
      repo,
      remoteName,
      entry.url,
      cred?.kind === "gdrive" ? cred : null,
      {
        ...mergedTransportOptions,
        ...gdriveOptions,
      },
    );
  }

  if (entry.kind === "webdav") {
    return new WebdavStorageTransport(
      repo,
      remoteName,
      entry.url,
      cred?.kind === "webdav" ? cred : null,
      mergedTransportOptions,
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
      mergedTransportOptions,
    );
  }

  if (entry.kind === "rclone") {
    return new RcloneStorageTransport(repo, remoteName, entry.url, {
      ...mergedTransportOptions,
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
    gdriveOptions?: GoogleDriveTransportOptions;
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
    options?.gdriveOptions,
  );

  const pull = await transport.pull({
    branch: options?.branch,
    autoMerge: options?.autoMerge,
    passphrase: options?.passphrase,
    encryptionPassphrase: options?.encryptionPassphrase,
    encryptionKey: options?.encryptionKey,
    concurrency: options?.concurrency,
    pacingDelayMs: options?.pacingDelayMs,
  });

  const push = await transport.push({
    branch: options?.branch,
    force: options?.force,
    autoForkOnDiverge: options?.autoForkOnDiverge ?? true,
    passphrase: options?.passphrase,
    encryptionPassphrase: options?.encryptionPassphrase,
    encryptionKey: options?.encryptionKey,
    concurrency: options?.concurrency,
    pacingDelayMs: options?.pacingDelayMs,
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
    gdriveOptions?: GoogleDriveTransportOptions;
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
        options?.gdriveOptions,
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

export interface SetRemoteQuotaOptions {
  preset?: RemoteQuotaPreset;
  maxBytes?: number | null;
  warnPercent?: number;
  onExceed?: RemoteQuotaOnExceed;
  rotate?: Partial<RemoteRotatePolicyInput> & { maxAgeDays?: number | null };
}

export interface SetRemoteQuotaResult {
  remoteName: string;
  url: string;
  kind: RemoteKind;
  policy: RemoteQuotaPolicy;
  resolvedPolicy: ResolvedRemoteQuotaPolicy;
  updatedAt: string;
}

export function setRemoteQuota(
  repo: HumaRepository,
  explicitRemoteName: string | undefined,
  update: SetRemoteQuotaOptions,
): SetRemoteQuotaResult {
  repo.ensureInitialized();
  const remoteName = resolveRemoteName(repo, explicitRemoteName);
  const config = repo.loadConfig();
  const entry = config.remotes[remoteName]!;
  const prev = entry.quota;

  const mergeRotate = (
    baseRotate: RemoteRotatePolicyInput | undefined,
    patch: SetRemoteQuotaOptions["rotate"],
  ) => {
    const merged: Record<string, unknown> = { ...(baseRotate ?? {}) };
    if (patch) {
      if (patch.compactBundles !== undefined) merged.compactBundles = patch.compactBundles;
      if (patch.keepRecentBundles !== undefined) merged.keepRecentBundles = patch.keepRecentBundles;
      if (patch.pruneOrphanBlobs !== undefined) merged.pruneOrphanBlobs = patch.pruneOrphanBlobs;
      if (patch.evictOldestBlobs !== undefined) merged.evictOldestBlobs = patch.evictOldestBlobs;
      if (patch.targetPercent !== undefined) merged.targetPercent = patch.targetPercent;
      if (patch.maxAgeDays === null) {
        delete merged.maxAgeDays;
      } else if (patch.maxAgeDays !== undefined) {
        merged.maxAgeDays = patch.maxAgeDays;
      }
    }
    return RemoteRotatePolicySchema.parse(merged);
  };

  let nextPolicyInput: RemoteQuotaPolicyInput;

  if (update.preset === "r2-free") {
    const r2Default = createR2FreeQuotaPolicy();
    const rotate = mergeRotate(r2Default.rotate, update.rotate);
    nextPolicyInput = {
      ...r2Default,
      ...(update.maxBytes !== undefined && update.maxBytes !== null
        ? { maxBytes: update.maxBytes }
        : {}),
      ...(update.warnPercent !== undefined ? { warnPercent: update.warnPercent } : {}),
      ...(update.onExceed !== undefined ? { onExceed: update.onExceed } : {}),
      preset: "r2-free",
      rotate,
    };
  } else if (update.preset === "gdrive-free") {
    const gdriveDefault = createGdriveFreeQuotaPolicy();
    const rotate = mergeRotate(gdriveDefault.rotate, update.rotate);
    nextPolicyInput = {
      ...gdriveDefault,
      ...(update.maxBytes !== undefined && update.maxBytes !== null
        ? { maxBytes: update.maxBytes }
        : {}),
      ...(update.warnPercent !== undefined ? { warnPercent: update.warnPercent } : {}),
      ...(update.onExceed !== undefined ? { onExceed: update.onExceed } : {}),
      preset: "gdrive-free",
      rotate,
    };
  } else if (update.preset === "unlimited") {
    const rotate =
      prev?.rotate || update.rotate ? mergeRotate(prev?.rotate, update.rotate) : undefined;
    nextPolicyInput = {
      ...(prev ?? {}),
      ...(update.warnPercent !== undefined ? { warnPercent: update.warnPercent } : {}),
      ...(update.onExceed !== undefined ? { onExceed: update.onExceed } : {}),
      preset: "unlimited",
      maxBytes: undefined,
      ...(rotate ? { rotate } : {}),
    };
  } else {
    const base: Record<string, unknown> = { ...(prev ?? {}) };
    if (update.preset !== undefined) {
      base.preset = update.preset;
    }
    if (update.maxBytes === null) {
      delete base.maxBytes;
      if (update.preset === undefined) {
        base.preset = "unlimited";
      }
    } else if (update.maxBytes !== undefined) {
      base.maxBytes = update.maxBytes;
      if (update.preset === undefined) {
        base.preset = "custom";
      }
    }
    if (update.warnPercent !== undefined) {
      base.warnPercent = update.warnPercent;
    }
    if (update.onExceed !== undefined) {
      base.onExceed = update.onExceed;
    }
    if (prev?.rotate || update.rotate) {
      base.rotate = mergeRotate(prev?.rotate, update.rotate);
    }
    nextPolicyInput = base as RemoteQuotaPolicyInput;
  }

  const validatedPolicy = RemoteQuotaPolicySchema.parse(nextPolicyInput);
  const now = new Date().toISOString();

  const updated = HumaConfigSchema.parse({
    ...config,
    remotes: {
      ...config.remotes,
      [remoteName]: {
        ...entry,
        quota: validatedPolicy,
        updatedAt: now,
      },
    },
    updatedAt: now,
  });
  repo.saveConfig(updated);

  return {
    remoteName,
    url: entry.url,
    kind: entry.kind,
    policy: validatedPolicy,
    resolvedPolicy: resolveRemoteQuotaPolicy(validatedPolicy),
    updatedAt: now,
  };
}

export interface GetRemoteQuotaOptions extends MeasureQuotaOptions {
  rcloneOptions?: RcloneTransportOptions;
  cfR2Options?: CfR2TransportOptions;
  gdriveOptions?: GoogleDriveTransportOptions;
}

export async function getRemoteQuota(
  repo: HumaRepository,
  explicitRemoteName?: string,
  options?: GetRemoteQuotaOptions,
): Promise<RemoteQuotaReport> {
  const remoteName = resolveRemoteName(repo, explicitRemoteName);
  const config = repo.loadConfig();
  const entry = config.remotes[remoteName]!;
  const transport = createStorageTransport(
    repo,
    remoteName,
    options?.rcloneOptions,
    options?.cfR2Options,
    undefined,
    options?.gdriveOptions,
  );
  if (!transport.measureQuota) {
    return buildUnsupportedQuotaReport({
      remoteName,
      transportKind: entry.kind,
      url: entry.url,
      policy: options?.policyOverride ?? entry.quota,
    });
  }
  return transport.measureQuota(repo, options);
}

export interface RotateRemoteOptions extends RemoteRotateOptions {
  rcloneOptions?: RcloneTransportOptions;
  cfR2Options?: CfR2TransportOptions;
  gdriveOptions?: GoogleDriveTransportOptions;
}

export async function rotateRemote(
  repo: HumaRepository,
  explicitRemoteName?: string,
  options?: RotateRemoteOptions,
): Promise<RemoteRotateResult> {
  const remoteName = resolveRemoteName(repo, explicitRemoteName);
  const config = repo.loadConfig();
  const entry = config.remotes[remoteName]!;
  const transport = createStorageTransport(
    repo,
    remoteName,
    options?.rcloneOptions,
    options?.cfR2Options,
    {
      passphrase: options?.passphrase,
      encryptionPassphrase: options?.encryptionPassphrase,
      encryptionKey: options?.encryptionKey,
      concurrency: options?.concurrency,
    },
    options?.gdriveOptions,
  );
  if (!transport.rotateStorage) {
    return buildUnsupportedRotateResult({
      remoteName,
      transportKind: entry.kind,
      url: entry.url,
      dryRun: Boolean(options?.dryRun),
      policy: entry.quota,
    });
  }
  return transport.rotateStorage(options);
}

/**
 * Convenience OOP facade over the remote storage manager functions for callers
 * that prefer an instance bound to a `HumaRepository`.
 */
export class StorageManager {
  readonly repo: HumaRepository;

  constructor(repo: HumaRepository) {
    this.repo = repo;
  }

  listRemotes(): ConfiguredRemote[] {
    return listConfiguredRemotes(this.repo);
  }

  createTransport(
    remoteName?: string,
    rcloneOptions?: RcloneTransportOptions,
    cfR2Options?: CfR2TransportOptions,
    transportOptions?: ObjectBundleTransportOptions,
    gdriveOptions?: GoogleDriveTransportOptions,
  ): StorageTransport {
    return createStorageTransport(
      this.repo,
      remoteName,
      rcloneOptions,
      cfR2Options,
      transportOptions,
      gdriveOptions,
    );
  }

  getRemoteQuota(
    remoteName?: string,
    options?: GetRemoteQuotaOptions,
  ): Promise<RemoteQuotaReport> {
    return getRemoteQuota(this.repo, remoteName, options);
  }

  setRemoteQuota(
    remoteName: string | undefined,
    update: SetRemoteQuotaOptions,
  ): SetRemoteQuotaResult {
    return setRemoteQuota(this.repo, remoteName, update);
  }

  rotateRemote(
    remoteName?: string,
    options?: RotateRemoteOptions,
  ): Promise<RemoteRotateResult> {
    return rotateRemote(this.repo, remoteName, options);
  }
}
