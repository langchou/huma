/**
 * Zero-dependency Protobuf wire-format reader, writer, and lossless field patcher
 * for Antigravity Desktop & CLI native metadata (`SummariesState`, `CascadeTrajectorySummary`,
 * and `TrajectoryMetadata`).
 *
 * Unknown fields and wire bytes are preserved verbatim so Antigravity version upgrades
 * never lose undocumented fields during cross-machine workspace/projectId remapping.
 */

export type ProtoWireType = 0 | 1 | 2 | 5;

export interface ProtoField {
  fieldNumber: number;
  wireType: ProtoWireType;
  /** Unsigned 64-bit varint value (wireType === 0). */
  varint?: bigint;
  /** Raw bytes payload (wireType === 1, 2, or 5). */
  bytes?: Uint8Array;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: false });

export function writeVarint(value: bigint | number): Uint8Array {
  let v = typeof value === "bigint" ? BigInt.asUintN(64, value) : BigInt.asUintN(64, BigInt(Math.trunc(value)));
  const out: number[] = [];
  while (v >= 0x80n) {
    out.push(Number((v & 0x7fn) | 0x80n));
    v >>= 7n;
  }
  out.push(Number(v));
  return new Uint8Array(out);
}

export function readVarint(
  buf: Uint8Array,
  offset: number,
): { value: bigint; nextOffset: number } {
  let value = 0n;
  let shift = 0n;
  let i = offset;
  while (i < buf.byteLength) {
    const byte = buf[i]!;
    i += 1;
    if (shift > 63n) {
      throw new Error(`Protobuf varint overflow at offset ${offset}`);
    }
    value |= BigInt(byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) {
      return { value, nextOffset: i };
    }
    shift += 7n;
  }
  throw new Error(`Truncated protobuf varint at offset ${offset}`);
}

export function parseProtoFields(data: Uint8Array): ProtoField[] {
  const fields: ProtoField[] = [];
  let offset = 0;

  while (offset < data.byteLength) {
    const tagRes = readVarint(data, offset);
    offset = tagRes.nextOffset;
    const tag = tagRes.value;
    const wireType = Number(tag & 7n);
    const fieldNumber = Number(tag >> 3n);

    if (fieldNumber <= 0) {
      throw new Error(`Invalid protobuf field number ${fieldNumber} at offset ${offset}`);
    }

    if (wireType === 0) {
      const valRes = readVarint(data, offset);
      offset = valRes.nextOffset;
      fields.push({ fieldNumber, wireType: 0, varint: valRes.value });
    } else if (wireType === 1) {
      if (offset + 8 > data.byteLength) {
        throw new Error(`Truncated 64-bit protobuf field #${fieldNumber}`);
      }
      fields.push({ fieldNumber, wireType: 1, bytes: data.slice(offset, offset + 8) });
      offset += 8;
    } else if (wireType === 2) {
      const lenRes = readVarint(data, offset);
      offset = lenRes.nextOffset;
      const len = Number(lenRes.value);
      if (!Number.isSafeInteger(len) || len < 0 || offset + len > data.byteLength) {
        throw new Error(`Invalid length-delimited protobuf field #${fieldNumber} (len=${len})`);
      }
      fields.push({ fieldNumber, wireType: 2, bytes: data.slice(offset, offset + len) });
      offset += len;
    } else if (wireType === 5) {
      if (offset + 4 > data.byteLength) {
        throw new Error(`Truncated 32-bit protobuf field #${fieldNumber}`);
      }
      fields.push({ fieldNumber, wireType: 5, bytes: data.slice(offset, offset + 4) });
      offset += 4;
    } else {
      throw new Error(`Unsupported protobuf wire type ${wireType} for field #${fieldNumber}`);
    }
  }

  return fields;
}

export function encodeProtoFields(fields: readonly ProtoField[]): Uint8Array {
  const chunks: Uint8Array[] = [];
  let totalLength = 0;

  const pushChunk = (chunk: Uint8Array): void => {
    chunks.push(chunk);
    totalLength += chunk.byteLength;
  };

  for (const field of fields) {
    const tag = (BigInt(field.fieldNumber) << 3n) | BigInt(field.wireType);
    pushChunk(writeVarint(tag));

    if (field.wireType === 0) {
      pushChunk(writeVarint(field.varint ?? 0n));
    } else if (field.wireType === 2) {
      const payload = field.bytes ?? new Uint8Array(0);
      pushChunk(writeVarint(payload.byteLength));
      pushChunk(payload);
    } else if (field.wireType === 1) {
      const payload = field.bytes ?? new Uint8Array(8);
      if (payload.byteLength !== 8) {
        throw new Error(`Protobuf fixed64 field #${field.fieldNumber} must be 8 bytes`);
      }
      pushChunk(payload);
    } else if (field.wireType === 5) {
      const payload = field.bytes ?? new Uint8Array(4);
      if (payload.byteLength !== 4) {
        throw new Error(`Protobuf fixed32 field #${field.fieldNumber} must be 4 bytes`);
      }
      pushChunk(payload);
    }
  }

  const out = new Uint8Array(totalLength);
  let cursor = 0;
  for (const chunk of chunks) {
    out.set(chunk, cursor);
    cursor += chunk.byteLength;
  }
  return out;
}

export function varintField(fieldNumber: number, value: bigint | number): ProtoField {
  return {
    fieldNumber,
    wireType: 0,
    varint: typeof value === "bigint" ? BigInt.asUintN(64, value) : BigInt.asUintN(64, BigInt(Math.trunc(value))),
  };
}

export function stringField(fieldNumber: number, value: string): ProtoField {
  return {
    fieldNumber,
    wireType: 2,
    bytes: textEncoder.encode(value),
  };
}

export function bytesField(fieldNumber: number, value: Uint8Array): ProtoField {
  return {
    fieldNumber,
    wireType: 2,
    bytes: value,
  };
}

export function readStringField(fields: readonly ProtoField[], fieldNumber: number): string | null {
  for (const f of fields) {
    if (f.fieldNumber === fieldNumber && f.wireType === 2 && f.bytes) {
      return textDecoder.decode(f.bytes);
    }
  }
  return null;
}

export function readBytesField(fields: readonly ProtoField[], fieldNumber: number): Uint8Array | null {
  for (const f of fields) {
    if (f.fieldNumber === fieldNumber && f.wireType === 2 && f.bytes) {
      return f.bytes;
    }
  }
  return null;
}

export function readVarintField(fields: readonly ProtoField[], fieldNumber: number): bigint | null {
  for (const f of fields) {
    if (f.fieldNumber === fieldNumber && f.wireType === 0 && f.varint !== undefined) {
      return f.varint;
    }
  }
  return null;
}

/** Encodes a `google.protobuf.Timestamp` message (`{ 1: seconds, 2: nanos }`). */
export function encodeProtobufTimestamp(isoOrDate?: string | Date | null): Uint8Array {
  let ms = Date.now();
  if (isoOrDate instanceof Date) {
    if (!Number.isNaN(isoOrDate.getTime())) {
      ms = isoOrDate.getTime();
    }
  } else if (typeof isoOrDate === "string" && isoOrDate.trim().length > 0) {
    const parsed = Date.parse(isoOrDate);
    if (!Number.isNaN(parsed)) {
      ms = parsed;
    }
  }

  const seconds = Math.floor(ms / 1000);
  const remMs = ms - seconds * 1000;
  const nanos = remMs * 1_000_000;

  const fields: ProtoField[] = [varintField(1, seconds)];
  if (nanos > 0) {
    fields.push(varintField(2, nanos));
  }
  return encodeProtoFields(fields);
}

/** Builds a minimal Antigravity `Workspace` message (`{ 1: workspaceFolderAbsoluteUri, 3: "" }`). */
export function buildWorkspaceMessage(workspaceUri: string): Uint8Array {
  return encodeProtoFields([stringField(1, workspaceUri), bytesField(3, new Uint8Array(0))]);
}

/**
 * Patches an existing Antigravity `Workspace` message in-place:
 * - field 1 (`workspaceFolderAbsoluteUri`) -> `newWorkspaceUri`
 * - field 2 (`gitRootAbsoluteUri`, if present as a `file://` URI) -> `newWorkspaceUri`
 * Preserves all other fields (e.g. field 3 git repo metadata, field 4 branch name).
 */
export function patchWorkspaceMessage(
  existingBytes: Uint8Array,
  newWorkspaceUri: string,
): Uint8Array {
  let fields: ProtoField[];
  try {
    fields = parseProtoFields(existingBytes);
  } catch {
    return buildWorkspaceMessage(newWorkspaceUri);
  }

  const out: ProtoField[] = [];
  let replacedField1 = false;
  for (const field of fields) {
    if (field.fieldNumber === 1 && field.wireType === 2) {
      if (!replacedField1) {
        out.push(stringField(1, newWorkspaceUri));
        replacedField1 = true;
      }
      continue;
    }
    if (field.fieldNumber === 2 && field.wireType === 2 && field.bytes) {
      const existingVal = textDecoder.decode(field.bytes);
      if (existingVal.startsWith("file://")) {
        out.push(stringField(2, newWorkspaceUri));
        continue;
      }
    }
    out.push(field);
  }

  if (!replacedField1) {
    out.unshift(stringField(1, newWorkspaceUri));
  }

  return encodeProtoFields(out);
}

function remapWorkspaceFieldEntries(
  existingWorkspacePayloads: readonly Uint8Array[],
  targetWorkspaceUris: readonly string[],
): Uint8Array[] {
  return targetWorkspaceUris.map((uri, idx) => {
    const template = existingWorkspacePayloads[idx] ?? existingWorkspacePayloads[0];
    return template ? patchWorkspaceMessage(template, uri) : buildWorkspaceMessage(uri);
  });
}

export interface PatchTrajectoryMetadataOptions {
  /** Target machine `file://` workspace URIs. Omit or pass empty array to leave existing workspaces untouched. */
  workspaceUris?: string[];
  /** Target machine Antigravity `projectId` (UUID, `"outside-of-project"`, or `"default-cli-project"`). */
  projectId?: string;
  /** Optional `cascade_id` (`conversationId`) override when synthesizing from empty bytes. */
  cascadeId?: string;
  /** Optional creation timestamp ISO string used only when synthesizing from empty bytes. */
  createdAtIso?: string;
}

/**
 * Wire-safely patches an Antigravity `TrajectoryMetadata` protobuf (`trajectory_metadata_blob.data`
 * in `conversations/<id>.db`, or field 17 of `CascadeTrajectorySummary`):
 * - field 1 (`workspaces` repeated `Workspace`): remaps `workspaceFolderAbsoluteUri` (and `gitRootAbsoluteUri`)
 * - field 7 (`workspaceUris` repeated string): replaces with `workspaceUris`
 * - field 18 (`projectId` string): replaces with `projectId`
 * All other fields (created timestamp, IDs, opaque blob #15, flags #25, etc.) are preserved verbatim.
 */
export function patchTrajectoryMetadataBlob(
  blobBytes: Uint8Array,
  options: PatchTrajectoryMetadataOptions,
): Uint8Array {
  const hasWorkspaces = Boolean(options.workspaceUris && options.workspaceUris.length > 0);
  const hasProjectId = options.projectId !== undefined;

  let fields: ProtoField[];
  if (blobBytes.byteLength === 0) {
    fields = [];
    if (options.createdAtIso) {
      fields.push(bytesField(2, encodeProtobufTimestamp(options.createdAtIso)));
    }
    if (options.cascadeId) {
      fields.push(stringField(6, options.cascadeId));
    }
    fields.push(varintField(25, 1));
  } else {
    fields = parseProtoFields(blobBytes);
  }

  const existingWorkspaces = fields
    .filter((f) => f.fieldNumber === 1 && f.wireType === 2 && f.bytes)
    .map((f) => f.bytes!);

  const patchedWorkspaces = hasWorkspaces
    ? remapWorkspaceFieldEntries(existingWorkspaces, options.workspaceUris!)
    : [];

  const out: ProtoField[] = [];
  let emittedWorkspaces = false;
  let emittedWorkspaceUris = false;
  let emittedProjectId = false;

  for (const field of fields) {
    if (hasWorkspaces && field.fieldNumber === 1 && field.wireType === 2) {
      if (!emittedWorkspaces) {
        for (const ws of patchedWorkspaces) {
          out.push(bytesField(1, ws));
        }
        emittedWorkspaces = true;
      }
      continue;
    }

    if (hasWorkspaces && field.fieldNumber === 7 && field.wireType === 2) {
      if (!emittedWorkspaceUris) {
        for (const uri of options.workspaceUris!) {
          out.push(stringField(7, uri));
        }
        emittedWorkspaceUris = true;
      }
      continue;
    }

    if (hasProjectId && field.fieldNumber === 18 && field.wireType === 2) {
      if (!emittedProjectId) {
        out.push(stringField(18, options.projectId!));
        emittedProjectId = true;
      }
      continue;
    }

    out.push(field);
  }

  if (hasWorkspaces && !emittedWorkspaces) {
    for (let i = patchedWorkspaces.length - 1; i >= 0; i -= 1) {
      out.unshift(bytesField(1, patchedWorkspaces[i]!));
    }
  }

  if (hasWorkspaces && !emittedWorkspaceUris) {
    for (const uri of options.workspaceUris!) {
      out.push(stringField(7, uri));
    }
  }

  if (hasProjectId && !emittedProjectId) {
    out.push(stringField(18, options.projectId!));
  }

  return encodeProtoFields(out);
}

/**
 * Strips heavy opaque field 15 from a `TrajectoryMetadata` blob before embedding it inside
 * `CascadeTrajectorySummary.field_17`, matching Antigravity Desktop's compact summary layout.
 */
export function stripOpaqueFieldsForSummaryMetadata(metadataBytes: Uint8Array): Uint8Array {
  try {
    const fields = parseProtoFields(metadataBytes);
    const filtered = fields.filter((f) => f.fieldNumber !== 15);
    return encodeProtoFields(filtered);
  } catch {
    return metadataBytes;
  }
}

export function mapCascadeRunStatusToEnum(status?: string | null): number {
  const upper = (status ?? "").trim().toUpperCase();
  if (upper === "CASCADE_RUN_STATUS_RUNNING" || upper === "RUNNING") {
    return 1; // Always restore archived/transferred sessions as IDLE so UI doesn't spin forever
  }
  if (upper === "CASCADE_RUN_STATUS_IDLE" || upper === "IDLE" || upper === "") {
    return 1;
  }
  return 1;
}

export interface PatchCascadeSummaryOptions {
  title?: string;
  workspaceUris?: string[];
  projectId?: string;
  patchedTrajectoryMetadata?: Uint8Array | null;
  statusEnum?: number;
}

/**
 * Wire-safely patches an existing `CascadeTrajectorySummary` protobuf (`raw_summary`):
 * - field 9 (`workspaces`): remaps workspace URIs to target machine
 * - field 17 (`trajectoryMetadata`): patches embedded metadata's workspace URIs & `projectId`
 * - field 5 (`status`): defaults to `1` (`CASCADE_RUN_STATUS_IDLE`) if `statusEnum` provided
 * - field 1 (`summary`/title) & field 15 (`annotations.title`): filled only if missing/empty
 * Preserves all other fields verbatim.
 */
export function patchCascadeTrajectorySummary(
  rawSummaryBytes: Uint8Array,
  options: PatchCascadeSummaryOptions,
): Uint8Array {
  const fields = parseProtoFields(rawSummaryBytes);
  const hasWorkspaces = Boolean(options.workspaceUris && options.workspaceUris.length > 0);
  const hasProjectId = options.projectId !== undefined;

  const existingWorkspaces = fields
    .filter((f) => f.fieldNumber === 9 && f.wireType === 2 && f.bytes)
    .map((f) => f.bytes!);

  const patchedWorkspaces = hasWorkspaces
    ? remapWorkspaceFieldEntries(existingWorkspaces, options.workspaceUris!)
    : [];

  const out: ProtoField[] = [];
  let emittedWorkspaces = false;
  let emittedMetadata = false;
  let emittedStatus = false;
  let hasTitleField = false;
  let hasAnnotationsField = false;

  for (const field of fields) {
    if (field.fieldNumber === 1 && field.wireType === 2 && field.bytes && field.bytes.byteLength > 0) {
      hasTitleField = true;
    }
    if (field.fieldNumber === 15 && field.wireType === 2 && field.bytes && field.bytes.byteLength > 0) {
      hasAnnotationsField = true;
    }

    if (options.statusEnum !== undefined && field.fieldNumber === 5 && field.wireType === 0) {
      if (!emittedStatus) {
        out.push(varintField(5, options.statusEnum));
        emittedStatus = true;
      }
      continue;
    }

    if (hasWorkspaces && field.fieldNumber === 9 && field.wireType === 2) {
      if (!emittedWorkspaces) {
        for (const ws of patchedWorkspaces) {
          out.push(bytesField(9, ws));
        }
        emittedWorkspaces = true;
      }
      continue;
    }

    if (field.fieldNumber === 17 && field.wireType === 2 && field.bytes) {
      if (!emittedMetadata) {
        const patchedMeta = patchTrajectoryMetadataBlob(field.bytes, {
          workspaceUris: options.workspaceUris,
          projectId: options.projectId,
        });
        out.push(bytesField(17, patchedMeta));
        emittedMetadata = true;
      }
      continue;
    }

    out.push(field);
  }

  if (!hasTitleField && options.title && options.title.trim().length > 0) {
    out.unshift(stringField(1, options.title.trim()));
  }

  if (options.statusEnum !== undefined && !emittedStatus) {
    out.push(varintField(5, options.statusEnum));
  }

  if (hasWorkspaces && !emittedWorkspaces) {
    for (const ws of patchedWorkspaces) {
      out.push(bytesField(9, ws));
    }
  }

  if (!hasAnnotationsField && options.title && options.title.trim().length > 0) {
    out.push(bytesField(15, encodeProtoFields([stringField(1, options.title.trim())])));
  }

  if (!emittedMetadata && (options.patchedTrajectoryMetadata || hasWorkspaces || hasProjectId)) {
    const baseMeta = options.patchedTrajectoryMetadata
      ? stripOpaqueFieldsForSummaryMetadata(options.patchedTrajectoryMetadata)
      : patchTrajectoryMetadataBlob(new Uint8Array(0), {
          workspaceUris: options.workspaceUris,
          projectId: options.projectId,
        });
    out.push(bytesField(17, baseMeta));
  }

  return encodeProtoFields(out);
}

export interface SynthesizeCascadeSummaryInput {
  title: string;
  stepCount: number;
  trajectoryId: string;
  cascadeId: string;
  createdAtIso: string;
  lastModifiedIso: string;
  lastUserInputIso?: string;
  lastUserInputStepIndex?: number;
  status?: string;
  workspaceUris: string[];
  projectId: string;
  patchedTrajectoryMetadata?: Uint8Array | null;
}

/**
 * Synthesizes a valid Antigravity 2.36 `CascadeTrajectorySummary` protobuf when `raw_summary.pb`
 * was not captured (e.g. legacy v0.2.3 commits).
 *
 * Verified field layout against real Antigravity Desktop `language_server` 2.36.0 & `agy` 1.5.20:
 * - 1: string title/summary
 * - 2: uint32 step_count
 * - 3: google.protobuf.Timestamp last_modified_time
 * - 4: string trajectory_id
 * - 5: enum status (1 = CASCADE_RUN_STATUS_IDLE)
 * - 7: google.protobuf.Timestamp created_time
 * - 9: repeated Workspace workspaces ({ 1: workspaceFolderAbsoluteUri, 3: "" })
 * - 10: google.protobuf.Timestamp last_user_input_time
 * - 15: Annotations ({ 1: title })
 * - 16: int32 last_user_input_step_index (omitted if < 0)
 * - 17: TrajectoryMetadata (patched with target workspaceUris + projectId)
 */
export function synthesizeCascadeTrajectorySummary(
  input: SynthesizeCascadeSummaryInput,
): Uint8Array {
  const fields: ProtoField[] = [];
  const trimmedTitle = input.title.trim();

  if (trimmedTitle.length > 0) {
    fields.push(stringField(1, trimmedTitle));
  }

  fields.push(varintField(2, Math.max(0, Math.trunc(input.stepCount))));
  fields.push(bytesField(3, encodeProtobufTimestamp(input.lastModifiedIso)));
  fields.push(stringField(4, input.trajectoryId || input.cascadeId));
  fields.push(varintField(5, mapCascadeRunStatusToEnum(input.status)));
  fields.push(bytesField(7, encodeProtobufTimestamp(input.createdAtIso)));

  for (const uri of input.workspaceUris) {
    fields.push(bytesField(9, buildWorkspaceMessage(uri)));
  }

  fields.push(
    bytesField(10, encodeProtobufTimestamp(input.lastUserInputIso ?? input.lastModifiedIso)),
  );

  if (trimmedTitle.length > 0) {
    fields.push(bytesField(15, encodeProtoFields([stringField(1, trimmedTitle)])));
  }

  if (
    typeof input.lastUserInputStepIndex === "number" &&
    Number.isFinite(input.lastUserInputStepIndex) &&
    input.lastUserInputStepIndex >= 0
  ) {
    fields.push(varintField(16, Math.trunc(input.lastUserInputStepIndex)));
  }

  const metaBytes = input.patchedTrajectoryMetadata
    ? stripOpaqueFieldsForSummaryMetadata(
        patchTrajectoryMetadataBlob(input.patchedTrajectoryMetadata, {
          workspaceUris: input.workspaceUris,
          projectId: input.projectId,
        }),
      )
    : patchTrajectoryMetadataBlob(new Uint8Array(0), {
        workspaceUris: input.workspaceUris,
        projectId: input.projectId,
        cascadeId: input.cascadeId,
        createdAtIso: input.createdAtIso,
      });

  fields.push(bytesField(17, metaBytes));
  return encodeProtoFields(fields);
}

/**
 * Extracts a conversation's raw `CascadeTrajectorySummary` bytes from `agyhub_summaries_proto.pb`
 * or `jetbox_summaries_proto.pb` (`SummariesState` field 1 map entry).
 */
export function extractRawSummaryFromSummariesProto(
  protoBytes: Uint8Array,
  conversationId: string,
): Uint8Array | null {
  if (protoBytes.byteLength === 0) {
    return null;
  }
  let topFields: ProtoField[];
  try {
    topFields = parseProtoFields(protoBytes);
  } catch {
    return null;
  }

  for (const field of topFields) {
    if (field.fieldNumber !== 1 || field.wireType !== 2 || !field.bytes) {
      continue;
    }
    try {
      const entryFields = parseProtoFields(field.bytes);
      const key = readStringField(entryFields, 1);
      if (key === conversationId) {
        return readBytesField(entryFields, 2);
      }
    } catch {
      continue;
    }
  }
  return null;
}

/**
 * Lists all `conversation_id` keys present in `SummariesState` field 1 (`agyhub_summaries_proto.pb`
 * or `jetbox_summaries_proto.pb`).
 */
export function listSummariesStateConversationIds(protoBytes: Uint8Array): string[] {
  if (protoBytes.byteLength === 0) {
    return [];
  }
  const topFields = parseProtoFields(protoBytes);
  const ids: string[] = [];
  for (const field of topFields) {
    if (field.fieldNumber !== 1 || field.wireType !== 2 || !field.bytes) {
      continue;
    }
    try {
      const entryFields = parseProtoFields(field.bytes);
      const key = readStringField(entryFields, 1);
      if (key) {
        ids.push(key);
      }
    } catch {
      continue;
    }
  }
  return ids;
}

export interface UpsertSummariesStateEntry {
  conversationId: string;
  rawSummary: Uint8Array;
  /** Unix timestamp in seconds for field 2 (`file_mod_time_unix_sec`). Defaults to current time. */
  modTimeUnixSec?: number;
  /**
   * Whether to write field 2 (`conversation_id -> file_mod_time_unix_sec`).
   * Desktop (`agyhub_summaries_proto.pb`) uses field 1 + field 2 (`true`);
   * CLI (`jetbox_summaries_proto.pb`) uses field 1 only (`false`).
   */
  includeModTimeMap?: boolean;
}

/**
 * Reads an existing `SummariesState` protobuf (`agyhub_summaries_proto.pb` or
 * `jetbox_summaries_proto.pb`), replaces or inserts the entry for `conversationId`,
 * and preserves all other conversations and unknown fields verbatim.
 */
export function upsertSummariesStateProto(
  existingBytes: Uint8Array | null,
  entry: UpsertSummariesStateEntry,
): Uint8Array {
  const includeModTimeMap = entry.includeModTimeMap !== false;
  const modTimeSec =
    typeof entry.modTimeUnixSec === "number" && Number.isFinite(entry.modTimeUnixSec)
      ? Math.max(0, Math.floor(entry.modTimeUnixSec))
      : Math.floor(Date.now() / 1000);

  const retainedFields: ProtoField[] = [];

  if (existingBytes && existingBytes.byteLength > 0) {
    const existingFields = parseProtoFields(existingBytes);
    for (const field of existingFields) {
      if ((field.fieldNumber === 1 || field.fieldNumber === 2) && field.wireType === 2 && field.bytes) {
        try {
          const mapEntryFields = parseProtoFields(field.bytes);
          const key = readStringField(mapEntryFields, 1);
          if (key === entry.conversationId) {
            // Replace this conversation's existing entry
            continue;
          }
        } catch {
          // Keep unparseable entry verbatim rather than dropping data
        }
      }
      retainedFields.push(field);
    }
  }

  // Append field 1 map entry: { 1: conversation_id, 2: CascadeTrajectorySummary }
  const summaryMapEntry = encodeProtoFields([
    stringField(1, entry.conversationId),
    bytesField(2, entry.rawSummary),
  ]);
  retainedFields.push(bytesField(1, summaryMapEntry));

  // Append field 2 map entry for Desktop: { 1: conversation_id, 2: int64 file_mod_time_unix_sec }
  if (includeModTimeMap) {
    const modTimeMapEntry = encodeProtoFields([
      stringField(1, entry.conversationId),
      varintField(2, modTimeSec),
    ]);
    retainedFields.push(bytesField(2, modTimeMapEntry));
  }

  return encodeProtoFields(retainedFields);
}
