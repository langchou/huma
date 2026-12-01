import { createHumaServerApp } from "./app.ts";
import { type CloudflareR2Bucket, R2HostStorage } from "./storage-r2.ts";

export interface HumaWorkerEnv {
  HUMA_BUCKET: CloudflareR2Bucket;
  HUMA_ADMIN_TOKEN: string;
}

export default {
  async fetch(request: Request, env: HumaWorkerEnv): Promise<Response> {
    if (!env.HUMA_ADMIN_TOKEN || env.HUMA_ADMIN_TOKEN.trim().length === 0) {
      return new Response(
        JSON.stringify({
          ok: false,
          error:
            "HUMA_ADMIN_TOKEN secret is not configured. Run `wrangler secret put HUMA_ADMIN_TOKEN`.",
        }),
        { status: 503, headers: { "Content-Type": "application/json" } },
      );
    }

    const storage = new R2HostStorage(env.HUMA_BUCKET);
    const app = createHumaServerApp({
      storage,
      adminToken: env.HUMA_ADMIN_TOKEN,
      runtime: "cloudflare-workers",
    });

    return app.fetch(request);
  },
};
