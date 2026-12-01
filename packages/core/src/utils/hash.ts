import { createHash } from "node:crypto";
import { hostname } from "node:os";

export function sha256Hex(input: string | Uint8Array): string {
  const hash = createHash("sha256");
  hash.update(input);
  return hash.digest("hex");
}

export function shortHash(input: string | Uint8Array, length = 12): string {
  return sha256Hex(input).slice(0, length);
}

export function slugify(input: string, fallback = "item", maxLength = 48): string {
  const normalized = input
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, maxLength)
    .replace(/-+$/g, "");

  return normalized.length > 0 ? normalized : fallback;
}

export function sanitizeDeviceId(input: string): string {
  const cleaned = input
    .toLowerCase()
    .replace(/\.local$/i, "")
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 24)
    .replace(/-+$/g, "");

  return cleaned.length > 0 ? cleaned : "device";
}

export function generateDefaultDeviceId(host: string = hostname()): string {
  const base = sanitizeDeviceId(host);
  const suffix = shortHash(`${host}:${Date.now()}:${Math.random()}`, 4);
  return `${base}-${suffix}`;
}
