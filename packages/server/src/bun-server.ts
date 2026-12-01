import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHumaServerApp } from "./app.ts";
import { generateSecureToken } from "./auth.ts";
import { DiskHostStorage } from "./storage-disk.ts";

export interface BunHumaServerOptions {
  port?: number;
  host?: string;
  dataDir: string;
  adminToken?: string;
}

export interface RunningBunHumaServer {
  url: string;
  port: number;
  host: string;
  dataDir: string;
  adminToken: string;
  adminTokenGenerated: boolean;
  stop: () => void;
}

function resolveOrCreateAdminToken(
  dataDir: string,
  explicitToken?: string,
): { token: string; generated: boolean } {
  const fromArgOrEnv = explicitToken?.trim() || process.env.HUMA_ADMIN_TOKEN?.trim();
  if (fromArgOrEnv) {
    return { token: fromArgOrEnv, generated: false };
  }

  mkdirSync(dataDir, { recursive: true });
  const tokenFile = join(dataDir, ".admin-token");
  if (existsSync(tokenFile)) {
    const saved = readFileSync(tokenFile, "utf-8").trim();
    if (saved.length > 0) {
      return { token: saved, generated: false };
    }
  }

  const fresh = generateSecureToken("huma_adm");
  writeFileSync(tokenFile, `${fresh}\n`, { encoding: "utf-8", mode: 0o600 });
  try {
    chmodSync(tokenFile, 0o600);
  } catch {
    // ignore on restricted FS
  }
  return { token: fresh, generated: true };
}

export function startBunHumaServer(options: BunHumaServerOptions): RunningBunHumaServer {
  const dataDir = resolve(options.dataDir);
  const host = options.host ?? "127.0.0.1";
  const requestedPort = options.port ?? 8787;
  const { token: adminToken, generated: adminTokenGenerated } = resolveOrCreateAdminToken(
    dataDir,
    options.adminToken,
  );

  const storage = new DiskHostStorage(dataDir);
  const app = createHumaServerApp({
    storage,
    adminToken,
    runtime: "bun",
  });

  const server = Bun.serve({
    hostname: host,
    port: requestedPort,
    fetch: app.fetch,
  });

  const actualPort = server.port ?? requestedPort;
  const displayHost = host === "0.0.0.0" ? "127.0.0.1" : host;
  const url = `http://${displayHost}:${actualPort}`;

  return {
    url,
    port: actualPort,
    host,
    dataDir,
    adminToken,
    adminTokenGenerated,
    stop: () => server.stop(true),
  };
}
