import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createHumaServerApp, DiskHostStorage, MemoryHostStorage } from "../src/index.ts";

const ADMIN_TOKEN = "huma_adm_test_secret_token_1234567890";

describe("Huma Host Hono Server (@huma/server)", () => {
  test("serves public health check and Web Portal / Approve HTML pages", async () => {
    const app = createHumaServerApp({
      storage: new MemoryHostStorage(),
      adminToken: ADMIN_TOKEN,
      runtime: "bun",
    });

    const healthRes = await app.request("/api/v1/health");
    expect(healthRes.status).toBe(200);
    const health = (await healthRes.json()) as { ok: boolean; service: string; storage: string };
    expect(health.ok).toBe(true);
    expect(health.service).toBe("huma-host");
    expect(health.storage).toBe("memory");

    const portalRes = await app.request("/");
    expect(portalRes.status).toBe(200);
    const portalHtml = await portalRes.text();
    expect(portalHtml).toContain("Huma Hub");
    expect(portalHtml).toContain("HUMA_ADMIN_TOKEN");

    const approveRes = await app.request("/approve?id=dev_test12345");
    expect(approveRes.status).toBe(200);
    const approveHtml = await approveRes.text();
    expect(approveHtml).toContain("Authorize CLI Device");
    expect(approveHtml).toContain("dev_test12345");
  });

  test("authenticates admin cookie login/logout and manages revocable device tokens", async () => {
    const app = createHumaServerApp({
      storage: new MemoryHostStorage(),
      adminToken: ADMIN_TOKEN,
      runtime: "bun",
    });

    // Unauthenticated whoami fails
    expect((await app.request("/api/v1/auth/whoami")).status).toBe(401);

    // Wrong admin token fails
    const badLogin = await app.request("/api/v1/auth/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token: "wrong-token" }),
    });
    expect(badLogin.status).toBe(401);

    // Valid admin login issues signed HttpOnly cookie
    const goodLogin = await app.request("/api/v1/auth/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token: ADMIN_TOKEN }),
    });
    expect(goodLogin.status).toBe(200);
    const setCookie = goodLogin.headers.get("set-cookie");
    expect(setCookie).toContain("huma_session=");
    expect(setCookie).toContain("HttpOnly");
    const cookieHeader = setCookie!.split(";")[0]!;

    // Cookie authenticates whoami as admin
    const whoRes = await app.request("/api/v1/auth/whoami", {
      headers: { Cookie: cookieHeader },
    });
    expect(whoRes.status).toBe(200);
    expect((await whoRes.json()) as { role: string }).toMatchObject({ ok: true, role: "admin" });

    // Create a device token
    const createRes = await app.request("/api/v1/tokens", {
      method: "POST",
      headers: { Cookie: cookieHeader, "Content-Type": "application/json" },
      body: JSON.stringify({ name: "MacBook Pro" }),
    });
    expect(createRes.status).toBe(201);
    const created = (await createRes.json()) as { token: string; record: { id: string; name: string } };
    expect(created.token.startsWith("huma_tok_")).toBe(true);

    // Device token authenticates Bearer requests
    const devWho = await app.request("/api/v1/auth/whoami", {
      headers: { Authorization: `Bearer ${created.token}` },
    });
    expect(devWho.status).toBe(200);
    expect(await devWho.json()).toMatchObject({
      ok: true,
      role: "device",
      tokenId: created.record.id,
      label: "MacBook Pro",
    });

    // Device token cannot access admin-only token management endpoints
    const devCreateAttempt = await app.request("/api/v1/tokens", {
      method: "POST",
      headers: { Authorization: `Bearer ${created.token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ name: "Sneaky" }),
    });
    expect(devCreateAttempt.status).toBe(403);

    // Admin revokes device token -> Bearer immediately rejected
    const revokeRes = await app.request(`/api/v1/tokens/${created.record.id}`, {
      method: "DELETE",
      headers: { Cookie: cookieHeader },
    });
    expect(revokeRes.status).toBe(200);

    const revokedWho = await app.request("/api/v1/auth/whoami", {
      headers: { Authorization: `Bearer ${created.token}` },
    });
    expect(revokedWho.status).toBe(401);
  });

  test("executes Browser Device-Approval Flow with single-use token handoff and deny support", async () => {
    const app = createHumaServerApp({
      storage: new MemoryHostStorage(),
      adminToken: ADMIN_TOKEN,
      runtime: "cloudflare-workers",
    });

    // 1. CLI starts device flow
    const startRes = await app.request("/api/v1/auth/device-flow/start", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ deviceName: "Work Linux" }),
    });
    expect(startRes.status).toBe(200);
    const started = (await startRes.json()) as {
      id: string;
      userCode: string;
      pollSecret: string;
      approveUrl: string;
    };
    expect(started.userCode).toMatch(/^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
    expect(started.approveUrl).toContain(`/approve?id=${started.id}`);

    // 2. Poll before approval -> pending
    const poll1 = await app.request("/api/v1/auth/device-flow/poll", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: started.id, pollSecret: started.pollSecret }),
    });
    expect(await poll1.json()).toEqual({ status: "pending" });

    // Wrong pollSecret -> 403 invalid
    const badPoll = await app.request("/api/v1/auth/device-flow/poll", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: started.id, pollSecret: "wrong-secret" }),
    });
    expect(badPoll.status).toBe(403);

    // 3. Browser loads public info
    const infoRes = await app.request(`/api/v1/auth/device-flow/info/${started.id}`);
    expect(infoRes.status).toBe(200);
    expect(await infoRes.json()).toMatchObject({
      id: started.id,
      userCode: started.userCode,
      deviceName: "Work Linux",
      status: "pending",
    });

    // 4. Admin approves in browser
    const approveRes = await app.request("/api/v1/auth/device-flow/approve", {
      method: "POST",
      headers: {
        Authorization: `Bearer ${ADMIN_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ id: started.id, label: "Office Workstation" }),
    });
    expect(approveRes.status).toBe(200);

    // 5. CLI polls and receives minted token once
    const poll2 = await app.request("/api/v1/auth/device-flow/poll", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: started.id, pollSecret: started.pollSecret }),
    });
    const approved = (await poll2.json()) as {
      status: string;
      token: string;
      tokenId: string;
      label: string;
    };
    expect(approved.status).toBe("approved");
    expect(approved.token.startsWith("huma_tok_")).toBe(true);
    expect(approved.label).toBe("Office Workstation");

    // 6. Second poll must NOT return the token again
    const poll3 = await app.request("/api/v1/auth/device-flow/poll", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: started.id, pollSecret: started.pollSecret }),
    });
    expect(await poll3.json()).toEqual({ status: "expired" });

    // Minted token works immediately
    const who = await app.request("/api/v1/auth/whoami", {
      headers: { Authorization: `Bearer ${approved.token}` },
    });
    expect(who.status).toBe(200);

    // Deny flow check
    const startDeny = (await (
      await app.request("/api/v1/auth/device-flow/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ deviceName: "Unknown" }),
      })
    ).json()) as { id: string; pollSecret: string };

    await app.request("/api/v1/auth/device-flow/deny", {
      method: "POST",
      headers: { Authorization: `Bearer ${ADMIN_TOKEN}`, "Content-Type": "application/json" },
      body: JSON.stringify({ id: startDeny.id }),
    });
    const denyPoll = await app.request("/api/v1/auth/device-flow/poll", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: startDeny.id, pollSecret: startDeny.pollSecret }),
    });
    expect(await denyPoll.json()).toEqual({ status: "denied" });
  });

  test("enforces object key security allowlist and atomic ETag CAS on DiskHostStorage", async () => {
    const tmpDir = mkdtempSync(join(tmpdir(), "huma-disk-host-test-"));
    try {
      const storage = new DiskHostStorage(tmpDir);
      const app = createHumaServerApp({
        storage,
        adminToken: ADMIN_TOKEN,
        runtime: "bun",
      });
      const auth = { Authorization: `Bearer ${ADMIN_TOKEN}` };

      // Forbidden internal keys must be blocked (403)
      expect(
        (await app.request("/api/v1/objects/auth/tokens.json", { headers: auth })).status,
      ).toBe(403);
      expect(
        (await app.request("/api/v1/objects/index/catalog.json", { headers: auth })).status,
      ).toBe(403);
      expect(
        (await app.request("/api/v1/objects/bundles/%2e%2e/auth/tokens.json", { headers: auth }))
          .status,
      ).toBe(403);

      // Conditional create with If-None-Match: *
      const put1 = await app.request("/api/v1/objects/manifest.json", {
        method: "PUT",
        headers: { ...auth, "Content-Type": "application/json", "If-None-Match": "*" },
        body: JSON.stringify({ generation: 1 }),
      });
      expect(put1.status).toBe(200);
      const etag1 = put1.headers.get("etag");
      expect(etag1).toBeTruthy();

      // Second If-None-Match: * must fail with 412
      const putDup = await app.request("/api/v1/objects/manifest.json", {
        method: "PUT",
        headers: { ...auth, "Content-Type": "application/json", "If-None-Match": "*" },
        body: JSON.stringify({ generation: 2 }),
      });
      expect(putDup.status).toBe(412);

      // Stale If-Match must fail with 412
      const putStale = await app.request("/api/v1/objects/manifest.json", {
        method: "PUT",
        headers: { ...auth, "Content-Type": "application/json", "If-Match": '"wrong-etag"' },
        body: JSON.stringify({ generation: 2 }),
      });
      expect(putStale.status).toBe(412);

      // Matching If-Match succeeds and returns new ETag
      const put2 = await app.request("/api/v1/objects/manifest.json", {
        method: "PUT",
        headers: { ...auth, "Content-Type": "application/json", "If-Match": etag1! },
        body: JSON.stringify({ generation: 2 }),
      });
      expect(put2.status).toBe(200);
      const etag2 = put2.headers.get("etag");
      expect(etag2).not.toBe(etag1);

      // HEAD & GET & DELETE work cleanly
      const headRes = await app.request("/api/v1/objects/manifest.json", {
        method: "HEAD",
        headers: auth,
      });
      expect(headRes.status).toBe(200);
      expect(headRes.headers.get("etag")).toBe(etag2);

      const getRes = await app.request("/api/v1/objects/manifest.json", { headers: auth });
      expect(getRes.status).toBe(200);
      expect(await getRes.json()).toEqual({ generation: 2 });

      const delRes = await app.request("/api/v1/objects/manifest.json", {
        method: "DELETE",
        headers: auth,
      });
      expect(delRes.status).toBe(204);
      expect((await app.request("/api/v1/objects/manifest.json", { headers: auth })).status).toBe(
        404,
      );
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
