import { mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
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

if (import.meta.main) {
  const target = parseArg("target");
  const outfile = resolve(ROOT, parseArg("outfile") ?? "dist/huma");
  mkdirSync(dirname(outfile), { recursive: true });

  const args = [process.execPath, "build", CLI_ENTRY_PATH, "--compile", "--outfile", outfile];
  if (target) {
    args.push(`--target=${target}`);
  }
  const defaultGdriveClientId = process.env.HUMA_DEFAULT_GDRIVE_CLIENT_ID?.trim();
  if (defaultGdriveClientId) {
    args.push(
      "--define",
      `process.env.HUMA_DEFAULT_GDRIVE_CLIENT_ID=${JSON.stringify(defaultGdriveClientId)}`,
    );
    const defaultGdriveClientSecret = process.env.HUMA_DEFAULT_GDRIVE_CLIENT_SECRET?.trim();
    if (defaultGdriveClientSecret) {
      args.push(
        "--define",
        `process.env.HUMA_DEFAULT_GDRIVE_CLIENT_SECRET=${JSON.stringify(defaultGdriveClientSecret)}`,
      );
    }
  }
  const proc = Bun.spawnSync(args, {
    cwd: ROOT,
    stdout: "inherit",
    stderr: "inherit",
  });
  if (proc.exitCode !== 0) {
    throw new Error(`bun build --compile failed with exit code ${proc.exitCode}`);
  }

  console.log(`Built standalone binary: ${outfile}`);
}
