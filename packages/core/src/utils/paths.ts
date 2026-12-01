import { homedir } from "node:os";
import { join, posix, resolve } from "node:path";

export const GLOBAL_PROJECT_FINGERPRINT = "_global";
export const DEFAULT_BLOB_THRESHOLD_BYTES = 1024 * 1024; // 1 MiB
export const HUMA_SCHEMA_VERSION = 1 as const;

export function resolveHumaHome(override?: string): string {
  const raw = override ?? process.env.HUMA_HOME;
  if (raw && raw.trim().length > 0) {
    return resolve(raw.trim());
  }
  return join(homedir(), ".huma");
}

export interface HumaPaths {
  readonly home: string;
  readonly configPath: string;
  readonly credentialsPath: string;
  readonly devicePathsPath: string;
  readonly daemonPidPath: string;
  readonly daemonStatePath: string;
  readonly daemonControlPath: string;
  readonly daemonLogPath: string;
  readonly menubarPidPath: string;
  readonly menubarLogPath: string;
  readonly binDir: string;
  readonly repoDir: string;
  readonly repoConfigPath: string;
  readonly projectsDir: string;
  readonly cacheDir: string;
  readonly blobsCacheDir: string;
  readonly bundlesCacheDir: string;
}

export function createHumaPaths(humaHome?: string): HumaPaths {
  const home = resolveHumaHome(humaHome);
  const repoDir = join(home, "repo");
  const cacheDir = join(home, "cache");

  return {
    home,
    configPath: join(home, "config.json"),
    credentialsPath: join(home, "credentials.json"),
    devicePathsPath: join(home, "device-paths.json"),
    daemonPidPath: join(home, "daemon.pid"),
    daemonStatePath: join(home, "daemon-state.json"),
    daemonControlPath: join(home, "daemon-control.json"),
    daemonLogPath: join(home, "daemon.log"),
    menubarPidPath: join(home, "menubar.pid"),
    menubarLogPath: join(home, "menubar.log"),
    binDir: join(home, "bin"),
    repoDir,
    repoConfigPath: join(repoDir, "huma.json"),
    projectsDir: join(repoDir, "projects"),
    cacheDir,
    blobsCacheDir: join(cacheDir, "blobs"),
    bundlesCacheDir: join(cacheDir, "bundles"),
  };
}

export function getProjectRelDir(fingerprint: string): string {
  return posix.join("projects", fingerprint);
}

export function getProjectMetaRelPath(fingerprint: string): string {
  return posix.join("projects", fingerprint, "project.yaml");
}

export function getSessionRelDir(fingerprint: string, sessionSlug: string): string {
  return posix.join("projects", fingerprint, "sessions", sessionSlug);
}

export function getSessionMetaRelPath(fingerprint: string, sessionSlug: string): string {
  return posix.join(getSessionRelDir(fingerprint, sessionSlug), "meta.yaml");
}

export function getSessionTurnsRelDir(fingerprint: string, sessionSlug: string): string {
  return posix.join(getSessionRelDir(fingerprint, sessionSlug), "turns");
}

export function getSessionArtifactsRelDir(fingerprint: string, sessionSlug: string): string {
  return posix.join(getSessionRelDir(fingerprint, sessionSlug), "artifacts");
}

export function getSessionContextRelPath(fingerprint: string, sessionSlug: string): string {
  return posix.join(getSessionRelDir(fingerprint, sessionSlug), "context.md");
}

export function getSessionMergesRelDir(fingerprint: string, sessionSlug: string): string {
  return posix.join(getSessionRelDir(fingerprint, sessionSlug), "merges");
}

export function getBlobStorageKey(sha256: string): string {
  return posix.join("blobs", "sha256", sha256.slice(0, 2), sha256);
}

export function toRepoAbsPath(paths: HumaPaths, repoRelPath: string): string {
  return join(paths.repoDir, ...repoRelPath.split("/"));
}

export function getBlobCacheAbsPath(paths: HumaPaths, sha256: string): string {
  return join(paths.blobsCacheDir, "sha256", sha256.slice(0, 2), sha256);
}
