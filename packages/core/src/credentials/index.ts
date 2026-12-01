import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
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
  writeFileSync(paths.credentialsPath, `${JSON.stringify(validated, null, 2)}\n`, {
    encoding: "utf-8",
    mode: 0o600,
  });
  try {
    chmodSync(paths.credentialsPath, 0o600);
  } catch {
    // Windows / restricted FS fallback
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
