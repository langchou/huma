import { existsSync, mkdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const TSNET_SOURCE_DIR = join(ROOT, "tools", "huma-tsnet");
const TAURI_BINARIES_DIR = join(ROOT, "apps", "desktop", "src-tauri", "binaries");

export interface GoTargetMapping {
  readonly rustTarget: string;
  readonly goos: string;
  readonly goarch: string;
  readonly ext: string;
}

export function resolveHostRustTarget(): string {
  const platform = process.platform;
  const arch = process.arch;
  if (platform === "darwin" && arch === "arm64") return "aarch64-apple-darwin";
  if (platform === "darwin" && arch === "x64") return "x86_64-apple-darwin";
  if (platform === "win32" && arch === "x64") return "x86_64-pc-windows-msvc";
  if (platform === "win32" && arch === "arm64") return "aarch64-pc-windows-msvc";
  if (platform === "linux" && arch === "x64") return "x86_64-unknown-linux-gnu";
  if (platform === "linux" && arch === "arm64") return "aarch64-unknown-linux-gnu";
  throw new Error(`Unsupported host platform/arch for huma-tsnet: ${platform}/${arch}`);
}

export function mapRustTargetToGo(rustTarget: string): GoTargetMapping {
  const normalized = rustTarget.trim();
  switch (normalized) {
    case "aarch64-apple-darwin":
      return { rustTarget: normalized, goos: "darwin", goarch: "arm64", ext: "" };
    case "x86_64-apple-darwin":
      return { rustTarget: normalized, goos: "darwin", goarch: "amd64", ext: "" };
    case "x86_64-pc-windows-msvc":
    case "x86_64-pc-windows-gnu":
      return { rustTarget: normalized, goos: "windows", goarch: "amd64", ext: ".exe" };
    case "aarch64-pc-windows-msvc":
      return { rustTarget: normalized, goos: "windows", goarch: "arm64", ext: ".exe" };
    case "x86_64-unknown-linux-gnu":
    case "x86_64-unknown-linux-musl":
      return { rustTarget: normalized, goos: "linux", goarch: "amd64", ext: "" };
    case "aarch64-unknown-linux-gnu":
    case "aarch64-unknown-linux-musl":
      return { rustTarget: normalized, goos: "linux", goarch: "arm64", ext: "" };
    default:
      throw new Error(`Unsupported Rust target triple for huma-tsnet: "${rustTarget}"`);
  }
}

export function tsnetOutputPathForTarget(rustTarget: string): string {
  const mapping = mapRustTargetToGo(rustTarget);
  return join(TAURI_BINARIES_DIR, `huma-tsnet-${mapping.rustTarget}${mapping.ext}`);
}

export function buildTsnetSidecar(options?: {
  readonly rustTarget?: string;
  readonly quiet?: boolean;
}): string {
  const rustTarget = options?.rustTarget?.trim() || resolveHostRustTarget();
  const mapping = mapRustTargetToGo(rustTarget);
  const outPath = tsnetOutputPathForTarget(rustTarget);

  if (!existsSync(join(TSNET_SOURCE_DIR, "go.mod"))) {
    throw new Error(`huma-tsnet Go module not found at ${TSNET_SOURCE_DIR}`);
  }

  mkdirSync(TAURI_BINARIES_DIR, { recursive: true });

  if (!options?.quiet) {
    console.log(
      `Building huma-tsnet sidecar (${mapping.goos}/${mapping.goarch} -> ${outPath})...`,
    );
  }

  const proc = Bun.spawnSync(
    [
      "go",
      "build",
      "-trimpath",
      "-ldflags=-s -w",
      "-o",
      outPath,
      ".",
    ],
    {
      cwd: TSNET_SOURCE_DIR,
      stdin: "ignore",
      stdout: "inherit",
      stderr: "inherit",
      env: {
        ...process.env,
        CGO_ENABLED: "0",
        GOOS: mapping.goos,
        GOARCH: mapping.goarch,
      },
    },
  );

  if (proc.exitCode !== 0) {
    throw new Error(
      `Failed to build huma-tsnet sidecar for ${rustTarget} (exit ${proc.exitCode}). Ensure Go >= 1.24 is installed.`,
    );
  }

  if (!existsSync(outPath)) {
    throw new Error(`Expected huma-tsnet binary at ${outPath} was not created.`);
  }

  if (!options?.quiet) {
    const sizeMb = (statSync(outPath).size / (1024 * 1024)).toFixed(1);
    console.log(`Built huma-tsnet sidecar (${sizeMb} MiB): ${outPath}`);
  }

  return outPath;
}

function parseTargetArg(argv: readonly string[]): string | undefined {
  for (let i = 2; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg.startsWith("--target=")) {
      return arg.slice("--target=".length);
    }
    if (arg === "--target" && i + 1 < argv.length) {
      return argv[i + 1];
    }
  }
  return undefined;
}

if (import.meta.main) {
  try {
    buildTsnetSidecar({ rustTarget: parseTargetArg(process.argv) });
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
}
