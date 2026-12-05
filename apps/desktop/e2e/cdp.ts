import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve } from "node:path";

const MIME_TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".map": "application/json; charset=utf-8",
};

export interface DistServer {
  url: string;
  port: number;
  stop: () => void;
}

/**
 * Serves the built `apps/desktop/dist` directory over `127.0.0.1:0` (ephemeral port)
 * with instant startup and SPA fallback to `index.html`.
 */
export function startDistServer(distDir: string): DistServer {
  const root = resolve(distDir);
  const indexHtmlPath = join(root, "index.html");
  if (!existsSync(indexHtmlPath)) {
    throw new Error(`Built desktop bundle not found at ${indexHtmlPath}. Run \`bun run build\` first.`);
  }

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(req) {
      const url = new URL(req.url);
      let pathname = decodeURIComponent(url.pathname);
      if (pathname === "/") {
        pathname = "/index.html";
      }
      const safeRel = normalize(pathname).replace(/^(\.\.(\/|\\|$))+/, "").replace(/^\/+/, "");
      const candidate = resolve(root, safeRel);
      const targetPath =
        candidate.startsWith(root) && existsSync(candidate) && !candidate.endsWith("/")
          ? candidate
          : indexHtmlPath;

      const file = Bun.file(targetPath);
      const mime = MIME_TYPES[extname(targetPath).toLowerCase()] ?? "application/octet-stream";
      return new Response(file, {
        headers: {
          "Content-Type": mime,
          "Cache-Control": "no-store",
        },
      });
    },
  });

  const port = server.port;
  if (typeof port !== "number" || port <= 0) {
    server.stop(true);
    throw new Error("Failed to bind ephemeral localhost port for desktop E2E static server.");
  }
  return {
    url: `http://127.0.0.1:${port}`,
    port,
    stop: () => {
      server.stop(true);
    },
  };
}

/**
 * Auto-detects a local Chrome/Chromium executable across macOS, Linux, Windows,
 * and an explicit `CHROME_BIN` environment override.
 */
export function findChromeBinary(): string {
  const envOverride = process.env.CHROME_BIN?.trim();
  if (envOverride) {
    if (existsSync(envOverride)) return envOverride;
    const resolved = Bun.which(envOverride);
    if (resolved) return resolved;
    throw new Error(`CHROME_BIN was set to "${envOverride}", but the executable was not found.`);
  }

  const pathCandidates = [
    // macOS
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    // Linux
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/snap/bin/chromium",
  ];

  for (const candidate of pathCandidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }

  const commandCandidates = [
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
    "msedge",
  ];

  for (const cmd of commandCandidates) {
    const found = Bun.which(cmd);
    if (found) return found;
  }

  throw new Error(
    "No Chrome/Chromium binary found. Install Google Chrome/Chromium or set CHROME_BIN=/path/to/chrome.",
  );
}

interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

/**
 * Minimal zero-dependency Chrome DevTools Protocol WebSocket client over Bun's native WebSocket.
 */
export class CdpSocket {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, PendingRpc>();
  private listeners = new Map<string, Set<(params: Record<string, unknown>) => void>>();
  private closed = false;

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.onmessage = (ev) => {
      try {
        const text = typeof ev.data === "string" ? ev.data : new TextDecoder().decode(ev.data as ArrayBuffer);
        const msg = JSON.parse(text) as {
          id?: number;
          result?: unknown;
          error?: { code?: number; message?: string; data?: string };
          method?: string;
          params?: Record<string, unknown>;
        };
        if (typeof msg.id === "number") {
          const entry = this.pending.get(msg.id);
          if (entry) {
            clearTimeout(entry.timer);
            this.pending.delete(msg.id);
            if (msg.error) {
              entry.reject(
                new Error(
                  `CDP error (${msg.error.code ?? "?"}): ${msg.error.message ?? "Unknown error"}${
                    msg.error.data ? ` — ${msg.error.data}` : ""
                  }`,
                ),
              );
            } else {
              entry.resolve(msg.result ?? {});
            }
          }
        } else if (typeof msg.method === "string") {
          const set = this.listeners.get(msg.method);
          if (set) {
            for (const fn of set) {
              fn(msg.params ?? {});
            }
          }
        }
      } catch {
        // ignore malformed frames
      }
    };
    ws.onclose = () => {
      this.closed = true;
      for (const [id, entry] of this.pending) {
        clearTimeout(entry.timer);
        entry.reject(new Error(`CDP WebSocket closed before response for request #${id}`));
      }
      this.pending.clear();
    };
  }

  static connect(wsUrl: string, timeoutMs = 10_000): Promise<CdpSocket> {
    return new Promise((resolveConn, rejectConn) => {
      const ws = new WebSocket(wsUrl);
      const timer = setTimeout(() => {
        try {
          ws.close();
        } catch {
          // ignore
        }
        rejectConn(new Error(`Timed out connecting to CDP WebSocket: ${wsUrl}`));
      }, timeoutMs);

      ws.onopen = () => {
        clearTimeout(timer);
        resolveConn(new CdpSocket(ws));
      };
      ws.onerror = (err) => {
        clearTimeout(timer);
        rejectConn(new Error(`CDP WebSocket connection failed (${wsUrl}): ${String(err)}`));
      };
    });
  }

  send<T = Record<string, unknown>>(
    method: string,
    params: Record<string, unknown> = {},
    timeoutMs = 15_000,
  ): Promise<T> {
    if (this.closed) {
      return Promise.reject(new Error(`Cannot send CDP "${method}": socket already closed.`));
    }
    const id = this.nextId++;
    return new Promise<T>((resolveReq, rejectReq) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectReq(new Error(`CDP "${method}" timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: resolveReq as (v: unknown) => void,
        reject: rejectReq,
        timer,
      });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  on(method: string, handler: (params: Record<string, unknown>) => void): () => void {
    let set = this.listeners.get(method);
    if (!set) {
      set = new Set();
      this.listeners.set(method, set);
    }
    set.add(handler);
    return () => {
      set?.delete(handler);
    };
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
    }
    this.pending.clear();
    try {
      this.ws.close();
    } catch {
      // ignore
    }
  }
}

export interface ViewportSize {
  width: number;
  height: number;
  deviceScaleFactor?: number;
}

export class CdpPage {
  readonly targetId: string;
  readonly socket: CdpSocket;
  private browserSocket: CdpSocket;
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];

  constructor(targetId: string, socket: CdpSocket, browserSocket: CdpSocket) {
    this.targetId = targetId;
    this.socket = socket;
    this.browserSocket = browserSocket;

    socket.on("Runtime.exceptionThrown", (params) => {
      const details = params.exceptionDetails as
        | {
            text?: string;
            exception?: { description?: string; value?: unknown };
            url?: string;
            lineNumber?: number;
          }
        | undefined;
      const msg =
        details?.exception?.description ||
        (details?.exception?.value !== undefined ? String(details.exception.value) : null) ||
        details?.text ||
        "Uncaught page exception";
      const loc = details?.url ? ` (${details.url}:${details.lineNumber ?? 0})` : "";
      this.pageErrors.push(`${msg}${loc}`);
    });

    socket.on("Runtime.consoleAPICalled", (params) => {
      if (params.type === "error") {
        const args = Array.isArray(params.args)
          ? (params.args as Array<{ value?: unknown; description?: string }>)
          : [];
        const rendered = args
          .map((a) => (a.description !== undefined ? a.description : a.value !== undefined ? String(a.value) : ""))
          .filter(Boolean)
          .join(" ");
        this.consoleErrors.push(rendered || "console.error()");
      }
    });

    socket.on("Log.entryAdded", (params) => {
      const entry = params.entry as { level?: string; text?: string; url?: string } | undefined;
      if (entry?.level === "error") {
        this.consoleErrors.push(
          `${entry.text ?? "Browser error"}${entry.url ? ` (${entry.url})` : ""}`,
        );
      }
    });
  }

  resetErrorLogs(): void {
    this.consoleErrors.length = 0;
    this.pageErrors.length = 0;
  }

  async setViewport(viewport: ViewportSize): Promise<void> {
    await this.socket.send("Emulation.setDeviceMetricsOverride", {
      width: viewport.width,
      height: viewport.height,
      deviceScaleFactor: viewport.deviceScaleFactor ?? 1,
      mobile: false,
    });
    await this.waitFrames(2);
  }

  async setColorScheme(scheme: "dark" | "light"): Promise<void> {
    await this.socket.send("Emulation.setEmulatedMedia", {
      features: [{ name: "prefers-color-scheme", value: scheme }],
    });
    await this.waitFrames(2);
  }

  async addInitScript(source: string): Promise<void> {
    await this.socket.send("Page.addScriptToEvaluateOnNewDocument", { source });
  }

  async goto(url: string, timeoutMs = 15_000): Promise<void> {
    const loadPromise = new Promise<void>((resolveLoad, rejectLoad) => {
      const timer = setTimeout(() => {
        unsub();
        rejectLoad(new Error(`Timed out waiting for Page.loadEventFired on ${url}`));
      }, timeoutMs);
      const unsub = this.socket.on("Page.loadEventFired", () => {
        clearTimeout(timer);
        unsub();
        resolveLoad();
      });
    });

    await this.socket.send("Page.navigate", { url });
    await loadPromise;
  }

  async eval<T = unknown>(expression: string, timeoutMs = 15_000): Promise<T> {
    const res = await this.socket.send<{
      result?: { type?: string; value?: unknown; description?: string };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>(
      "Runtime.evaluate",
      {
        expression,
        awaitPromise: true,
        returnByValue: true,
      },
      timeoutMs,
    );

    if (res.exceptionDetails) {
      const msg =
        res.exceptionDetails.exception?.description ||
        res.exceptionDetails.text ||
        "Runtime.evaluate exception";
      throw new Error(`Page eval failed: ${msg}`);
    }
    return res.result?.value as T;
  }

  async waitFor<T>(
    expression: string,
    options: { timeoutMs?: number; intervalMs?: number; label?: string } = {},
  ): Promise<T> {
    const timeoutMs = options.timeoutMs ?? 8_000;
    const intervalMs = options.intervalMs ?? 25;
    const deadline = Date.now() + timeoutMs;
    let lastError: unknown = null;

    while (Date.now() < deadline) {
      try {
        const val = await this.eval<T>(expression, Math.min(timeoutMs, 5_000));
        if (val) return val;
      } catch (err) {
        lastError = err;
      }
      await Bun.sleep(intervalMs);
    }

    throw new Error(
      `Timed out after ${timeoutMs}ms waiting for ${options.label ?? expression}${
        lastError ? ` (last error: ${String(lastError)})` : ""
      }`,
    );
  }

  async waitFrames(count = 2): Promise<void> {
    await this.eval(
      `new Promise((resolve) => {
        let left = ${Math.max(1, count)};
        const step = () => {
          left -= 1;
          if (left <= 0) resolve(true);
          else requestAnimationFrame(step);
        };
        requestAnimationFrame(step);
      })`,
    );
  }

  async hoverPoint(x: number, y: number): Promise<void> {
    await this.socket.send("Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: Math.round(x),
      y: Math.round(y),
      button: "none",
      buttons: 0,
    });
  }

  async clickPoint(x: number, y: number): Promise<void> {
    const rx = Math.round(x);
    const ry = Math.round(y);
    await this.socket.send("Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: rx,
      y: ry,
      button: "none",
      buttons: 0,
    });
    await this.socket.send("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: rx,
      y: ry,
      button: "left",
      buttons: 1,
      clickCount: 1,
    });
    await this.socket.send("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: rx,
      y: ry,
      button: "left",
      buttons: 0,
      clickCount: 1,
    });
  }

  async wheel(x: number, y: number, deltaY: number, deltaX = 0): Promise<void> {
    await this.socket.send("Input.dispatchMouseEvent", {
      type: "mouseWheel",
      x: Math.round(x),
      y: Math.round(y),
      deltaX,
      deltaY,
    });
  }

  async setInputValue(selector: string, value: string): Promise<void> {
    const ok = await this.eval<boolean>(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return false;
      el.focus();
      const proto = Object.getPrototypeOf(el);
      const desc = Object.getOwnPropertyDescriptor(proto, "value");
      if (desc && desc.set) {
        desc.set.call(el, ${JSON.stringify(value)});
      } else {
        el.value = ${JSON.stringify(value)};
      }
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return true;
    })()`);
    if (!ok) {
      throw new Error(`Input not found for selector: ${selector}`);
    }
  }

  async close(): Promise<void> {
    this.socket.close();
    try {
      await this.browserSocket.send("Target.closeTarget", { targetId: this.targetId }, 3_000);
    } catch {
      // ignore on shutdown
    }
  }
}

export class HeadlessChrome {
  private proc: Bun.Subprocess<"ignore", "pipe", "pipe">;
  private userDataDir: string;
  private browserSocket: CdpSocket;
  private debugPort: number;
  private closed = false;
  private signalHandler: () => void;

  private constructor(
    proc: Bun.Subprocess<"ignore", "pipe", "pipe">,
    userDataDir: string,
    browserSocket: CdpSocket,
    debugPort: number,
  ) {
    this.proc = proc;
    this.userDataDir = userDataDir;
    this.browserSocket = browserSocket;
    this.debugPort = debugPort;

    this.signalHandler = () => {
      this.forceKillSync();
    };
    process.once("SIGINT", this.signalHandler);
    process.once("SIGTERM", this.signalHandler);
  }

  static async launch(): Promise<HeadlessChrome> {
    const chromeBin = findChromeBinary();
    const userDataDir = mkdtempSync(join(tmpdir(), "huma-e2e-chrome-"));

    const args = [
      chromeBin,
      "--headless=new",
      "--disable-gpu",
      "--no-sandbox",
      "--disable-setuid-sandbox",
      "--disable-dev-shm-usage",
      "--disable-extensions",
      "--disable-sync",
      "--disable-background-networking",
      "--disable-background-timer-throttling",
      "--disable-backgrounding-occluded-windows",
      "--disable-renderer-backgrounding",
      "--disable-component-update",
      "--no-first-run",
      "--no-default-browser-check",
      "--mute-audio",
      "--lang=zh-CN",
      "--remote-debugging-address=127.0.0.1",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ];

    const proc = Bun.spawn(args, {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      env: {
        ...process.env,
        // Prevent any local proxy from intercepting 127.0.0.1 CDP connections
        HTTP_PROXY: "",
        HTTPS_PROXY: "",
        ALL_PROXY: "",
        http_proxy: "",
        https_proxy: "",
        all_proxy: "",
        NO_PROXY: "127.0.0.1,localhost",
        no_proxy: "127.0.0.1,localhost",
      },
    });

    try {
      const wsUrl = await waitForDevToolsWsUrl(proc, userDataDir, 15_000);
      const parsed = new URL(wsUrl);
      const debugPort = Number(parsed.port);
      const browserSocket = await CdpSocket.connect(wsUrl, 10_000);
      return new HeadlessChrome(proc, userDataDir, browserSocket, debugPort);
    } catch (err) {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      try {
        rmSync(userDataDir, { recursive: true, force: true });
      } catch {
        // ignore
      }
      throw err;
    }
  }

  async newPage(options: {
    viewport: ViewportSize;
    colorScheme?: "dark" | "light";
    initScript?: string;
  }): Promise<CdpPage> {
    const created = await this.browserSocket.send<{ targetId: string }>("Target.createTarget", {
      url: "about:blank",
    });
    const targetId = created.targetId;
    const pageWsUrl = `ws://127.0.0.1:${this.debugPort}/devtools/page/${targetId}`;
    const pageSocket = await CdpSocket.connect(pageWsUrl, 10_000);
    const page = new CdpPage(targetId, pageSocket, this.browserSocket);

    await pageSocket.send("Page.enable");
    await pageSocket.send("Runtime.enable");
    await pageSocket.send("Log.enable");
    await page.setViewport(options.viewport);
    if (options.colorScheme) {
      await page.setColorScheme(options.colorScheme);
    }
    if (options.initScript) {
      await page.addInitScript(options.initScript);
    }
    return page;
  }

  private forceKillSync(): void {
    try {
      this.browserSocket.close();
    } catch {
      // ignore
    }
    try {
      this.proc.kill("SIGKILL");
    } catch {
      // ignore
    }
    try {
      rmSync(this.userDataDir, { recursive: true, force: true });
    } catch {
      // ignore
    }
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    process.off("SIGINT", this.signalHandler);
    process.off("SIGTERM", this.signalHandler);

    try {
      await this.browserSocket.send("Browser.close", {}, 2_000);
    } catch {
      // ignore
    }
    this.browserSocket.close();

    try {
      this.proc.kill("SIGTERM");
    } catch {
      // ignore
    }

    const exited = await Promise.race([
      this.proc.exited.then(() => true),
      Bun.sleep(2_000).then(() => false),
    ]);
    if (!exited) {
      try {
        this.proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      await Promise.race([this.proc.exited, Bun.sleep(1_000)]);
    }

    try {
      rmSync(this.userDataDir, { recursive: true, force: true });
    } catch {
      // ignore
    }
  }
}

async function waitForDevToolsWsUrl(
  proc: Bun.Subprocess<"ignore", "pipe", "pipe">,
  userDataDir: string,
  timeoutMs: number,
): Promise<string> {
  const activePortFile = join(userDataDir, "DevToolsActivePort");
  let stderrAccum = "";
  let foundUrl: string | null = null;

  const reader = proc.stderr.getReader();
  const decoder = new TextDecoder();

  const readStderrLoop = (async () => {
    try {
      while (!foundUrl) {
        const { value, done } = await reader.read();
        if (done) break;
        if (value) {
          const chunk = decoder.decode(value, { stream: true });
          stderrAccum += chunk;
          const match = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderrAccum);
          if (match) {
            foundUrl = match[1].trim();
            break;
          }
        }
      }
    } catch {
      // stream closed
    } finally {
      try {
        reader.releaseLock();
      } catch {
        // ignore
      }
    }
  })();

  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (foundUrl) {
      return foundUrl;
    }
    if (existsSync(activePortFile)) {
      try {
        const lines = readFileSync(activePortFile, "utf8")
          .split(/\r?\n/)
          .map((l) => l.trim())
          .filter(Boolean);
        if (lines.length >= 2) {
          const port = Number(lines[0]);
          const path = lines[1];
          if (Number.isFinite(port) && port > 0 && path.startsWith("/")) {
            foundUrl = `ws://127.0.0.1:${port}${path}`;
            return foundUrl;
          }
        }
      } catch {
        // file still being written
      }
    }
    if (proc.exitCode !== null) {
      await readStderrLoop;
      throw new Error(
        `Headless Chrome exited prematurely (code=${proc.exitCode}). Stderr:\n${stderrAccum.slice(-1500)}`,
      );
    }
    await Bun.sleep(30);
  }

  throw new Error(
    `Timed out after ${timeoutMs}ms waiting for headless Chrome DevTools URL. Stderr:\n${stderrAccum.slice(-1500)}`,
  );
}
