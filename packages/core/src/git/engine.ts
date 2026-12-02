import { existsSync, mkdirSync } from "node:fs";
import { join } from "node:path";

export class GitError extends Error {
  readonly args: string[];
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;

  constructor(message: string, args: string[], exitCode: number, stdout: string, stderr: string) {
    super(message);
    this.name = "GitError";
    this.args = args;
    this.exitCode = exitCode;
    this.stdout = stdout;
    this.stderr = stderr;
  }
}

export interface GitExecResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

export interface GitStatusFile {
  path: string;
  indexStatus: string;
  workTreeStatus: string;
  origPath?: string;
}

export interface GitStatusResult {
  branch: string | null;
  headCommit: string | null;
  isClean: boolean;
  files: GitStatusFile[];
}

export interface BranchInfo {
  name: string;
  isCurrent: boolean;
  commitSha: string;
  shortSha: string;
  subject: string;
  committedAt: string;
}

export interface TagInfo {
  name: string;
  commitSha: string;
  shortSha: string;
  subject: string;
  createdAt: string;
}

export interface GitCommitEntry {
  sha: string;
  shortSha: string;
  parents: string[];
  refs: string[];
  authorName: string;
  authorEmail: string;
  authoredAt: string;
  subject: string;
  body: string;
  files: GitDiffFile[];
}

export interface GitDiffFile {
  status: "A" | "M" | "D" | "R" | "C" | "T" | "U" | "?";
  path: string;
  oldPath?: string;
}

export interface GitRemoteInfo {
  name: string;
  fetchUrl: string;
  pushUrl: string;
}

export class GitEngine {
  readonly repoDir: string;

  constructor(repoDir: string) {
    this.repoDir = repoDir;
  }

  isInitialized(): boolean {
    return existsSync(join(this.repoDir, ".git"));
  }

  async exec(
    args: string[],
    options?: { allowFailure?: boolean; env?: Record<string, string> },
  ): Promise<GitExecResult> {
    const proc = Bun.spawn(["git", "-C", this.repoDir, ...args], {
      stdout: "pipe",
      stderr: "pipe",
      env: {
        ...process.env,
        GIT_TERMINAL_PROMPT: "0",
        LC_ALL: "C",
        ...options?.env,
      },
    });

    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    if (exitCode !== 0 && !options?.allowFailure) {
      const detail = stderr.trim() || stdout.trim() || `exit code ${exitCode}`;
      throw new GitError(`git ${args.join(" ")} failed: ${detail}`, args, exitCode, stdout, stderr);
    }

    return { exitCode, stdout, stderr };
  }

  async execBytes(args: string[]): Promise<{ exitCode: number; stdout: Uint8Array; stderr: string }> {
    const proc = Bun.spawn(["git", "-C", this.repoDir, ...args], {
      stdout: "pipe",
      stderr: "pipe",
      env: {
        ...process.env,
        GIT_TERMINAL_PROMPT: "0",
        LC_ALL: "C",
      },
    });

    const [arrayBuf, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).arrayBuffer(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    return { exitCode, stdout: new Uint8Array(arrayBuf), stderr };
  }

  async init(options?: {
    defaultBranch?: string;
    authorName?: string;
    authorEmail?: string;
  }): Promise<void> {
    mkdirSync(this.repoDir, { recursive: true });
    const defaultBranch = options?.defaultBranch ?? "main";

    if (!this.isInitialized()) {
      await this.exec(["init", "-b", defaultBranch]);
    }

    // Preserve UTF-8 paths without octal escaping
    await this.exec(["config", "core.quotepath", "false"]);

    // Ensure repo has valid commit identity even on fresh machines without global git config
    const existingName = await this.exec(["config", "user.name"], { allowFailure: true });
    if (existingName.exitCode !== 0 || existingName.stdout.trim().length === 0) {
      await this.exec(["config", "user.name", options?.authorName ?? "huma"]);
    }

    const existingEmail = await this.exec(["config", "user.email"], { allowFailure: true });
    if (existingEmail.exitCode !== 0 || existingEmail.stdout.trim().length === 0) {
      await this.exec(["config", "user.email", options?.authorEmail ?? "huma@local"]);
    }
  }

  async getCurrentBranch(): Promise<string | null> {
    const res = await this.exec(["symbolic-ref", "--short", "HEAD"], { allowFailure: true });
    if (res.exitCode !== 0) {
      return null;
    }
    const name = res.stdout.trim();
    return name.length > 0 ? name : null;
  }

  async getHeadCommit(): Promise<string | null> {
    const res = await this.exec(["rev-parse", "--verify", "HEAD"], { allowFailure: true });
    if (res.exitCode !== 0) {
      return null;
    }
    const sha = res.stdout.trim();
    return sha.length > 0 ? sha : null;
  }

  async resolveRef(ref: string): Promise<string | null> {
    const res = await this.exec(["rev-parse", "--verify", `${ref}^{commit}`], {
      allowFailure: true,
    });
    if (res.exitCode !== 0) {
      return null;
    }
    const sha = res.stdout.trim();
    return sha.length > 0 ? sha : null;
  }

  async mergeBase(refA: string, refB: string): Promise<string | null> {
    const res = await this.exec(["merge-base", refA, refB], { allowFailure: true });
    if (res.exitCode !== 0) {
      return null;
    }
    const sha = res.stdout.trim();
    return sha.length > 0 ? sha : null;
  }

  async status(): Promise<GitStatusResult> {
    const [branch, headCommit, porcelain] = await Promise.all([
      this.getCurrentBranch(),
      this.getHeadCommit(),
      this.exec(["status", "--porcelain=v1", "-z", "--untracked-files=all"]),
    ]);

    const files: GitStatusFile[] = [];
    const tokens = porcelain.stdout.split("\0");
    let i = 0;
    while (i < tokens.length) {
      const entry = tokens[i];
      i += 1;
      if (!entry || entry.length < 4) {
        continue;
      }

      const indexStatus = entry[0] ?? " ";
      const workTreeStatus = entry[1] ?? " ";
      const path = entry.slice(3);

      // Rename or copy emits an extra NUL-terminated original path token
      if (indexStatus === "R" || indexStatus === "C" || workTreeStatus === "R" || workTreeStatus === "C") {
        const origPath = tokens[i];
        i += 1;
        files.push({
          path,
          indexStatus,
          workTreeStatus,
          origPath,
        });
      } else {
        files.push({
          path,
          indexStatus,
          workTreeStatus,
        });
      }
    }

    return {
      branch,
      headCommit,
      isClean: files.length === 0,
      files,
    };
  }

  async stageAll(): Promise<void> {
    await this.exec(["add", "-A"]);
  }

  async stage(paths: string[]): Promise<void> {
    if (paths.length === 0) {
      return;
    }
    await this.exec(["add", "-A", "--", ...paths]);
  }

  async hasStagedChanges(): Promise<boolean> {
    const head = await this.getHeadCommit();
    if (!head) {
      const res = await this.exec(["diff", "--cached", "--name-only"]);
      return res.stdout.trim().length > 0;
    }
    const res = await this.exec(["diff", "--cached", "--quiet"], { allowFailure: true });
    return res.exitCode === 1;
  }

  async commit(
    message: string,
    options?: { allowEmpty?: boolean },
  ): Promise<{ sha: string; shortSha: string }> {
    const args = ["commit", "-m", message];
    if (options?.allowEmpty) {
      args.push("--allow-empty");
    }
    await this.exec(args);
    const sha = await this.getHeadCommit();
    if (!sha) {
      throw new Error("Git commit succeeded but HEAD could not be resolved.");
    }
    return { sha, shortSha: sha.slice(0, 7) };
  }

  async listBranches(): Promise<BranchInfo[]> {
    const res = await this.exec([
      "for-each-ref",
      "--sort=-committerdate",
      "--format=%(HEAD)\x1f%(refname:short)\x1f%(objectname)\x1f%(objectname:short)\x1f%(subject)\x1f%(committerdate:iso-strict)",
      "refs/heads",
    ]);

    const branches: BranchInfo[] = [];
    for (const line of res.stdout.split(/\r?\n/)) {
      if (!line.trim()) {
        continue;
      }
      const parts = line.split("\x1f");
      if (parts.length < 6) {
        continue;
      }
      branches.push({
        isCurrent: parts[0] === "*",
        name: parts[1]!,
        commitSha: parts[2]!,
        shortSha: parts[3]!,
        subject: parts[4]!,
        committedAt: parts[5]!,
      });
    }
    return branches;
  }

  async createBranch(
    name: string,
    options?: { startPoint?: string; checkout?: boolean },
  ): Promise<void> {
    if (options?.checkout) {
      const args = ["checkout", "-b", name];
      if (options.startPoint) {
        args.push(options.startPoint);
      }
      await this.exec(args);
    } else {
      const args = ["branch", name];
      if (options?.startPoint) {
        args.push(options.startPoint);
      }
      await this.exec(args);
    }
  }

  async switchBranch(name: string): Promise<void> {
    await this.exec(["checkout", name]);
  }

  async deleteBranch(name: string, force = false): Promise<void> {
    await this.exec(["branch", force ? "-D" : "-d", name]);
  }

  async createAnnotatedTag(tagName: string, message: string, ref?: string): Promise<void> {
    const args = ["tag", "-a", tagName, "-m", message];
    if (ref) {
      args.push(ref);
    }
    await this.exec(args);
  }

  async listTags(pattern?: string): Promise<TagInfo[]> {
    const args = [
      "for-each-ref",
      "--sort=-creatordate",
      "--format=%(refname:short)\x1f%(*objectname)\x1f%(objectname)\x1f%(subject)\x1f%(creatordate:iso-strict)",
      pattern ? `refs/tags/${pattern}` : "refs/tags",
    ];
    const res = await this.exec(args);
    const tags: TagInfo[] = [];

    for (const line of res.stdout.split(/\r?\n/)) {
      if (!line.trim()) {
        continue;
      }
      const parts = line.split("\x1f");
      if (parts.length < 5) {
        continue;
      }
      const commitSha = parts[1] || parts[2]!;
      tags.push({
        name: parts[0]!,
        commitSha,
        shortSha: commitSha.slice(0, 7),
        subject: parts[3]!,
        createdAt: parts[4]!,
      });
    }
    return tags;
  }

  async log(options?: {
    limit?: number;
    ref?: string;
    all?: boolean;
    pathFilter?: string;
  }): Promise<GitCommitEntry[]> {
    const head = await this.getHeadCommit();
    if (!head) {
      return [];
    }

    const args = [
      "log",
      "--name-status",
      "--no-renames",
      "--pretty=format:\x1e%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ae\x1f%aI\x1f%s\x1f%b\x1d",
    ];

    if (options?.limit && options.limit > 0) {
      args.push("-n", String(options.limit));
    }
    if (options?.all) {
      args.push("--all");
    } else if (options?.ref) {
      args.push(options.ref);
    }
    if (options?.pathFilter) {
      args.push("--", options.pathFilter);
    }

    const res = await this.exec(args, { allowFailure: true });
    if (res.exitCode !== 0 || !res.stdout.trim()) {
      return [];
    }

    const entries: GitCommitEntry[] = [];
    const records = res.stdout.split("\x1e").filter((r) => r.length > 0);

    for (const record of records) {
      const sepIndex = record.indexOf("\x1d");
      if (sepIndex === -1) {
        continue;
      }
      const metaPart = record.slice(0, sepIndex);
      const filesPart = record.slice(sepIndex + 1);
      const fields = metaPart.split("\x1f");
      if (fields.length < 9) {
        continue;
      }

      const refsRaw = fields[3]!.trim();
      const refs = refsRaw
        ? refsRaw
            .split(",")
            .map((r) => r.trim())
            .filter(Boolean)
        : [];

      const files: GitDiffFile[] = [];
      for (const line of filesPart.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed) {
          continue;
        }
        const parsed = parseNameStatusLine(trimmed);
        if (parsed) {
          files.push(parsed);
        }
      }

      entries.push({
        sha: fields[0]!,
        shortSha: fields[1]!,
        parents: fields[2]!.trim() ? fields[2]!.trim().split(" ") : [],
        refs,
        authorName: fields[4]!,
        authorEmail: fields[5]!,
        authoredAt: fields[6]!,
        subject: fields[7]!,
        body: fields[8]!.trim(),
        files,
      });
    }

    return entries;
  }

  async logGraphText(options?: {
    limit?: number;
    all?: boolean;
    pathFilter?: string;
  }): Promise<string> {
    const head = await this.getHeadCommit();
    if (!head) {
      return "";
    }

    const args = ["log", "--graph", "--decorate=short", "--oneline"];
    if (options?.limit && options.limit > 0) {
      args.push("-n", String(options.limit));
    }
    if (options?.all) {
      args.push("--all");
    }
    if (options?.pathFilter) {
      args.push("--", options.pathFilter);
    }

    const res = await this.exec(args, { allowFailure: true });
    return res.stdout.trimEnd();
  }

  async diffNameStatus(
    refA?: string,
    refB?: string,
    pathFilter?: string,
  ): Promise<GitDiffFile[]> {
    const args = ["diff", "--name-status", "--no-renames"];
    if (refA && refB) {
      args.push(refA, refB);
    } else if (refA) {
      args.push(refA);
    } else {
      const head = await this.getHeadCommit();
      if (head) {
        args.push("HEAD");
      }
    }

    if (pathFilter) {
      args.push("--", pathFilter);
    }

    const res = await this.exec(args, { allowFailure: true });
    if (res.exitCode !== 0) {
      return [];
    }

    const files: GitDiffFile[] = [];
    for (const line of res.stdout.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) {
        continue;
      }
      const parsed = parseNameStatusLine(trimmed);
      if (parsed) {
        files.push(parsed);
      }
    }
    return files;
  }

  async diffRaw(refA?: string, refB?: string, pathFilter?: string): Promise<string> {
    const args = ["diff", "--no-color"];
    if (refA && refB) {
      args.push(refA, refB);
    } else if (refA) {
      args.push(refA);
    } else {
      const head = await this.getHeadCommit();
      if (head) {
        args.push("HEAD");
      }
    }

    if (pathFilter) {
      args.push("--", pathFilter);
    }

    const res = await this.exec(args, { allowFailure: true });
    return res.stdout;
  }

  async showFileBytes(ref: string, repoRelPath: string): Promise<Uint8Array | null> {
    const res = await this.execBytes(["show", `${ref}:${repoRelPath}`]);
    if (res.exitCode !== 0) {
      return null;
    }
    return res.stdout;
  }

  async showFileText(ref: string, repoRelPath: string): Promise<string | null> {
    const bytes = await this.showFileBytes(ref, repoRelPath);
    if (!bytes) {
      return null;
    }
    return new TextDecoder("utf-8").decode(bytes);
  }

  async listTreeFiles(ref: string, pathPrefix?: string): Promise<string[]> {
    const args = ["ls-tree", "-r", "--name-only", ref];
    if (pathPrefix) {
      args.push("--", pathPrefix);
    }
    const res = await this.exec(args, { allowFailure: true });
    if (res.exitCode !== 0 || !res.stdout.trim()) {
      return [];
    }
    return res.stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .sort();
  }

  async listRemotes(): Promise<GitRemoteInfo[]> {
    const res = await this.exec(["remote", "-v"], { allowFailure: true });
    if (res.exitCode !== 0 || !res.stdout.trim()) {
      return [];
    }

    const map = new Map<string, GitRemoteInfo>();
    for (const line of res.stdout.split(/\r?\n/)) {
      const match = /^(\S+)\s+(\S+)\s+\((fetch|push)\)$/.exec(line.trim());
      if (!match) {
        continue;
      }
      const name = match[1]!;
      const url = match[2]!;
      const kind = match[3]!;
      const existing = map.get(name) ?? { name, fetchUrl: url, pushUrl: url };
      if (kind === "fetch") {
        existing.fetchUrl = url;
      } else {
        existing.pushUrl = url;
      }
      map.set(name, existing);
    }

    return Array.from(map.values());
  }

  async addRemote(name: string, url: string): Promise<void> {
    await this.exec(["remote", "add", "--", name, url]);
  }

  async setRemoteUrl(name: string, url: string): Promise<void> {
    await this.exec(["remote", "set-url", "--", name, url]);
  }

  async removeRemote(name: string): Promise<void> {
    await this.exec(["remote", "remove", "--", name]);
  }

  async isAncestor(ancestorRef: string, descendantRef: string): Promise<boolean> {
    const res = await this.exec(["merge-base", "--is-ancestor", ancestorRef, descendantRef], {
      allowFailure: true,
    });
    return res.exitCode === 0;
  }

  async fastForwardTo(targetRef: string): Promise<void> {
    await this.exec(["merge", "--ff-only", targetRef]);
  }

  async isMergeInProgress(): Promise<boolean> {
    const res = await this.exec(["rev-parse", "-q", "--verify", "MERGE_HEAD"], {
      allowFailure: true,
    });
    return res.exitCode === 0 && res.stdout.trim().length > 0;
  }

  async mergeNoCommit(
    theirsRef: string,
    options?: { allowUnrelatedHistories?: boolean },
  ): Promise<{
    ok: boolean;
    conflicted: boolean;
    exitCode: number;
    stdout: string;
    stderr: string;
  }> {
    const args = ["merge", "--no-commit", "--no-ff"];
    if (options?.allowUnrelatedHistories) {
      args.push("--allow-unrelated-histories");
    }
    args.push(theirsRef);

    const res = await this.exec(args, { allowFailure: true });
    if (res.exitCode === 0) {
      return {
        ok: true,
        conflicted: false,
        exitCode: 0,
        stdout: res.stdout,
        stderr: res.stderr,
      };
    }

    const conflictedFiles = await this.listConflictedFiles();
    return {
      ok: false,
      conflicted: conflictedFiles.length > 0,
      exitCode: res.exitCode,
      stdout: res.stdout,
      stderr: res.stderr,
    };
  }

  async abortMerge(): Promise<void> {
    if (!(await this.isMergeInProgress())) {
      return;
    }
    const res = await this.exec(["merge", "--abort"], { allowFailure: true });
    if (res.exitCode !== 0) {
      await this.exec(["reset", "--merge"], { allowFailure: true });
    }
  }

  async listConflictedFiles(): Promise<string[]> {
    const res = await this.exec(["diff", "--name-only", "--diff-filter=U", "-z"], {
      allowFailure: true,
    });
    if (res.exitCode !== 0 || res.stdout.length === 0) {
      return [];
    }
    return res.stdout
      .split("\0")
      .filter((p) => p.length > 0)
      .sort();
  }

  async readIndexStage(stage: 1 | 2 | 3, repoRelPath: string): Promise<Uint8Array | null> {
    const res = await this.execBytes(["show", `:${stage}:${repoRelPath}`]);
    if (res.exitCode !== 0) {
      return null;
    }
    return res.stdout;
  }

  async readIndexStageText(stage: 1 | 2 | 3, repoRelPath: string): Promise<string | null> {
    const bytes = await this.readIndexStage(stage, repoRelPath);
    if (!bytes) {
      return null;
    }
    return new TextDecoder("utf-8").decode(bytes);
  }

  async getCommitTimestamp(ref: string): Promise<number | null> {
    const res = await this.exec(["show", "-s", "--format=%ct", ref], { allowFailure: true });
    if (res.exitCode !== 0) {
      return null;
    }
    const parsed = Number.parseInt(res.stdout.trim(), 10);
    return Number.isFinite(parsed) ? parsed : null;
  }

  async commitMerge(message: string): Promise<{ sha: string; shortSha: string }> {
    await this.exec(["commit", "-m", message]);
    const sha = await this.getHeadCommit();
    if (!sha) {
      throw new Error("Git merge commit succeeded but HEAD could not be resolved.");
    }
    return { sha, shortSha: sha.slice(0, 7) };
  }

  async updateRef(refName: string, targetSha: string): Promise<void> {
    await this.exec(["update-ref", refName, targetSha]);
  }

  async listRefs(prefix?: string): Promise<Record<string, string>> {
    const args = ["for-each-ref", "--format=%(refname)\x1f%(objectname)"];
    if (prefix) {
      args.push(prefix);
    }
    const res = await this.exec(args, { allowFailure: true });
    const refs: Record<string, string> = {};
    if (res.exitCode !== 0) {
      return refs;
    }
    for (const line of res.stdout.split(/\r?\n/)) {
      if (!line.trim()) continue;
      const [name, sha] = line.split("\x1f");
      if (name && sha) {
        refs[name] = sha;
      }
    }
    return refs;
  }

  async createBundle(bundlePath: string, revArgs: string[]): Promise<void> {
    await this.exec(["bundle", "create", bundlePath, ...revArgs]);
  }

  async verifyBundle(bundlePath: string): Promise<boolean> {
    const res = await this.exec(["bundle", "verify", bundlePath], { allowFailure: true });
    return res.exitCode === 0;
  }
}

function parseNameStatusLine(line: string): GitDiffFile | null {
  const parts = line.split("\t");
  const rawStatus = parts[0];
  if (!rawStatus || parts.length < 2) {
    return null;
  }
  const code = rawStatus[0] as GitDiffFile["status"];
  if ((code === "R" || code === "C") && parts.length >= 3) {
    return {
      status: code,
      oldPath: parts[1],
      path: parts[2]!,
    };
  }
  return {
    status: code,
    path: parts[1]!,
  };
}
