import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository } from "@huma/core";

const CLI_ENTRY = join(import.meta.dir, "..", "src", "index.ts");

function createMockWranglerScript(rootDir: string): { scriptPath: string; bucketsDir: string } {
  const scriptPath = join(rootDir, "mock-wrangler.mjs");
  const stateDir = join(rootDir, "cf-state");
  const bucketsDir = join(stateDir, "buckets");
  mkdirSync(bucketsDir, { recursive: true });

  const script = `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const STATE = ${JSON.stringify(stateDir)};
const AUTH_FILE = join(STATE, ".authed");
const BUCKETS_DIR = ${JSON.stringify(bucketsDir)};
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
  return { scriptPath, bucketsDir };
}

function listFilesRecursive(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...listFilesRecursive(full));
    } else {
      out.push(full);
    }
  }
  return out;
}

async function runCli(args: string[], env: Record<string, string>) {
  const cleanEnv = { ...process.env };
  delete cleanEnv.HUMA_PASSPHRASE;
  delete cleanEnv.HUMA_ENCRYPTION_KEY;
  const proc = Bun.spawn([process.execPath, "run", CLI_ENTRY, ...args], {
    env: {
      ...cleanEnv,
      HUMA_NO_BROWSER: "1",
      HUMA_LANG: "en",
      NO_COLOR: "1",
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

describe("CLI end-to-end encryption (`--passphrase` across mount, sync, remote, pull, logout)", () => {
  test(
    "encrypts bundles & blobs via `huma mount cloudflare --passphrase`, decrypts on 2nd machine, and rejects missing/wrong passphrases",
    async () => {
      const root = mkdtempSync(join(tmpdir(), "huma-enc-cli-test-"));
      const { scriptPath: mockWrangler, bucketsDir } = createMockWranglerScript(root);
      const homeA = join(root, "home-a");
      const homeNoKey = join(root, "home-nokey");
      const homeWrongKey = join(root, "home-wrongkey");
      const homeB = join(root, "home-b");
      const harnessHome = join(root, "empty-harness");
      const projectDir = join(root, "secret-project");
      mkdirSync(harnessHome, { recursive: true });
      mkdirSync(projectDir, { recursive: true });

      const secretPassphrase = "correct-horse-battery-staple-42";
      const secretTurnContent = "TOP_SECRET_ARCHITECTURE_DECISION_TOKEN_99182";
      const secretBlobContent = new TextEncoder().encode(
        "SUPER_CONFIDENTIAL_ARTIFACT_PAYLOAD_".repeat(20),
      );

      try {
        // 1. Machine A mounts Cloudflare R2 with `--passphrase`
        const mountA = await runCli(
          [
            "mount",
            "cloudflare",
            "--device-id",
            "mac-a",
            "--passphrase",
            secretPassphrase,
            "--json",
          ],
          {
            HUMA_HOME: homeA,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountA.exitCode).toBe(0);
        const mountAJson = JSON.parse(mountA.stdout) as {
          remote: { hasEncryptionPassphrase: boolean; hasStoredCredentials: boolean };
        };
        expect(mountAJson.remote.hasEncryptionPassphrase).toBe(true);
        expect(mountAJson.remote.hasStoredCredentials).toBe(true);

        // Verify passphrase is stored in 0600 credentials.json and NOT leaked in config.json
        const repoA = new HumaRepository({ humaHome: homeA });
        const configTextA = readFileSync(repoA.paths.configPath, "utf-8");
        expect(configTextA).not.toContain(secretPassphrase);
        if (process.platform !== "win32") {
          expect(statSync(repoA.paths.credentialsPath).mode & 0o777).toBe(0o600);
        }

        // `huma remote list` displays `(encrypted)`
        const remoteListA = await runCli(["remote", "list"], {
          HUMA_HOME: homeA,
          HUMA_HARNESS_HOME: harnessHome,
        });
        expect(remoteListA.exitCode).toBe(0);
        expect(remoteListA.stdout).toContain("(encrypted)");

        // 2. Machine A records a session + turn + blob artifact and runs `huma sync`
        writeFileSync(
          repoA.paths.repoConfigPath,
          `${JSON.stringify({ schemaVersion: 1, blobThresholdBytes: 128, createdAt: new Date().toISOString() }, null, 2)}\n`,
        );

        const meta = await repoA.createSession({
          cwd: projectDir,
          title: "Encrypted Design Review",
          slug: "encrypted-design-review",
          sourceHarness: "claude-code",
        });
        const projectFp = repoA
          .listProjects()
          .find((p) => p.meta.name === "secret-project")!.meta.fingerprint;

        await repoA.appendTurn(projectFp, meta.slug, {
          role: "user",
          content: secretTurnContent,
        });
        const art = await repoA.writeArtifact(
          projectFp,
          meta.slug,
          "design-secret.txt",
          secretBlobContent,
        );
        expect(art.storedAsBlobPointer).toBe(true);
        await repoA.commit({ all: true, message: "Commit confidential session" });

        const syncA = await runCli(["sync", "--no-commit", "--json"], {
          HUMA_HOME: homeA,
          HUMA_HARNESS_HOME: harnessHome,
          HUMA_WRANGLER_BIN: mockWrangler,
        });
        expect(syncA.exitCode).toBe(0);
        const syncAJson = JSON.parse(syncA.stdout) as {
          push: { updated: boolean; encrypted: boolean; blobsUploaded: number };
        };
        expect(syncAJson.push.updated).toBe(true);
        expect(syncAJson.push.encrypted).toBe(true);
        expect(syncAJson.push.blobsUploaded).toBe(1);

        // Verify stored objects in R2 bucket have HUMAENC1 framing and zero plaintext leak
        const bucketFiles = listFilesRecursive(join(bucketsDir, "huma-storage"));
        const binaryObjects = bucketFiles.filter((f) => !f.endsWith("manifest.json"));
        expect(binaryObjects.length).toBeGreaterThanOrEqual(2); // bundle + blob
        for (const objFile of binaryObjects) {
          const rawBytes = readFileSync(objFile);
          expect(new TextDecoder().decode(rawBytes.subarray(0, 8))).toBe("HUMAENC1");
          const rawLatin1 = Buffer.from(rawBytes).toString("latin1");
          expect(rawLatin1).not.toContain(secretTurnContent);
          expect(rawLatin1).not.toContain("SUPER_CONFIDENTIAL_ARTIFACT_PAYLOAD_");
        }

        // 3. Machine without passphrase fails cleanly when mounting encrypted bucket
        const mountNoKey = await runCli(
          ["mount", "cloudflare", "--device-id", "mac-nokey", "--json"],
          {
            HUMA_HOME: homeNoKey,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountNoKey.exitCode).not.toBe(0);
        expect(`${mountNoKey.stdout}\n${mountNoKey.stderr}`).toMatch(/encrypted|passphrase/i);

        // 4. Machine with wrong passphrase fails cleanly when mounting encrypted bucket
        const mountWrongKey = await runCli(
          [
            "mount",
            "cloudflare",
            "--device-id",
            "mac-wrong",
            "--passphrase",
            "wrong-passphrase-attempt",
            "--json",
          ],
          {
            HUMA_HOME: homeWrongKey,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountWrongKey.exitCode).not.toBe(0);
        expect(`${mountWrongKey.stdout}\n${mountWrongKey.stderr}`).toMatch(
          /wrong|invalid|passphrase|key/i,
        );

        // 5. Machine B with matching `--passphrase` mounts, pulls, and decrypts everything cleanly!
        const mountB = await runCli(
          [
            "mount",
            "cloudflare",
            "--device-id",
            "mac-b",
            "--passphrase",
            secretPassphrase,
            "--json",
          ],
          {
            HUMA_HOME: homeB,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(mountB.exitCode).toBe(0);
        const mountBJson = JSON.parse(mountB.stdout) as {
          sessionsCount: number;
          pull: { updated: boolean; encrypted: boolean; blobsDownloaded: number };
        };
        expect(mountBJson.pull.updated).toBe(true);
        expect(mountBJson.pull.encrypted).toBe(true);
        expect(mountBJson.pull.blobsDownloaded).toBe(1);
        expect(mountBJson.sessionsCount).toBe(1);

        const repoB = new HumaRepository({ humaHome: homeB });
        const detailB = repoB.getSession(projectFp, meta.slug);
        expect(detailB).not.toBeNull();
        expect(detailB!.turns[0]!.content).toBe(secretTurnContent);
        const restoredArt = repoB.readArtifact(projectFp, meta.slug, "design-secret.txt");
        expect(restoredArt).not.toBeNull();
        expect(restoredArt!.content).toEqual(secretBlobContent);

        // 6. `huma logout origin` clears saved encryption passphrase, and one-off `--passphrase` override still works
        const logoutB = await runCli(["logout", "origin", "--json"], {
          HUMA_HOME: homeB,
          HUMA_HARNESS_HOME: harnessHome,
        });
        expect(logoutB.exitCode).toBe(0);
        expect(JSON.parse(logoutB.stdout).removedPassphrase).toBe(true);

        // Machine A pushes a 2nd turn so Machine B has an update to pull
        await repoA.appendTurn(projectFp, meta.slug, {
          role: "assistant",
          content: "Follow-up encrypted response",
        });
        await repoA.commit({ all: true, message: "Second encrypted commit" });
        const pushA2 = await runCli(["push"], {
          HUMA_HOME: homeA,
          HUMA_HARNESS_HOME: harnessHome,
          HUMA_WRANGLER_BIN: mockWrangler,
        });
        expect(pushA2.exitCode).toBe(0);
        expect(pushA2.stdout).toContain("encrypted");

        // Machine B pull without passphrase now fails (since logout cleared it)
        const pullBNoKey = await runCli(["pull"], {
          HUMA_HOME: homeB,
          HUMA_HARNESS_HOME: harnessHome,
          HUMA_WRANGLER_BIN: mockWrangler,
        });
        expect(pullBNoKey.exitCode).not.toBe(0);

        // Machine B pull with one-off `--passphrase` succeeds
        const pullBOverride = await runCli(
          ["pull", "origin", "main", "--passphrase", secretPassphrase],
          {
            HUMA_HOME: homeB,
            HUMA_HARNESS_HOME: harnessHome,
            HUMA_WRANGLER_BIN: mockWrangler,
          },
        );
        expect(pullBOverride.exitCode).toBe(0);
        expect(pullBOverride.stdout).toContain("encrypted");
        expect(repoB.getSession(projectFp, meta.slug)!.turns).toHaveLength(2);
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    },
    25_000,
  );
});
