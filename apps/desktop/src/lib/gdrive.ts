export interface GoogleOAuthClientCredentials {
  clientId: string;
  clientSecret?: string;
}

export interface ParsedGdriveRemoteUrl {
  appData: boolean;
  folder: string;
}

// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_RE = /[\x00-\x1f\x7f]/;

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readCleanString(
  obj: Record<string, unknown>,
  snakeKey: string,
  camelKey: string,
): { value: string | null; invalid: boolean } {
  const raw = obj[snakeKey] !== undefined ? obj[snakeKey] : obj[camelKey];
  if (raw === undefined || raw === null) {
    return { value: null, invalid: false };
  }
  if (typeof raw !== "string") {
    return { value: null, invalid: true };
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return { value: null, invalid: false };
  }
  if (CONTROL_CHAR_RE.test(trimmed)) {
    return { value: null, invalid: true };
  }
  return { value: trimmed, invalid: false };
}

/**
 * Parses Google Cloud Console OAuth Desktop/Web client JSON (`{ installed: ... }`,
 * `{ web: ... }`, or flat `{ client_id, client_secret }`) into clean credentials.
 * Never throws; returns `null` when invalid or missing `client_id`.
 */
export function parseGoogleOAuthClientJson(raw: string): GoogleOAuthClientCredentials | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return null;
  }

  if (!isPlainObject(parsed)) return null;

  const container = isPlainObject(parsed.installed)
    ? parsed.installed
    : isPlainObject(parsed.web)
      ? parsed.web
      : parsed;

  const idField = readCleanString(container, "client_id", "clientId");
  if (idField.invalid || !idField.value) {
    return null;
  }

  const secretField = readCleanString(container, "client_secret", "clientSecret");
  if (secretField.invalid) {
    return null;
  }

  return secretField.value
    ? { clientId: idField.value, clientSecret: secretField.value }
    : { clientId: idField.value };
}

function sanitizeSegments(raw: string): string[] {
  const cleaned = raw
    .trim()
    .replace(/^gdrive:\/\//i, "")
    .replace(/^rclone:\/\/huma-gdrive(?:[:/]+|$)/i, "")
    .replace(/\\/g, "/")
    // eslint-disable-next-line no-control-regex
    .replace(/[\x00-\x1f\x7f]/g, "");

  return cleaned
    .split("/")
    .map((seg) => seg.trim())
    .filter((seg) => seg.length > 0 && seg !== "." && seg !== "..");
}

/**
 * Builds a canonical `gdrive://` remote URL:
 * - `appData === true` -> `gdrive://appDataFolder` or `gdrive://appDataFolder/<subpath>`
 * - `appData === false` -> `gdrive://<folder>` (defaults to `gdrive://HumaSync` when empty)
 */
export function buildGdriveRemoteUrl(folder: string, appData: boolean): string {
  const segments = sanitizeSegments(folder);

  if (appData) {
    const rest =
      segments.length > 0 && segments[0].toLowerCase() === "appdatafolder"
        ? segments.slice(1)
        : segments;
    return rest.length > 0 ? `gdrive://appDataFolder/${rest.join("/")}` : "gdrive://appDataFolder";
  }

  if (segments.length === 0) {
    return "gdrive://HumaSync";
  }

  return `gdrive://${segments.join("/")}`;
}

/**
 * Parses an existing `gdrive://` remote URL back into UI form fields (`appData` + `folder`).
 */
export function parseGdriveRemoteUrl(url: string): ParsedGdriveRemoteUrl {
  const segments = sanitizeSegments(url);
  if (segments.length > 0 && segments[0].toLowerCase() === "appdatafolder") {
    return {
      appData: true,
      folder: segments.slice(1).join("/"),
    };
  }
  return {
    appData: false,
    folder: segments.join("/") || "HumaSync",
  };
}
