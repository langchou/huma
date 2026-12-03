import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import {
  isPermissionDeniedError,
  shouldAutoRefreshPermissionsOnFocus,
  shouldGateStartupScan,
  shouldShowPermissionBanner,
  summarizeDirectoryAudit,
} from "../permissions-helper.ts";
import type { DirectoryAccessEntry } from "../types.ts";

describe("isPermissionDeniedError", () => {
  test("matches macOS, POSIX, Rust, and Windows permission-denied strings", () => {
    const samples = [
      "EACCES: permission denied, scandir '/Users/dev/.claude'",
      "EPERM: operation not permitted, open '/Users/dev/Library/Application Support/Huma'",
      "Operation not permitted (os error 1)",
      "Permission denied (os error 13)",
      "std::io::ErrorKind::PermissionDenied",
      "directory audit failed: permission_denied",
      "Access is denied.",
      "failed to read directory: PermissionDenied",
    ];

    for (const msg of samples) {
      expect(isPermissionDeniedError(msg)).toBe(true);
    }
  });

  test("matches Error instances and structured Tauri IpcError payloads", () => {
    expect(isPermissionDeniedError(new Error("EACCES: cannot open folder"))).toBe(true);
    expect(
      isPermissionDeniedError({
        code: "EPERM",
        message: "Failed to read agent directory",
      }),
    ).toBe(true);
    expect(
      isPermissionDeniedError({
        code: "IO_ERROR",
        message: "Unable to read ~/.gemini",
        detail: "Operation not permitted (os error 1)",
      }),
    ).toBe(true);
    expect(
      isPermissionDeniedError(
        new Error("wrapper failure", {
          cause: { code: "PERMISSION_DENIED", message: "Permission denied" },
        }),
      ),
    ).toBe(true);
  });

  test("returns false for benign errors and non-error values", () => {
    const benign: unknown[] = [
      null,
      undefined,
      "",
      42,
      {},
      "ENOENT: no such file or directory",
      "NotFound: session does not exist",
      "ETIMEDOUT connecting to remote",
      "merge conflict in context.md",
      new Error("Remote returned HTTP 502 Bad Gateway"),
      { code: "NOT_INITIALIZED", message: "Huma repository is not initialized" },
      { code: "INVALID_INPUT", message: "deviceName cannot be empty" },
    ];

    for (const item of benign) {
      expect(isPermissionDeniedError(item)).toBe(false);
    }
  });
});

describe("onboarding startup gating and focus refresh logic", () => {
  test("shouldGateStartupScan fails closed until onboardingCompleted is true", () => {
    expect(shouldGateStartupScan(null)).toBe(true);
    expect(shouldGateStartupScan(undefined)).toBe(true);
    expect(shouldGateStartupScan({ onboardingCompleted: false })).toBe(true);
    expect(shouldGateStartupScan({ onboardingCompleted: true })).toBe(false);
  });

  test("shouldAutoRefreshPermissionsOnFocus triggers only on OnboardingModal or Settings › Permissions", () => {
    expect(
      shouldAutoRefreshPermissionsOnFocus({
        onboardingOpen: true,
        nav: "overview",
        settingsTab: "general",
      }),
    ).toBe(true);
    expect(
      shouldAutoRefreshPermissionsOnFocus({
        onboardingOpen: false,
        nav: "settings",
        settingsTab: "permissions",
      }),
    ).toBe(true);
    expect(
      shouldAutoRefreshPermissionsOnFocus({
        onboardingOpen: false,
        nav: "settings",
        settingsTab: "general",
      }),
    ).toBe(false);
    expect(
      shouldAutoRefreshPermissionsOnFocus({
        onboardingOpen: false,
        nav: "sessions",
        settingsTab: "permissions",
      }),
    ).toBe(false);
  });

  test("shouldShowPermissionBanner respects onboarding modal, dismiss state, and active permissions tab", () => {
    expect(
      shouldShowPermissionBanner({
        onboardingOpen: false,
        dismissed: false,
        permissions: { anyDirectoryDenied: true },
        runtimePermissionDenied: false,
      }),
    ).toBe(true);

    expect(
      shouldShowPermissionBanner({
        onboardingOpen: false,
        dismissed: false,
        permissions: { anyDirectoryDenied: false },
        runtimePermissionDenied: true,
      }),
    ).toBe(true);

    expect(
      shouldShowPermissionBanner({
        onboardingOpen: true,
        dismissed: false,
        permissions: { anyDirectoryDenied: true },
        runtimePermissionDenied: true,
      }),
    ).toBe(false);

    expect(
      shouldShowPermissionBanner({
        onboardingOpen: false,
        dismissed: true,
        permissions: { anyDirectoryDenied: true },
        runtimePermissionDenied: true,
      }),
    ).toBe(false);

    expect(
      shouldShowPermissionBanner({
        onboardingOpen: false,
        dismissed: false,
        permissions: { anyDirectoryDenied: true },
        runtimePermissionDenied: false,
        onPermissionsPage: true,
      }),
    ).toBe(false);

    expect(
      shouldShowPermissionBanner({
        onboardingOpen: false,
        dismissed: false,
        permissions: { anyDirectoryDenied: false },
        runtimePermissionDenied: false,
      }),
    ).toBe(false);
  });

  test("summarizeDirectoryAudit aggregates readable, denied, and not_found counts", () => {
    const entries: DirectoryAccessEntry[] = [
      { id: "huma", label: "Huma", path: "~/.huma", status: "readable" },
      { id: "claude", label: "Claude", path: "~/.claude", status: "readable" },
      { id: "gemini", label: "Gemini", path: "~/.gemini", status: "permission_denied" },
      { id: "zcode", label: "ZCode", path: "~/.zcode", status: "not_found" },
    ];

    expect(summarizeDirectoryAudit(entries)).toEqual({
      readable: 2,
      denied: 1,
      notFound: 1,
      total: 4,
    });
  });
});

describe("permissions and onboarding browser-preview IPC mocks", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("round-trips resetOnboarding, getPermissionsStatus, openSystemPermissionSettings, and completeOnboarding", async () => {
    const resetRes = await humaApi.resetOnboarding();
    expect(resetRes.onboardingCompleted).toBe(false);

    const statusBefore = await humaApi.getPermissionsStatus();
    expect(statusBefore.onboardingCompleted).toBe(false);
    expect(statusBefore.requestedAuxiliaryPermissions).toEqual([]);
    expect(statusBefore.directories.length).toBeGreaterThan(0);

    const openRes = await humaApi.openSystemPermissionSettings("fullDiskAccess");
    expect(openRes.pane).toBe("fullDiskAccess");
    expect(typeof openRes.opened).toBe("boolean");

    const doneRes = await humaApi.completeOnboarding({
      startDaemon: true,
      enableAutostart: false,
      initIfNeeded: true,
    });
    expect(doneRes.onboardingCompleted).toBe(true);
    expect(doneRes.initialized).toBe(true);

    const statusAfter = await humaApi.getPermissionsStatus();
    expect(statusAfter.onboardingCompleted).toBe(true);
  });
});
