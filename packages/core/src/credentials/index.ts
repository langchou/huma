import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  type CredentialsFile,
  CredentialsFileSchema,
  type RemoteCredential,
  RemoteCredentialSchema,
} from "../schema/index.ts";
import { SGIT_SCHEMA_VERSION, type SgitPaths } from "../utils/paths.ts";

export function loadCredentials(paths: SgitPaths): CredentialsFile {
  if (!existsSync(paths.credentialsPath)) {
    return CredentialsFileSchema.parse({
      schemaVersion: SGIT_SCHEMA_VERSION,
      remotes: {},
      updatedAt: new Date().toISOString(),
    });
  }
  const raw = readFileSync(paths.credentialsPath, "utf-8");
  return CredentialsFileSchema.parse(JSON.parse(raw));
}

export function saveCredentials(paths: SgitPaths, creds: CredentialsFile): void {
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
  paths: SgitPaths,
  remoteName: string,
): RemoteCredential | null {
  const file = loadCredentials(paths);
  return file.remotes[remoteName] ?? null;
}

export function setRemoteCredential(
  paths: SgitPaths,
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

export function deleteRemoteCredential(paths: SgitPaths, remoteName: string): void {
  if (!existsSync(paths.credentialsPath)) {
    return;
  }
  const file = loadCredentials(paths);
  if (!(remoteName in file.remotes)) {
    return;
  }
  const nextRemotes = { ...file.remotes };
  delete nextRemotes[remoteName];
  saveCredentials(paths, {
    ...file,
    remotes: nextRemotes,
  });
}
