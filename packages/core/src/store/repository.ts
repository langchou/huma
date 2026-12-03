import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { hostname } from "node:os";
import { dirname, join, normalize, posix } from "node:path";
import { computeSemanticDiff, type SemanticDiffResult } from "../diff/index.ts";
import {
  isMacOsTccProtectedPath,
  type ProjectIdentity,
  resolveProjectIdentity,
} from "../fingerprint/index.ts";
import {
  type HandoffBundleOptions,
  type HandoffBundleResult,
  type HistoricalArtifact,
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "../handoff/index.ts";
import {
  type BranchInfo,
  type GitCommitEntry,
  GitEngine,
  type GitStatusFile,
  type TagInfo,
} from "../git/engine.ts";
import {
  type BlobPointer,
  BlobPointerSchema,
  computeTurnId,
  type DevicePaths,
  DevicePathsSchema,
  formatTurnFilename,
  type HarnessConfigEntry,
  type HarnessType,
  type MergeRecord,
  MergeRecordSchema,
  parseYamlWithSchema,
  type ProjectMeta,
  ProjectMetaSchema,
  type RepoConfig,
  RepoConfigSchema,
  type SessionMeta,
  SessionMetaSchema,
  type HumaConfig,
  HumaConfigSchema,
  stringifyYaml,
  type TokenUsage,
  type ToolCall,
  type Turn,
  type TurnRole,
  TurnSchema,
  type TurnStatus,
  type TurnType,
} from "../schema/index.ts";
import { generateDefaultDeviceId, sha256Hex, shortHash, slugify } from "../utils/hash.ts";
import {
  createHumaPaths,
  DEFAULT_BLOB_THRESHOLD_BYTES,
  getBlobCacheAbsPath,
  getBlobStorageKey,
  getProjectMetaRelPath,
  getProjectRelDir,
  getSessionArtifactsRelDir,
  getSessionContextRelPath,
  getSessionMergesRelDir,
  getSessionMetaRelPath,
  getSessionRelDir,
  getSessionTurnsRelDir,
  GLOBAL_PROJECT_FINGERPRINT,
  HUMA_SCHEMA_VERSION,
  type HumaPaths,
  toRepoAbsPath,
} from "../utils/paths.ts";

export class HumaNotInitializedError extends Error {
  readonly humaHome: string;

  constructor(humaHome: string) {
    super(`huma is not initialized at "${humaHome}". Run "huma init" first.`);
    this.name = "HumaNotInitializedError";
    this.humaHome = humaHome;
  }
}

export interface InitOptions {
  defaultBranch?: string;
  deviceId?: string;
  deviceName?: string;
  blobThresholdBytes?: number;
  detectedHarnesses?: Partial<Record<HarnessType, HarnessConfigEntry>>;
  authorName?: string;
  authorEmail?: string;
}

export interface InitResult {
  alreadyInitialized: boolean;
  paths: HumaPaths;
  config: HumaConfig;
  repoConfig: RepoConfig;
  headCommit: string | null;
}

export interface ProjectSummary {
  meta: ProjectMeta;
  sessionCount: number;
  localPaths: string[];
}

export interface SessionSummary {
  projectFingerprint: string;
  projectName: string;
  meta: SessionMeta;
  turnCount: number;
  artifactCount: number;
  mergeCount: number;
  lastTurnAt: string | null;
}

export interface LightweightSessionRecord {
  projectFingerprint: string;
  meta: SessionMeta;
  turnCount: number;
}

export interface SessionDetail {
  projectFingerprint: string;
  meta: SessionMeta;
  turns: Turn[];
  artifacts: string[];
  context: string;
  merges: MergeRecord[];
}

export interface CreateSessionInput {
  projectFingerprint?: string;
  cwd?: string | null;
  title: string;
  slug?: string;
  sourceHarness?: HarnessType;
  sourceConversationId?: string | null;
  tags?: string[];
  metadata?: Record<string, unknown>;
  initialContext?: string;
}

export interface ImportArtifactInput {
  relativeName: string;
  content: Uint8Array | string;
  mimeType?: string;
}

export interface ImportSessionInput {
  projectFingerprint?: string;
  cwd?: string | null;
  title: string;
  slug?: string;
  sourceHarness: HarnessType;
  sourceConversationId: string | null;
  tags?: string[];
  metadata?: Record<string, unknown>;
  createdAt?: string;
  updatedAt?: string;
  turns: AppendTurnInput[];
  artifacts?: ImportArtifactInput[];
  contextMarkdown?: string;
}

export interface ImportSessionResult {
  action: "created" | "updated" | "unchanged";
  projectFingerprint: string;
  session: SessionMeta;
  turnsAdded: number;
  artifactsWritten: number;
  contextUpdated: boolean;
}

export interface AppendTurnInput {
  id?: string;
  sequence?: number;
  stepIndex?: number | null;
  role: TurnRole;
  type?: TurnType;
  sourceHarness?: HarnessType;
  sourceDevice?: string;
  createdAt?: string;
  model?: string | null;
  status?: TurnStatus;
  content: string;
  thinking?: string | null;
  toolCalls?: ToolCall[];
  usage?: TokenUsage;
  parentTurnId?: string | null;
  metadata?: Record<string, unknown>;
}

export interface WriteArtifactResult {
  relativeName: string;
  repoRelPath: string;
  storedAsBlobPointer: boolean;
  sizeBytes: number;
  pointer?: BlobPointer;
}

export interface PendingChangeSummary {
  totalFiles: number;
  byProject: Record<
    string,
    {
      turns: number;
      artifacts: number;
      metadata: number;
      context: number;
      other: number;
      files: GitStatusFile[];
    }
  >;
  otherFiles: GitStatusFile[];
}

export interface HumaStatusResult {
  humaHome: string;
  deviceId: string;
  branch: string | null;
  headCommit: string | null;
  headShortSha: string | null;
  isClean: boolean;
  currentProject: ProjectIdentity | null;
  currentProjectRegistered: boolean;
  currentProjectSessions: number;
  totalProjects: number;
  totalSessions: number;
  pending: PendingChangeSummary;
  detectedHarnesses: Partial<Record<HarnessType, HarnessConfigEntry>>;
}

export interface CommitOptions {
  message?: string;
  cwd?: string | null;
  projectFingerprint?: string;
  sessionSlug?: string;
  all?: boolean;
  allowEmpty?: boolean;
  note?: string;
}

export interface CommitResult {
  committed: boolean;
  reason?: "nothing_to_commit";
  sha: string | null;
  shortSha: string | null;
  branch: string | null;
  message: string;
  filesCommitted: number;
  projectFingerprint: string | null;
  sessionSlug: string | null;
}

export interface CheckpointOptions {
  name?: string;
  message?: string;
  cwd?: string | null;
  projectFingerprint?: string;
  sessionSlug?: string;
}

export interface CheckpointResult {
  checkpointName: string;
  tagName: string;
  sha: string;
  shortSha: string;
  branch: string | null;
  message: string;
  projectFingerprint: string | null;
  sessionSlug: string | null;
}

export interface HumaLogEntry extends GitCommitEntry {
  checkpoints: string[];
  branches: string[];
  trailers: Record<string, string>;
  projectsTouched: string[];
  sessionsTouched: string[];
}

export class HumaRepository {
  readonly paths: HumaPaths;
  readonly git: GitEngine;

  constructor(options?: { humaHome?: string }) {
    this.paths = createHumaPaths(options?.humaHome);
    this.git = new GitEngine(this.paths.repoDir);
  }

  isInitialized(): boolean {
    return existsSync(this.paths.configPath) && this.git.isInitialized();
  }

  ensureInitialized(): void {
    if (!this.isInitialized()) {
      throw new HumaNotInitializedError(this.paths.home);
    }
  }

  async init(options?: InitOptions): Promise<InitResult> {
    const now = new Date().toISOString();
    mkdirSync(this.paths.home, { recursive: true });
    mkdirSync(this.paths.blobsCacheDir, { recursive: true });

    if (this.isInitialized()) {
      const config = this.loadConfig();
      if (options?.detectedHarnesses) {
        const mergedHarnesses: Partial<Record<HarnessType, HarnessConfigEntry>> = {
          ...config.harnesses,
        };
        for (const [rawId, incoming] of Object.entries(options.detectedHarnesses)) {
          if (!incoming) continue;
          const harnessId = rawId as HarnessType;
          const existing = config.harnesses[harnessId];
          mergedHarnesses[harnessId] = {
            ...incoming,
            // Never clobber an explicit user-configured enabled flag (especially enabled: false) on re-init
            enabled: typeof existing?.enabled === "boolean" ? existing.enabled : incoming.enabled,
          };
        }
        const updated = HumaConfigSchema.parse({
          ...config,
          harnesses: mergedHarnesses,
          updatedAt: now,
        });
        this.saveConfig(updated);
      }
      return {
        alreadyInitialized: true,
        paths: this.paths,
        config: this.loadConfig(),
        repoConfig: this.loadRepoConfig(),
        headCommit: await this.git.getHeadCommit(),
      };
    }

    const defaultBranch = options?.defaultBranch ?? "main";
    const deviceName = options?.deviceName ?? hostname();
    const deviceId = options?.deviceId ?? generateDefaultDeviceId(deviceName);

    await this.git.init({
      defaultBranch,
      authorName: options?.authorName,
      authorEmail: options?.authorEmail,
    });

    const config = HumaConfigSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      deviceId,
      deviceName,
      defaultBranch,
      autoSync: false,
      harnesses: options?.detectedHarnesses ?? {},
      createdAt: now,
      updatedAt: now,
    });
    this.saveConfig(config);

    if (!existsSync(this.paths.devicePathsPath)) {
      const devicePaths = DevicePathsSchema.parse({
        schemaVersion: HUMA_SCHEMA_VERSION,
        projects: {},
      });
      this.saveDevicePaths(devicePaths);
    }

    const repoConfig = RepoConfigSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      blobThresholdBytes: options?.blobThresholdBytes ?? DEFAULT_BLOB_THRESHOLD_BYTES,
      createdAt: now,
    });
    writeFileSync(this.paths.repoConfigPath, `${JSON.stringify(repoConfig, null, 2)}\n`, "utf-8");

    const gitattributesPath = join(this.paths.repoDir, ".gitattributes");
    if (!existsSync(gitattributesPath)) {
      writeFileSync(
        gitattributesPath,
        ["*.json text eol=lf", "*.yaml text eol=lf", "*.md text eol=lf", ""].join("\n"),
        "utf-8",
      );
    }

    // Bootstrap _global project directory
    const globalMetaAbs = toRepoAbsPath(this.paths, getProjectMetaRelPath(GLOBAL_PROJECT_FINGERPRINT));
    mkdirSync(dirname(globalMetaAbs), { recursive: true });
    mkdirSync(
      toRepoAbsPath(this.paths, posix.join(getProjectRelDir(GLOBAL_PROJECT_FINGERPRINT), "sessions")),
      { recursive: true },
    );

    const globalMeta = ProjectMetaSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      fingerprint: GLOBAL_PROJECT_FINGERPRINT,
      name: "Global Sessions",
      kind: "global",
      gitRootCommit: null,
      gitRemoteUrl: null,
      harnesses: [],
      createdAt: now,
      updatedAt: now,
    });
    writeFileSync(globalMetaAbs, stringifyYaml(globalMeta), "utf-8");

    await this.git.stageAll();
    const hasChanges = await this.git.hasStagedChanges();
    let headCommit = await this.git.getHeadCommit();
    if (hasChanges || !headCommit) {
      const committed = await this.git.commit(
        `huma: initialize session repository\n\nHuma-Device: ${config.deviceId}`,
      );
      headCommit = committed.sha;
    }

    return {
      alreadyInitialized: false,
      paths: this.paths,
      config,
      repoConfig,
      headCommit,
    };
  }

  loadConfig(): HumaConfig {
    this.ensureInitialized();
    const raw = readFileSync(this.paths.configPath, "utf-8");
    return HumaConfigSchema.parse(JSON.parse(raw));
  }

  saveConfig(config: HumaConfig): void {
    const validated = HumaConfigSchema.parse(config);
    mkdirSync(dirname(this.paths.configPath), { recursive: true });
    writeFileSync(this.paths.configPath, `${JSON.stringify(validated, null, 2)}\n`, "utf-8");
  }

  loadRepoConfig(): RepoConfig {
    this.ensureInitialized();
    const raw = readFileSync(this.paths.repoConfigPath, "utf-8");
    return RepoConfigSchema.parse(JSON.parse(raw));
  }

  loadDevicePaths(): DevicePaths {
    if (!existsSync(this.paths.devicePathsPath)) {
      return DevicePathsSchema.parse({ schemaVersion: HUMA_SCHEMA_VERSION, projects: {} });
    }
    const raw = readFileSync(this.paths.devicePathsPath, "utf-8");
    return DevicePathsSchema.parse(JSON.parse(raw));
  }

  saveDevicePaths(devicePaths: DevicePaths): void {
    const validated = DevicePathsSchema.parse(devicePaths);
    mkdirSync(dirname(this.paths.devicePathsPath), { recursive: true });
    writeFileSync(this.paths.devicePathsPath, `${JSON.stringify(validated, null, 2)}\n`, "utf-8");
  }

  recordDevicePath(identity: ProjectIdentity): void {
    if (!identity.rootPath || identity.fingerprint === GLOBAL_PROJECT_FINGERPRINT) {
      return;
    }
    const dp = this.loadDevicePaths();
    const now = new Date().toISOString();
    const existing = dp.projects[identity.fingerprint];
    const pathsSet = new Set<string>(existing?.paths ?? []);
    pathsSet.add(identity.rootPath);

    dp.projects[identity.fingerprint] = {
      primaryPath: identity.rootPath,
      paths: Array.from(pathsSet).sort(),
      name: identity.name,
      lastAccessedAt: now,
    };
    this.saveDevicePaths(dp);
  }

  async ensureProject(
    identityOrCwd?: ProjectIdentity | string | null,
    harness?: HarnessType,
  ): Promise<{ project: ProjectMeta; identity: ProjectIdentity; created: boolean }> {
    this.ensureInitialized();

    const identity =
      identityOrCwd && typeof identityOrCwd === "object"
        ? identityOrCwd
        : await resolveProjectIdentity(identityOrCwd);

    const metaRel = getProjectMetaRelPath(identity.fingerprint);
    const metaAbs = toRepoAbsPath(this.paths, metaRel);
    const sessionsAbs = toRepoAbsPath(
      this.paths,
      posix.join(getProjectRelDir(identity.fingerprint), "sessions"),
    );

    const now = new Date().toISOString();
    let created = false;
    let project: ProjectMeta;

    if (existsSync(metaAbs)) {
      project = parseYamlWithSchema(readFileSync(metaAbs, "utf-8"), ProjectMetaSchema);
      const harnessesSet = new Set<HarnessType>(project.harnesses);
      if (harness) {
        harnessesSet.add(harness);
      }

      const nextHarnesses = Array.from(harnessesSet).sort();
      const needsUpdate =
        JSON.stringify(nextHarnesses) !== JSON.stringify(project.harnesses) ||
        (identity.gitRemoteUrl && project.gitRemoteUrl !== identity.gitRemoteUrl) ||
        (identity.gitRootCommit && project.gitRootCommit !== identity.gitRootCommit);

      if (needsUpdate) {
        project = ProjectMetaSchema.parse({
          ...project,
          gitRootCommit: identity.gitRootCommit ?? project.gitRootCommit,
          gitRemoteUrl: identity.gitRemoteUrl ?? project.gitRemoteUrl,
          harnesses: nextHarnesses,
          updatedAt: now,
        });
        writeFileSync(metaAbs, stringifyYaml(project), "utf-8");
      }
    } else {
      created = true;
      mkdirSync(sessionsAbs, { recursive: true });
      project = ProjectMetaSchema.parse({
        schemaVersion: HUMA_SCHEMA_VERSION,
        fingerprint: identity.fingerprint,
        name: identity.name,
        kind: identity.kind,
        gitRootCommit: identity.gitRootCommit,
        gitRemoteUrl: identity.gitRemoteUrl,
        harnesses: harness ? [harness] : [],
        createdAt: now,
        updatedAt: now,
      });
      writeFileSync(metaAbs, stringifyYaml(project), "utf-8");
    }

    this.recordDevicePath(identity);
    return { project, identity, created };
  }

  getProject(fingerprint: string): ProjectMeta | null {
    this.ensureInitialized();
    const metaAbs = toRepoAbsPath(this.paths, getProjectMetaRelPath(fingerprint));
    let raw: string;
    try {
      raw = readFileSync(metaAbs, "utf-8");
    } catch {
      return null;
    }
    return parseYamlWithSchema(raw, ProjectMetaSchema);
  }

  listProjects(): ProjectSummary[] {
    this.ensureInitialized();
    if (!existsSync(this.paths.projectsDir)) {
      return [];
    }

    const dp = this.loadDevicePaths();
    const entries = readdirSync(this.paths.projectsDir, { withFileTypes: true });
    const projects: ProjectSummary[] = [];

    for (const entry of entries) {
      if (!entry.isDirectory()) {
        continue;
      }
      const fp = entry.name;
      const meta = this.getProject(fp);
      if (!meta) {
        continue;
      }
      const sessionsDir = toRepoAbsPath(this.paths, posix.join(getProjectRelDir(fp), "sessions"));
      let sessionCount = 0;
      if (existsSync(sessionsDir)) {
        for (const s of readdirSync(sessionsDir, { withFileTypes: true })) {
          if (s.isDirectory() && existsSync(join(sessionsDir, s.name, "meta.yaml"))) {
            sessionCount += 1;
          }
        }
      }
      projects.push({
        meta,
        sessionCount,
        localPaths: dp.projects[fp]?.paths ?? [],
      });
    }

    return projects.sort((a, b) => a.meta.fingerprint.localeCompare(b.meta.fingerprint));
  }

  async createSession(input: CreateSessionInput): Promise<SessionMeta> {
    this.ensureInitialized();
    const config = this.loadConfig();
    const harness: HarnessType = input.sourceHarness ?? "manual";

    let identity: ProjectIdentity;
    let projectFp: string;

    if (input.projectFingerprint) {
      projectFp = input.projectFingerprint;
      const existing = this.getProject(projectFp);
      if (existing) {
        identity = {
          fingerprint: existing.fingerprint,
          name: existing.name,
          kind: existing.kind,
          rootPath: null,
          gitRootCommit: existing.gitRootCommit,
          gitRemoteUrl: existing.gitRemoteUrl,
          rawGitRemoteUrl: existing.gitRemoteUrl,
          codeCommitSha: null,
          codeBranch: null,
        };
      } else {
        identity = {
          fingerprint: projectFp,
          name: projectFp,
          kind: projectFp === GLOBAL_PROJECT_FINGERPRINT ? "global" : "directory",
          rootPath: null,
          gitRootCommit: null,
          gitRemoteUrl: null,
          rawGitRemoteUrl: null,
          codeCommitSha: null,
          codeBranch: null,
        };
      }
      await this.ensureProject(identity, harness);
    } else {
      const ensured = await this.ensureProject(input.cwd ?? null, harness);
      identity = ensured.identity;
      projectFp = ensured.project.fingerprint;
    }

    const baseSlug = slugify(input.slug ?? input.title, "session", 48);
    let finalSlug = baseSlug;
    let sessionDirAbs = toRepoAbsPath(this.paths, getSessionRelDir(projectFp, finalSlug));
    if (existsSync(sessionDirAbs)) {
      finalSlug = `${baseSlug}-${shortHash(`${input.title}:${Date.now()}:${Math.random()}`, 6)}`;
      sessionDirAbs = toRepoAbsPath(this.paths, getSessionRelDir(projectFp, finalSlug));
    }

    const now = new Date().toISOString();
    mkdirSync(toRepoAbsPath(this.paths, getSessionTurnsRelDir(projectFp, finalSlug)), {
      recursive: true,
    });
    mkdirSync(toRepoAbsPath(this.paths, getSessionArtifactsRelDir(projectFp, finalSlug)), {
      recursive: true,
    });
    mkdirSync(toRepoAbsPath(this.paths, getSessionMergesRelDir(projectFp, finalSlug)), {
      recursive: true,
    });

    const sessionId = crypto.randomUUID();
    const meta = SessionMetaSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      id: sessionId,
      slug: finalSlug,
      title: input.title,
      sourceHarness: harness,
      sourceConversationId: input.sourceConversationId ?? null,
      sourceDevice: config.deviceId,
      codeCommitSha: identity.codeCommitSha,
      codeBranch: identity.codeBranch,
      tags: input.tags ?? [],
      metadata: input.metadata,
      createdAt: now,
      updatedAt: now,
    });

    writeFileSync(
      toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFp, finalSlug)),
      stringifyYaml(meta),
      "utf-8",
    );

    const contextContent =
      input.initialContext ??
      `# ${meta.title}\n\n- Session ID: \`${meta.id}\`\n- Source Harness: \`${meta.sourceHarness}\`\n- Source Device: \`${meta.sourceDevice}\`\n`;
    writeFileSync(
      toRepoAbsPath(this.paths, getSessionContextRelPath(projectFp, finalSlug)),
      contextContent,
      "utf-8",
    );

    return meta;
  }

  getSession(projectFingerprint: string, sessionSlug: string): SessionDetail | null {
    this.ensureInitialized();
    const metaAbs = toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug));
    if (!existsSync(metaAbs)) {
      return null;
    }

    const meta = parseYamlWithSchema(readFileSync(metaAbs, "utf-8"), SessionMetaSchema);

    // Read turns
    const turnsAbs = toRepoAbsPath(this.paths, getSessionTurnsRelDir(projectFingerprint, sessionSlug));
    const turns: Turn[] = [];
    if (existsSync(turnsAbs)) {
      const files = readdirSync(turnsAbs)
        .filter((f) => f.endsWith(".json"))
        .sort();
      for (const file of files) {
        const raw = readFileSync(join(turnsAbs, file), "utf-8");
        turns.push(TurnSchema.parse(JSON.parse(raw)));
      }
      turns.sort((a, b) => a.sequence - b.sequence || a.createdAt.localeCompare(b.createdAt));
    }

    // Read artifacts list (recursively)
    const artifactsAbs = toRepoAbsPath(
      this.paths,
      getSessionArtifactsRelDir(projectFingerprint, sessionSlug),
    );
    const artifacts = listFilesRecursive(artifactsAbs);

    // Read context
    const contextAbs = toRepoAbsPath(
      this.paths,
      getSessionContextRelPath(projectFingerprint, sessionSlug),
    );
    const context = existsSync(contextAbs) ? readFileSync(contextAbs, "utf-8") : "";

    // Read merge records
    const mergesAbs = toRepoAbsPath(this.paths, getSessionMergesRelDir(projectFingerprint, sessionSlug));
    const merges: MergeRecord[] = [];
    if (existsSync(mergesAbs)) {
      for (const file of readdirSync(mergesAbs).sort()) {
        if (!file.endsWith(".json") && !file.endsWith(".yaml") && !file.endsWith(".yml")) {
          continue;
        }
        const raw = readFileSync(join(mergesAbs, file), "utf-8");
        merges.push(
          file.endsWith(".json")
            ? MergeRecordSchema.parse(JSON.parse(raw))
            : parseYamlWithSchema(raw, MergeRecordSchema),
        );
      }
    }

    return {
      projectFingerprint,
      meta,
      turns,
      artifacts,
      context,
      merges,
    };
  }

  listSessionArtifacts(projectFingerprint: string, sessionSlug: string): string[] {
    this.ensureInitialized();
    const artifactsAbs = toRepoAbsPath(
      this.paths,
      getSessionArtifactsRelDir(projectFingerprint, sessionSlug),
    );
    return listFilesRecursive(artifactsAbs);
  }

  listSessions(options?: { projectFingerprint?: string; all?: boolean }): SessionSummary[] {
    this.ensureInitialized();

    const targetProjects: Array<{ fingerprint: string; name: string; projectAbsDir: string }> = [];
    const readProjectMetaDirect = (projDir: string): ProjectMeta | null => {
      try {
        return parseYamlWithSchema(readFileSync(join(projDir, "project.yaml"), "utf-8"), ProjectMetaSchema);
      } catch {
        return null;
      }
    };

    if (options?.projectFingerprint && !options.all) {
      const projAbs = join(this.paths.projectsDir, options.projectFingerprint);
      const meta = readProjectMetaDirect(projAbs);
      if (meta) {
        targetProjects.push({
          fingerprint: meta.fingerprint,
          name: meta.name,
          projectAbsDir: projAbs,
        });
      }
    } else {
      let projEntries;
      try {
        projEntries = readdirSync(this.paths.projectsDir, { withFileTypes: true });
      } catch {
        projEntries = null;
      }
      if (projEntries) {
        for (const projEntry of projEntries) {
          if (!projEntry.isDirectory()) {
            continue;
          }
          const projAbs = join(this.paths.projectsDir, projEntry.name);
          const meta = readProjectMetaDirect(projAbs);
          if (meta) {
            targetProjects.push({
              fingerprint: meta.fingerprint,
              name: meta.name,
              projectAbsDir: projAbs,
            });
          }
        }
      }
    }

    const summaries: SessionSummary[] = [];
    for (const proj of targetProjects) {
      const fp = proj.fingerprint;
      const sessionsAbs = join(proj.projectAbsDir, "sessions");
      let sessionEntries;
      try {
        sessionEntries = readdirSync(sessionsAbs, { withFileTypes: true });
      } catch {
        continue;
      }

      for (const entry of sessionEntries) {
        if (!entry.isDirectory()) {
          continue;
        }
        const sessionAbs = join(sessionsAbs, entry.name);
        let metaRaw: string;
        try {
          metaRaw = readFileSync(join(sessionAbs, "meta.yaml"), "utf-8");
        } catch {
          continue;
        }
        const meta = parseYamlWithSchema(metaRaw, SessionMetaSchema);

        const turnsAbs = join(sessionAbs, "turns");
        let turnCount = 0;
        let lastTurnFile: string | null = null;
        try {
          for (const file of readdirSync(turnsAbs)) {
            if (!file.endsWith(".json")) {
              continue;
            }
            turnCount += 1;
            if (lastTurnFile === null || compareTurnFilenames(file, lastTurnFile) > 0) {
              lastTurnFile = file;
            }
          }
        } catch {
          // turns directory absent or unreadable
        }

        const lastTurnAt =
          lastTurnFile !== null
            ? (peekTurnCreatedAt(join(turnsAbs, lastTurnFile)) ?? meta.updatedAt)
            : null;

        const artifactCount = countFilesRecursive(join(sessionAbs, "artifacts"));

        const mergesAbs = join(sessionAbs, "merges");
        let mergeCount = 0;
        try {
          for (const file of readdirSync(mergesAbs)) {
            if (file.endsWith(".json") || file.endsWith(".yaml") || file.endsWith(".yml")) {
              mergeCount += 1;
            }
          }
        } catch {
          // merges directory absent
        }

        summaries.push({
          projectFingerprint: fp,
          projectName: proj.name,
          meta,
          turnCount,
          artifactCount,
          mergeCount,
          lastTurnAt,
        });
      }
    }

    return summaries.sort((a, b) => b.meta.updatedAt.localeCompare(a.meta.updatedAt));
  }

  async appendTurn(
    projectFingerprint: string,
    sessionSlug: string,
    input: AppendTurnInput,
  ): Promise<{ turn: Turn; filename: string; relPath: string }> {
    this.ensureInitialized();
    const detail = this.getSession(projectFingerprint, sessionSlug);
    if (!detail) {
      throw new Error(`Session "${sessionSlug}" not found in project "${projectFingerprint}".`);
    }

    const config = this.loadConfig();
    const now = input.createdAt ?? new Date().toISOString();
    const maxSeq = detail.turns.reduce((acc, t) => Math.max(acc, t.sequence), 0);
    const sequence = input.sequence ?? maxSeq + 1;
    const sourceDevice = input.sourceDevice ?? config.deviceId;
    const sourceHarness = input.sourceHarness ?? detail.meta.sourceHarness;
    const turnType: TurnType = input.type ?? "message";
    const id =
      input.id ??
      computeTurnId({
        sequence,
        stepIndex: input.stepIndex ?? null,
        role: input.role,
        type: turnType,
        sourceHarness,
        sourceDevice,
        createdAt: now,
        content: input.content,
      });

    const parentTurnId =
      input.parentTurnId !== undefined
        ? input.parentTurnId
        : detail.turns[detail.turns.length - 1]?.id ?? null;

    const turn = TurnSchema.parse({
      schemaVersion: HUMA_SCHEMA_VERSION,
      id,
      sequence,
      stepIndex: input.stepIndex ?? null,
      role: input.role,
      type: turnType,
      sourceHarness,
      sourceDevice,
      createdAt: now,
      model: input.model ?? null,
      status: input.status ?? "completed",
      content: input.content,
      thinking: input.thinking ?? null,
      toolCalls: input.toolCalls,
      usage: input.usage,
      parentTurnId,
      metadata: input.metadata,
    });

    const filename = formatTurnFilename(turn.sequence, turn.sourceDevice, turn.id);
    const turnsRelDir = getSessionTurnsRelDir(projectFingerprint, sessionSlug);
    const relPath = posix.join(turnsRelDir, filename);
    const absPath = toRepoAbsPath(this.paths, relPath);

    mkdirSync(dirname(absPath), { recursive: true });
    writeFileSync(absPath, `${JSON.stringify(turn, null, 2)}\n`, "utf-8");

    // Touch session meta updatedAt
    const updatedMeta = SessionMetaSchema.parse({
      ...detail.meta,
      updatedAt: now,
    });
    writeFileSync(
      toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug)),
      stringifyYaml(updatedMeta),
      "utf-8",
    );

    return { turn, filename, relPath };
  }

  async writeArtifact(
    projectFingerprint: string,
    sessionSlug: string,
    relativeName: string,
    content: Uint8Array | string,
    options?: { mimeType?: string },
  ): Promise<WriteArtifactResult> {
    this.ensureInitialized();
    const detail = this.getSession(projectFingerprint, sessionSlug);
    if (!detail) {
      throw new Error(`Session "${sessionSlug}" not found in project "${projectFingerprint}".`);
    }

    const safeRel = sanitizeArtifactRelativePath(relativeName);
    const bytes = typeof content === "string" ? new TextEncoder().encode(content) : content;
    const repoConfig = this.loadRepoConfig();
    const artifactsRelDir = getSessionArtifactsRelDir(projectFingerprint, sessionSlug);
    const now = new Date().toISOString();

    const directRelPath = posix.join(artifactsRelDir, safeRel);
    const directAbsPath = toRepoAbsPath(this.paths, directRelPath);
    const pointerRelPath = posix.join(artifactsRelDir, `${safeRel}.huma-blob.json`);
    const pointerAbsPath = toRepoAbsPath(this.paths, pointerRelPath);

    let result: WriteArtifactResult;
    if (bytes.byteLength > repoConfig.blobThresholdBytes) {
      const digest = sha256Hex(bytes);
      const storageKey = getBlobStorageKey(digest);
      const cacheAbs = getBlobCacheAbsPath(this.paths, digest);
      mkdirSync(dirname(cacheAbs), { recursive: true });
      writeFileSync(cacheAbs, bytes);

      const pointer = BlobPointerSchema.parse({
        schemaVersion: HUMA_SCHEMA_VERSION,
        type: "huma-blob-pointer",
        sha256: digest,
        sizeBytes: bytes.byteLength,
        mimeType: options?.mimeType ?? null,
        originalFilename: safeRel,
        storageKey,
      });

      mkdirSync(dirname(pointerAbsPath), { recursive: true });
      writeFileSync(pointerAbsPath, `${JSON.stringify(pointer, null, 2)}\n`, "utf-8");

      // Remove stale inline file if the artifact previously crossed the blob threshold
      if (existsSync(directAbsPath)) {
        rmSync(directAbsPath, { force: true });
      }

      result = {
        relativeName: safeRel,
        repoRelPath: pointerRelPath,
        storedAsBlobPointer: true,
        sizeBytes: bytes.byteLength,
        pointer,
      };
    } else {
      mkdirSync(dirname(directAbsPath), { recursive: true });
      writeFileSync(directAbsPath, bytes);

      // Remove stale blob pointer if the artifact shrank below the blob threshold
      if (existsSync(pointerAbsPath)) {
        rmSync(pointerAbsPath, { force: true });
      }

      result = {
        relativeName: safeRel,
        repoRelPath: directRelPath,
        storedAsBlobPointer: false,
        sizeBytes: bytes.byteLength,
      };
    }

    const updatedMeta = SessionMetaSchema.parse({
      ...detail.meta,
      updatedAt: now,
    });
    writeFileSync(
      toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug)),
      stringifyYaml(updatedMeta),
      "utf-8",
    );

    return result;
  }

  readArtifact(
    projectFingerprint: string,
    sessionSlug: string,
    relativeName: string,
  ): { content: Uint8Array; isBlobPointer: boolean; pointer?: BlobPointer } | null {
    this.ensureInitialized();
    const safeRel = sanitizeArtifactRelativePath(relativeName);
    const artifactsRelDir = getSessionArtifactsRelDir(projectFingerprint, sessionSlug);

    // Prefer `.huma-blob.json` over inline file if a legacy commit left both behind
    const pointerAbs = toRepoAbsPath(
      this.paths,
      posix.join(artifactsRelDir, `${safeRel}.huma-blob.json`),
    );
    if (existsSync(pointerAbs) && statSync(pointerAbs).isFile()) {
      const pointer = BlobPointerSchema.parse(JSON.parse(readFileSync(pointerAbs, "utf-8")));
      const blobAbs = getBlobCacheAbsPath(this.paths, pointer.sha256);
      if (!existsSync(blobAbs)) {
        throw new Error(
          `Blob ${pointer.sha256} for artifact "${safeRel}" is not cached locally yet.`,
        );
      }
      return {
        content: new Uint8Array(readFileSync(blobAbs)),
        isBlobPointer: true,
        pointer,
      };
    }

    const directAbs = toRepoAbsPath(this.paths, posix.join(artifactsRelDir, safeRel));
    if (existsSync(directAbs) && statSync(directAbs).isFile()) {
      return {
        content: new Uint8Array(readFileSync(directAbs)),
        isBlobPointer: false,
      };
    }

    return null;
  }

  async updateContext(
    projectFingerprint: string,
    sessionSlug: string,
    markdown: string,
  ): Promise<string> {
    this.ensureInitialized();
    const detail = this.getSession(projectFingerprint, sessionSlug);
    if (!detail) {
      throw new Error(`Session "${sessionSlug}" not found in project "${projectFingerprint}".`);
    }

    const relPath = getSessionContextRelPath(projectFingerprint, sessionSlug);
    const absPath = toRepoAbsPath(this.paths, relPath);
    writeFileSync(absPath, markdown, "utf-8");

    const updatedMeta = SessionMetaSchema.parse({
      ...detail.meta,
      updatedAt: new Date().toISOString(),
    });
    writeFileSync(
      toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug)),
      stringifyYaml(updatedMeta),
      "utf-8",
    );

    return relPath;
  }

  async status(options?: { cwd?: string | null; all?: boolean }): Promise<HumaStatusResult> {
    this.ensureInitialized();
    const config = this.loadConfig();
    const [gitStatus, currentProject] = await Promise.all([
      this.git.status(),
      options?.cwd !== undefined ? resolveProjectIdentity(options.cwd) : Promise.resolve(null),
    ]);

    const projects = this.listProjects();
    const totalSessions = projects.reduce((sum, p) => sum + p.sessionCount, 0);
    const currentProjectSummary = currentProject
      ? projects.find((p) => p.meta.fingerprint === currentProject.fingerprint) ?? null
      : null;

    const pending = summarizePendingFiles(gitStatus.files);

    return {
      humaHome: this.paths.home,
      deviceId: config.deviceId,
      branch: gitStatus.branch,
      headCommit: gitStatus.headCommit,
      headShortSha: gitStatus.headCommit ? gitStatus.headCommit.slice(0, 7) : null,
      isClean: gitStatus.isClean,
      currentProject,
      currentProjectRegistered: currentProjectSummary !== null,
      currentProjectSessions: currentProjectSummary?.sessionCount ?? 0,
      totalProjects: projects.length,
      totalSessions,
      pending,
      detectedHarnesses: config.harnesses,
    };
  }

  async commit(options?: CommitOptions): Promise<CommitResult> {
    this.ensureInitialized();
    const config = this.loadConfig();

    let projectFingerprint = options?.projectFingerprint ?? null;
    let sessionSlug = options?.sessionSlug ?? null;

    if (!projectFingerprint && options?.cwd !== undefined) {
      const identity = await resolveProjectIdentity(options.cwd);
      projectFingerprint = identity.fingerprint;
    }

    // Optional quick manual turn via --note
    if (options?.note && options.note.trim().length > 0) {
      const ensured = await this.ensureProject(
        options.projectFingerprint
          ? {
              fingerprint: options.projectFingerprint,
              name: options.projectFingerprint,
              kind: options.projectFingerprint === GLOBAL_PROJECT_FINGERPRINT ? "global" : "directory",
              rootPath: null,
              gitRootCommit: null,
              gitRemoteUrl: null,
              rawGitRemoteUrl: null,
              codeCommitSha: null,
              codeBranch: null,
            }
          : options.cwd ?? null,
        "manual",
      );
      projectFingerprint = ensured.project.fingerprint;

      if (!sessionSlug) {
        const existingSessions = this.listSessions({ projectFingerprint });
        if (existingSessions[0]) {
          sessionSlug = existingSessions[0].meta.slug;
        } else {
          const created = await this.createSession({
            projectFingerprint,
            title: `${ensured.project.name} Notes`,
            slug: "notes",
            sourceHarness: "manual",
          });
          sessionSlug = created.slug;
        }
      } else if (!this.getSession(projectFingerprint, sessionSlug)) {
        const created = await this.createSession({
          projectFingerprint,
          title: sessionSlug,
          slug: sessionSlug,
          sourceHarness: "manual",
        });
        sessionSlug = created.slug;
      }

      await this.appendTurn(projectFingerprint, sessionSlug, {
        role: "user",
        type: "message",
        sourceHarness: "manual",
        content: options.note.trim(),
      });
    }

    // Stage target paths
    if (options?.all || (!projectFingerprint && !sessionSlug)) {
      await this.git.stageAll();
    } else if (projectFingerprint && sessionSlug) {
      const toStage = [
        getProjectMetaRelPath(projectFingerprint),
        getSessionRelDir(projectFingerprint, sessionSlug),
      ].filter((p) => existsSync(toRepoAbsPath(this.paths, p)));
      if (toStage.length > 0) {
        await this.git.stage(toStage);
      }
    } else if (projectFingerprint) {
      const projRel = getProjectRelDir(projectFingerprint);
      if (existsSync(toRepoAbsPath(this.paths, projRel))) {
        await this.git.stage([projRel]);
      }
    }

    const staged = await this.git.hasStagedChanges();
    const branch = await this.git.getCurrentBranch();

    if (!staged && !options?.allowEmpty) {
      return {
        committed: false,
        reason: "nothing_to_commit",
        sha: null,
        shortSha: null,
        branch,
        message: options?.message ?? "",
        filesCommitted: 0,
        projectFingerprint,
        sessionSlug,
      };
    }

    const cachedFilesRes = await this.git.exec(["diff", "--cached", "--name-only"]);
    const stagedFiles = cachedFilesRes.stdout
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);

    const subject =
      options?.message?.trim() ||
      buildAutoCommitSubject(stagedFiles, projectFingerprint, sessionSlug);

    const trailers = [`Huma-Device: ${config.deviceId}`];
    if (projectFingerprint) {
      trailers.push(`Huma-Project: ${projectFingerprint}`);
    }
    if (sessionSlug) {
      trailers.push(`Huma-Session: ${sessionSlug}`);
    }

    const fullMessage = `${subject}\n\n${trailers.join("\n")}`;
    const committed = await this.git.commit(fullMessage, { allowEmpty: options?.allowEmpty });

    return {
      committed: true,
      sha: committed.sha,
      shortSha: committed.shortSha,
      branch,
      message: subject,
      filesCommitted: stagedFiles.length,
      projectFingerprint,
      sessionSlug,
    };
  }

  async checkpoint(options?: CheckpointOptions): Promise<CheckpointResult> {
    this.ensureInitialized();
    const config = this.loadConfig();

    const now = new Date();
    const timestampLabel = now
      .toISOString()
      .replace(/[-:]/g, "")
      .replace(/\.\d+Z$/, "Z")
      .replace("T", "-");

    const rawName = options?.name?.trim() || (options?.message ? slugify(options.message, "", 32) : "");
    const baseName = rawName.length > 0 ? slugify(rawName, timestampLabel, 48) : timestampLabel;

    let tagName = `checkpoint/${baseName}`;
    const existingTag = await this.git.resolveRef(`refs/tags/${tagName}`);
    if (existingTag) {
      tagName = `checkpoint/${baseName}-${shortHash(`${baseName}:${Date.now()}`, 4)}`;
    }
    const checkpointName = tagName.slice("checkpoint/".length);

    let projectFingerprint = options?.projectFingerprint ?? null;
    if (!projectFingerprint && options?.cwd !== undefined) {
      const identity = await resolveProjectIdentity(options.cwd);
      if (this.getProject(identity.fingerprint)) {
        projectFingerprint = identity.fingerprint;
      }
    }

    const sessionSlug = options?.sessionSlug ?? null;
    const message = options?.message?.trim() || `checkpoint: ${checkpointName}`;

    // If tied to an existing session, record an explicit checkpoint turn
    if (projectFingerprint && sessionSlug && this.getSession(projectFingerprint, sessionSlug)) {
      await this.appendTurn(projectFingerprint, sessionSlug, {
        role: "system",
        type: "checkpoint",
        sourceHarness: "manual",
        content: message,
        metadata: {
          checkpointName,
          tagName,
        },
      });
    }

    await this.git.stageAll();

    const trailers = [`Huma-Device: ${config.deviceId}`, `Huma-Checkpoint: ${checkpointName}`];
    if (projectFingerprint) {
      trailers.push(`Huma-Project: ${projectFingerprint}`);
    }
    if (sessionSlug) {
      trailers.push(`Huma-Session: ${sessionSlug}`);
    }

    const fullCommitMessage = `checkpoint(${checkpointName}): ${message}\n\n${trailers.join("\n")}`;
    const committed = await this.git.commit(fullCommitMessage, { allowEmpty: true });
    await this.git.createAnnotatedTag(tagName, message, committed.sha);

    return {
      checkpointName,
      tagName,
      sha: committed.sha,
      shortSha: committed.shortSha,
      branch: await this.git.getCurrentBranch(),
      message,
      projectFingerprint,
      sessionSlug,
    };
  }

  async listCheckpoints(): Promise<TagInfo[]> {
    this.ensureInitialized();
    return this.git.listTags("checkpoint/*");
  }

  async resolveRef(ref: string): Promise<string> {
    this.ensureInitialized();
    const direct = await this.git.resolveRef(ref);
    if (direct) {
      return direct;
    }
    const asCheckpoint = await this.git.resolveRef(`refs/tags/checkpoint/${ref}`);
    if (asCheckpoint) {
      return asCheckpoint;
    }
    throw new Error(`Unable to resolve ref "${ref}" (checked branches, commits, and checkpoints).`);
  }

  async listBranches(): Promise<BranchInfo[]> {
    this.ensureInitialized();
    return this.git.listBranches();
  }

  async createBranch(
    name: string,
    options?: { fromRef?: string; checkout?: boolean },
  ): Promise<BranchInfo> {
    this.ensureInitialized();
    const startPoint = options?.fromRef ? await this.resolveRef(options.fromRef) : undefined;
    await this.git.createBranch(name, {
      startPoint,
      checkout: options?.checkout,
    });
    const branches = await this.git.listBranches();
    const created = branches.find((b) => b.name === name);
    if (!created) {
      throw new Error(`Branch "${name}" was created but could not be listed.`);
    }
    return created;
  }

  async switchBranch(name: string): Promise<BranchInfo> {
    this.ensureInitialized();
    await this.git.switchBranch(name);
    const branches = await this.git.listBranches();
    const current = branches.find((b) => b.name === name);
    if (!current) {
      throw new Error(`Switched to branch "${name}" but could not locate it.`);
    }
    return current;
  }

  async deleteBranch(name: string, force = false): Promise<void> {
    this.ensureInitialized();
    await this.git.deleteBranch(name, force);
  }

  async log(options?: {
    limit?: number;
    ref?: string;
    all?: boolean;
    projectFingerprint?: string;
  }): Promise<HumaLogEntry[]> {
    this.ensureInitialized();
    const resolvedRef = options?.ref ? await this.resolveRef(options.ref) : undefined;
    const pathFilter = options?.projectFingerprint
      ? getProjectRelDir(options.projectFingerprint)
      : undefined;

    const rawEntries = await this.git.log({
      limit: options?.limit,
      ref: resolvedRef,
      all: options?.all,
      pathFilter,
    });

    return rawEntries.map((entry) => {
      const checkpoints: string[] = [];
      const branches: string[] = [];

      for (const ref of entry.refs) {
        const cleaned = ref.replace(/^HEAD -> /, "").trim();
        if (cleaned.startsWith("tag: checkpoint/")) {
          checkpoints.push(cleaned.slice("tag: checkpoint/".length));
        } else if (cleaned.startsWith("tag: ")) {
          // non-checkpoint tag
        } else if (cleaned !== "HEAD") {
          branches.push(cleaned);
        }
      }

      const trailers = parseTrailers(entry.body);
      const projectsSet = new Set<string>();
      const sessionsSet = new Set<string>();

      for (const file of entry.files) {
        const parts = file.path.split("/");
        if (parts[0] === "projects" && parts[1]) {
          projectsSet.add(parts[1]);
          if (parts[2] === "sessions" && parts[3]) {
            sessionsSet.add(`${parts[1]}/${parts[3]}`);
          }
        }
      }

      return {
        ...entry,
        checkpoints,
        branches,
        trailers,
        projectsTouched: Array.from(projectsSet).sort(),
        sessionsTouched: Array.from(sessionsSet).sort(),
      };
    });
  }

  async logGraph(options?: {
    limit?: number;
    all?: boolean;
    projectFingerprint?: string;
  }): Promise<string> {
    this.ensureInitialized();
    const pathFilter = options?.projectFingerprint
      ? getProjectRelDir(options.projectFingerprint)
      : undefined;
    return this.git.logGraphText({
      limit: options?.limit,
      all: options?.all,
      pathFilter,
    });
  }

  async diff(options?: {
    refA?: string;
    refB?: string;
    projectFingerprint?: string;
    includeRaw?: boolean;
  }): Promise<SemanticDiffResult> {
    this.ensureInitialized();
    const resolvedA = options?.refA ? await this.resolveRef(options.refA) : undefined;
    const resolvedB = options?.refB ? await this.resolveRef(options.refB) : undefined;

    const result = await computeSemanticDiff(this.git, this.paths, {
      refA: resolvedA,
      refB: resolvedB,
      projectFingerprint: options?.projectFingerprint,
      includeRaw: options?.includeRaw,
    });

    return {
      ...result,
      refA: options?.refA ?? result.refA,
      refB: options?.refB ?? result.refB,
    };
  }

  /**
   * Lightweight session metadata index: reads only `meta.yaml` and counts turn files
   * without parsing every turn JSON. Used for O(N) live discovery and source lookups.
   */
  listSessionIndex(options?: {
    projectFingerprint?: string;
    all?: boolean;
  }): LightweightSessionRecord[] {
    this.ensureInitialized();
    const projects = this.listProjects();
    const targetProjects =
      options?.projectFingerprint && !options.all
        ? projects.filter((p) => p.meta.fingerprint === options.projectFingerprint)
        : projects;

    const records: LightweightSessionRecord[] = [];
    for (const proj of targetProjects) {
      const fp = proj.meta.fingerprint;
      const sessionsAbs = toRepoAbsPath(this.paths, posix.join(getProjectRelDir(fp), "sessions"));
      if (!existsSync(sessionsAbs)) {
        continue;
      }

      for (const entry of readdirSync(sessionsAbs, { withFileTypes: true })) {
        if (!entry.isDirectory()) {
          continue;
        }
        const metaAbs = toRepoAbsPath(this.paths, getSessionMetaRelPath(fp, entry.name));
        if (!existsSync(metaAbs)) {
          continue;
        }
        let meta: SessionMeta;
        try {
          meta = parseYamlWithSchema(readFileSync(metaAbs, "utf-8"), SessionMetaSchema);
        } catch {
          continue;
        }
        const turnsAbs = toRepoAbsPath(this.paths, getSessionTurnsRelDir(fp, entry.name));
        let turnCount = 0;
        if (existsSync(turnsAbs)) {
          for (const f of readdirSync(turnsAbs)) {
            if (f.endsWith(".json")) {
              turnCount += 1;
            }
          }
        }
        records.push({
          projectFingerprint: fp,
          meta,
          turnCount,
        });
      }
    }

    return records.sort((a, b) => b.meta.updatedAt.localeCompare(a.meta.updatedAt));
  }

  findSessionBySource(
    projectFingerprint: string,
    sourceHarness: HarnessType,
    sourceConversationId: string,
  ): SessionDetail | null {
    this.ensureInitialized();
    const sessions = this.listSessionIndex({ projectFingerprint });
    const match = sessions.find(
      (s) =>
        s.meta.sourceHarness === sourceHarness &&
        s.meta.sourceConversationId === sourceConversationId,
    );
    if (!match) {
      return null;
    }
    return this.getSession(projectFingerprint, match.meta.slug);
  }

  findSessionBySourceAcrossProjects(
    sourceHarness: HarnessType,
    sourceConversationId: string,
  ): SessionDetail | null {
    this.ensureInitialized();
    const sessions = this.listSessionIndex({ all: true });
    const match = sessions.find(
      (s) =>
        s.meta.sourceHarness === sourceHarness &&
        s.meta.sourceConversationId === sourceConversationId,
    );
    if (!match) {
      return null;
    }
    return this.getSession(match.projectFingerprint, match.meta.slug);
  }

  findSessionAcrossProjects(
    slugOrConversationId: string,
    preferredProjectFingerprint?: string,
  ): SessionDetail | null {
    this.ensureInitialized();
    const needle = slugOrConversationId.trim();
    if (!needle) {
      return null;
    }

    const searchIn = (projectFingerprint?: string): LightweightSessionRecord | undefined => {
      const candidates = this.listSessionIndex({
        projectFingerprint,
        all: !projectFingerprint,
      });
      return (
        candidates.find((s) => s.meta.slug === needle) ??
        candidates.find((s) => s.meta.sourceConversationId === needle) ??
        candidates.find((s) => s.meta.id === needle) ??
        candidates.find(
          (s) =>
            needle.length >= 6 &&
            ((s.meta.sourceConversationId && s.meta.sourceConversationId.startsWith(needle)) ||
              s.meta.id.startsWith(needle)),
        )
      );
    };

    const match =
      (preferredProjectFingerprint ? searchIn(preferredProjectFingerprint) : undefined) ??
      searchIn(undefined);
    if (!match) {
      return null;
    }
    return this.getSession(match.projectFingerprint, match.meta.slug);
  }

  async importSession(input: ImportSessionInput): Promise<ImportSessionResult> {
    this.ensureInitialized();
    const config = this.loadConfig();

    // If the live session's recorded project path no longer exists on disk (e.g. directory renamed)
    // or sits inside a macOS TCC-protected folder (which we must never probe via `existsSync`),
    // reuse an already-tracked project for this exact (sourceHarness, sourceConversationId) instead
    // of creating a duplicate directory-hash project.
    let targetProjectFingerprint = input.projectFingerprint;
    if (
      !targetProjectFingerprint &&
      input.sourceConversationId &&
      input.cwd &&
      (isMacOsTccProtectedPath(input.cwd) || !existsSync(input.cwd))
    ) {
      const relocated = this.findSessionBySourceAcrossProjects(
        input.sourceHarness,
        input.sourceConversationId,
      );
      if (relocated) {
        targetProjectFingerprint = relocated.projectFingerprint;
      }
    }

    const ensured = targetProjectFingerprint
      ? await this.ensureProject(
          this.getProject(targetProjectFingerprint)
            ? {
                fingerprint: targetProjectFingerprint,
                name: this.getProject(targetProjectFingerprint)!.name,
                kind: this.getProject(targetProjectFingerprint)!.kind,
                rootPath: null,
                gitRootCommit: this.getProject(targetProjectFingerprint)!.gitRootCommit,
                gitRemoteUrl: this.getProject(targetProjectFingerprint)!.gitRemoteUrl,
                rawGitRemoteUrl: this.getProject(targetProjectFingerprint)!.gitRemoteUrl,
                codeCommitSha: null,
                codeBranch: null,
              }
            : {
                fingerprint: targetProjectFingerprint,
                name: targetProjectFingerprint,
                kind:
                  targetProjectFingerprint === GLOBAL_PROJECT_FINGERPRINT ? "global" : "directory",
                rootPath: null,
                gitRootCommit: null,
                gitRemoteUrl: null,
                rawGitRemoteUrl: null,
                codeCommitSha: null,
                codeBranch: null,
              },
          input.sourceHarness,
        )
      : await this.ensureProject(input.cwd ?? null, input.sourceHarness);

    const projectFingerprint = ensured.project.fingerprint;
    const identity = ensured.identity;

    let existing: SessionDetail | null = null;
    if (input.sourceConversationId) {
      existing = this.findSessionBySource(
        projectFingerprint,
        input.sourceHarness,
        input.sourceConversationId,
      );
    }
    if (!existing && input.slug) {
      existing = this.getSession(projectFingerprint, input.slug);
    }

    let created = false;
    let sessionSlug: string;
    let currentMeta: SessionMeta;

    if (!existing) {
      created = true;
      const meta = await this.createSession({
        projectFingerprint,
        title: input.title,
        slug: input.slug,
        sourceHarness: input.sourceHarness,
        sourceConversationId: input.sourceConversationId,
        tags: input.tags,
        metadata: input.metadata,
        initialContext: input.contextMarkdown,
      });
      sessionSlug = meta.slug;

      // Preserve original timestamps / code info if supplied
      const patchedMeta = SessionMetaSchema.parse({
        ...meta,
        codeCommitSha: identity.codeCommitSha ?? meta.codeCommitSha,
        codeBranch: identity.codeBranch ?? meta.codeBranch,
        createdAt: input.createdAt ?? meta.createdAt,
        updatedAt: input.updatedAt ?? meta.updatedAt,
      });
      writeFileSync(
        toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug)),
        stringifyYaml(patchedMeta),
        "utf-8",
      );
      currentMeta = patchedMeta;
      existing = this.getSession(projectFingerprint, sessionSlug)!;
    } else {
      sessionSlug = existing.meta.slug;
      currentMeta = existing.meta;
    }

    // Deduplicate existing turns by ID and stepIndex
    const existingIds = new Set<string>(existing.turns.map((t) => t.id));
    const existingStepIndices = new Set<number>(
      existing.turns
        .map((t) => t.stepIndex)
        .filter((idx): idx is number => typeof idx === "number"),
    );

    let nextSeq = existing.turns.reduce((acc, t) => Math.max(acc, t.sequence), 0);
    let lastTurnId = existing.turns[existing.turns.length - 1]?.id ?? null;
    let turnsAdded = 0;

    for (const rawTurn of input.turns) {
      if (rawTurn.id && existingIds.has(rawTurn.id)) {
        continue;
      }
      if (typeof rawTurn.stepIndex === "number" && existingStepIndices.has(rawTurn.stepIndex)) {
        continue;
      }

      const seq = rawTurn.sequence ?? nextSeq + 1;
      const createdAt = rawTurn.createdAt ?? new Date().toISOString();
      const sourceDevice = rawTurn.sourceDevice ?? config.deviceId;
      const sourceHarness = rawTurn.sourceHarness ?? input.sourceHarness;
      const turnType = rawTurn.type ?? "message";
      const computedId =
        rawTurn.id ??
        computeTurnId({
          sequence: seq,
          stepIndex: rawTurn.stepIndex ?? null,
          role: rawTurn.role,
          type: turnType,
          sourceHarness,
          sourceDevice,
          createdAt,
          content: rawTurn.content,
        });

      if (existingIds.has(computedId)) {
        continue;
      }

      const turn = TurnSchema.parse({
        schemaVersion: HUMA_SCHEMA_VERSION,
        id: computedId,
        sequence: seq,
        stepIndex: rawTurn.stepIndex ?? null,
        role: rawTurn.role,
        type: turnType,
        sourceHarness,
        sourceDevice,
        createdAt,
        model: rawTurn.model ?? null,
        status: rawTurn.status ?? "completed",
        content: rawTurn.content,
        thinking: rawTurn.thinking ?? null,
        toolCalls: rawTurn.toolCalls,
        usage: rawTurn.usage,
        parentTurnId: rawTurn.parentTurnId !== undefined ? rawTurn.parentTurnId : lastTurnId,
        metadata: rawTurn.metadata,
      });

      const filename = formatTurnFilename(turn.sequence, turn.sourceDevice, turn.id);
      const relPath = posix.join(getSessionTurnsRelDir(projectFingerprint, sessionSlug), filename);
      const absPath = toRepoAbsPath(this.paths, relPath);
      mkdirSync(dirname(absPath), { recursive: true });
      writeFileSync(absPath, `${JSON.stringify(turn, null, 2)}\n`, "utf-8");

      existingIds.add(turn.id);
      if (typeof turn.stepIndex === "number") {
        existingStepIndices.add(turn.stepIndex);
      }
      nextSeq = Math.max(nextSeq, turn.sequence);
      lastTurnId = turn.id;
      turnsAdded += 1;
    }

    // Write only new or content-changed artifacts
    let artifactsWritten = 0;
    for (const art of input.artifacts ?? []) {
      const bytes =
        typeof art.content === "string" ? new TextEncoder().encode(art.content) : art.content;
      const incomingSha = sha256Hex(bytes);
      const currentArtSha = this.getExistingArtifactSha256(
        projectFingerprint,
        sessionSlug,
        art.relativeName,
      );
      if (currentArtSha === incomingSha) {
        continue;
      }
      await this.writeArtifact(projectFingerprint, sessionSlug, art.relativeName, bytes, {
        mimeType: art.mimeType,
      });
      artifactsWritten += 1;
    }

    // Update context.md only if changed
    let contextUpdated = false;
    if (input.contextMarkdown !== undefined) {
      const contextAbs = toRepoAbsPath(
        this.paths,
        getSessionContextRelPath(projectFingerprint, sessionSlug),
      );
      const existingContext = existsSync(contextAbs) ? readFileSync(contextAbs, "utf-8") : "";
      if (existingContext !== input.contextMarkdown) {
        writeFileSync(contextAbs, input.contextMarkdown, "utf-8");
        contextUpdated = true;
      }
    }

    // Update meta.yaml only if meaningful fields or contents changed (or restore original updatedAt after initial artifact writes)
    const mergedTags = Array.from(new Set([...currentMeta.tags, ...(input.tags ?? [])]));
    const mergedMetadata =
      input.metadata || currentMeta.metadata
        ? { ...(currentMeta.metadata ?? {}), ...(input.metadata ?? {}) }
        : undefined;

    const metaChanged =
      currentMeta.title !== input.title ||
      JSON.stringify(currentMeta.tags) !== JSON.stringify(mergedTags) ||
      JSON.stringify(currentMeta.metadata ?? null) !== JSON.stringify(mergedMetadata ?? null) ||
      (identity.codeCommitSha && currentMeta.codeCommitSha !== identity.codeCommitSha) ||
      (identity.codeBranch && currentMeta.codeBranch !== identity.codeBranch);

    if (
      (created && artifactsWritten > 0 && input.updatedAt) ||
      (!created && (turnsAdded > 0 || artifactsWritten > 0 || contextUpdated || metaChanged))
    ) {
      currentMeta = SessionMetaSchema.parse({
        ...currentMeta,
        title: input.title,
        tags: mergedTags,
        metadata: mergedMetadata,
        codeCommitSha: identity.codeCommitSha ?? currentMeta.codeCommitSha,
        codeBranch: identity.codeBranch ?? currentMeta.codeBranch,
        updatedAt: input.updatedAt ?? new Date().toISOString(),
      });
      writeFileSync(
        toRepoAbsPath(this.paths, getSessionMetaRelPath(projectFingerprint, sessionSlug)),
        stringifyYaml(currentMeta),
        "utf-8",
      );
    }

    const action: ImportSessionResult["action"] = created
      ? "created"
      : turnsAdded > 0 || artifactsWritten > 0 || contextUpdated || metaChanged
        ? "updated"
        : "unchanged";

    return {
      action,
      projectFingerprint,
      session: currentMeta,
      turnsAdded,
      artifactsWritten,
      contextUpdated,
    };
  }

  private getExistingArtifactSha256(
    projectFingerprint: string,
    sessionSlug: string,
    relativeName: string,
  ): string | null {
    const safeRel = sanitizeArtifactRelativePath(relativeName);
    const artifactsRelDir = getSessionArtifactsRelDir(projectFingerprint, sessionSlug);
    const directAbs = toRepoAbsPath(this.paths, posix.join(artifactsRelDir, safeRel));
    const pointerAbs = toRepoAbsPath(
      this.paths,
      posix.join(artifactsRelDir, `${safeRel}.huma-blob.json`),
    );

    const hasDirect = existsSync(directAbs) && statSync(directAbs).isFile();
    const hasPointer = existsSync(pointerAbs) && statSync(pointerAbs).isFile();

    // If a legacy commit left BOTH inline and `.huma-blob.json` behind, force a rewrite so `writeArtifact` cleans up the duplicate
    if (hasDirect && hasPointer) {
      return null;
    }

    if (hasPointer) {
      try {
        const pointer = BlobPointerSchema.parse(JSON.parse(readFileSync(pointerAbs, "utf-8")));
        return pointer.sha256;
      } catch {
        return null;
      }
    }

    if (hasDirect) {
      return sha256Hex(new Uint8Array(readFileSync(directAbs)));
    }
    return null;
  }

  async listSessionsAtRef(
    ref: string,
    projectFingerprint?: string,
  ): Promise<Array<{ projectFingerprint: string; meta: SessionMeta }>> {
    this.ensureInitialized();
    const commitSha = await this.resolveRef(ref);
    const prefix = projectFingerprint ? `projects/${projectFingerprint}/sessions` : "projects";
    const files = await this.git.listTreeFiles(commitSha, prefix);

    const results: Array<{ projectFingerprint: string; meta: SessionMeta }> = [];
    for (const file of files) {
      const parts = file.split("/");
      if (parts.length === 5 && parts[0] === "projects" && parts[2] === "sessions" && parts[4] === "meta.yaml") {
        const fp = parts[1]!;
        const raw = await this.git.showFileText(commitSha, file);
        if (!raw) continue;
        try {
          const meta = parseYamlWithSchema(raw, SessionMetaSchema);
          results.push({ projectFingerprint: fp, meta });
        } catch {
          // ignore malformed historical metadata
        }
      }
    }

    return results.sort((a, b) => b.meta.updatedAt.localeCompare(a.meta.updatedAt));
  }

  async getSessionAtRef(
    ref: string,
    projectFingerprint: string,
    sessionSlug: string,
  ): Promise<HistoricalSessionSnapshot | null> {
    this.ensureInitialized();
    const commitSha = await this.resolveRef(ref);
    const sessionRelDir = getSessionRelDir(projectFingerprint, sessionSlug);
    const metaRel = getSessionMetaRelPath(projectFingerprint, sessionSlug);

    const metaRaw = await this.git.showFileText(commitSha, metaRel);
    if (!metaRaw) {
      return null;
    }
    const meta = parseYamlWithSchema(metaRaw, SessionMetaSchema);

    const projMetaRaw = await this.git.showFileText(
      commitSha,
      getProjectMetaRelPath(projectFingerprint),
    );
    const projectMeta = projMetaRaw ? parseYamlWithSchema(projMetaRaw, ProjectMetaSchema) : null;

    const treeFiles = await this.git.listTreeFiles(commitSha, sessionRelDir);

    const turns: Turn[] = [];
    const artifactMap = new Map<string, HistoricalArtifact>();
    const merges: MergeRecord[] = [];
    let context = "";

    const turnsPrefix = `${getSessionTurnsRelDir(projectFingerprint, sessionSlug)}/`;
    const artifactsPrefix = `${getSessionArtifactsRelDir(projectFingerprint, sessionSlug)}/`;
    const mergesPrefix = `${getSessionMergesRelDir(projectFingerprint, sessionSlug)}/`;
    const contextRel = getSessionContextRelPath(projectFingerprint, sessionSlug);

    for (const file of treeFiles) {
      if (file.startsWith(turnsPrefix) && file.endsWith(".json")) {
        const raw = await this.git.showFileText(commitSha, file);
        if (raw) {
          turns.push(TurnSchema.parse(JSON.parse(raw)));
        }
      } else if (file.startsWith(artifactsPrefix)) {
        const relArtName = file.slice(artifactsPrefix.length);
        if (relArtName.endsWith(".huma-blob.json")) {
          const raw = await this.git.showFileText(commitSha, file);
          if (!raw) continue;
          const pointer = BlobPointerSchema.parse(JSON.parse(raw));
          const blobAbs = getBlobCacheAbsPath(this.paths, pointer.sha256);
          const hasLocalBlob = existsSync(blobAbs);
          const logicalName = relArtName.slice(0, -".huma-blob.json".length);
          // Prefer `.huma-blob.json` over stale inline file if a legacy commit contains both
          artifactMap.set(logicalName, {
            relativeName: logicalName,
            content: hasLocalBlob ? new Uint8Array(readFileSync(blobAbs)) : null,
            isBlobPointer: true,
            pointer,
            missingBlob: !hasLocalBlob,
          });
        } else {
          // Skip inline duplicate if a blob pointer entry for this relativeName was already recorded
          if (artifactMap.get(relArtName)?.isBlobPointer) {
            continue;
          }
          const bytes = await this.git.showFileBytes(commitSha, file);
          artifactMap.set(relArtName, {
            relativeName: relArtName,
            content: bytes,
            isBlobPointer: false,
            missingBlob: false,
          });
        }
      } else if (file === contextRel) {
        context = (await this.git.showFileText(commitSha, file)) ?? "";
      } else if (
        file.startsWith(mergesPrefix) &&
        (file.endsWith(".json") || file.endsWith(".yaml") || file.endsWith(".yml"))
      ) {
        const raw = await this.git.showFileText(commitSha, file);
        if (raw) {
          merges.push(
            file.endsWith(".json")
              ? MergeRecordSchema.parse(JSON.parse(raw))
              : parseYamlWithSchema(raw, MergeRecordSchema),
          );
        }
      }
    }

    const artifacts: HistoricalArtifact[] = Array.from(artifactMap.values());

    turns.sort((a, b) => a.sequence - b.sequence || a.createdAt.localeCompare(b.createdAt));

    return {
      ref,
      commitSha,
      projectFingerprint,
      projectMeta,
      meta,
      turns,
      artifacts,
      context,
      merges,
    };
  }

  materializeHandoff(
    snapshot: HistoricalSessionSnapshot,
    options?: HandoffBundleOptions,
  ): HandoffBundleResult {
    this.ensureInitialized();
    return materializeHandoffBundle(this.paths, snapshot, options);
  }
}

function sanitizeArtifactRelativePath(input: string): string {
  const posixPath = input.replace(/\\/g, "/").replace(/^\/+/, "");
  const normalized = posix.normalize(posixPath);
  if (
    normalized.length === 0 ||
    normalized === "." ||
    normalized === ".." ||
    normalized.startsWith("../")
  ) {
    throw new Error(`Invalid artifact relative path: "${input}"`);
  }
  return normalized;
}

const TURN_CREATED_AT_PEEK_BYTES = 512;
const turnPeekBuffer = Buffer.allocUnsafe(TURN_CREATED_AT_PEEK_BYTES);
const TURN_CREATED_AT_RE = /"createdAt"\s*:\s*"([^"]+)"/;

function peekTurnCreatedAt(filePath: string): string | null {
  try {
    const fd = openSync(filePath, "r");
    let bytesRead = 0;
    try {
      bytesRead = readSync(fd, turnPeekBuffer, 0, TURN_CREATED_AT_PEEK_BYTES, 0);
    } finally {
      closeSync(fd);
    }
    if (bytesRead <= 0) {
      return null;
    }
    const head = turnPeekBuffer.toString("utf-8", 0, bytesRead);
    const match = TURN_CREATED_AT_RE.exec(head);
    if (match?.[1] && match[1].trim().length > 0) {
      return match[1];
    }
    if (bytesRead < TURN_CREATED_AT_PEEK_BYTES) {
      return null;
    }
    const parsed = JSON.parse(readFileSync(filePath, "utf-8")) as { createdAt?: unknown };
    return typeof parsed?.createdAt === "string" && parsed.createdAt.trim().length > 0
      ? parsed.createdAt
      : null;
  } catch {
    return null;
  }
}

function compareTurnFilenames(a: string, b: string): number {
  const matchA = /^(\d+)_/.exec(a);
  const matchB = /^(\d+)_/.exec(b);
  if (matchA?.[1] && matchB?.[1]) {
    const seqA = Number.parseInt(matchA[1], 10);
    const seqB = Number.parseInt(matchB[1], 10);
    if (seqA !== seqB) {
      return seqA - seqB;
    }
  }
  return a < b ? -1 : a > b ? 1 : 0;
}

function countFilesRecursive(rootDir: string): number {
  let entries;
  try {
    entries = readdirSync(rootDir, { withFileTypes: true });
  } catch {
    return 0;
  }
  let count = 0;
  for (const entry of entries) {
    if (entry.isDirectory()) {
      count += countFilesRecursive(join(rootDir, entry.name));
    } else if (entry.isFile()) {
      count += 1;
    }
  }
  return count;
}

function listFilesRecursive(rootDir: string, prefix = ""): string[] {
  if (!existsSync(rootDir)) {
    return [];
  }
  const results: string[] = [];
  for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
    const rel = prefix ? posix.join(prefix, entry.name) : entry.name;
    const abs = join(rootDir, entry.name);
    if (entry.isDirectory()) {
      results.push(...listFilesRecursive(abs, rel));
    } else if (entry.isFile()) {
      results.push(rel);
    }
  }
  return results.sort();
}

function summarizePendingFiles(files: GitStatusFile[]): PendingChangeSummary {
  const byProject: PendingChangeSummary["byProject"] = {};
  const otherFiles: GitStatusFile[] = [];

  for (const file of files) {
    const parts = normalize(file.path).replace(/\\/g, "/").split("/");
    if (parts[0] === "projects" && parts[1]) {
      const fp = parts[1];
      let bucket = byProject[fp];
      if (!bucket) {
        bucket = { turns: 0, artifacts: 0, metadata: 0, context: 0, other: 0, files: [] };
        byProject[fp] = bucket;
      }
      bucket.files.push(file);

      if (parts[2] === "project.yaml" || (parts[2] === "sessions" && parts[4] === "meta.yaml")) {
        bucket.metadata += 1;
      } else if (parts[2] === "sessions" && parts[4] === "turns") {
        bucket.turns += 1;
      } else if (parts[2] === "sessions" && parts[4] === "artifacts") {
        bucket.artifacts += 1;
      } else if (parts[2] === "sessions" && parts[4] === "context.md") {
        bucket.context += 1;
      } else {
        bucket.other += 1;
      }
    } else {
      otherFiles.push(file);
    }
  }

  return {
    totalFiles: files.length,
    byProject,
    otherFiles,
  };
}

function buildAutoCommitSubject(
  stagedFiles: string[],
  projectFingerprint: string | null,
  sessionSlug: string | null,
): string {
  let turns = 0;
  let artifacts = 0;
  for (const file of stagedFiles) {
    if (file.includes("/turns/")) {
      turns += 1;
    } else if (file.includes("/artifacts/")) {
      artifacts += 1;
    }
  }

  const scope =
    projectFingerprint && sessionSlug
      ? `${projectFingerprint}/${sessionSlug}`
      : projectFingerprint ?? "sessions";

  const details: string[] = [];
  if (turns > 0) {
    details.push(`${turns} turn${turns === 1 ? "" : "s"}`);
  }
  if (artifacts > 0) {
    details.push(`${artifacts} artifact${artifacts === 1 ? "" : "s"}`);
  }
  if (details.length === 0) {
    details.push(`${stagedFiles.length} file${stagedFiles.length === 1 ? "" : "s"}`);
  }

  return `huma: snapshot ${scope} (${details.join(", ")})`;
}

function parseTrailers(body: string): Record<string, string> {
  const trailers: Record<string, string> = {};
  for (const line of body.split(/\r?\n/)) {
    const match = /^(Huma-[A-Za-z0-9-]+):\s*(.+)$/.exec(line.trim());
    if (match) {
      trailers[match[1]!] = match[2]!.trim();
    }
  }
  return trailers;
}
