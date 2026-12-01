import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository } from "@huma/core";
import { createStorageTransport } from "@huma/storage";

const CLI_ENTRY = join(import.meta.dir, "..", "src", "index.ts");

function createMockWranglerScript(rootDir: string): string {
  const scriptPath = join(rootDir, "mock-wrangler.mjs");
  const stateDir = join(rootDir, "cf-state");
  mkdirSync(stateDir, { recursive: true });

  const script = `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const STATE = ${JSON.stringify(stateDir)};
const AUTH_FILE = join(STATE, ".authed");
const BUCKETS_DIR = join(STATE, "buckets");
mkdirSync(BUCKETS_DIR, { recursive: true });

const args = process.argv.slice(2);
const cmd = args[0];

if (cmd === "whoami") {
  if (!existsSync(AUTH_FILE)) {
    console.log("You are not authenticated. Please run \`wrangler login\`.");
    process.exit(0);
  }
  console.log("You are logged in with an OAuth Token, associated with the email test@example.com.");
  process.exit(0);
}

if (cmd === "login") {
  writeFileSync(AUTH_FILE, "ok\\n");
  console.log("Successfully logged in.");
  process.exit(0);
}

if (cmd === "r2" && args[1] === "bucket" && args[2] === "create") {
  const bucket = args[3];
  const dir = join(BUCKETS_DIR, bucket);
  if (existsSync(dir)) {
    console.error(\`The bucket "\${bucket}" already exists (code: 10004).\`);
    process.exit(1);
  }
  mkdirSync(dir, { recursive: true });
  console.log(\`Created bucket '\${bucket}'.\`);
  process.exit(0);
}

if (cmd === "r2" && args[1] === "bucket" && args[2] === "list") {
  const names = readdirSync(BUCKETS_DIR);
  for (const n of names) console.log(\`name: \${n}\`);
  process.exit(0);
}

if (cmd === "r2" && args[1] === "object") {
  const action = args[2];
  const spec = args[3];
  const slash = spec.indexOf("/");
  const bucket = spec.slice(0, slash);
  const key = spec.slice(slash + 1);
  const objPath = join(BUCKETS_DIR, bucket, key);

  const fileFlagIdx = args.indexOf("--file");
  const filePath = fileFlagIdx !== -1 ? args[fileFlagIdx + 1] : null;

  if (action === "put") {
    mkdirSync(dirname(objPath), { recursive: true });
    copyFileSync(filePath, objPath);
    console.log(\`Uploading \${key} to \${bucket}\`);
    process.exit(0);
  }

  if (action === "get") {
    if (!existsSync(objPath)) {
      console.error("The specified key does not exist (code: 10007).");
      process.exit(1);
    }
    mkdirSync(dirname(filePath), { recursive: true });
    copyFileSync(objPath, filePath);
    console.log(\`Downloading \${key} from \${bucket}\`);
    process.exit(0);
  }

  if (action === "delete") {
    rmSync(objPath, { force: true });
    process.exit(0);
  }
}

console.error("Unsupported mock wrangler args:", args.join(" "));
process.exit(1);
`;

  writeFileSync(scriptPath, script, "utf-8");
  chmodSync(scriptPath, 0o755);
  return scriptPath;
}

async function runCli(args: string[], env: Record<string, string>) {
  const proc = Bun.spawn([process.execPath, "run", CLI_ENTRY, ...args], {
    env: {
      ...process.env,
      HUMA_NO_BROWSER: "1",
      ...env,
    },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describe("Zero-server Cloudflare R2 OAuth Mount (`huma mount cloudflare` & `cf-r2://`)", () => {
  test(
    "authenticates via browser OAuth, mounts R2 bucket without keys/server, auto-clones on 2nd machine, and auto-forks on divergence",
    async () => {
      const root = mkdtempSync(join(tmpdir(), "huma-cfr2-test-"));
      const mockWrangler = createMockWranglerScript(root);
      const homeA = join(root, "home-a");
      const homeB = join(root, "home-b");
      const harnessHome = join(root, "empty-harness");
      const projectDir = join(root, "zero-server-app");
      mkdirSync(harnessHome, { recursive: true });
      mkdirSync(projectDir, { recursive: true });

      try {
        // --- Machine A: First-time `huma mount cloudflare` triggers browser login + bucket creation ---
        const mountA = await runCli(
          ["mount", "cloudflare", "--device-id", "mac-a", "--json"],
          {
            HUMA_HOME: homeA,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountA.exitCode).toBe(0);
        const mountAJson = JSON.parse(mountA.stdout) as {
          authenticatedViaBrowser: boolean;
          bucketCreated: boolean;
          remote: { kind: string; url: string };
        };
        expect(mountAJson.authenticatedViaBrowser).toBe(true);
        expect(mountAJson.bucketCreated).toBe(true);
        expect(mountAJson.remote.kind).toBe("cf-r2");
        expect(mountAJson.remote.url).toBe("cf-r2://huma-storage");

        // Machine A creates a session + turns + large blob artifact (override threshold via repoConfig)
        const repoA = new HumaRepository({ humaHome: homeA });
        writeFileSync(
          repoA.paths.repoConfigPath,
          `${JSON.stringify({ schemaVersion: 1, blobThresholdBytes: 128, createdAt: new Date().toISOString() }, null, 2)}\n`,
        );

        const meta = await repoA.createSession({
          cwd: projectDir,
          title: "Zero Server R2 Session",
          slug: "zero-server-r2-session",
          sourceHarness: "antigravity",
        });
        const projectFp = repoA
          .listProjects()
          .find((p) => p.meta.name === "zero-server-app")!.meta.fingerprint;

        await repoA.appendTurn(projectFp, meta.slug, {
          role: "user",
          content: "Mount Cloudflare R2 with a single browser OAuth click.",
        });

        const payload = new Uint8Array(400);
        for (let i = 0; i < payload.length; i += 1) payload[i] = (i * 13) & 0xff;
        const art = await repoA.writeArtifact(projectFp, meta.slug, "snapshot.bin", payload);
        expect(art.storedAsBlobPointer).toBe(true);

        await repoA.commit({ all: true, message: "Add zero-server session" });
        await repoA.checkpoint({ name: "v1-r2", message: "Zero server checkpoint" });

        // Verify & push via `cf-r2://`
        const transportA = createStorageTransport(repoA, "origin", undefined, {
          wranglerCommand: [mockWrangler],
        });
        expect((await transportA.verify()).ok).toBe(true);
        const pushA = await transportA.push();
        expect(pushA.updated).toBe(true);
        expect(pushA.blobsUploaded).toBe(1);

        // --- Machine B: Same single command `huma mount cloudflare` -> reuses bucket & auto-clones everything! ---
        const mountB = await runCli(
          ["mount", "cloudflare", "--device-id", "mac-b", "--json"],
          {
            HUMA_HOME: homeB,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountB.exitCode).toBe(0);
        const mountBJson = JSON.parse(mountB.stdout) as {
          bucketCreated: boolean;
          sessionsCount: number;
          pull: { updated: boolean; blobsDownloaded: number; diverged: boolean };
        };
        expect(mountBJson.bucketCreated).toBe(false);
        expect(mountBJson.pull.updated).toBe(true);
        expect(mountBJson.pull.diverged).toBe(false);
        expect(mountBJson.pull.blobsDownloaded).toBe(1);
        expect(mountBJson.sessionsCount).toBe(1);

        const repoB = new HumaRepository({ humaHome: homeB });
        const restored = repoB.readArtifact(projectFp, meta.slug, "snapshot.bin");
        expect(restored).not.toBeNull();
        expect(restored!.content).toEqual(payload);

        // Concurrent divergence test on cf-r2:// -> safely auto-forks to device/mac-b/main
        const transportB = createStorageTransport(repoB, "origin", undefined, {
          wranglerCommand: [mockWrangler],
        });
        await repoA.appendTurn(projectFp, meta.slug, { role: "assistant", content: "Offline A" });
        await repoA.commit({ all: true, message: "Offline A" });
        await repoB.appendTurn(projectFp, meta.slug, { role: "assistant", content: "Offline B" });
        await repoB.commit({ all: true, message: "Offline B" });

        expect((await transportA.push()).diverged).toBe(false);
        const pushB = await transportB.push();
        expect(pushB.diverged).toBe(true);
        expect(pushB.deviceBranchCreated).toBe("device/mac-b/main");
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    },
    20_000,
  );
});
