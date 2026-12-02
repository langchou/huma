import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { CURRENT_VERSION } from "../src/update.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function runHuma(
  args: string[],
  options: { humaHome: string; harnessHome: string; cwd: string },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...process.env,
      HUMA_HOME: options.humaHome,
      HUMA_HARNESS_HOME: options.harnessHome,
      HUMA_LANG: "en",
      NO_COLOR: "1",
    },
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

async function initBusinessRepo(): Promise<string> {
  const dir = createTempDir("huma-cli-biz-");
  const run = async (args: string[]) => {
    const proc = Bun.spawn(["git", "-C", dir, ...args], { stdout: "pipe", stderr: "pipe" });
    if ((await proc.exited) !== 0) {
      throw new Error(await new Response(proc.stderr).text());
    }
  };
  await run(["init", "-b", "main"]);
  await run(["config", "user.name", "Tester"]);
  await run(["config", "user.email", "tester@example.com"]);
  writeFileSync(join(dir, "app.ts"), "console.log('hi');\n");
  await run(["add", "."]);
  await run(["commit", "-m", "init app"]);
  await run(["remote", "add", "origin", "https://github.com/acme/demo-cli.git"]);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("huma CLI Phase 1 end-to-end", () => {
  test("executes init, session, status, commit, checkpoint, branch, diff, list, and log", async () => {
    const humaHome = createTempDir("huma-cli-home-");
    const harnessHome = createTempDir("huma-cli-harness-");
    const bizRepo = await initBusinessRepo();
    const ctx = { humaHome, harnessHome, cwd: bizRepo };

    // 1. init
    const initRes = await runHuma(["init", "--device-id", "test-mac", "--json"], ctx);
    expect(initRes.exitCode).toBe(0);
    const initJson = JSON.parse(initRes.stdout);
    expect(initJson.alreadyInitialized).toBe(false);
    expect(initJson.config.deviceId).toBe("test-mac");

    // 2. status on clean repo
    const st1 = await runHuma(["status", "--json"], ctx);
    expect(st1.exitCode).toBe(0);
    const st1Json = JSON.parse(st1.stdout);
    expect(st1Json.isClean).toBe(true);
    expect(st1Json.currentProject.name).toBe("demo-cli");
    expect(st1Json.branch).toBe("main");

    // 3. create session & append turn & attach artifact
    const newSess = await runHuma(
      ["session", "new", "API Refactor", "--harness", "antigravity", "--json"],
      ctx,
    );
    expect(newSess.exitCode).toBe(0);
    expect(JSON.parse(newSess.stdout).slug).toBe("api-refactor");

    const addTurn = await runHuma(
      ["session", "turn", "api-refactor", "Migrate REST endpoints to RPC", "--role", "user", "--json"],
      ctx,
    );
    expect(addTurn.exitCode).toBe(0);
    expect(JSON.parse(addTurn.stdout).turn.sequence).toBe(1);

    const tmpArtifact = join(createTempDir("huma-cli-art-"), "spec.md");
    writeFileSync(tmpArtifact, "# RPC Spec\nAll methods typed.\n");
    const addArt = await runHuma(
      ["session", "artifact", "api-refactor", tmpArtifact, "--json"],
      ctx,
    );
    expect(addArt.exitCode).toBe(0);
    expect(JSON.parse(addArt.stdout).storedAsBlobPointer).toBe(false);

    // 4. list sessions
    const listRes = await runHuma(["list", "--json"], ctx);
    expect(listRes.exitCode).toBe(0);
    const listJson = JSON.parse(listRes.stdout);
    expect(listJson.sessions).toHaveLength(1);
    expect(listJson.sessions[0].turnCount).toBe(1);
    expect(listJson.sessions[0].artifactCount).toBe(1);

    // 5. commit
    const commitRes = await runHuma(["commit", "-m", "Snapshot API refactor start", "--json"], ctx);
    expect(commitRes.exitCode).toBe(0);
    expect(JSON.parse(commitRes.stdout).committed).toBe(true);

    // 6. checkpoint
    const cpRes = await runHuma(
      ["checkpoint", "rpc-v1", "-m", "RPC spec approved", "--session", "api-refactor", "--json"],
      ctx,
    );
    expect(cpRes.exitCode).toBe(0);
    expect(JSON.parse(cpRes.stdout).tagName).toBe("checkpoint/rpc-v1");

    // 7. branch off checkpoint and switch
    const brRes = await runHuma(["branch", "exp/graphql", "rpc-v1", "-c", "--json"], ctx);
    expect(brRes.exitCode).toBe(0);
    expect(JSON.parse(brRes.stdout).branch.isCurrent).toBe(true);

    // 8. commit --note on experiment branch
    const noteCommit = await runHuma(
      [
        "commit",
        "--session",
        "api-refactor",
        "--note",
        "Evaluate GraphQL schema federation as alternative",
        "-m",
        "Try GraphQL approach",
        "--json",
      ],
      ctx,
    );
    expect(noteCommit.exitCode).toBe(0);
    expect(JSON.parse(noteCommit.stdout).committed).toBe(true);

    // 9. semantic diff between main and exp/graphql (JSON and human readable)
    const diffJsonRes = await runHuma(["diff", "main", "exp/graphql", "--json"], ctx);
    expect(diffJsonRes.exitCode).toBe(0);
    const diffJson = JSON.parse(diffJsonRes.stdout);
    expect(diffJson.hasChanges).toBe(true);
    expect(diffJson.projects[0].sessions[0].turns).toHaveLength(1);
    expect(diffJson.projects[0].sessions[0].turns[0].contentPreview).toContain("GraphQL");

    const diffHumanRes = await runHuma(["diff", "main", "exp/graphql"], ctx);
    expect(diffHumanRes.exitCode).toBe(0);
    expect(diffHumanRes.stdout).toContain("Session api-refactor");
    expect(diffHumanRes.stdout).toContain("GraphQL");

    // 10. log (JSON, oneline, graph)
    const logJsonRes = await runHuma(["log", "--all", "--json"], ctx);
    expect(logJsonRes.exitCode).toBe(0);
    const logEntries = JSON.parse(logJsonRes.stdout).entries;
    expect(logEntries.length).toBeGreaterThanOrEqual(4);

    const logGraphRes = await runHuma(["log", "--graph", "--all"], ctx);
    expect(logGraphRes.exitCode).toBe(0);
    expect(logGraphRes.stdout).toContain("rpc-v1");

    // 11. branch list & switch back
    const brList = await runHuma(["branch", "--json"], ctx);
    expect(brList.exitCode).toBe(0);
    expect(JSON.parse(brList.stdout).branches).toHaveLength(2);

    const brSwitch = await runHuma(["branch", "-s", "main", "--json"], ctx);
    expect(brSwitch.exitCode).toBe(0);
    expect(JSON.parse(brSwitch.stdout).branch.name).toBe("main");

    // 12. verify business repository still has zero untracked/modified files
    const gitStatusProc = Bun.spawn(["git", "-C", bizRepo, "status", "--porcelain"], {
      stdout: "pipe",
    });
    await gitStatusProc.exited;
    expect((await new Response(gitStatusProc.stdout).text()).trim()).toBe("");
  }, 15_000);

  test("supports -v, -V, and --version flags cleanly", async () => {
    const humaHome = createTempDir("huma-cli-ver-home-");
    const harnessHome = createTempDir("huma-cli-ver-harness-");
    const cwd = createTempDir("huma-cli-ver-cwd-");
    const ctx = { humaHome, harnessHome, cwd };

    for (const args of [["-v"], ["-V"], ["--version"], ["--home", humaHome, "-V"]]) {
      const res = await runHuma(args, ctx);
      expect(res.exitCode).toBe(0);
      expect(res.stdout.trim()).toBe(CURRENT_VERSION);
    }

    const helpRes = await runHuma(["--help"], ctx);
    expect(helpRes.exitCode).toBe(0);
    expect(helpRes.stdout).toContain("-v, --version");
  });

  test("executes huma merge <ref> with --dry-run, custom --message, and bilingual output", async () => {
    const humaHome = createTempDir("huma-cli-merge-home-");
    const harnessHome = createTempDir("huma-cli-merge-harness-");
    const cwd = createTempDir("huma-cli-merge-cwd-");
    const ctx = { humaHome, harnessHome, cwd };

    expect((await runHuma(["init", "--device-id", "mac-cli"], ctx)).exitCode).toBe(0);
    expect(
      (await runHuma(["session", "new", "Merge CLI Session", "--global"], ctx)).exitCode,
    ).toBe(0);
    expect(
      (
        await runHuma(
          ["session", "turn", "merge-cli-session", "Base turn", "--role", "user", "--global"],
          ctx,
        )
      ).exitCode,
    ).toBe(0);
    expect((await runHuma(["commit", "--all", "-m", "Base commit"], ctx)).exitCode).toBe(0);

    // Diverge on branch feat-b vs main
    expect((await runHuma(["branch", "feat-b", "-c"], ctx)).exitCode).toBe(0);
    expect(
      (
        await runHuma(
          ["session", "turn", "merge-cli-session", "Branch B turn", "--role", "assistant", "--global"],
          ctx,
        )
      ).exitCode,
    ).toBe(0);
    expect((await runHuma(["commit", "--all", "-m", "Branch B turn"], ctx)).exitCode).toBe(0);

    expect((await runHuma(["branch", "-s", "main"], ctx)).exitCode).toBe(0);
    expect(
      (
        await runHuma(
          ["session", "turn", "merge-cli-session", "Main turn", "--role", "assistant", "--global"],
          ctx,
        )
      ).exitCode,
    ).toBe(0);
    expect((await runHuma(["commit", "--all", "-m", "Main turn"], ctx)).exitCode).toBe(0);

    // 1. Dry-run preview in Chinese (zh-CN)
    const dryZh = await runHuma(["merge", "feat-b", "--dry-run", "--lang", "zh-CN"], ctx);
    expect(dryZh.exitCode).toBe(0);
    expect(dryZh.stdout).toContain("演练模式");
    expect(dryZh.stdout).toContain("feat-b");

    // 2. Real merge with custom --message and --json
    const mergeJsonRes = await runHuma(
      ["merge", "feat-b", "--message", "Custom CLI merge", "--json"],
      ctx,
    );
    expect(mergeJsonRes.exitCode).toBe(0);
    const mergeJson = JSON.parse(mergeJsonRes.stdout);
    expect(mergeJson.status).toBe("merged");
    expect(mergeJson.merged).toBe(true);
    expect(mergeJson.mergeRecordsWritten).toHaveLength(1);

    // 3. Re-running merge reports already up to date (both en and zh-CN)
    const upToDateEn = await runHuma(["merge", "feat-b", "--lang", "en"], ctx);
    expect(upToDateEn.exitCode).toBe(0);
    expect(upToDateEn.stdout).toContain("Already up to date");

    const upToDateZh = await runHuma(["merge", "feat-b", "--lang", "zh-CN"], ctx);
    expect(upToDateZh.exitCode).toBe(0);
    expect(upToDateZh.stdout).toContain("当前已是最新");

    // 4. Verify merged session has all 3 turns + 1 MergeRecord
    const showRes = await runHuma(["session", "show", "merge-cli-session", "--global", "--json"], ctx);
    expect(showRes.exitCode).toBe(0);
    const showJson = JSON.parse(showRes.stdout);
    expect(showJson.turns).toHaveLength(3);
    expect(showJson.merges).toHaveLength(1);
  }, 15_000);
});
