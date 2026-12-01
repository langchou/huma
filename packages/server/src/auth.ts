import { z } from "zod";
import {
  type HostStorageBackend,
  sha256HexWeb,
  streamOrBytesToUint8Array,
} from "./storage.ts";

const TOKENS_KEY = "auth/tokens.json";
export const SESSION_COOKIE_NAME = "huma_session";

export const StoredDeviceTokenSchema = z.object({
  id: z.string().min(1),
  name: z.string().min(1),
  prefix: z.string().min(1),
  tokenHash: z.string().regex(/^[a-f0-9]{64}$/),
  createdAt: z.string().datetime(),
  lastUsedAt: z.string().datetime().nullable().default(null),
  revokedAt: z.string().datetime().nullable().default(null),
});
export type StoredDeviceToken = z.infer<typeof StoredDeviceTokenSchema>;

const TokenRegistrySchema = z.object({
  schemaVersion: z.literal(1).default(1),
  tokens: z.array(StoredDeviceTokenSchema).default([]),
});

export interface PublicDeviceToken {
  id: string;
  name: string;
  prefix: string;
  createdAt: string;
  lastUsedAt: string | null;
  revokedAt: string | null;
}

export interface AuthPrincipal {
  role: "admin" | "device";
  tokenId: string;
  label: string;
}

/**
 * Constant-time equality over SHA-256 digests using Web Crypto (safe in both
 * Cloudflare Workers and Bun, never leaks string length or early mismatch timing).
 */
export async function timingSafeStringEqual(a: string, b: string): Promise<boolean> {
  const enc = new TextEncoder();
  const [hashA, hashB] = await Promise.all([
    crypto.subtle.digest("SHA-256", enc.encode(a)),
    crypto.subtle.digest("SHA-256", enc.encode(b)),
  ]);
  const bytesA = new Uint8Array(hashA);
  const bytesB = new Uint8Array(hashB);
  let diff = 0;
  for (let i = 0; i < bytesA.length; i += 1) {
    diff |= bytesA[i]! ^ bytesB[i]!;
  }
  return diff === 0;
}

export function generateSecureToken(prefix: "huma_adm" | "huma_tok" = "huma_tok"): string {
  const bytes = new Uint8Array(24);
  crypto.getRandomValues(bytes);
  const hex = Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
  return `${prefix}_${hex}`;
}

async function hmacSignHex(secret: string, message: string): Promise<string> {
  const enc = new TextEncoder();
  const key = await crypto.subtle.importKey(
    "raw",
    enc.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", key, enc.encode(message));
  return Array.from(new Uint8Array(sig))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

export async function createSignedSessionCookie(
  adminToken: string,
  ttlSeconds = 60 * 60 * 24 * 7,
): Promise<string> {
  const exp = Math.floor(Date.now() / 1000) + ttlSeconds;
  const payload = `admin:${exp}`;
  const sig = await hmacSignHex(adminToken, payload);
  return `${payload}.${sig}`;
}

export async function verifySignedSessionCookie(
  adminToken: string,
  cookieValue: string | undefined,
): Promise<AuthPrincipal | null> {
  if (!cookieValue) return null;
  const dotIdx = cookieValue.lastIndexOf(".");
  if (dotIdx <= 0) return null;
  const payload = cookieValue.slice(0, dotIdx);
  const sig = cookieValue.slice(dotIdx + 1);
  if (!payload.startsWith("admin:")) return null;

  const exp = Number.parseInt(payload.slice("admin:".length), 10);
  if (!Number.isFinite(exp) || exp < Math.floor(Date.now() / 1000)) {
    return null;
  }

  const expectedSig = await hmacSignHex(adminToken, payload);
  const valid = await timingSafeStringEqual(sig, expectedSig);
  if (!valid) return null;

  return {
    role: "admin",
    tokenId: "admin-cookie",
    label: "Admin Web Session",
  };
}

async function readTokenRegistry(storage: HostStorageBackend): Promise<StoredDeviceToken[]> {
  const res = await storage.get(TOKENS_KEY);
  if (!res) return [];
  const bytes = await streamOrBytesToUint8Array(res.body);
  const text = new TextDecoder("utf-8").decode(bytes).trim();
  if (!text) return [];
  try {
    return TokenRegistrySchema.parse(JSON.parse(text)).tokens;
  } catch {
    return [];
  }
}

async function writeTokenRegistry(
  storage: HostStorageBackend,
  tokens: StoredDeviceToken[],
): Promise<void> {
  const payload = TokenRegistrySchema.parse({ schemaVersion: 1, tokens });
  await storage.put(
    TOKENS_KEY,
    new TextEncoder().encode(`${JSON.stringify(payload, null, 2)}\n`),
    { contentType: "application/json" },
  );
}

export async function listDeviceTokens(storage: HostStorageBackend): Promise<PublicDeviceToken[]> {
  const tokens = await readTokenRegistry(storage);
  return tokens.map(({ id, name, prefix, createdAt, lastUsedAt, revokedAt }) => ({
    id,
    name,
    prefix,
    createdAt,
    lastUsedAt,
    revokedAt,
  }));
}

export async function createDeviceToken(
  storage: HostStorageBackend,
  name: string,
): Promise<{ token: string; record: PublicDeviceToken }> {
  const trimmed = name.trim();
  if (!trimmed) {
    throw new Error("Token name cannot be empty.");
  }

  const plaintext = generateSecureToken("huma_tok");
  const tokenHash = await sha256HexWeb(new TextEncoder().encode(plaintext));
  const now = new Date().toISOString();
  const id = `tok_${crypto.randomUUID().slice(0, 8)}`;
  const prefix = plaintext.slice(0, 14);

  const stored: StoredDeviceToken = {
    id,
    name: trimmed,
    prefix,
    tokenHash,
    createdAt: now,
    lastUsedAt: null,
    revokedAt: null,
  };

  const existing = await readTokenRegistry(storage);
  existing.unshift(stored);
  await writeTokenRegistry(storage, existing);

  return {
    token: plaintext,
    record: {
      id: stored.id,
      name: stored.name,
      prefix: stored.prefix,
      createdAt: stored.createdAt,
      lastUsedAt: stored.lastUsedAt,
      revokedAt: stored.revokedAt,
    },
  };
}

export async function revokeDeviceToken(
  storage: HostStorageBackend,
  tokenId: string,
): Promise<boolean> {
  const tokens = await readTokenRegistry(storage);
  const idx = tokens.findIndex((t) => t.id === tokenId);
  if (idx === -1) return false;
  tokens[idx] = {
    ...tokens[idx]!,
    revokedAt: new Date().toISOString(),
  };
  await writeTokenRegistry(storage, tokens);
  return true;
}

export async function authenticateBearerToken(
  storage: HostStorageBackend,
  adminToken: string,
  bearer: string | undefined,
): Promise<AuthPrincipal | null> {
  if (!bearer || bearer.trim().length === 0) return null;
  const candidate = bearer.trim();

  if (await timingSafeStringEqual(candidate, adminToken)) {
    return {
      role: "admin",
      tokenId: "admin",
      label: "Admin Token",
    };
  }

  const candidateHash = await sha256HexWeb(new TextEncoder().encode(candidate));
  const tokens = await readTokenRegistry(storage);
  for (const item of tokens) {
    if (item.revokedAt) continue;
    if (await timingSafeStringEqual(candidateHash, item.tokenHash)) {
      return {
        role: "device",
        tokenId: item.id,
        label: item.name,
      };
    }
  }

  return null;
}

export function parseCookieHeader(header: string | undefined, name: string): string | undefined {
  if (!header) return undefined;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq === -1) continue;
    const k = part.slice(0, eq).trim();
    if (k === name) {
      return decodeURIComponent(part.slice(eq + 1).trim());
    }
  }
  return undefined;
}
