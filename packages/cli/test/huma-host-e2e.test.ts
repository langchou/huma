import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository } from "@huma/core";
import { startBunHumaServer } from "@huma/server";
import {
  addRemote,
  createStorageTransport,
  probeHumaHost,
  toHumaRemoteUrl,
} from "@huma/storage";

const CLI_ENTRY = join(import.meta.dir, "..", "src", "index.ts");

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

describe("Huma Host E2E (2-Device Sync, Web Portal Index & CLI login/clone)", () => {
  test(
    "syncs sessions, large blobs, checkpoints, portal catalog, divergence auto-fork, and CLI login --clone",
    async () => {
      const root = mkdtempSync(join(tmpdir(), "huma-host-e2e-"));
      const serverDataDir = join(root, "host-data");
      const homeA = join(root, "home-a");
      const homeB = join(root, "home-b");
      const homeC = join(root, "home-c");
      const harnessHome = join(root, "empty-harness");
      const projectDir = join(root, "my-app");
      mkdirSync(harnessHome, { recursive: true });
      mkdirSync(projectDir, { recursive: true });

      const server = startBunHumaServer({
        port: 0,
        host: "127.0.0.1",
        dataDir: serverDataDir,
      });

      try {
        expect(server.adminToken.startsWith("huma_adm_")).toBe(true);
        expect(server.adminTokenGenerated).toBe(true);
        expect(existsSync(join(serverDataDir, ".admin-token"))).toBe(true);

        const health = await probeHumaHost(server.url);
        expect(health?.ok).toBe(true);
        expect(health?.service).toBe("huma-host");

        // --- Device A: Initialize with low blob threshold, create session + turns + small & large artifacts ---
        const repoA = new HumaRepository({ humaHome: homeA });
        await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

        const meta = await repoA.createSession({
          cwd: projectDir,
          title: "Cloudflare Host Design",
          slug: "cloudflare-host-design",
          sourceHarness: "antigravity",
        });
        const projectsA = repoA.listProjects();
        const projectFp = projectsA.find((p) => p.meta.name === "my-app")!.meta.fingerprint;

        await repoA.appendTurn(projectFp, meta.slug, {
          role: "user",
          content: "Let us design a Huma Host on Cloudflare Workers + R2.",
        });
        await repoA.appendTurn(projectFp, meta.slug, {
          role: "assistant",
          model: "gemini-4-neon",
          content: "Using Hono with R2 ETag conditional writes and a built-in Web Portal.",
        });
        await repoA.writeArtifact(
          projectFp,
          meta.slug,
          "architecture.md",
          "# Huma Host\n\nDual runtime: Cloudflare Workers + Docker.",
        );

        const largePayload = new Uint8Array(512);
        for (let i = 0; i < largePayload.length; i += 1) {
          largePayload[i] = (i * 17) & 0xff;
        }
        const blobRes = await repoA.writeArtifact(projectFp, meta.slug, "diagram.bin", largePayload);
        expect(blobRes.storedAsBlobPointer).toBe(true);

        await repoA.commit({ all: true, message: "Add Huma Host design session" });
        await repoA.checkpoint({ name: "v1-host", message: "Host MVP milestone" });

        // Bind Device A to live Huma Host and push
        const { remoteUrl } = toHumaRemoteUrl(server.url);
        await addRemote(repoA, "origin", remoteUrl, { humaToken: server.adminToken });
        const transportA = createStorageTransport(repoA, "origin");
        expect((await transportA.verify()).ok).toBe(true);

        const pushA = await transportA.push();
        expect(pushA.updated).toBe(true);
        expect(pushA.blobsUploaded).toBe(1);
        expect(pushA.manifestGeneration).toBe(1);

        // Verify Web Portal read-index endpoints were populated automatically by push()
        const authHeaders = { Authorization: `Bearer ${server.adminToken}` };
        const catRes = await fetch(`${server.url}/api/v1/catalog`, { headers: authHeaders });
        expect(catRes.status).toBe(200);
        const catalog = (await catRes.json()) as {
          projects: Array<{ fingerprint: string; name: string; sessionCount: number }>;
          sessions: Array<{ slug: string; turnCount: number; artifactCount: number }>;
          checkpoints: Array<{ name: string }>;
        };
        expect(catalog.projects.some((p) => p.fingerprint === projectFp)).toBe(true);
        expect(catalog.sessions.some((s) => s.slug === "cloudflare-host-design" && s.turnCount === 2)).toBe(
          true,
        );
        expect(catalog.checkpoints.some((c) => c.name === "v1-host")).toBe(true);

        const docRes = await fetch(
          `${server.url}/api/v1/sessions/${encodeURIComponent(projectFp)}/cloudflare-host-design`,
          { headers: authHeaders },
        );
        expect(docRes.status).toBe(200);
        const doc = (await docRes.json()) as {
          turns: Array<{ content: string }>;
          artifacts: Array<{ relativeName: string; isBlobPointer: boolean; inlinePreview?: string | null }>;
        };
        expect(doc.turns.length).toBe(2);
        expect(doc.artifacts.some((a) => a.relativeName === "architecture.md" && a.inlinePreview?.includes("Dual runtime"))).toBe(true);
        expect(doc.artifacts.some((a) => a.relativeName === "diagram.bin" && a.isBlobPointer)).toBe(true);

        // --- Device B: Join pristine via transport pull (auto-adopt + blob download) ---
        const repoB = new HumaRepository({ humaHome: homeB });
        await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });
        await addRemote(repoB, "origin", remoteUrl, { humaToken: server.adminToken });
        const transportB = createStorageTransport(repoB, "origin");

        const pullB = await transportB.pull();
        expect(pullB.updated).toBe(true);
        expect(pullB.diverged).toBe(false);
        expect(pullB.blobsDownloaded).toBe(1);

        const restoredBlob = repoB.readArtifact(projectFp, meta.slug, "diagram.bin");
        expect(restoredBlob).not.toBeNull();
        expect(restoredBlob!.content).toEqual(largePayload);

        // Device B adds a turn & pushes -> Device A pulls (fast-forward)
        await repoB.appendTurn(projectFp, meta.slug, {
          role: "user",
          content: "Continuing from Laptop B!",
        });
        await repoB.commit({ all: true, message: "Turn from Laptop B" });
        const pushB = await transportB.push();
        expect(pushB.updated).toBe(true);
        expect(pushB.diverged).toBe(false);

        const pullA = await transportA.pull();
        expect(pullA.updated).toBe(true);
        expect(repoA.getSession(projectFp, meta.slug)!.turns.length).toBe(3);

        // Concurrent divergence -> Device B auto-forks to device/mac-b/main
        await repoA.appendTurn(projectFp, meta.slug, {
          role: "assistant",
          content: "Offline branch edit from A",
        });
        await repoA.commit({ all: true, message: "Offline A" });
        await repoB.appendTurn(projectFp, meta.slug, {
          role: "assistant",
          content: "Offline branch edit from B",
        });
        await repoB.commit({ all: true, message: "Offline B" });

        expect((await transportA.push()).diverged).toBe(false);
        const pushBDiverged = await transportB.push();
        expect(pushBDiverged.diverged).toBe(true);
        expect(pushBDiverged.deviceBranchCreated).toBe("device/mac-b/main");

        // --- Device C: Full CLI `huma login <url> --token <tok> --clone --json` ---
        // Mint a dedicated revocable device token via Host API first
        const tokRes = await fetch(`${server.url}/api/v1/tokens`, {
          method: "POST",
          headers: { ...authHeaders, "Content-Type": "application/json" },
          body: JSON.stringify({ name: "CLI Laptop C" }),
        });
        expect(tokRes.status).toBe(201);
        const { token: deviceTokenC } = (await tokRes.json()) as { token: string };

        const loginRes = await runCli(
          ["login", server.url, "--token", deviceTokenC, "--clone", "--device-id", "mac-c", "--json"],
          { HUMA_HOME: homeC, HUMA_HARNESS_HOME: harnessHome },
        );
        expect(loginRes.exitCode).toBe(0);
        const loginJson = JSON.parse(loginRes.stdout) as {
          role: string;
          sessionsCount: number;
          remote: { kind: string };
        };
        expect(loginJson.role).toBe("device");
        expect(loginJson.remote.kind).toBe("huma");
        expect(loginJson.sessionsCount).toBe(1);

        // Verify `huma list --all --json` on Device C sees the cloned session
        const listC = await runCli(["list", "--all", "--json"], {
          HUMA_HOME: homeC,
          HUMA_HARNESS_HOME: harnessHome,
        });
        expect(listC.exitCode).toBe(0);
        const listJson = JSON.parse(listC.stdout) as { sessions: Array<{ meta: { slug: string } }> };
        expect(listJson.sessions.some((s) => s.meta.slug === "cloudflare-host-design")).toBe(true);

        // Verify `huma logout --json` clears credentials cleanly
        const logoutC = await runCli(["logout", "--json"], {
          HUMA_HOME: homeC,
          HUMA_HARNESS_HOME: harnessHome,
        });
        expect(logoutC.exitCode).toBe(0);
        expect(JSON.parse(logoutC.stdout)).toEqual({ remote: "origin", removed: true });
      } finally {
        server.stop();
        rmSync(root, { recursive: true, force: true });
      }
    },
    20_000,
  );
});
