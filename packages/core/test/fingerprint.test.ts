import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  computeProjectFingerprint,
  normalizeGitRemoteUrl,
  resolveProjectIdentity,
} from "../src/fingerprint/index.ts";
import { GLOBAL_PROJECT_FINGERPRINT } from "../src/utils/paths.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function runGit(cwd: string, args: string[]): Promise<void> {
  const proc = Bun.spawn(["git", "-C", cwd, ...args], {
    stdout: "pipe",
    stderr: "pipe",
  });
  const code = await proc.exited;
  if (code !== 0) {
    const err = await new Response(proc.stderr).text();
    throw new Error(`git ${args.join(" ")} failed: ${err}`);
  }
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("Project fingerprinting", () => {
  test("normalizes SSH, HTTPS, credentialed, and port remote URLs consistently", () => {
    expect(normalizeGitRemoteUrl("git@github.com:Acme/HUMA.git")).toBe("github.com/acme/huma");
    expect(normalizeGitRemoteUrl("https://github.com/Acme/HUMA.git/")).toBe("github.com/acme/huma");
    expect(normalizeGitRemoteUrl("https://token123@github.com/Acme/HUMA")).toBe(
      "github.com/acme/huma",
    );
    expect(normalizeGitRemoteUrl("ssh://git@gitlab.com:22/Group/Sub/Repo.git")).toBe(
      "gitlab.com/group/sub/repo",
    );
    expect(normalizeGitRemoteUrl("ssh://git@git.example.com:2222/Team/App.git")).toBe(
      "git.example.com:2222/team/app",
    );
    expect(normalizeGitRemoteUrl("file:///srv/git/huma.git")).toBe("file:///srv/git/huma");
    expect(normalizeGitRemoteUrl("")).toBeNull();
    expect(normalizeGitRemoteUrl(null)).toBeNull();
  });

  test("produces identical fingerprint for SSH vs HTTPS clones of the same repository", async () => {
    const rootCommit = "1111111111111111111111111111111111111111";
    const fpSsh = computeProjectFingerprint({
      name: "huma",
      gitRootCommit: rootCommit,
      gitRemoteUrl: "git@github.com:Jonty/huma.git",
    });
    const fpHttps = computeProjectFingerprint({
      name: "huma",
      gitRootCommit: rootCommit,
      gitRemoteUrl: "https://github.com/jonty/huma",
    });
    const fpFork = computeProjectFingerprint({
      name: "huma",
      gitRootCommit: rootCommit,
      gitRemoteUrl: "https://github.com/other-user/huma.git",
    });

    expect(fpSsh).toBe(fpHttps);
    expect(fpSsh).toMatch(/^huma-[a-f0-9]{12}$/);
    expect(fpSsh).not.toBe(fpFork);
  });

  test("resolves identical project identity across two local clones in different directories", async () => {
    const originBare = createTempDir("huma-fp-origin-");
    await runGit(originBare, ["init", "--bare", "-b", "main"]);

    const machineA = createTempDir("huma-fp-macA-");
    const repoA = join(machineA, "workspace-a");
    mkdirSync(repoA);
    await runGit(repoA, ["init", "-b", "main"]);
    await runGit(repoA, ["config", "user.name", "Alice"]);
    await runGit(repoA, ["config", "user.email", "alice@example.com"]);
    writeFileSync(join(repoA, "README.md"), "# Hello\n");
    await runGit(repoA, ["add", "."]);
    await runGit(repoA, ["commit", "-m", "initial commit"]);
    await runGit(repoA, ["remote", "add", "origin", originBare]);
    await runGit(repoA, ["push", "-u", "origin", "main"]);

    // Clone into machine B under a totally different folder name
    const machineB = createTempDir("huma-fp-macB-");
    const repoB = join(machineB, "different-folder-name");
    await runGit(machineB, ["clone", originBare, repoB]);

    // Simulate SSH on machine A and HTTPS on machine B
    await runGit(repoA, ["remote", "set-url", "origin", "git@github.com:jonty/demo-app.git"]);
    await runGit(repoB, ["remote", "set-url", "origin", "https://github.com/Jonty/demo-app.git"]);

    // Also test from a nested subdirectory in repoB
    const nestedDir = join(repoB, "src", "nested");
    mkdirSync(nestedDir, { recursive: true });

    const idA = await resolveProjectIdentity(repoA);
    const idB = await resolveProjectIdentity(nestedDir);

    expect(idA.kind).toBe("git");
    expect(idB.kind).toBe("git");
    expect(idA.fingerprint).toBe(idB.fingerprint);
    expect(idA.name).toBe("demo-app");
    expect(idB.name).toBe("demo-app");
    expect(idA.gitRootCommit).toBe(idB.gitRootCommit);
    expect(idA.gitRemoteUrl).toBe("github.com/jonty/demo-app");
    expect(idA.codeBranch).toBe("main");
    expect(idA.codeCommitSha).toBeTruthy();
  });

  test("resolves non-git directory and global project identities", async () => {
    const plainDir = createTempDir("huma-fp-plain-");
    const dirId = await resolveProjectIdentity(plainDir);
    expect(dirId.kind).toBe("directory");
    expect(dirId.gitRootCommit).toBeNull();
    expect(dirId.fingerprint).toMatch(/-[a-f0-9]{12}$/);

    const globalId = await resolveProjectIdentity(null);
    expect(globalId.kind).toBe("global");
    expect(globalId.fingerprint).toBe(GLOBAL_PROJECT_FINGERPRINT);
  });
});
