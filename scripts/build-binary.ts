import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const EMBEDDED_WORKER_PATH = join(ROOT, "packages", "cli", "src", "embedded-worker.ts");
const WORKER_ENTRY_PATH = join(ROOT, "packages", "server", "src", "worker.ts");
const CLI_ENTRY_PATH = join(ROOT, "packages", "cli", "src", "index.ts");

function parseArg(name: string): string | undefined {
  const prefix = `--${name}=`;
  for (let i = 2; i < process.argv.length; i += 1) {
    const arg = process.argv[i]!;
    if (arg.startsWith(prefix)) {
      return arg.slice(prefix.length);
    }
    if (arg === `--${name}` && i + 1 < process.argv.length) {
      return process.argv[i + 1];
    }
  }
  return undefined;
}

export async function withEmbeddedWorkerBundle<T>(fn: () => Promise<T>): Promise<T> {
  const originalContent = readFileSync(EMBEDDED_WORKER_PATH, "utf-8");

  const built = await Bun.build({
    entrypoints: [WORKER_ENTRY_PATH],
    target: "browser",
    format: "esm",
    minify: true,
  });

  if (!built.success || built.outputs.length === 0) {
    const logs = built.logs.map((l) => l.message).join("\n");
    throw new Error(`Failed to build Cloudflare Worker bundle:\n${logs}`);
  }

  const workerCode = await built.outputs[0]!.text();
  if (/["']node:[a-z]+["']/.test(workerCode)) {
    throw new Error("Cloudflare Worker bundle unexpectedly references a node:* builtin module.");
  }

  writeFileSync(
    EMBEDDED_WORKER_PATH,
    `// Auto-generated during build by scripts/build-binary.ts\nexport const EMBEDDED_WORKER_BUNDLE: string | null = ${JSON.stringify(workerCode)};\n`,
    "utf-8",
  );

  try {
    return await fn();
  } finally {
    writeFileSync(EMBEDDED_WORKER_PATH, originalContent, "utf-8");
  }
}

if (import.meta.main) {
  const target = parseArg("target");
  const outfile = resolve(ROOT, parseArg("outfile") ?? "dist/huma");
  mkdirSync(dirname(outfile), { recursive: true });

  await withEmbeddedWorkerBundle(async () => {
    const args = [process.execPath, "build", CLI_ENTRY_PATH, "--compile", "--outfile", outfile];
    if (target) {
      args.push(`--target=${target}`);
    }
    const proc = Bun.spawnSync(args, {
      cwd: ROOT,
      stdout: "inherit",
      stderr: "inherit",
    });
    if (proc.exitCode !== 0) {
      throw new Error(`bun build --compile failed with exit code ${proc.exitCode}`);
    }
  });

  console.log(`Built standalone binary (with embedded Cloudflare Worker bundle): ${outfile}`);
}
