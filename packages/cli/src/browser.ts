/**
 * Best-effort cross-platform browser launcher for OAuth and Huma device login flows.
 */
export function openBrowserUrl(url: string): boolean {
  if (process.env.HUMA_NO_BROWSER === "1" || process.env.CI === "true") {
    return false;
  }

  try {
    let cmd: string[];
    if (process.platform === "darwin") {
      cmd = ["open", url];
    } else if (process.platform === "win32") {
      cmd = ["cmd", "/c", "start", "", url];
    } else {
      cmd = ["xdg-open", url];
    }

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
