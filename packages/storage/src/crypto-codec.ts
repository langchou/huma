import {
  createCipheriv,
  createDecipheriv,
  createHmac,
  randomBytes,
  scrypt,
  scryptSync,
  timingSafeEqual,
} from "node:crypto";
import { promisify } from "node:util";
import { gunzip, gunzipSync, gzip, gzipSync } from "node:zlib";
import {
  deleteRemoteEncryptionSecret,
  getRemoteEncryptionSecret,
  type HumaPaths,
  type HumaRepository,
  setRemoteEncryptionSecret,
} from "@huma/core";

const gzipAsync = promisify(gzip);
const gunzipAsync = promisify(gunzip);

function scryptAsync(
  password: Buffer,
  salt: Uint8Array,
  keylen: number,
  options: { N: number; r: number; p: number },
): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    scrypt(password, salt, keylen, options, (err, derivedKey) => {
      if (err) {
        reject(err);
      } else {
        resolve(derivedKey);
      }
    });
  });
}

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

/** Fast gzip level (~3x faster than default level 6 on multi-MB SQLite blobs with near-identical ratio). */
export const DEFAULT_GZIP_LEVEL = 4;
/** If gzip does not shrink below 96% of raw size, store raw (`0x00`) inside `HUMACMP1` to avoid bloat. */
export const INCOMPRESSIBLE_RATIO_THRESHOLD = 0.96;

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

/**
 * Derives a 256-bit (32-byte) symmetric key asynchronously from a parsed secret and 16-byte salt.
 * Offloads scrypt KDF to libuv worker threads so parallel blob encryptions scale across CPU cores.
 */
export async function deriveEncryptionKeyAsync(
  secret: EncryptionSecretInput | ParsedEncryptionSecret,
  salt: Uint8Array,
): Promise<{ key: Buffer; kdf: typeof ENCRYPTION_KDF_SCRYPT | typeof ENCRYPTION_KDF_RAW_KEY }> {
  if (salt.byteLength !== SALT_LEN) {
    throw new StorageCodecError(`Invalid KDF salt length: expected ${SALT_LEN}, got ${salt.byteLength}.`);
  }

  const parsed =
    typeof secret === "object" && "kdf" in secret && "secretBytes" in secret
      ? secret
      : parseEncryptionSecret(secret);

  if (parsed.kdf === ENCRYPTION_KDF_RAW_KEY) {
    const subkey = createHmac("sha256", parsed.secretBytes)
      .update(RAW_SUBKEY_DOMAIN, "utf-8")
      .update(salt)
      .digest();
    return { key: subkey, kdf: ENCRYPTION_KDF_RAW_KEY };
  }

  const derived = await scryptAsync(parsed.secretBytes, salt, 32, SCRYPT_OPTIONS);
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
 * Fast magic-byte sniff for already-compressed / incompressible binary formats
 * (PNG, JPEG, GIF, WebP, ZIP, GZIP, ZSTD, BZIP2, XZ, PDF, MP4/MOV) so compression
 * skips wasted CPU cycles and stores directly as `HUMACMP1` raw (`0x00`).
 */
export function isLikelyIncompressible(bytes: Uint8Array): boolean {
  const len = bytes.byteLength;
  if (len < 2) {
    return false;
  }

  const b0 = bytes[0]!;
  const b1 = bytes[1]!;

  // GZIP: 1F 8B
  if (b0 === 0x1f && b1 === 0x8b) {
    return true;
  }

  if (len >= 3) {
    const b2 = bytes[2]!;
    // JPEG: FF D8 FF
    if (b0 === 0xff && b1 === 0xd8 && b2 === 0xff) {
      return true;
    }
    // BZIP2: 42 5A 68 ("BZh")
    if (b0 === 0x42 && b1 === 0x5a && b2 === 0x68) {
      return true;
    }
  }

  if (len >= 4) {
    const b2 = bytes[2]!;
    const b3 = bytes[3]!;
    // PNG: 89 50 4E 47
    if (b0 === 0x89 && b1 === 0x50 && b2 === 0x4e && b3 === 0x47) {
      return true;
    }
    // GIF: 47 49 46 38 ("GIF8")
    if (b0 === 0x47 && b1 === 0x49 && b2 === 0x46 && b3 === 0x38) {
      return true;
    }
    // ZIP: 50 4B 03 04
    if (b0 === 0x50 && b1 === 0x4b && b2 === 0x03 && b3 === 0x04) {
      return true;
    }
    // ZSTD: 28 B5 2F FD
    if (b0 === 0x28 && b1 === 0xb5 && b2 === 0x2f && b3 === 0xfd) {
      return true;
    }
    // PDF: 25 50 44 46 ("%PDF")
    if (b0 === 0x25 && b1 === 0x50 && b2 === 0x44 && b3 === 0x46) {
      return true;
    }
  }

  // XZ: FD 37 7A 58 5A
  if (
    len >= 5 &&
    b0 === 0xfd &&
    b1 === 0x37 &&
    bytes[2] === 0x7a &&
    bytes[3] === 0x58 &&
    bytes[4] === 0x5a
  ) {
    return true;
  }

  // MP4 / MOV ISO BMFF: ....ftyp (66 74 79 70 at offset 4)
  if (
    len >= 8 &&
    bytes[4] === 0x66 &&
    bytes[5] === 0x74 &&
    bytes[6] === 0x79 &&
    bytes[7] === 0x70
  ) {
    return true;
  }

  // WebP: RIFF....WEBP (52 49 46 46 at 0..3, 57 45 42 50 at 8..11)
  if (
    len >= 12 &&
    b0 === 0x52 &&
    b1 === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return true;
  }

  return false;
}

function frameCompressionPayload(algo: number, body: Uint8Array): Uint8Array {
  const out = new Uint8Array(CMP_HEADER_LEN + body.byteLength);
  out.set(CMP_MAGIC_BUF, 0);
  out[8] = algo;
  out.set(body, CMP_HEADER_LEN);
  return out;
}

/**
 * Wraps `bytes` in a `HUMACMP1` lossless compression frame.
 * Skips gzip and stores raw (`0x00`) for already-compressed magic headers or when gzip
 * fails to achieve at least 4% savings (`compressed.byteLength >= bytes.byteLength * 0.96`).
 */
export function compressPayload(bytes: Uint8Array): Uint8Array {
  if (bytes.byteLength === 0 || isLikelyIncompressible(bytes)) {
    return frameCompressionPayload(COMPRESSION_ALGO_NONE, bytes);
  }
  const compressed = gzipSync(bytes, { level: DEFAULT_GZIP_LEVEL });
  if (compressed.byteLength >= bytes.byteLength * INCOMPRESSIBLE_RATIO_THRESHOLD) {
    return frameCompressionPayload(COMPRESSION_ALGO_NONE, bytes);
  }
  return frameCompressionPayload(COMPRESSION_ALGO_GZIP, compressed);
}

/**
 * Async version of `compressPayload`, running gzip level 4 on native worker threads.
 */
export async function compressPayloadAsync(bytes: Uint8Array): Promise<Uint8Array> {
  if (bytes.byteLength === 0 || isLikelyIncompressible(bytes)) {
    return frameCompressionPayload(COMPRESSION_ALGO_NONE, bytes);
  }
  const compressed = await gzipAsync(bytes, { level: DEFAULT_GZIP_LEVEL });
  if (compressed.byteLength >= bytes.byteLength * INCOMPRESSIBLE_RATIO_THRESHOLD) {
    return frameCompressionPayload(COMPRESSION_ALGO_NONE, bytes);
  }
  return frameCompressionPayload(COMPRESSION_ALGO_GZIP, compressed);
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
 * Async version of `decompressPayload`, running gunzip on native worker threads.
 */
export async function decompressPayloadAsync(bytes: Uint8Array): Promise<Uint8Array> {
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
      return new Uint8Array(await gunzipAsync(body));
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
 * Async version of `encryptPayloadFrame`, offloading scrypt KDF onto native worker threads.
 */
export async function encryptPayloadFrameAsync(
  bytes: Uint8Array,
  secret: EncryptionSecretInput,
): Promise<Uint8Array> {
  const salt = randomBytes(SALT_LEN);
  const iv = randomBytes(IV_LEN);
  const { key, kdf } = await deriveEncryptionKeyAsync(secret, salt);
  const verifier = computeKeyCheckBytes(key, FRAME_VERIFIER_LEN);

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
 * Async version of `decryptPayloadFrame`, offloading scrypt KDF onto native worker threads.
 */
export async function decryptPayloadFrameAsync(
  bytes: Uint8Array,
  secret?: EncryptionSecretInput | null,
): Promise<Uint8Array> {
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

  const { key } = await deriveEncryptionKeyAsync(parsedSecret, salt);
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
 * Async version of `encodeStoragePayload` for parallel multi-core compression + encryption:
 * 1. Applies `HUMACMP1` compression (`level: 4` on native worker threads, skipping incompressible formats).
 * 2. Optionally wraps in `HUMAENC1` AES-256-GCM authenticated encryption (async scrypt KDF).
 */
export async function encodeStorageObjectAsync(
  bytes: Uint8Array,
  options?: EncodeStoragePayloadOptions,
): Promise<Uint8Array> {
  const compress = options?.compress !== false;
  const inner = compress ? await compressPayloadAsync(bytes) : bytes;

  const secret = options?.secret;
  if (secret !== undefined && secret !== null) {
    if (typeof secret === "string" && !secret.trim()) {
      throw new MissingEncryptionKeyError("Encryption passphrase or key cannot be empty.");
    }
    return encryptPayloadFrameAsync(inner, secret);
  }

  return inner;
}

/**
 * Decodes an incoming bundle or blob payload with full backward compatibility:
 * - If framed with `HUMAENC1`: verifies passphrase/key & GCM tag, then unwraps inner `HUMACMP1` if present.
 * - If framed with `HUMACMP1`: decompresses gzip payload (or unwraps `0x00` raw payload).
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

/**
 * Async version of `decodeStoragePayload` for parallel multi-core decryption + decompression.
 */
export async function decodeStorageObjectAsync(
  bytes: Uint8Array,
  options?: DecodeStoragePayloadOptions,
): Promise<Uint8Array> {
  const afterDecrypt = hasEncryptionMagic(bytes)
    ? await decryptPayloadFrameAsync(bytes, options?.secret)
    : bytes;

  return hasCompressionMagic(afterDecrypt) ? decompressPayloadAsync(afterDecrypt) : afterDecrypt;
}

export const encodeStoragePayloadAsync = encodeStorageObjectAsync;
export const decodeStoragePayloadAsync = decodeStorageObjectAsync;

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

