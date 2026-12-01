import {
  createCipheriv,
  createDecipheriv,
  createHmac,
  randomBytes,
  scryptSync,
  timingSafeEqual,
} from "node:crypto";
import { gunzipSync, gzipSync } from "node:zlib";
import {
  deleteRemoteEncryptionSecret,
  getRemoteEncryptionSecret,
  type HumaPaths,
  type HumaRepository,
  setRemoteEncryptionSecret,
} from "@huma/core";

/**
 * Magic-byte framing headers for Huma object-bundle & blob payloads.
 *
 * Compression frame (`HUMACMP1`):
 *   [0..8)   8B ASCII magic "HUMACMP1"
 *   [8]      1B algorithm id (0x00 = raw/store, 0x01 = gzip)
 *   [9..)    compressed payload
 *
 * Encryption frame (`HUMAENC1`, wrapping inner payload / `HUMACMP1` frame):
 *   [0..8)   8B ASCII magic "HUMAENC1"
 *   [8]      1B format version (0x01)
 *   [9]      1B KDF id (0x01 = scrypt passphrase, 0x02 = raw 32-byte key + HMAC-SHA256 salt)
 *   [10..26) 16B random salt
 *   [26..34) 8B truncated key verifier: HMAC-SHA256(derivedKey, "huma-key-check")[0..8]
 *   [34..46) 12B random AES-256-GCM IV (nonce)
 *   [46..62) 16B AES-256-GCM authentication tag (with header [0..46) bound as AAD)
 *   [62..)   AES-256-GCM ciphertext
 */
export const COMPRESSION_MAGIC = "HUMACMP1";
export const ENCRYPTION_MAGIC = "HUMAENC1";

export const COMPRESSION_ALGO_NONE = 0x00;
export const COMPRESSION_ALGO_GZIP = 0x01;

export const ENCRYPTION_VERSION_V1 = 0x01;
export const ENCRYPTION_KDF_SCRYPT = 0x01;
export const ENCRYPTION_KDF_RAW_KEY = 0x02;

const MAGIC_BYTES_LEN = 8;
const CMP_HEADER_LEN = 9; // 8B magic + 1B algo

const SALT_LEN = 16;
const FRAME_VERIFIER_LEN = 8;
const MANIFEST_VERIFIER_LEN = 16;
const IV_LEN = 12;
const AUTH_TAG_LEN = 16;
const ENC_AAD_LEN = MAGIC_BYTES_LEN + 1 + 1 + SALT_LEN + FRAME_VERIFIER_LEN + IV_LEN; // 46B
const ENC_HEADER_LEN = ENC_AAD_LEN + AUTH_TAG_LEN; // 62B

const KEY_CHECK_DOMAIN = "huma-key-check";
const RAW_SUBKEY_DOMAIN = "huma-aes256gcm-subkey-v1";

const SCRYPT_OPTIONS = {
  N: 16384,
  r: 8,
  p: 1,
} as const;

const CMP_MAGIC_BUF = Buffer.from(COMPRESSION_MAGIC, "ascii");
const ENC_MAGIC_BUF = Buffer.from(ENCRYPTION_MAGIC, "ascii");

export type EncryptionSecretInput = string | Uint8Array;

export class StorageCodecError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "StorageCodecError";
  }
}

export class MissingEncryptionKeyError extends StorageCodecError {
  constructor(
    message = "Encrypted storage payload requires an encryption passphrase or key. Pass --passphrase, save a remote passphrase in credentials.json, or set HUMA_PASSPHRASE / HUMA_ENCRYPTION_KEY.",
  ) {
    super(message);
    this.name = "MissingEncryptionKeyError";
  }
}

export class WrongEncryptionKeyError extends StorageCodecError {
  constructor(
    message = "Incorrect encryption passphrase or key (key fingerprint mismatch). Check --passphrase or HUMA_PASSPHRASE / HUMA_ENCRYPTION_KEY.",
  ) {
    super(message);
    this.name = "WrongEncryptionKeyError";
  }
}

export class CiphertextIntegrityError extends StorageCodecError {
  constructor(
    message = "AES-256-GCM authentication failed: encrypted storage payload was tampered with or corrupted.",
  ) {
    super(message);
    this.name = "CiphertextIntegrityError";
  }
}

export interface ParsedEncryptionSecret {
  kdf: typeof ENCRYPTION_KDF_SCRYPT | typeof ENCRYPTION_KDF_RAW_KEY;
  secretBytes: Buffer;
}

export interface StoragePayloadInspection {
  format: "encrypted" | "compressed" | "raw";
  encrypted: boolean;
  compressed: boolean;
  version?: number;
  kdf?: number;
  compressionAlgo?: number;
}

export interface EncodeStoragePayloadOptions {
  /** Apply lossless gzip framing (`HUMACMP1`). Defaults to `true`. */
  compress?: boolean;
  /** Optional passphrase or 32-byte key (hex/base64/Uint8Array) for `HUMAENC1` AES-256-GCM encryption. */
  secret?: EncryptionSecretInput | null;
}

export interface DecodeStoragePayloadOptions {
  /** Optional passphrase or 32-byte key (hex/base64/Uint8Array) for `HUMAENC1` decryption. */
  secret?: EncryptionSecretInput | null;
}

function startsWithMagic(bytes: Uint8Array, magic: Buffer): boolean {
  if (bytes.byteLength < magic.byteLength) {
    return false;
  }
  for (let i = 0; i < magic.byteLength; i += 1) {
    if (bytes[i] !== magic[i]) {
      return false;
    }
  }
  return true;
}

export function hasCompressionMagic(bytes: Uint8Array): boolean {
  return startsWithMagic(bytes, CMP_MAGIC_BUF);
}

export function hasEncryptionMagic(bytes: Uint8Array): boolean {
  return startsWithMagic(bytes, ENC_MAGIC_BUF);
}

export function inspectStoragePayload(bytes: Uint8Array): StoragePayloadInspection {
  if (hasEncryptionMagic(bytes)) {
    return {
      format: "encrypted",
      encrypted: true,
      compressed: false,
      version: bytes[8],
      kdf: bytes[9],
    };
  }
  if (hasCompressionMagic(bytes)) {
    return {
      format: "compressed",
      encrypted: false,
      compressed: true,
      compressionAlgo: bytes[8],
    };
  }
  return {
    format: "raw",
    encrypted: false,
    compressed: false,
  };
}

/**
 * Normalizes an encryption secret input into either:
 * - A 32-byte raw key (`ENCRYPTION_KDF_RAW_KEY`) when provided as a 32-byte `Uint8Array`,
 *   `hex:<64-hex>`, `base64:<base64>`, a 64-char hex string, or canonical 44-char base64 key.
 * - A UTF-8 passphrase (`ENCRYPTION_KDF_SCRYPT`) for human passphrases.
 */
export function parseEncryptionSecret(secret: EncryptionSecretInput): ParsedEncryptionSecret {
  if (secret instanceof Uint8Array) {
    if (secret.byteLength !== 32) {
      throw new StorageCodecError(
        `Invalid raw encryption key length: expected 32 bytes, got ${secret.byteLength}.`,
      );
    }
    return {
      kdf: ENCRYPTION_KDF_RAW_KEY,
      secretBytes: Buffer.from(secret),
    };
  }

  const trimmed = secret.trim();
  if (!trimmed) {
    throw new MissingEncryptionKeyError("Encryption passphrase or key cannot be empty.");
  }

  if (trimmed.startsWith("hex:")) {
    const hexBody = trimmed.slice(4).trim();
    if (!/^[0-9a-fA-F]{64}$/.test(hexBody)) {
      throw new StorageCodecError(
        "Invalid hex encryption key: expected 64 hex characters (32 bytes) after 'hex:'.",
      );
    }
    return {
      kdf: ENCRYPTION_KDF_RAW_KEY,
      secretBytes: Buffer.from(hexBody, "hex"),
    };
  }

  if (trimmed.startsWith("base64:")) {
    const b64Body = trimmed.slice(7).trim();
    const decoded = Buffer.from(b64Body, "base64");
    if (decoded.byteLength !== 32) {
      throw new StorageCodecError(
        `Invalid base64 encryption key: expected 32 decoded bytes after 'base64:', got ${decoded.byteLength}.`,
      );
    }
    return {
      kdf: ENCRYPTION_KDF_RAW_KEY,
      secretBytes: decoded,
    };
  }

  if (/^[0-9a-fA-F]{64}$/.test(trimmed)) {
    return {
      kdf: ENCRYPTION_KDF_RAW_KEY,
      secretBytes: Buffer.from(trimmed, "hex"),
    };
  }

  if (/^[A-Za-z0-9+/]{43}=$/.test(trimmed)) {
    const decoded = Buffer.from(trimmed, "base64");
    if (decoded.byteLength === 32) {
      return {
        kdf: ENCRYPTION_KDF_RAW_KEY,
        secretBytes: decoded,
      };
    }
  }

  return {
    kdf: ENCRYPTION_KDF_SCRYPT,
    secretBytes: Buffer.from(trimmed, "utf-8"),
  };
}

/**
 * Derives a 256-bit (32-byte) symmetric key from a parsed secret and 16-byte salt.
 */
export function deriveEncryptionKey(
  secret: EncryptionSecretInput | ParsedEncryptionSecret,
  salt: Uint8Array,
): { key: Buffer; kdf: typeof ENCRYPTION_KDF_SCRYPT | typeof ENCRYPTION_KDF_RAW_KEY } {
  if (salt.byteLength !== SALT_LEN) {
    throw new StorageCodecError(`Invalid KDF salt length: expected ${SALT_LEN}, got ${salt.byteLength}.`);
  }

  const parsed =
    typeof secret === "object" && "kdf" in secret && "secretBytes" in secret
      ? secret
      : parseEncryptionSecret(secret);

  if (parsed.kdf === ENCRYPTION_KDF_RAW_KEY) {
    // Derive per-salt 256-bit subkey via HMAC-SHA256(masterKey, domain || salt)
    const subkey = createHmac("sha256", parsed.secretBytes)
      .update(RAW_SUBKEY_DOMAIN, "utf-8")
      .update(salt)
      .digest();
    return { key: subkey, kdf: ENCRYPTION_KDF_RAW_KEY };
  }

  const derived = scryptSync(parsed.secretBytes, salt, 32, SCRYPT_OPTIONS);
  return { key: derived, kdf: ENCRYPTION_KDF_SCRYPT };
}

function computeKeyCheckBytes(derivedKey: Uint8Array, length: number): Buffer {
  const full = createHmac("sha256", derivedKey).update(KEY_CHECK_DOMAIN, "utf-8").digest();
  return full.subarray(0, length);
}

/**
 * Computes a non-reversible truncated hex fingerprint `HMAC-SHA256(derivedKey, "huma-key-check")`.
 */
export function computeKeyVerifier(
  derivedKey: Uint8Array,
  byteLength = MANIFEST_VERIFIER_LEN,
): string {
  return computeKeyCheckBytes(derivedKey, byteLength).toString("hex");
}

/**
 * Creates a salted, non-reversible `keyHint` string for `manifest.json` (`v1:<kdfHex>:<saltHex>:<verifierHex>`)
 * so any device mounting the remote can verify its passphrase/key before downloading or pushing bundles.
 */
export function createManifestKeyHint(secret: EncryptionSecretInput): string {
  const salt = randomBytes(SALT_LEN);
  const { key, kdf } = deriveEncryptionKey(secret, salt);
  const verifierHex = computeKeyVerifier(key, MANIFEST_VERIFIER_LEN);
  const kdfHex = kdf.toString(16).padStart(2, "0");
  return `v1:${kdfHex}:${salt.toString("hex")}:${verifierHex}`;
}

/**
 * Verifies whether `secret` matches an existing `manifest.json` `keyHint`.
 */
export function verifyManifestKeyHint(secret: EncryptionSecretInput, keyHint: string): boolean {
  const parts = keyHint.trim().split(":");
  if (parts.length !== 4 || parts[0] !== "v1") {
    return false;
  }
  const [, kdfHex, saltHex, expectedVerifierHex] = parts;
  if (!kdfHex || !saltHex || !expectedVerifierHex) {
    return false;
  }
  const expectedKdf = Number.parseInt(kdfHex, 16);
  if (expectedKdf !== ENCRYPTION_KDF_SCRYPT && expectedKdf !== ENCRYPTION_KDF_RAW_KEY) {
    return false;
  }
  if (!/^[0-9a-fA-F]{32}$/.test(saltHex) || !/^[0-9a-fA-F]+$/.test(expectedVerifierHex)) {
    return false;
  }

  let parsed: ParsedEncryptionSecret;
  try {
    parsed = parseEncryptionSecret(secret);
  } catch {
    return false;
  }
  if (parsed.kdf !== expectedKdf) {
    return false;
  }

  const salt = Buffer.from(saltHex, "hex");
  const expectedVerifier = Buffer.from(expectedVerifierHex, "hex");
  const { key } = deriveEncryptionKey(parsed, salt);
  const actualVerifier = computeKeyCheckBytes(key, expectedVerifier.byteLength);
  if (actualVerifier.byteLength !== expectedVerifier.byteLength) {
    return false;
  }
  return timingSafeEqual(actualVerifier, expectedVerifier);
}

/**
 * Wraps `bytes` in a `HUMACMP1` lossless gzip compression frame.
 */
export function compressPayload(bytes: Uint8Array): Uint8Array {
  const compressed = gzipSync(bytes);
  const out = new Uint8Array(CMP_HEADER_LEN + compressed.byteLength);
  out.set(CMP_MAGIC_BUF, 0);
  out[8] = COMPRESSION_ALGO_GZIP;
  out.set(compressed, CMP_HEADER_LEN);
  return out;
}

/**
 * Unwraps a `HUMACMP1` compression frame, or returns `bytes` unchanged if unframed (legacy backward compatibility).
 */
export function decompressPayload(bytes: Uint8Array): Uint8Array {
  if (!hasCompressionMagic(bytes)) {
    return bytes;
  }
  if (bytes.byteLength < CMP_HEADER_LEN) {
    throw new StorageCodecError("Truncated HUMACMP1 compression header.");
  }
  const algo = bytes[8];
  const body = bytes.subarray(CMP_HEADER_LEN);
  if (algo === COMPRESSION_ALGO_NONE) {
    return new Uint8Array(body);
  }
  if (algo === COMPRESSION_ALGO_GZIP) {
    try {
      return new Uint8Array(gunzipSync(body));
    } catch (err) {
      throw new StorageCodecError(
        `Failed to decompress HUMACMP1 gzip payload: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }
  throw new StorageCodecError(`Unsupported HUMACMP1 compression algorithm: 0x${algo?.toString(16)}.`);
}

/**
 * Wraps `bytes` in a `HUMAENC1` AES-256-GCM authenticated encryption frame.
 */
export function encryptPayloadFrame(bytes: Uint8Array, secret: EncryptionSecretInput): Uint8Array {
  const salt = randomBytes(SALT_LEN);
  const iv = randomBytes(IV_LEN);
  const { key, kdf } = deriveEncryptionKey(secret, salt);
  const verifier = computeKeyCheckBytes(key, FRAME_VERIFIER_LEN);

  // Construct 46-byte authenticated header (bound as GCM AAD)
  const aadHeader = Buffer.allocUnsafe(ENC_AAD_LEN);
  ENC_MAGIC_BUF.copy(aadHeader, 0);
  aadHeader[8] = ENCRYPTION_VERSION_V1;
  aadHeader[9] = kdf;
  salt.copy(aadHeader, 10);
  verifier.copy(aadHeader, 26);
  iv.copy(aadHeader, 34);

  const cipher = createCipheriv("aes-256-gcm", key, iv, { authTagLength: AUTH_TAG_LEN });
  cipher.setAAD(aadHeader);
  const encryptedPart1 = cipher.update(bytes);
  const encryptedPart2 = cipher.final();
  const authTag = cipher.getAuthTag();

  const totalLen =
    ENC_HEADER_LEN + encryptedPart1.byteLength + encryptedPart2.byteLength;
  const out = new Uint8Array(totalLen);
  out.set(aadHeader, 0);
  out.set(authTag, ENC_AAD_LEN);
  out.set(encryptedPart1, ENC_HEADER_LEN);
  out.set(encryptedPart2, ENC_HEADER_LEN + encryptedPart1.byteLength);
  return out;
}

/**
 * Decrypts a `HUMAENC1` AES-256-GCM frame, distinguishing missing keys, wrong keys, and tampered ciphertexts.
 */
export function decryptPayloadFrame(
  bytes: Uint8Array,
  secret?: EncryptionSecretInput | null,
): Uint8Array {
  if (!hasEncryptionMagic(bytes)) {
    return bytes;
  }

  if (secret === undefined || secret === null || (typeof secret === "string" && !secret.trim())) {
    throw new MissingEncryptionKeyError();
  }

  if (bytes.byteLength < ENC_HEADER_LEN) {
    throw new CiphertextIntegrityError(
      `Truncated HUMAENC1 encryption frame: expected at least ${ENC_HEADER_LEN} bytes, got ${bytes.byteLength}.`,
    );
  }

  const version = bytes[8];
  if (version !== ENCRYPTION_VERSION_V1) {
    throw new StorageCodecError(`Unsupported HUMAENC1 frame version: 0x${version?.toString(16)}.`);
  }

  const kdf = bytes[9];
  if (kdf !== ENCRYPTION_KDF_SCRYPT && kdf !== ENCRYPTION_KDF_RAW_KEY) {
    throw new CiphertextIntegrityError(`Invalid or unsupported HUMAENC1 KDF id: 0x${kdf?.toString(16)}.`);
  }

  const parsedSecret = parseEncryptionSecret(secret);
  if (parsedSecret.kdf !== kdf) {
    throw new WrongEncryptionKeyError();
  }

  const salt = bytes.subarray(10, 26);
  const frameVerifier = bytes.subarray(26, 34);
  const iv = bytes.subarray(34, 46);
  const authTag = bytes.subarray(46, 62);
  const ciphertext = bytes.subarray(62);
  const aadHeader = bytes.subarray(0, ENC_AAD_LEN);

  const { key } = deriveEncryptionKey(parsedSecret, salt);
  const expectedVerifier = computeKeyCheckBytes(key, FRAME_VERIFIER_LEN);

  if (!timingSafeEqual(expectedVerifier, frameVerifier)) {
    throw new WrongEncryptionKeyError();
  }

  try {
    const decipher = createDecipheriv("aes-256-gcm", key, iv, { authTagLength: AUTH_TAG_LEN });
    decipher.setAAD(aadHeader);
    decipher.setAuthTag(authTag);
    const plainPart1 = decipher.update(ciphertext);
    const plainPart2 = decipher.final();
    const out = new Uint8Array(plainPart1.byteLength + plainPart2.byteLength);
    out.set(plainPart1, 0);
    out.set(plainPart2, plainPart1.byteLength);
    return out;
  } catch {
    throw new CiphertextIntegrityError();
  }
}

/**
 * Encodes an outgoing bundle or blob payload:
 * 1. Applies `HUMACMP1` lossless gzip compression by default (`compress !== false`).
 * 2. Optionally wraps in `HUMAENC1` AES-256-GCM authenticated encryption when `secret` is provided.
 */
export function encodeStoragePayload(
  bytes: Uint8Array,
  options?: EncodeStoragePayloadOptions,
): Uint8Array {
  const compress = options?.compress !== false;
  const inner = compress ? compressPayload(bytes) : bytes;

  const secret = options?.secret;
  if (secret !== undefined && secret !== null) {
    if (typeof secret === "string" && !secret.trim()) {
      throw new MissingEncryptionKeyError("Encryption passphrase or key cannot be empty.");
    }
    return encryptPayloadFrame(inner, secret);
  }

  return inner;
}

/**
 * Decodes an incoming bundle or blob payload with full backward compatibility:
 * - If framed with `HUMAENC1`: verifies passphrase/key & GCM tag, then unwraps inner `HUMACMP1` if present.
 * - If framed with `HUMACMP1`: decompresses gzip payload.
 * - Otherwise: returns raw legacy bytes unchanged (zero migration required).
 */
export function decodeStoragePayload(
  bytes: Uint8Array,
  options?: DecodeStoragePayloadOptions,
): Uint8Array {
  const afterDecrypt = hasEncryptionMagic(bytes)
    ? decryptPayloadFrame(bytes, options?.secret)
    : bytes;

  return hasCompressionMagic(afterDecrypt) ? decompressPayload(afterDecrypt) : afterDecrypt;
}

function toHumaPaths(target: HumaRepository | HumaPaths): HumaPaths {
  return "paths" in target ? target.paths : target;
}

/**
 * Saves a per-remote encryption passphrase/key in `~/.huma/credentials.json` (`0600` mode).
 * Works for all remote kinds (`cf-r2`, `rclone`, `webdav`, `s3`, `git`).
 */
export function setRemoteEncryptionPassphrase(
  target: HumaRepository | HumaPaths,
  remoteName: string,
  passphrase: string,
): void {
  setRemoteEncryptionSecret(toHumaPaths(target), remoteName.trim(), passphrase);
}

/**
 * Reads a saved per-remote encryption passphrase/key from `~/.huma/credentials.json`, if present.
 */
export function getRemoteEncryptionPassphrase(
  target: HumaRepository | HumaPaths,
  remoteName: string,
): string | null {
  return getRemoteEncryptionSecret(toHumaPaths(target), remoteName.trim());
}

/**
 * Deletes a saved per-remote encryption passphrase/key from `~/.huma/credentials.json`.
 */
export function deleteRemoteEncryptionPassphrase(
  target: HumaRepository | HumaPaths,
  remoteName: string,
): boolean {
  return deleteRemoteEncryptionSecret(toHumaPaths(target), remoteName.trim());
}

export interface ResolveEncryptionSecretOptions {
  explicitSecret?: EncryptionSecretInput | null;
  repo?: HumaRepository;
  paths?: HumaPaths;
  remoteName?: string;
}

/**
 * Resolves the active encryption secret in strict priority order:
 * 1. Explicit option/passphrase (`explicitSecret`)
 * 2. Per-remote credential in `~/.huma/credentials.json` (`encryption[remoteName]` or `remotes[remoteName].encryptionPassphrase`)
 * 3. Environment variable `HUMA_ENCRYPTION_KEY` or `HUMA_PASSPHRASE`
 */
export function resolveRemoteEncryptionSecret(
  options?: ResolveEncryptionSecretOptions,
): EncryptionSecretInput | null {
  const explicit = options?.explicitSecret;
  if (explicit instanceof Uint8Array) {
    return explicit;
  }
  if (typeof explicit === "string" && explicit.trim().length > 0) {
    return explicit.trim();
  }

  const paths = options?.paths ?? options?.repo?.paths;
  if (paths && options?.remoteName) {
    const stored = getRemoteEncryptionSecret(paths, options.remoteName.trim());
    if (stored) {
      return stored;
    }
  }

  const envKey = process.env.HUMA_ENCRYPTION_KEY?.trim();
  if (envKey) {
    return envKey;
  }

  const envPassphrase = process.env.HUMA_PASSPHRASE?.trim();
  if (envPassphrase) {
    return envPassphrase;
  }

  return null;
}

