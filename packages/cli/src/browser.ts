/**
 * Builds the OS-specific browser launch command for an `http://` or `https://` URL.
 * On Windows, avoids `cmd /c start` so `&` query separators in OAuth URLs are never
 * interpreted by `cmd.exe` as shell command delimiters.
 */
export function buildBrowserCommand(
  url: string,
  platform: NodeJS.Platform = process.platform,
): string[] | null {
  const trimmed = url.trim();
  if (!trimmed || /[\r\n\0]/.test(trimmed) || !/^https?:\/\//i.test(trimmed)) {
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return null;
  }

  if (platform === "darwin") {
    return ["open", trimmed];
  }
  if (platform === "win32") {
    return ["rundll32", "url.dll,FileProtocolHandler", trimmed];
  }
  return ["xdg-open", trimmed];
}

/**
 * Best-effort cross-platform browser launcher for cloud storage OAuth flows.
 */
export function openBrowserUrl(url: string): boolean {
  if (process.env.HUMA_NO_BROWSER === "1" || process.env.CI === "true") {
    return false;
  }

  const cmd = buildBrowserCommand(url);
  if (!cmd) {
    return false;
  }

  try {
    const proc = Bun.spawn(cmd, {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
    });
    proc.unref();
    return true;
  } catch {
    return false;
  }
}
