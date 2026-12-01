import { z } from "zod";
import { createDeviceToken, timingSafeStringEqual } from "./auth.ts";
import {
  type HostStorageBackend,
  sha256HexWeb,
  streamOrBytesToUint8Array,
} from "./storage.ts";

const DEVICE_REQ_PREFIX = "auth/device-requests/";
const REQUEST_TTL_MS = 5 * 60 * 1000;

const DeviceAuthRequestSchema = z.object({
  id: z.string().min(1),
  userCode: z.string().min(1),
  deviceName: z.string().min(1),
  pollSecretHash: z.string().regex(/^[a-f0-9]{64}$/),
  status: z.enum(["pending", "approved", "consumed", "denied"]),
  createdAt: z.string().datetime(),
  expiresAt: z.string().datetime(),
  issuedToken: z.string().nullable().default(null),
  issuedTokenId: z.string().nullable().default(null),
});
export type DeviceAuthRequest = z.infer<typeof DeviceAuthRequestSchema>;

function randomHex(byteLength: number): string {
  const bytes = new Uint8Array(byteLength);
  crypto.getRandomValues(bytes);
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

function generateUserCode(): string {
  const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
  const bytes = new Uint8Array(8);
  crypto.getRandomValues(bytes);
  let code = "";
  for (let i = 0; i < 8; i += 1) {
    code += alphabet[bytes[i]! % alphabet.length];
    if (i === 3) code += "-";
  }
  return code;
}

function requestKey(id: string): string {
  if (!/^[a-z0-9_-]{8,64}$/i.test(id)) {
    throw new Error("Invalid device flow request ID.");
  }
  return `${DEVICE_REQ_PREFIX}${id}.json`;
}

async function readDeviceRequest(
  storage: HostStorageBackend,
  id: string,
): Promise<DeviceAuthRequest | null> {
  const res = await storage.get(requestKey(id));
  if (!res) return null;
  const bytes = await streamOrBytesToUint8Array(res.body);
  try {
    return DeviceAuthRequestSchema.parse(JSON.parse(new TextDecoder("utf-8").decode(bytes)));
  } catch {
    return null;
  }
}

async function writeDeviceRequest(
  storage: HostStorageBackend,
  req: DeviceAuthRequest,
): Promise<void> {
  await storage.put(
    requestKey(req.id),
    new TextEncoder().encode(`${JSON.stringify(req, null, 2)}\n`),
    { contentType: "application/json" },
  );
}

export async function startDeviceAuthFlow(
  storage: HostStorageBackend,
  deviceName: string,
): Promise<{
  id: string;
  userCode: string;
  pollSecret: string;
  expiresAt: string;
}> {
  const id = `dev_${randomHex(12)}`;
  const userCode = generateUserCode();
  const pollSecret = randomHex(24);
  const pollSecretHash = await sha256HexWeb(new TextEncoder().encode(pollSecret));
  const now = Date.now();
  const expiresAt = new Date(now + REQUEST_TTL_MS).toISOString();

  const record: DeviceAuthRequest = {
    id,
    userCode,
    deviceName: deviceName.trim() || "Unknown Device",
    pollSecretHash,
    status: "pending",
    createdAt: new Date(now).toISOString(),
    expiresAt,
    issuedToken: null,
    issuedTokenId: null,
  };

  await writeDeviceRequest(storage, record);
  return { id, userCode, pollSecret, expiresAt };
}

export async function getPublicDeviceAuthRequest(
  storage: HostStorageBackend,
  id: string,
): Promise<{
  id: string;
  userCode: string;
  deviceName: string;
  status: DeviceAuthRequest["status"] | "expired";
  expiresAt: string;
} | null> {
  const req = await readDeviceRequest(storage, id);
  if (!req) return null;
  const expired = Date.parse(req.expiresAt) < Date.now();
  return {
    id: req.id,
    userCode: req.userCode,
    deviceName: req.deviceName,
    status: expired && req.status === "pending" ? "expired" : req.status,
    expiresAt: req.expiresAt,
  };
}

export async function approveDeviceAuthRequest(
  storage: HostStorageBackend,
  id: string,
  customLabel?: string,
): Promise<{ ok: true; tokenId: string; deviceName: string } | { ok: false; error: string }> {
  const req = await readDeviceRequest(storage, id);
  if (!req) return { ok: false, error: "Device login request not found." };
  if (Date.parse(req.expiresAt) < Date.now()) {
    return { ok: false, error: "Device login request has expired. Run `huma login` again." };
  }
  if (req.status !== "pending") {
    return { ok: false, error: `Request is already ${req.status}.` };
  }

  const label = customLabel?.trim() || req.deviceName;
  const { token, record } = await createDeviceToken(storage, label);

  await writeDeviceRequest(storage, {
    ...req,
    deviceName: label,
    status: "approved",
    issuedToken: token,
    issuedTokenId: record.id,
  });

  return { ok: true, tokenId: record.id, deviceName: label };
}

export async function denyDeviceAuthRequest(
  storage: HostStorageBackend,
  id: string,
): Promise<boolean> {
  const req = await readDeviceRequest(storage, id);
  if (!req || req.status !== "pending") return false;
  await writeDeviceRequest(storage, {
    ...req,
    status: "denied",
    issuedToken: null,
  });
  return true;
}

export async function pollDeviceAuthFlow(
  storage: HostStorageBackend,
  id: string,
  pollSecret: string,
): Promise<
  | { status: "pending" }
  | { status: "denied" }
  | { status: "expired" }
  | { status: "approved"; token: string; tokenId: string; label: string }
  | { status: "invalid" }
> {
  const req = await readDeviceRequest(storage, id);
  if (!req) return { status: "invalid" };

  const candidateHash = await sha256HexWeb(new TextEncoder().encode(pollSecret));
  const secretOk = await timingSafeStringEqual(candidateHash, req.pollSecretHash);
  if (!secretOk) return { status: "invalid" };

  if (req.status === "denied") {
    return { status: "denied" };
  }
  if (Date.parse(req.expiresAt) < Date.now() && req.status === "pending") {
    return { status: "expired" };
  }
  if (req.status === "pending") {
    return { status: "pending" };
  }
  if (req.status === "approved" && req.issuedToken && req.issuedTokenId) {
    const token = req.issuedToken;
    const tokenId = req.issuedTokenId;
    const label = req.deviceName;
    // Wipe plaintext token immediately after single-use handoff to CLI
    await writeDeviceRequest(storage, {
      ...req,
      status: "consumed",
      issuedToken: null,
    });
    return { status: "approved", token, tokenId, label };
  }

  return { status: "expired" };
}
