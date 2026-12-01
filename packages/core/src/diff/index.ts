import { existsSync, readFileSync } from "node:fs";
import type { GitDiffFile, GitEngine } from "../git/engine.ts";
import {
  BlobPointerSchema,
  type MergeRecord,
  MergeRecordSchema,
  type ProjectMeta,
  ProjectMetaSchema,
  type SessionMeta,
  SessionMetaSchema,
  type Turn,
  TurnSchema,
  parseYamlWithSchema,
} from "../schema/index.ts";
import { type SgitPaths, toRepoAbsPath } from "../utils/paths.ts";

export type ChangeKind = "added" | "modified" | "deleted";

export interface TurnDiffEntry {
  kind: ChangeKind;
  projectFingerprint: string;
  sessionSlug: string;
  filename: string;
  path: string;
  before: Turn | null;
  after: Turn | null;
  contentPreview: string;
}

export interface ArtifactDiffEntry {
  kind: ChangeKind;
  projectFingerprint: string;
  sessionSlug: string;
  artifactName: string;
  path: string;
  isBlobPointer: boolean;
  beforeSizeBytes: number | null;
  afterSizeBytes: number | null;
  rawDiff?: string;
}

export interface SessionMetaFieldChange {
  field: string;
  before: unknown;
  after: unknown;
}

export interface SessionDiffEntry {
  projectFingerprint: string;
  sessionSlug: string;
  kind: ChangeKind;
  title: string;
  metaBefore: SessionMeta | null;
  metaAfter: SessionMeta | null;
  metaChanges: SessionMetaFieldChange[];
  turns: TurnDiffEntry[];
  artifacts: ArtifactDiffEntry[];
  contextChanged: boolean;
  contextDiff: string | null;
  mergesAdded: MergeRecord[];
}

export interface ProjectDiffEntry {
  fingerprint: string;
  kind: ChangeKind;
  metaBefore: ProjectMeta | null;
  metaAfter: ProjectMeta | null;
  sessions: SessionDiffEntry[];
}

export interface SemanticDiffResult {
  refA: string;
  refB: string;
  mergeBase: string | null;
  hasChanges: boolean;
  totalFilesChanged: number;
  projects: ProjectDiffEntry[];
  otherFiles: GitDiffFile[];
  rawDiff: string;
}

async function readTextAtTarget(
  git: GitEngine,
  paths: SgitPaths,
  ref: string | "WORKTREE",
  repoRelPath: string,
): Promise<string | null> {
  if (ref === "WORKTREE") {
    const abs = toRepoAbsPath(paths, repoRelPath);
    if (!existsSync(abs)) {
      return null;
    }
    try {
      return readFileSync(abs, "utf-8");
    } catch {
      return null;
    }
  }
  return git.showFileText(ref, repoRelPath);
}

async function readByteLengthAtTarget(
  git: GitEngine,
  paths: SgitPaths,
  ref: string | "WORKTREE",
  repoRelPath: string,
): Promise<number | null> {
  if (ref === "WORKTREE") {
    const abs = toRepoAbsPath(paths, repoRelPath);
    if (!existsSync(abs)) {
      return null;
    }
    try {
      return readFileSync(abs).byteLength;
    } catch {
      return null;
    }
  }
  const bytes = await git.showFileBytes(ref, repoRelPath);
  return bytes ? bytes.byteLength : null;
}

function statusToChangeKind(status: GitDiffFile["status"]): ChangeKind {
  if (status === "A" || status === "?") {
    return "added";
  }
  if (status === "D") {
    return "deleted";
  }
  return "modified";
}

function previewText(text: string, maxLen = 120): string {
  const oneLine = text.replace(/\s+/g, " ").trim();
  if (oneLine.length <= maxLen) {
    return oneLine;
  }
  return `${oneLine.slice(0, maxLen - 1)}…`;
}

function safeParseTurn(raw: string | null): Turn | null {
  if (!raw) {
    return null;
  }
  try {
    return TurnSchema.parse(JSON.parse(raw));
  } catch {
    return null;
  }
}

function safeParseSessionMeta(raw: string | null): SessionMeta | null {
  if (!raw) {
    return null;
  }
  try {
    return parseYamlWithSchema(raw, SessionMetaSchema);
  } catch {
    return null;
  }
}

function safeParseProjectMeta(raw: string | null): ProjectMeta | null {
  if (!raw) {
    return null;
  }
  try {
    return parseYamlWithSchema(raw, ProjectMetaSchema);
  } catch {
    return null;
  }
}

function safeParseMergeRecord(raw: string | null): MergeRecord | null {
  if (!raw) {
    return null;
  }
  try {
    return parseYamlWithSchema(raw, MergeRecordSchema);
  } catch {
    return null;
  }
}

function diffSessionMetaFields(
  before: SessionMeta | null,
  after: SessionMeta | null,
): SessionMetaFieldChange[] {
  if (!before || !after) {
    return [];
  }
  const fields: (keyof SessionMeta)[] = [
    "title",
    "sourceHarness",
    "sourceDevice",
    "codeCommitSha",
    "codeBranch",
    "tags",
  ];
  const changes: SessionMetaFieldChange[] = [];
  for (const field of fields) {
    const a = before[field];
    const b = after[field];
    if (JSON.stringify(a) !== JSON.stringify(b)) {
      changes.push({ field, before: a, after: b });
    }
  }
  return changes;
}

export async function computeSemanticDiff(
  git: GitEngine,
  paths: SgitPaths,
  options?: {
    refA?: string;
    refB?: string;
    projectFingerprint?: string;
    includeRaw?: boolean;
  },
): Promise<SemanticDiffResult> {
  const pathFilter = options?.projectFingerprint
    ? `projects/${options.projectFingerprint}`
    : undefined;

  const isWorktreeCompare = !options?.refB;
  const fromRef = options?.refA ?? "HEAD";
  const toRef: string | "WORKTREE" = options?.refB ?? "WORKTREE";

  const diffFilesMap = new Map<string, GitDiffFile>();
  const gitDiffFiles = await git.diffNameStatus(options?.refA, options?.refB, pathFilter);
  for (const file of gitDiffFiles) {
    diffFilesMap.set(file.path, file);
  }

  // Include untracked files when diffing against working tree
  if (isWorktreeCompare) {
    const st = await git.status();
    for (const f of st.files) {
      if (f.indexStatus === "?" && f.workTreeStatus === "?") {
        if (!pathFilter || f.path === pathFilter || f.path.startsWith(`${pathFilter}/`)) {
          if (!diffFilesMap.has(f.path)) {
            diffFilesMap.set(f.path, { status: "?", path: f.path });
          }
        }
      }
    }
  }

  const allFiles = Array.from(diffFilesMap.values()).sort((a, b) => a.path.localeCompare(b.path));
  const mergeBase =
    options?.refA && options?.refB ? await git.mergeBase(options.refA, options.refB) : null;
  const rawDiff =
    options?.includeRaw !== false
      ? await git.diffRaw(options?.refA, options?.refB, pathFilter)
      : "";

  const projectsMap = new Map<string, ProjectDiffEntry>();
  const sessionsMap = new Map<string, SessionDiffEntry>();
  const otherFiles: GitDiffFile[] = [];

  const getOrCreateProject = async (fp: string): Promise<ProjectDiffEntry> => {
    let entry = projectsMap.get(fp);
    if (!entry) {
      const projMetaPath = `projects/${fp}/project.yaml`;
      const [beforeRaw, afterRaw] = await Promise.all([
        readTextAtTarget(git, paths, fromRef, projMetaPath),
        readTextAtTarget(git, paths, toRef, projMetaPath),
      ]);
      const metaBefore = safeParseProjectMeta(beforeRaw);
      const metaAfter = safeParseProjectMeta(afterRaw);
      entry = {
        fingerprint: fp,
        kind: !metaBefore && metaAfter ? "added" : metaBefore && !metaAfter ? "deleted" : "modified",
        metaBefore,
        metaAfter,
        sessions: [],
      };
      projectsMap.set(fp, entry);
    }
    return entry;
  };

  const getOrCreateSession = async (fp: string, slug: string): Promise<SessionDiffEntry> => {
    const key = `${fp}/${slug}`;
    let entry = sessionsMap.get(key);
    if (!entry) {
      const metaPath = `projects/${fp}/sessions/${slug}/meta.yaml`;
      const [beforeRaw, afterRaw] = await Promise.all([
        readTextAtTarget(git, paths, fromRef, metaPath),
        readTextAtTarget(git, paths, toRef, metaPath),
      ]);
      const metaBefore = safeParseSessionMeta(beforeRaw);
      const metaAfter = safeParseSessionMeta(afterRaw);

      entry = {
        projectFingerprint: fp,
        sessionSlug: slug,
        kind: !metaBefore && metaAfter ? "added" : metaBefore && !metaAfter ? "deleted" : "modified",
        title: metaAfter?.title ?? metaBefore?.title ?? slug,
        metaBefore,
        metaAfter,
        metaChanges: diffSessionMetaFields(metaBefore, metaAfter),
        turns: [],
        artifacts: [],
        contextChanged: false,
        contextDiff: null,
        mergesAdded: [],
      };
      sessionsMap.set(key, entry);
      (await getOrCreateProject(fp)).sessions.push(entry);
    }
    return entry;
  };

  for (const file of allFiles) {
    const parts = file.path.split("/");
    if (parts[0] !== "projects" || parts.length < 3) {
      otherFiles.push(file);
      continue;
    }

    const fp = parts[1]!;
    const sub = parts[2]!;
    const project = await getOrCreateProject(fp);

    if (sub === "project.yaml" && parts.length === 3) {
      project.kind = statusToChangeKind(file.status);
      continue;
    }

    if (sub === "sessions" && parts.length >= 5) {
      const slug = parts[3]!;
      const section = parts[4]!;
      const session = await getOrCreateSession(fp, slug);

      if (section === "meta.yaml" && parts.length === 5) {
        session.kind = statusToChangeKind(file.status);
        continue;
      }

      if (section === "turns" && parts.length === 6) {
        const filename = parts[5]!;
        const [beforeRaw, afterRaw] = await Promise.all([
          readTextAtTarget(git, paths, fromRef, file.path),
          readTextAtTarget(git, paths, toRef, file.path),
        ]);
        const before = safeParseTurn(beforeRaw);
        const after = safeParseTurn(afterRaw);
        session.turns.push({
          kind: statusToChangeKind(file.status),
          projectFingerprint: fp,
          sessionSlug: slug,
          filename,
          path: file.path,
          before,
          after,
          contentPreview: previewText(after?.content ?? before?.content ?? ""),
        });
        continue;
      }

      if (section === "artifacts" && parts.length >= 6) {
        const artifactName = parts.slice(5).join("/");
        const isBlobPointer = artifactName.endsWith(".sgit-blob.json");
        let beforeSizeBytes: number | null = null;
        let afterSizeBytes: number | null = null;

        if (isBlobPointer) {
          const [beforeRaw, afterRaw] = await Promise.all([
            readTextAtTarget(git, paths, fromRef, file.path),
            readTextAtTarget(git, paths, toRef, file.path),
          ]);
          try {
            if (beforeRaw) {
              beforeSizeBytes = BlobPointerSchema.parse(JSON.parse(beforeRaw)).sizeBytes;
            }
          } catch {
            // ignore
          }
          try {
            if (afterRaw) {
              afterSizeBytes = BlobPointerSchema.parse(JSON.parse(afterRaw)).sizeBytes;
            }
          } catch {
            // ignore
          }
        } else {
          [beforeSizeBytes, afterSizeBytes] = await Promise.all([
            readByteLengthAtTarget(git, paths, fromRef, file.path),
            readByteLengthAtTarget(git, paths, toRef, file.path),
          ]);
        }

        const fileDiff =
          !isBlobPointer && file.status !== "?"
            ? await git.diffRaw(options?.refA, options?.refB, file.path)
            : undefined;

        session.artifacts.push({
          kind: statusToChangeKind(file.status),
          projectFingerprint: fp,
          sessionSlug: slug,
          artifactName: isBlobPointer
            ? artifactName.slice(0, -".sgit-blob.json".length)
            : artifactName,
          path: file.path,
          isBlobPointer,
          beforeSizeBytes,
          afterSizeBytes,
          rawDiff: fileDiff && fileDiff.length > 0 ? fileDiff : undefined,
        });
        continue;
      }

      if (section === "context.md" && parts.length === 5) {
        session.contextChanged = true;
        session.contextDiff =
          file.status !== "?"
            ? await git.diffRaw(options?.refA, options?.refB, file.path)
            : await readTextAtTarget(git, paths, toRef, file.path);
        continue;
      }

      if (section === "merges" && parts.length === 6) {
        const afterRaw = await readTextAtTarget(git, paths, toRef, file.path);
        const mergeRecord = safeParseMergeRecord(afterRaw);
        if (mergeRecord) {
          session.mergesAdded.push(mergeRecord);
        }
        continue;
      }
    }

    otherFiles.push(file);
  }

  // Sort turns by sequence inside each session
  for (const project of projectsMap.values()) {
    for (const session of project.sessions) {
      session.turns.sort((a, b) => {
        const seqA = a.after?.sequence ?? a.before?.sequence ?? 0;
        const seqB = b.after?.sequence ?? b.before?.sequence ?? 0;
        if (seqA !== seqB) {
          return seqA - seqB;
        }
        return a.filename.localeCompare(b.filename);
      });
    }
    project.sessions.sort((a, b) => a.sessionSlug.localeCompare(b.sessionSlug));
  }

  return {
    refA: fromRef,
    refB: toRef,
    mergeBase,
    hasChanges: allFiles.length > 0,
    totalFilesChanged: allFiles.length,
    projects: Array.from(projectsMap.values()).sort((a, b) =>
      a.fingerprint.localeCompare(b.fingerprint),
    ),
    otherFiles,
    rawDiff,
  };
}
