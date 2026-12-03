import { randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname } from "node:path";
import {
  type CredentialsFile,
  CredentialsFileSchema,
  type RemoteCredential,
  RemoteCredentialSchema,
} from "../schema/index.ts";
import { HUMA_SCHEMA_VERSION, type HumaPaths } from "../utils/paths.ts";

export function loadCredentials(paths: HumaPaths): CredentialsFile {
  if (!existsSync(paths.credentialsPath)) {
    return CredentialsFileSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      remotes: {},
      encryption: {},
      updatedAt: new Date().toISOString(),
    });
  }
  const raw = readFileSync(paths.credentialsPath, "utf-8");
  return CredentialsFileSchema.parse(JSON.parse(raw));
}

export function saveCredentials(paths: HumaPaths, creds: CredentialsFile): void {
  const validated = CredentialsFileSchema.parse({
    ...creds,
    updatedAt: new Date().toISOString(),
  });
  mkdirSync(dirname(paths.credentialsPath), { recursive: true });
  const payload = `${JSON.stringify(validated, null, 2)}\n`;
  const tmpPath = `${paths.credentialsPath}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
  try {
    writeFileSync(tmpPath, payload, {
      encoding: "utf-8",
      mode: 0o600,
    });
    try {
      chmodSync(tmpPath, 0o600);
    } catch {
      // Windows / restricted FS fallback
    }
    renameSync(tmpPath, paths.credentialsPath);
    try {
      chmodSync(paths.credentialsPath, 0o600);
    } catch {
      // Windows / restricted FS fallback
    }
  } catch (err) {
    try {
      rmSync(tmpPath, { force: true });
    } catch {
      // ignore cleanup errors
    }
    throw err;
  }
}

export function getRemoteCredential(
  paths: HumaPaths,
  remoteName: string,
): RemoteCredential | null {
  const file = loadCredentials(paths);
  return file.remotes[remoteName] ?? null;
}

export function setRemoteCredential(
  paths: HumaPaths,
  remoteName: string,
  credential: RemoteCredential,
): void {
  const validated = RemoteCredentialSchema.parse(credential);
  const file = loadCredentials(paths);
  saveCredentials(paths, {
    ...file,
    remotes: {
      ...file.remotes,
      [remoteName]: validated,
    },
  });
}

export function deleteRemoteCredential(paths: HumaPaths, remoteName: string): boolean {
  if (!existsSync(paths.credentialsPath)) {
    return false;
  }
  const file = loadCredentials(paths);
  if (!(remoteName in file.remotes)) {
    return false;
  }
  const nextRemotes = { ...file.remotes };
  delete nextRemotes[remoteName];
  saveCredentials(paths, {
    ...file,
    remotes: nextRemotes,
  });
  return true;
}

export function getRemoteEncryptionSecret(
  paths: HumaPaths,
  remoteName: string,
): string | null {
  const file = loadCredentials(paths);
  const fromMap = file.encryption[remoteName]?.trim();
  if (fromMap) {
    return fromMap;
  }
  const fromCred = file.remotes[remoteName]?.encryptionPassphrase?.trim();
  return fromCred || null;
}

export function setRemoteEncryptionSecret(
  paths: HumaPaths,
  remoteName: string,
  passphrase: string,
): void {
  const trimmed = passphrase.trim();
  if (!trimmed) {
    throw new Error(`Encryption passphrase for remote "${remoteName}" cannot be empty.`);
  }
  const file = loadCredentials(paths);
  saveCredentials(paths, {
    ...file,
    encryption: {
      ...file.encryption,
      [remoteName]: trimmed,
    },
  });
}

export function deleteRemoteEncryptionSecret(
  paths: HumaPaths,
  remoteName: string,
): boolean {
  if (!existsSync(paths.credentialsPath)) {
    return false;
  }
  const file = loadCredentials(paths);
  const hadMapEntry = remoteName in file.encryption;
  const remoteCred = file.remotes[remoteName];
  const hadCredField = Boolean(remoteCred?.encryptionPassphrase);
  if (!hadMapEntry && !hadCredField) {
    return false;
  }

  const nextEncryption = { ...file.encryption };
  delete nextEncryption[remoteName];

  const nextRemotes = { ...file.remotes };
  if (remoteCred && remoteCred.encryptionPassphrase !== undefined) {
    const { encryptionPassphrase: _removed, ...rest } = remoteCred;
    nextRemotes[remoteName] = RemoteCredentialSchema.parse(rest);
  }

  saveCredentials(paths, {
    ...file,
    remotes: nextRemotes,
    encryption: nextEncryption,
  });
  return true;
}
