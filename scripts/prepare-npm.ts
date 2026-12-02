import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const OUT_DIR = join(ROOT, "dist", "npm");
const BIN_DIR = join(OUT_DIR, "bin");
const BUNDLE_DIR = join(OUT_DIR, "dist");

const rootPkg = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf-8")) as {
  version: string;
  description: string;
};

const REPO = "langchou/huma";
const NPM_PACKAGE_NAME = "huma-git";
const VERSION = process.env.HUMA_RELEASE_VERSION?.replace(/^v/, "") || rootPkg.version;

// Clean previous npm staging directory
rmSync(OUT_DIR, { recursive: true, force: true });
mkdirSync(BIN_DIR, { recursive: true });
mkdirSync(BUNDLE_DIR, { recursive: true });

// 1. Bundle CLI + all internal @huma/* packages
const buildProc = Bun.spawnSync(
  [
    process.execPath,
    "build",
    join(ROOT, "packages", "cli", "src", "index.ts"),
    "--outfile",
    join(BUNDLE_DIR, "index.js"),
    "--target",
    "bun",
    "--format",
    "esm",
  ],
  { stdout: "inherit", stderr: "inherit" },
);

if (buildProc.exitCode !== 0) {
  throw new Error(`Failed to bundle CLI for npm package (exit ${buildProc.exitCode}).`);
}

// 2. Write universal Node + Bun CLI shim (bin/huma.mjs)
const launcherSource = `#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, renameSync, writeFileSync } from "node:fs";
import { homedir, platform, arch } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = process.env.HUMA_REPO || ${JSON.stringify(REPO)};
const PKG_VERSION = ${JSON.stringify(VERSION)};
const __dirname = dirname(fileURLToPath(import.meta.url));
const BUNDLE_PATH = resolve(__dirname, "..", "dist", "index.js");

function exitWithChild(res) {
  if (res.error) {
    console.error("error:", res.error.message);
    process.exit(1);
  }
  if (res.signal) {
    process.kill(process.pid, res.signal);
    return;
  }
  process.exit(res.status ?? 0);
}

// Fast path 1: Already running inside Bun (e.g. bunx huma-git or bun)
if (typeof process.versions.bun === "string") {
  const mod = await import(BUNDLE_PATH);
  await mod.runCli(process.argv);
  process.exit(process.exitCode ?? 0);
}

// Fast path 2: Running under Node, but Bun is available on PATH (zero download)
if (process.env.HUMA_PREFER_BINARY !== "1") {
  const bunCheck = spawnSync("bun", ["--version"], { stdio: "ignore" });
  if (bunCheck.status === 0) {
    const res = spawnSync("bun", [BUNDLE_PATH, ...process.argv.slice(2)], {
      stdio: "inherit",
      env: process.env,
    });
    exitWithChild(res);
  }
}

// Fallback path 3: Pure Node machine without Bun -> fetch & cache standalone GitHub Release binary
function detectTarget() {
  const osName = platform();
  const cpuArch = arch();
  let osPart;
  if (osName === "darwin") osPart = "darwin";
  else if (osName === "linux") osPart = "linux";
  else {
    throw new Error(\`Unsupported OS "\${osName}" for standalone binary. Install Bun (https://bun.sh) to run huma-git.\`);
  }

  let archPart;
  if (cpuArch === "arm64") archPart = "arm64";
  else if (cpuArch === "x64") archPart = "x64";
  else {
    throw new Error(\`Unsupported CPU architecture "\${cpuArch}". Install Bun (https://bun.sh) to run huma-git.\`);
  }

  return \`\${osPart}-\${archPart}\`;
}

async function downloadFile(url) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) {
    return null;
  }
  return new Uint8Array(await res.arrayBuffer());
}

async function ensureStandaloneBinary() {
  const target = detectTarget();
  const asset = \`huma-\${target}\`;
  const cacheRoot = process.env.XDG_CACHE_HOME
    ? join(process.env.XDG_CACHE_HOME, "huma", "bin")
    : join(homedir(), ".cache", "huma", "bin");
  const binPath = join(cacheRoot, \`huma-v\${PKG_VERSION}-\${target}\`);

  if (existsSync(binPath)) {
    return binPath;
  }

  const candidateBases = [
    \`https://github.com/\${REPO}/releases/download/v\${PKG_VERSION}\`,
    \`https://github.com/\${REPO}/releases/latest/download\`,
  ];

  let binaryBytes = null;
  let chosenBase = null;
  for (const base of candidateBases) {
    binaryBytes = await downloadFile(\`\${base}/\${asset}\`);
    if (binaryBytes) {
      chosenBase = base;
      break;
    }
  }

  if (!binaryBytes || !chosenBase) {
    throw new Error(
      \`Could not download prebuilt binary \${asset} from GitHub Releases for \${REPO}.\\n\` +
      \`Either install Bun (curl -fsSL https://bun.sh/install | bash) or publish release v\${PKG_VERSION} first.\`,
    );
  }

  const checksumsBytes = await downloadFile(\`\${chosenBase}/checksums.txt\`);
  if (checksumsBytes) {
    const checksumsText = new TextDecoder("utf-8").decode(checksumsBytes);
    for (const line of checksumsText.split(/\\r?\\n/)) {
      const parts = line.trim().split(/\\s+/);
      if (parts.length >= 2 && (parts[1] === asset || parts[1] === \`*\${asset}\`)) {
        const expected = parts[0];
        const actual = createHash("sha256").update(binaryBytes).digest("hex");
        if (actual !== expected) {
          throw new Error(\`SHA-256 mismatch for \${asset} (expected \${expected}, got \${actual}).\`);
        }
        break;
      }
    }
  }

  mkdirSync(cacheRoot, { recursive: true });
  const tmpPath = \`\${binPath}.tmp.\${process.pid}\`;
  writeFileSync(tmpPath, binaryBytes);
  chmodSync(tmpPath, 0o755);
  renameSync(tmpPath, binPath);
  return binPath;
}

try {
  const binPath = await ensureStandaloneBinary();
  const res = spawnSync(binPath, process.argv.slice(2), {
    stdio: "inherit",
    env: process.env,
  });
  exitWithChild(res);
} catch (err) {
  console.error("error:", err instanceof Error ? err.message : String(err));
  process.exit(1);
}
`;

const binPath = join(BIN_DIR, "huma.mjs");
writeFileSync(binPath, launcherSource, "utf-8");
chmodSync(binPath, 0o755);

// 3. Generate clean zero-dependency npm package.json
const npmPkg = {
  name: NPM_PACKAGE_NAME,
  version: VERSION,
  description: rootPkg.description,
  type: "module",
  license: "MIT",
  bin: {
    huma: "bin/huma.mjs",
  },
  files: ["bin", "dist", "assets", "README.md"],
  keywords: [
    "huma",
    "git",
    "ai",
    "coding-agent",
    "session",
    "version-control",
    "antigravity",
    "agy-cli",
    "claude-code",
    "codex",
    "kimi",
    "zcode",
    "pi",
    "workbuddy",
    "cloudflare-r2",
    "zero-server",
    "encryption",
    "webdav",
    "r2",
    "s3",
  ],
  repository: {
    type: "git",
    url: `git+https://github.com/${REPO}.git`,
  },
  homepage: `https://github.com/${REPO}#readme`,
  bugs: {
    url: `https://github.com/${REPO}/issues`,
  },
  engines: {
    node: ">=18.0.0",
  },
  publishConfig: {
    access: "public",
  },
};

writeFileSync(join(OUT_DIR, "package.json"), `${JSON.stringify(npmPkg, null, 2)}\n`, "utf-8");

// 4. Copy README.md, logo assets (and LICENSE if present)
if (existsSync(join(ROOT, "README.md"))) {
  copyFileSync(join(ROOT, "README.md"), join(OUT_DIR, "README.md"));
}
const assetsOutDir = join(OUT_DIR, "assets");
for (const logoFile of ["logo.png", "logo-dark.png"]) {
  const srcLogo = join(ROOT, "assets", logoFile);
  if (existsSync(srcLogo)) {
    mkdirSync(assetsOutDir, { recursive: true });
    copyFileSync(srcLogo, join(assetsOutDir, logoFile));
  }
}
if (existsSync(join(ROOT, "LICENSE"))) {
  copyFileSync(join(ROOT, "LICENSE"), join(OUT_DIR, "LICENSE"));
}

console.log(`Prepared npm package ${NPM_PACKAGE_NAME}@${VERSION} at ${OUT_DIR}`);
