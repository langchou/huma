import { humaApi, isTauriRuntime, type OpenMainWindowOptions } from "./ipc.ts";
import type {
  MountGoogleDriveOauthInput,
  MountGoogleDriveOauthResponse,
  NavView,
  ThemePreference,
} from "./types.ts";

export { isTauriRuntime };

export const THEME_STORAGE_KEY = "huma.desktop.theme";

/**
 * Returns true when this webview was opened as the floating menu bar popover
 * (`index.html#popover` from Tauri or `?mode=popover` in browser preview).
 */
export function isPopoverWindow(): boolean {
  if (typeof window === "undefined") return false;
  if (window.location.hash === "#popover") return true;
  try {
    const params = new URLSearchParams(window.location.search);
    return params.get("mode") === "popover";
  } catch {
    return false;
  }
}

/**
 * Reads the initial theme preference, honoring an explicit `?theme=light|dark|system`
 * URL override (used for preview/screenshots) before saved localStorage preference.
 */
export function readInitialTheme(): ThemePreference {
  if (typeof window === "undefined") return "system";
  try {
    const params = new URLSearchParams(window.location.search);
    const param = params.get("theme");
    if (param === "light" || param === "dark" || param === "system") {
      return param;
    }
  } catch {
    // ignore URL errors
  }
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") return raw;
  } catch {
    // ignore storage errors
  }
  return "system";
}

export function persistThemePreference(theme: ThemePreference): void {
  if (typeof window === "undefined") return;
  try {
    // Do not overwrite user's persisted preference when viewing a URL override
    const params = new URLSearchParams(window.location.search);
    if (params.has("theme")) return;
    window.localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // ignore storage errors
  }
}

export async function openMainWindow(
  view?: NavView | string,
  harness?: string,
  tabOrOptions?: string | OpenMainWindowOptions,
  openUpdateModal?: boolean,
): Promise<void> {
  await humaApi.openMainWindow(view, harness, tabOrOptions, openUpdateModal);
}

export async function hidePopover(): Promise<void> {
  await humaApi.hidePopover();
}

export async function quitApp(): Promise<void> {
  await humaApi.quitApp();
}

export async function mountGoogleDriveOauth(
  input: MountGoogleDriveOauthInput,
): Promise<MountGoogleDriveOauthResponse> {
  return humaApi.mountGoogleDriveOauth(input);
}
