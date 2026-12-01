import { Hono } from "hono";
import {
  HostCatalogSchema,
  HostSessionDocumentSchema,
} from "@huma/core/host-schemas";
import {
  authenticateBearerToken,
  type AuthPrincipal,
  createDeviceToken,
  createSignedSessionCookie,
  listDeviceTokens,
  parseCookieHeader,
  revokeDeviceToken,
  SESSION_COOKIE_NAME,
  timingSafeStringEqual,
  verifySignedSessionCookie,
} from "./auth.ts";
import {
  approveDeviceAuthRequest,
  denyDeviceAuthRequest,
  getPublicDeviceAuthRequest,
  pollDeviceAuthFlow,
  startDeviceAuthFlow,
} from "./device-flow.ts";
import {
  HostPreconditionError,
  type HostStorageBackend,
  sanitizeStorageKey,
  streamOrBytesToUint8Array,
} from "./storage.ts";
import { renderApproveDeviceHtml, renderPortalHtml } from "./ui.ts";

export interface HumaServerOptions {
  storage: HostStorageBackend;
  adminToken: string;
  runtime: "bun" | "cloudflare-workers";
  version?: string;
}

const ALLOWED_OBJECT_PREFIXES = ["manifest.json", "bundles/", "blobs/", "locks/"];

function assertAllowedObjectKey(rawKey: string): string {
  const safe = sanitizeStorageKey(rawKey);
  const allowed = ALLOWED_OBJECT_PREFIXES.some((prefix) =>
    prefix.endsWith("/") ? safe.startsWith(prefix) : safe === prefix,
  );
  if (!allowed) {
    throw new Error(`Access denied for object key "${safe}".`);
  }
  return safe;
}

function extractBearer(authHeader: string | undefined): string | undefined {
  if (!authHeader) return undefined;
  const match = /^Bearer\s+(.+)$/i.exec(authHeader.trim());
  return match?.[1]?.trim();
}

export function createHumaServerApp(options: HumaServerOptions): Hono {
  const app = new Hono();
  const version = options.version ?? "0.2.0";

  const authenticateRequest = async (req: Request): Promise<AuthPrincipal | null> => {
    const bearer = extractBearer(req.headers.get("authorization") ?? undefined);
    if (bearer) {
      return authenticateBearerToken(options.storage, options.adminToken, bearer);
    }
    const cookieVal = parseCookieHeader(req.headers.get("cookie") ?? undefined, SESSION_COOKIE_NAME);
    return verifySignedSessionCookie(options.adminToken, cookieVal);
  };

  // Public health endpoint (used by CLI `huma login` & `huma remote verify`)
  app.get("/api/v1/health", (c) => {
    return c.json({
      ok: true,
      service: "huma-host",
      version,
      runtime: options.runtime,
      storage: options.storage.kind,
    });
  });

  // Web Portal HTML & Device Approval Page
  app.get("/", (c) => {
    return c.html(
      renderPortalHtml({
        runtime: options.runtime,
        storageKind: options.storage.kind,
        version,
      }),
    );
  });

  app.get("/approve", (c) => {
    const id = c.req.query("id") ?? "";
    return c.html(renderApproveDeviceHtml(id));
  });

  // Web Login / Logout / Whoami
  app.post("/api/v1/auth/login", async (c) => {
    const body = (await c.req.json().catch(() => ({}))) as { token?: string };
    const candidate = typeof body.token === "string" ? body.token.trim() : "";
    if (!candidate || !(await timingSafeStringEqual(candidate, options.adminToken))) {
      return c.json({ ok: false, error: "Invalid admin token." }, 401);
    }

    const cookieValue = await createSignedSessionCookie(options.adminToken);
    const isHttps = new URL(c.req.url).protocol === "https:";
    const cookieAttrs = [
      `${SESSION_COOKIE_NAME}=${encodeURIComponent(cookieValue)}`,
      "Path=/",
      "HttpOnly",
      "SameSite=Lax",
      `Max-Age=${60 * 60 * 24 * 7}`,
      ...(isHttps ? ["Secure"] : []),
    ].join("; ");

    c.header("Set-Cookie", cookieAttrs);
    return c.json({ ok: true, role: "admin" });
  });

  app.post("/api/v1/auth/logout", (c) => {
    c.header("Set-Cookie", `${SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0`);
    return c.json({ ok: true });
  });

  app.get("/api/v1/auth/whoami", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) {
      return c.json({ ok: false, error: "Unauthorized" }, 401);
    }
    return c.json({ ok: true, ...principal });
  });

  // Browser Device-Approval Auth Flow (for `huma login <host>`)
  app.post("/api/v1/auth/device-flow/start", async (c) => {
    const body = (await c.req.json().catch(() => ({}))) as { deviceName?: string };
    const started = await startDeviceAuthFlow(options.storage, body.deviceName ?? "Huma CLI");
    const origin = new URL(c.req.url).origin;
    return c.json({
      ...started,
      approveUrl: `${origin}/approve?id=${encodeURIComponent(started.id)}`,
    });
  });

  app.get("/api/v1/auth/device-flow/info/:id", async (c) => {
    const info = await getPublicDeviceAuthRequest(options.storage, c.req.param("id"));
    if (!info) {
      return c.json({ ok: false, error: "Not found" }, 404);
    }
    return c.json(info);
  });

  app.post("/api/v1/auth/device-flow/approve", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal || principal.role !== "admin") {
      return c.json({ ok: false, error: "Admin authentication required." }, 403);
    }
    const body = (await c.req.json().catch(() => ({}))) as { id?: string; label?: string };
    if (!body.id) {
      return c.json({ ok: false, error: "Missing id." }, 400);
    }
    const res = await approveDeviceAuthRequest(options.storage, body.id, body.label);
    if (!res.ok) {
      return c.json(res, 400);
    }
    return c.json(res);
  });

  app.post("/api/v1/auth/device-flow/deny", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal || principal.role !== "admin") {
      return c.json({ ok: false, error: "Admin authentication required." }, 403);
    }
    const body = (await c.req.json().catch(() => ({}))) as { id?: string };
    if (!body.id) {
      return c.json({ ok: false, error: "Missing id." }, 400);
    }
    await denyDeviceAuthRequest(options.storage, body.id);
    return c.json({ ok: true });
  });

  app.post("/api/v1/auth/device-flow/poll", async (c) => {
    const body = (await c.req.json().catch(() => ({}))) as { id?: string; pollSecret?: string };
    if (!body.id || !body.pollSecret) {
      return c.json({ status: "invalid" }, 400);
    }
    const res = await pollDeviceAuthFlow(options.storage, body.id, body.pollSecret);
    if (res.status === "invalid") {
      return c.json(res, 403);
    }
    return c.json(res);
  });

  // Device Token Management (Admin only)
  app.get("/api/v1/tokens", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal || principal.role !== "admin") {
      return c.json({ ok: false, error: "Admin authentication required." }, 403);
    }
    const tokens = await listDeviceTokens(options.storage);
    return c.json({ tokens });
  });

  app.post("/api/v1/tokens", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal || principal.role !== "admin") {
      return c.json({ ok: false, error: "Admin authentication required." }, 403);
    }
    const body = (await c.req.json().catch(() => ({}))) as { name?: string };
    if (!body.name || !body.name.trim()) {
      return c.json({ ok: false, error: "Token name is required." }, 400);
    }
    const created = await createDeviceToken(options.storage, body.name);
    return c.json(created, 201);
  });

  app.delete("/api/v1/tokens/:id", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal || principal.role !== "admin") {
      return c.json({ ok: false, error: "Admin authentication required." }, 403);
    }
    const ok = await revokeDeviceToken(options.storage, c.req.param("id"));
    if (!ok) {
      return c.json({ ok: false, error: "Token not found." }, 404);
    }
    return c.json({ ok: true });
  });

  // Catalog & Session Read/Write Index (powers the Web Portal on Workers & Docker without git binary)
  app.get("/api/v1/catalog", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) {
      return c.json({ ok: false, error: "Unauthorized" }, 401);
    }
    const obj = await options.storage.get("index/catalog.json");
    if (!obj) {
      return c.json(
        HostCatalogSchema.parse({
          updatedAt: new Date().toISOString(),
          updatedByDevice: "host",
          branch: "main",
          headCommit: null,
          projects: [],
          sessions: [],
          branches: [],
          checkpoints: [],
        }),
      );
    }
    const bytes = await streamOrBytesToUint8Array(obj.body);
    return new Response(new Uint8Array(bytes), {
      status: 200,
      headers: {
        "Content-Type": "application/json",
        ETag: obj.etag,
      },
    });
  });

  app.put("/api/v1/catalog", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) {
      return c.json({ ok: false, error: "Unauthorized" }, 401);
    }
    const parsed = HostCatalogSchema.parse(await c.req.json());
    const bytes = new TextEncoder().encode(`${JSON.stringify(parsed, null, 2)}\n`);
    const res = await options.storage.put("index/catalog.json", bytes, {
      contentType: "application/json",
    });
    return c.json({ ok: true, etag: res.etag });
  });

  app.get("/api/v1/sessions/:projectFp/:slug", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) {
      return c.json({ ok: false, error: "Unauthorized" }, 401);
    }
    const key = sanitizeStorageKey(
      `index/sessions/${c.req.param("projectFp")}/${c.req.param("slug")}.json`,
    );
    const obj = await options.storage.get(key);
    if (!obj) {
      return c.json({ ok: false, error: "Session not found." }, 404);
    }
    const bytes = await streamOrBytesToUint8Array(obj.body);
    return new Response(new Uint8Array(bytes), {
      status: 200,
      headers: {
        "Content-Type": "application/json",
        ETag: obj.etag,
      },
    });
  });

  app.put("/api/v1/sessions/:projectFp/:slug", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) {
      return c.json({ ok: false, error: "Unauthorized" }, 401);
    }
    const parsed = HostSessionDocumentSchema.parse(await c.req.json());
    const key = sanitizeStorageKey(
      `index/sessions/${c.req.param("projectFp")}/${c.req.param("slug")}.json`,
    );
    const bytes = new TextEncoder().encode(`${JSON.stringify(parsed, null, 2)}\n`);
    const res = await options.storage.put(key, bytes, {
      contentType: "application/json",
    });
    return c.json({ ok: true, etag: res.etag });
  });

  // Object Storage Sync API (streams directly to/from R2 or Disk, strict key allowlist!)
  const extractObjectKey = (urlPath: string): string => {
    const prefix = "/api/v1/objects/";
    const idx = urlPath.indexOf(prefix);
    const raw = idx >= 0 ? urlPath.slice(idx + prefix.length) : "";
    return decodeURIComponent(raw);
  };

  app.get("/api/v1/objects/*", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) return c.json({ ok: false, error: "Unauthorized" }, 401);

    let key: string;
    try {
      key = assertAllowedObjectKey(extractObjectKey(new URL(c.req.url).pathname));
    } catch (err) {
      return c.json({ ok: false, error: err instanceof Error ? err.message : "Forbidden" }, 403);
    }

    const obj = await options.storage.get(key);
    if (!obj) return c.json({ ok: false, error: "Not found" }, 404);

    const headers = new Headers({
      ETag: obj.etag,
      "Content-Length": String(obj.size),
      "Content-Type": obj.contentType ?? "application/octet-stream",
    });

    if (obj.body instanceof Uint8Array) {
      return new Response(new Uint8Array(obj.body), { status: 200, headers });
    }
    return new Response(obj.body, { status: 200, headers });
  });

  app.on("HEAD", "/api/v1/objects/*", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) return new Response(null, { status: 401 });

    let key: string;
    try {
      key = assertAllowedObjectKey(extractObjectKey(new URL(c.req.url).pathname));
    } catch {
      return new Response(null, { status: 403 });
    }

    const meta = await options.storage.head(key);
    if (!meta) return new Response(null, { status: 404 });
    return new Response(null, {
      status: 200,
      headers: {
        ETag: meta.etag,
        "Content-Length": String(meta.size),
        "Content-Type": meta.contentType ?? "application/octet-stream",
      },
    });
  });

  app.put("/api/v1/objects/*", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) return c.json({ ok: false, error: "Unauthorized" }, 401);

    let key: string;
    try {
      key = assertAllowedObjectKey(extractObjectKey(new URL(c.req.url).pathname));
    } catch (err) {
      return c.json({ ok: false, error: err instanceof Error ? err.message : "Forbidden" }, 403);
    }

    const ifMatch = c.req.header("if-match");
    const ifNoneMatch = c.req.header("if-none-match");
    const contentType = c.req.header("content-type") ?? "application/octet-stream";

    // Stream request body directly to R2/Disk when available
    const body = c.req.raw.body ?? new Uint8Array(0);
    try {
      const res = await options.storage.put(key, body, {
        contentType,
        ifMatch,
        ifNoneMatch,
      });
      return new Response(JSON.stringify({ ok: true, etag: res.etag, size: res.size }), {
        status: 200,
        headers: {
          "Content-Type": "application/json",
          ETag: res.etag,
        },
      });
    } catch (err) {
      if (err instanceof HostPreconditionError) {
        return c.json({ ok: false, error: err.message }, 412);
      }
      throw err;
    }
  });

  app.delete("/api/v1/objects/*", async (c) => {
    const principal = await authenticateRequest(c.req.raw);
    if (!principal) return c.json({ ok: false, error: "Unauthorized" }, 401);

    let key: string;
    try {
      key = assertAllowedObjectKey(extractObjectKey(new URL(c.req.url).pathname));
    } catch (err) {
      return c.json({ ok: false, error: err instanceof Error ? err.message : "Forbidden" }, 403);
    }

    await options.storage.delete(key);
    return new Response(null, { status: 204 });
  });

  return app;
}
