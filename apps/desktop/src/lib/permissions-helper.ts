import type {
  AppBootstrap,
  DirectoryAccessEntry,
  NavView,
  PermissionsStatusReport,
  SettingsTab,
} from "./types.ts";

const PERMISSION_DENIED_PATTERNS: RegExp[] = [
  /\bEACCES\b/i,
  /\bEPERM\b/i,
  /PermissionDenied/i,
  /permission[_\s]+denied/i,
  /operation not permitted/i,
  /access is denied/i,
  /\bos error (?:1|13)\b/i,
];

function collectErrorStrings(err: unknown, depth = 0): string[] {
  if (err === null || err === undefined || depth > 4) return [];
  if (typeof err === "string") return [err];
  if (err instanceof Error) {
    const out: string[] = [];
    if (err.name) out.push(err.name);
    if (err.message) out.push(err.message);
    const extra = err as unknown as Record<string, unknown>;
    if (typeof extra.code === "string") out.push(extra.code);
    if (typeof extra.detail === "string") out.push(extra.detail);
    if (extra.cause !== undefined) {
      out.push(...collectErrorStrings(extra.cause, depth + 1));
    }
    return out;
  }
  if (typeof err === "object") {
    const obj = err as Record<string, unknown>;
    const out: string[] = [];
    for (const key of ["code", "message", "detail", "error", "kind", "reason"]) {
      const val = obj[key];
      if (typeof val === "string") {
        out.push(val);
      } else if (val && typeof val === "object") {
        out.push(...collectErrorStrings(val, depth + 1));
      }
    }
    if (obj.cause !== undefined) {
      out.push(...collectErrorStrings(obj.cause, depth + 1));
    }
    return out;
  }
  return [];
}

/**
 * Pure detector for filesystem/OS permission-denied errors originating from
 * Node/POSIX (EACCES/EPERM), Rust std::io::Error (PermissionDenied, os error 1/13),
 * macOS TCC ("Operation not permitted"), or Tauri IpcError payloads.
 */
export function isPermissionDeniedError(err: unknown): boolean {
  const candidates = collectErrorStrings(err);
  if (candidates.length === 0) return false;
  return candidates.some((text) =>
    PERMISSION_DENIED_PATTERNS.some((pattern) => pattern.test(text)),
  );
}

/**
 * Returns true when startup must avoid cold-scanning local Agent directories
 * or live sessions (before the user completes first-run onboarding).
 */
export function shouldGateStartupScan(
  bootstrap: Pick<AppBootstrap, "onboardingCompleted"> | null | undefined,
): boolean {
  if (!bootstrap) return true;
  return !bootstrap.onboardingCompleted;
}

/**
 * Returns true when window focus should silently re-check system permissions
 * (e.g., user returning from macOS System Settings).
 */
export function shouldAutoRefreshPermissionsOnFocus(params: {
  onboardingOpen: boolean;
  nav: NavView;
  settingsTab: SettingsTab;
}): boolean {
  return params.onboardingOpen || (params.nav === "settings" && params.settingsTab === "permissions");
}

/**
 * Determines whether to render the workspace-level dismissible permission banner.
 */
export function shouldShowPermissionBanner(params: {
  onboardingOpen: boolean;
  dismissed: boolean;
  permissions: Pick<PermissionsStatusReport, "anyDirectoryDenied"> | null;
  runtimePermissionDenied: boolean;
  onPermissionsPage?: boolean;
}): boolean {
  if (params.onboardingOpen || params.dismissed || params.onPermissionsPage) {
    return false;
  }
  return Boolean(params.permissions?.anyDirectoryDenied) || params.runtimePermissionDenied;
}

export interface DirectoryAuditSummary {
  readable: number;
  denied: number;
  notFound: number;
  total: number;
}

export function summarizeDirectoryAudit(
  directories: ReadonlyArray<DirectoryAccessEntry>,
): DirectoryAuditSummary {
  let readable = 0;
  let denied = 0;
  let notFound = 0;
  for (const entry of directories) {
    if (entry.status === "readable") readable += 1;
    else if (entry.status === "permission_denied") denied += 1;
    else notFound += 1;
  }
  return {
    readable,
    denied,
    notFound,
    total: directories.length,
  };
}
