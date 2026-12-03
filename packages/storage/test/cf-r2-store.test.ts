import { afterEach, describe, expect, test } from "bun:test";
import { accessSync, constants, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildWranglerEnv,
  CfR2ObjectStore,
  resolveWranglerWorkDir,
  stripAnsi,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Cloudflare R2 Wrangler working directory & ANSI sanitization", () => {
  test("stripAnsi removes CSI color codes, cursor escapes, and OSC hyperlinks while keeping text intact", () => {
    const raw =
      "\x1b[31m✘ \x1b[41;31m[\x1b[41;97mERROR\x1b[41;31m]\x1b[0m \x1b[1mMissing file or directory: /.wrangler/cache\x1b[0m\n" +
      "\x1b]8;;https://developers.cloudflare.com\x07Cloudflare Docs\x1b]8;;\x07";
    const cleaned = stripAnsi(raw);
    expect(cleaned).toBe(
      "✘ [ERROR] Missing file or directory: /.wrangler/cache\nCloudflare Docs",
    );
    expect(cleaned).not.toContain("\x1b");
    expect(cleaned).not.toContain("[31m");
    expect(cleaned).not.toContain("[41;31m");
  });

  test("resolveWranglerWorkDir creates a writable non-root directory and falls back from root or unwritable paths", () => {
    const humaHome = createTempDir("huma-wrangler-home-");
    const workDir = resolveWranglerWorkDir(humaHome);
    expect(workDir).toBe(resolve(join(humaHome, ".wrangler-work")));
    expect(workDir).not.toBe("/");
    expect(existsSync(workDir)).toBe(true);
    expect(() => accessSync(workDir, constants.W_OK)).not.toThrow();

    // Never returns "/" or "/.wrangler-work" when humaHome is "/"
    const rootFallback = resolveWranglerWorkDir("/");
    expect(rootFallback).not.toBe("/");
    expect(rootFallback).not.toBe("/.wrangler-work");
    expect(existsSync(rootFallback)).toBe(true);
    expect(() => accessSync(rootFallback, constants.W_OK)).not.toThrow();

    // Falls back to tmpdir when humaHome/.wrangler-work is blocked by a regular file
    const blockedHome = createTempDir("huma-wrangler-blocked-");
    writeFileSync(join(blockedHome, ".wrangler-work"), "not-a-directory", "utf-8");
    const blockedFallback = resolveWranglerWorkDir(blockedHome);
    expect(blockedFallback).toBe(resolve(join(tmpdir(), "huma-wrangler-work")));
    expect(blockedFallback).not.toBe("/");
    expect(() => accessSync(blockedFallback, constants.W_OK)).not.toThrow();
  });

  test("buildWranglerEnv disables color and metrics while preserving existing env variables", () => {
    const env = buildWranglerEnv({ PATH: "/usr/bin", CUSTOM_FLAG: "yes" });
    expect(env.PATH).toBe("/usr/bin");
    expect(env.CUSTOM_FLAG).toBe("yes");
    expect(env.NO_COLOR).toBe("1");
    expect(env.FORCE_COLOR).toBe("0");
    expect(env.WRANGLER_SEND_METRICS).toBe("false");
  });

  test("CfR2ObjectStore spawns wrangler in a writable cwd with NO_COLOR env and strips ANSI from errors", async () => {
    const sandbox = createTempDir("huma-cfr2-mock-");
    const envCaptureFile = join(sandbox, "captured.json");
    const mockScript = join(sandbox, "mock-wrangler.ts");

    writeFileSync(
      mockScript,
      `
import { writeFileSync } from "node:fs";
const args = process.argv.slice(2);
writeFileSync(
  ${JSON.stringify(envCaptureFile)},
  JSON.stringify({
    cwd: process.cwd(),
    NO_COLOR: process.env.NO_COLOR,
    FORCE_COLOR: process.env.FORCE_COLOR,
    WRANGLER_SEND_METRICS: process.env.WRANGLER_SEND_METRICS,
    args,
  }),
  "utf-8",
);
if (args[0] === "whoami") {
  console.log("You are logged in as test@example.com");
  process.exit(0);
}
if (args[0] === "r2" && args[1] === "bucket" && args[2] === "list") {
  console.error("\\x1b[31m✘ \\x1b[41;31m[\\x1b[41;97mERROR\\x1b[41;31m]\\x1b[0m Simulated R2 list failure");
  process.exit(1);
}
console.error("\\x1b[31m✘ [ERROR]\\x1b[0m Simulated R2 object failure");
process.exit(1);
`,
      "utf-8",
    );

    const store = new CfR2ObjectStore("my-huma-bucket", "sync", {
      wranglerCommand: [process.execPath, "run", mockScript],
      wranglerWorkDir: "/", // Intentionally pass "/" to verify it refuses root and falls back!
    });

    const verifyRes = await store.verify();
    expect(verifyRes.ok).toBe(false);
    expect(verifyRes.message).toContain("Simulated R2 list failure");
    expect(verifyRes.message).not.toContain("\x1b");
    expect(verifyRes.message).not.toContain("[31m");

    const captured = JSON.parse(readFileSync(envCaptureFile, "utf-8")) as {
      cwd: string;
      NO_COLOR: string;
      FORCE_COLOR: string;
      WRANGLER_SEND_METRICS: string;
    };
    expect(captured.cwd).not.toBe("/");
    expect(captured.NO_COLOR).toBe("1");
    expect(captured.FORCE_COLOR).toBe("0");
    expect(captured.WRANGLER_SEND_METRICS).toBe("false");

    await expect(store.read("manifest.json")).rejects.toThrow("Simulated R2 object failure");
    try {
      await store.write("manifest.json", new TextEncoder().encode("{}"));
      throw new Error("expected write to fail");
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      expect(msg).toContain("Simulated R2 object failure");
      expect(msg).not.toContain("\x1b");
      expect(msg).not.toContain("[31m");
    }
  });
});
