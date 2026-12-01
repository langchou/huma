export function renderPortalHtml(options: {
  runtime: string;
  storageKind: string;
  version: string;
}): string {
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>Huma Hub — AI Coding Session Host</title>
  <style>
    :root {
      --bg: #ffffff;
      --sidebar: #f6f7f9;
      --surface: #ffffff;
      --border: #e4e6eb;
      --fg: #111318;
      --muted: #5d6472;
      --primary: #2563eb;
      --primary-fg: #ffffff;
      --success: #16a34a;
      --warning: #d97706;
      --danger: #dc2626;
      --code-bg: #f1f3f6;
      --font-sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, sans-serif;
      --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --bg: #0d1017;
        --sidebar: #131720;
        --surface: #161b26;
        --border: #252c3b;
        --fg: #eef1f7;
        --muted: #8b94a8;
        --primary: #3b82f6;
        --primary-fg: #ffffff;
        --success: #22c55e;
        --warning: #f59e0b;
        --danger: #ef4444;
        --code-bg: #0f131c;
      }
    }
    * { box-sizing: border-box; }
    html, body { margin: 0; padding: 0; height: 100%; background: var(--bg); color: var(--fg); font-family: var(--font-sans); font-size: 13.5px; line-height: 1.5; }
    code, pre, .mono { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
    button { font-family: inherit; cursor: pointer; }
    input, select { font-family: inherit; color: var(--fg); background: var(--bg); border: 1px solid var(--border); border-radius: 6px; padding: 6px 10px; font-size: 13px; }
    input:focus, button:focus-visible { outline: 2px solid var(--primary); outline-offset: 1px; }
    .hidden { display: none !important; }
    .btn { display: inline-flex; align-items: center; gap: 6px; padding: 6px 12px; border-radius: 6px; font-size: 12.5px; font-weight: 500; border: 1px solid var(--border); background: var(--surface); color: var(--fg); transition: opacity 150ms ease; }
    .btn:hover { opacity: 0.88; }
    .btn-primary { background: var(--primary); color: var(--primary-fg); border-color: transparent; }
    .btn-danger { color: var(--danger); border-color: color-mix(in srgb, var(--danger) 40%, var(--border)); }
    .btn-sm { padding: 4px 9px; font-size: 12px; }
    .pill { display: inline-flex; align-items: center; gap: 5px; font-size: 11px; padding: 2px 7px; border-radius: 999px; border: 1px solid var(--border); background: var(--sidebar); color: var(--muted); font-family: var(--font-mono); }
    .pill-warn { color: var(--warning); }
    .pill-ok { color: var(--success); }

    /* Login Gate */
    #login-screen { min-height: 100vh; display: flex; align-items: center; justify-content: center; padding: 24px; }
    .login-box { width: 100%; max-width: 400px; background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 28px; }
    .login-box h1 { margin: 0 0 6px; font-size: 18px; }
    .login-box p { margin: 0 0 18px; color: var(--muted); font-size: 13px; }
    .login-box label { display: block; font-size: 12px; font-weight: 500; margin-bottom: 6px; }
    .login-box input { width: 100%; margin-bottom: 12px; }
    .err-msg { color: var(--danger); font-size: 12px; margin-bottom: 10px; }

    /* App Shell */
    #app-shell { display: flex; flex-direction: column; height: 100vh; overflow: hidden; }
    header { height: 46px; shrink: 0; background: var(--sidebar); border-bottom: 1px solid var(--border); padding: 0 14px; display: flex; align-items: center; justify-content: space-between; gap: 12px; }
    .brand { display: flex; align-items: center; gap: 8px; font-weight: 600; font-size: 14px; }
    .search-wrap { flex: 1; max-width: 420px; }
    .search-wrap input { width: 100%; height: 30px; }
    .top-actions { display: flex; align-items: center; gap: 8px; }

    .layout { flex: 1; display: flex; min-height: 0; overflow: hidden; }
    aside { width: 248px; flex-shrink: 0; background: var(--sidebar); border-right: 1px solid var(--border); overflow-y: auto; padding: 12px 10px; display: flex; flex-direction: column; gap: 16px; }
    .sec-title { font-size: 11px; font-weight: 600; color: var(--muted); letter-spacing: 0.04em; padding: 0 8px 6px; text-transform: uppercase; }
    .nav-item { width: 100%; text-align: left; padding: 7px 8px; border-radius: 6px; border: 1px solid transparent; background: transparent; color: var(--muted); display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 12.5px; }
    .nav-item:hover { background: var(--bg); color: var(--fg); }
    .nav-item.active { background: var(--surface); color: var(--fg); border-color: var(--border); font-weight: 500; }
    .nav-sub { font-size: 11px; color: var(--muted); font-family: var(--font-mono); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

    .mid-pane { width: 350px; flex-shrink: 0; border-right: 1px solid var(--border); overflow-y: auto; background: var(--bg); }
    .session-row { width: 100%; text-align: left; padding: 12px 14px; border: 0; border-bottom: 1px solid var(--border); background: transparent; color: var(--fg); display: block; }
    .session-row:hover { background: var(--sidebar); }
    .session-row.active { background: var(--sidebar); box-shadow: inset 2px 0 0 var(--primary); }
    .session-row-title { font-weight: 500; font-size: 13px; margin-bottom: 4px; }
    .session-row-meta { font-size: 11.5px; color: var(--muted); font-family: var(--font-mono); display: flex; justify-content: space-between; gap: 8px; }

    main { flex: 1; min-width: 0; overflow-y: auto; padding: 20px 24px; background: var(--bg); }
    .panel-header { padding-bottom: 14px; margin-bottom: 16px; border-bottom: 1px solid var(--border); display: flex; justify-content: space-between; align-items: flex-start; gap: 16px; flex-wrap: wrap; }
    .panel-header h2 { margin: 0 0 4px; font-size: 17px; }
    .cmd-box { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 10px 12px; font-family: var(--font-mono); font-size: 12px; display: flex; align-items: center; justify-content: space-between; gap: 12px; overflow-x: auto; }
    .turn { padding: 14px 0; border-bottom: 1px solid var(--border); max-width: 76ch; }
    .turn-head { display: flex; justify-content: space-between; gap: 12px; font-size: 11.5px; color: var(--muted); font-family: var(--font-mono); margin-bottom: 6px; }
    .turn-role-user { color: var(--primary); font-weight: 600; }
    .turn-body { white-space: pre-wrap; word-break: break-word; font-size: 13.5px; line-height: 1.6; }
    details.thinking { margin-top: 8px; border: 1px solid var(--border); border-radius: 6px; background: var(--sidebar); }
    details.thinking summary { padding: 6px 10px; font-size: 11.5px; color: var(--muted); cursor: pointer; }
    details.thinking pre { margin: 0; padding: 0 10px 10px; white-space: pre-wrap; font-size: 12px; color: var(--muted); }
    .pre-block { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 12px; overflow-x: auto; font-size: 12px; white-space: pre-wrap; max-width: 76ch; }
    .tabs { display: flex; gap: 16px; border-bottom: 1px solid var(--border); margin-bottom: 16px; }
    .tab-btn { padding: 8px 2px; border: 0; border-bottom: 2px solid transparent; background: transparent; color: var(--muted); font-size: 13px; font-weight: 500; }
    .tab-btn.active { color: var(--fg); border-bottom-color: var(--primary); }
    .empty { padding: 40px 20px; text-align: center; color: var(--muted); }
    .token-row { display: flex; justify-content: space-between; align-items: center; gap: 12px; padding: 10px 12px; border: 1px solid var(--border); border-radius: 6px; margin-bottom: 8px; max-width: 680px; }
    #toast { position: fixed; bottom: 16px; right: 16px; padding: 8px 14px; border-radius: 6px; background: var(--surface); border: 1px solid var(--border); box-shadow: 0 8px 24px rgba(0,0,0,0.18); font-size: 12.5px; z-index: 99; }
    @media (max-width: 900px) {
      .layout { flex-direction: column; overflow-y: auto; }
      aside, .mid-pane { width: 100%; border-right: 0; border-bottom: 1px solid var(--border); max-height: 260px; }
    }
  </style>
</head>
<body>
  <!-- LOGIN GATE -->
  <div id="login-screen" class="hidden">
    <form class="login-box" onsubmit="submitLogin(event)">
      <div class="brand" style="margin-bottom:14px">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="var(--primary)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="3"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M6 9v6"/><path d="M18 9a6 6 0 0 1-6 6H9"/></svg>
        <span>Huma Hub</span>
        <span class="pill">v${options.version}</span>
      </div>
      <h1>Sign in to your Session Host</h1>
      <p>Enter your <code class="mono">HUMA_ADMIN_TOKEN</code> to browse synced projects, sessions, and manage device tokens.</p>
      <div id="login-error" class="err-msg hidden"></div>
      <label for="admin-token-input">Admin Token</label>
      <input id="admin-token-input" type="password" placeholder="huma_adm_..." autocomplete="current-password" required />
      <button type="submit" class="btn btn-primary" style="width:100%;justify-content:center;height:36px">Sign in</button>
    </form>
  </div>

  <!-- MAIN PORTAL SHELL -->
  <div id="app-shell" class="hidden">
    <header>
      <div class="brand">
        <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="var(--primary)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="3"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M6 9v6"/><path d="M18 9a6 6 0 0 1-6 6H9"/></svg>
        <span>Huma Hub</span>
        <span class="pill">${options.runtime} · ${options.storageKind}</span>
      </div>
      <div class="search-wrap">
        <input id="search-input" type="search" placeholder="Search sessions, projects, slugs..." oninput="renderSessions()" />
      </div>
      <div class="top-actions">
        <button class="btn btn-sm btn-primary" onclick="openView('connect')">+ Connect Device</button>
        <button class="btn btn-sm" onclick="openView('tokens')">Tokens</button>
        <button class="btn btn-sm" onclick="refreshCatalog()">Refresh</button>
        <button class="btn btn-sm" onclick="signOut()">Sign out</button>
      </div>
    </header>

    <div class="layout">
      <aside>
        <div>
          <div class="sec-title">Projects</div>
          <div id="project-nav"></div>
        </div>
        <div>
          <div class="sec-title">Branches</div>
          <div id="branch-nav"></div>
        </div>
        <div>
          <div class="sec-title">Checkpoints</div>
          <div id="checkpoint-nav"></div>
        </div>
      </aside>

      <section class="mid-pane" id="session-list"></section>
      <main id="main-pane"></main>
    </div>
  </div>

  <div id="toast" class="hidden"></div>

  <script>
    const state = {
      catalog: null,
      selectedProject: "ALL",
      selectedSession: null,
      sessionDoc: null,
      activeTab: "turns",
      view: "explorer", // "explorer" | "connect" | "tokens"
      tokens: [],
      freshToken: null
    };

    const hostOrigin = window.location.origin;

    function esc(s) {
      return String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
    }

    function toast(msg) {
      const el = document.getElementById("toast");
      el.textContent = msg;
      el.classList.remove("hidden");
      clearTimeout(window.__t);
      window.__t = setTimeout(() => el.classList.add("hidden"), 2500);
    }

    function copyText(text) {
      navigator.clipboard?.writeText(text).then(() => toast("Copied to clipboard")).catch(() => toast("Copy failed"));
    }

    async function api(path, init = {}) {
      const res = await fetch(path, {
        credentials: "same-origin",
        ...init,
        headers: { "Content-Type": "application/json", ...(init.headers || {}) }
      });
      if (res.status === 401) {
        showLogin();
        throw new Error("Unauthorized");
      }
      return res;
    }

    function showLogin() {
      document.getElementById("login-screen").classList.remove("hidden");
      document.getElementById("app-shell").classList.add("hidden");
    }

    function showApp() {
      document.getElementById("login-screen").classList.add("hidden");
      document.getElementById("app-shell").classList.remove("hidden");
    }

    async function submitLogin(e) {
      e.preventDefault();
      const token = document.getElementById("admin-token-input").value.trim();
      const errEl = document.getElementById("login-error");
      errEl.classList.add("hidden");
      const res = await fetch("/api/v1/auth/login", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ token })
      });
      if (!res.ok) {
        errEl.textContent = "Invalid admin token.";
        errEl.classList.remove("hidden");
        return;
      }
      document.getElementById("admin-token-input").value = "";
      showApp();
      await refreshCatalog();
    }

    async function signOut() {
      await fetch("/api/v1/auth/logout", { method: "POST", credentials: "same-origin" });
      showLogin();
    }

    async function refreshCatalog() {
      const res = await api("/api/v1/catalog");
      state.catalog = await res.json();
      renderSidebar();
      renderSessions();
      if (state.view === "explorer") {
        if (!state.selectedSession && state.catalog.sessions.length > 0) {
          await selectSession(state.catalog.sessions[0].projectFingerprint, state.catalog.sessions[0].slug);
        } else {
          renderMain();
        }
      } else {
        renderMain();
      }
    }

    function renderSidebar() {
      const cat = state.catalog;
      if (!cat) return;
      const projHtml = [
        \`<button class="nav-item \${state.selectedProject === "ALL" ? "active" : ""}" onclick="selectProject('ALL')"><span>All Projects</span><span class="mono">\${cat.sessions.length}</span></button>\`,
        ...cat.projects.map(p => \`
          <button class="nav-item \${state.selectedProject === p.fingerprint ? "active" : ""}" onclick="selectProject('\${esc(p.fingerprint)}')">
            <div style="min-width:0"><div style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">\${esc(p.name)}</div><div class="nav-sub">\${esc(p.gitRemoteUrl || p.fingerprint)}</div></div>
            <span class="mono">\${p.sessionCount}</span>
          </button>\`)
      ].join("");
      document.getElementById("project-nav").innerHTML = projHtml;

      document.getElementById("branch-nav").innerHTML = cat.branches.length
        ? cat.branches.map(b => \`
          <div class="nav-item" style="cursor:default">
            <span class="mono" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">\${esc(b.name)}</span>
            <span class="pill \${b.isDeviceBranch ? "pill-warn" : ""}">\${esc(b.shortSha)}</span>
          </div>\`).join("")
        : '<div class="nav-sub" style="padding:0 8px">No branches yet</div>';

      document.getElementById("checkpoint-nav").innerHTML = cat.checkpoints.length
        ? cat.checkpoints.map(c => \`
          <div class="nav-item" style="cursor:default">
            <span class="mono" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">\${esc(c.name)}</span>
            <span class="mono" style="font-size:11px">\${esc(c.shortSha)}</span>
          </div>\`).join("")
        : '<div class="nav-sub" style="padding:0 8px">No checkpoints</div>';
    }

    function selectProject(fp) {
      state.selectedProject = fp;
      state.view = "explorer";
      renderSidebar();
      renderSessions();
    }

    function renderSessions() {
      const cat = state.catalog;
      if (!cat) return;
      const q = (document.getElementById("search-input").value || "").trim().toLowerCase();
      const filtered = cat.sessions.filter(s => {
        if (state.selectedProject !== "ALL" && s.projectFingerprint !== state.selectedProject) return false;
        if (q && !(\`\${s.title} \${s.slug} \${s.projectName} \${s.sourceDevice}\`.toLowerCase().includes(q))) return false;
        return true;
      });

      const el = document.getElementById("session-list");
      if (!filtered.length) {
        el.innerHTML = '<div class="empty">No synced sessions yet.<br/><br/>Run <code class="mono">huma sync</code> from any connected machine.</div>';
        return;
      }

      el.innerHTML = filtered.map(s => {
        const isActive = state.selectedSession && state.selectedSession.projectFingerprint === s.projectFingerprint && state.selectedSession.slug === s.slug;
        return \`
          <button class="session-row \${isActive ? "active" : ""}" onclick="selectSession('\${esc(s.projectFingerprint)}','\${esc(s.slug)}')">
            <div class="session-row-title">\${esc(s.title)}</div>
            <div class="session-row-meta">
              <span>[\${esc(s.sourceHarness)}] \${s.turnCount} turns · \${s.artifactCount} art</span>
              <span>@\${esc(s.sourceDevice)}</span>
            </div>
          </button>\`;
      }).join("");
    }

    async function selectSession(projectFp, slug) {
      state.selectedSession = { projectFingerprint: projectFp, slug };
      state.view = "explorer";
      renderSessions();
      const res = await api(\`/api/v1/sessions/\${encodeURIComponent(projectFp)}/\${encodeURIComponent(slug)}\`);
      state.sessionDoc = res.ok ? await res.json() : null;
      renderMain();
    }

    async function openView(v) {
      state.view = v;
      if (v === "tokens" || v === "connect") {
        const res = await api("/api/v1/tokens");
        if (res.ok) state.tokens = (await res.json()).tokens || [];
      }
      renderMain();
    }

    function renderMain() {
      const main = document.getElementById("main-pane");
      if (state.view === "connect") return renderConnectView(main);
      if (state.view === "tokens") return renderTokensView(main);

      const doc = state.sessionDoc;
      if (!doc) {
        main.innerHTML = \`
          <div class="empty">
            <h2 style="color:var(--fg)">Welcome to Huma Hub</h2>
            <p>Connect your first computer to start syncing AI coding sessions here.</p>
            <button class="btn btn-primary" onclick="openView('connect')">Connect a Device</button>
          </div>\`;
        return;
      }

      const checkoutCmd = \`huma checkout \${doc.meta.slug}\`;
      const claudeCmd = \`huma checkout \${doc.meta.slug} --to claude-code\`;

      let tabBody = "";
      if (state.activeTab === "turns") {
        tabBody = doc.turns.map(t => \`
          <div class="turn">
            <div class="turn-head">
              <span class="\${t.role === "user" ? "turn-role-user" : ""}">#\${String(t.sequence).padStart(4, "0")} \${esc(t.role.toUpperCase())}\${t.model ? " · " + esc(t.model) : ""}</span>
              <span>@\${esc(t.sourceDevice)} · \${esc((t.createdAt || "").slice(0, 19).replace("T", " "))}</span>
            </div>
            <div class="turn-body">\${esc(t.content || (t.toolCalls ? "[Tool calls: " + t.toolCalls.map(c => c.name).join(", ") + "]" : ""))}</div>
            \${t.thinking ? \`<details class="thinking"><summary>Thinking trace</summary><pre>\${esc(t.thinking)}</pre></details>\` : ""}
          </div>\`).join("") || '<div class="empty">No turns in this session.</div>';
      } else if (state.activeTab === "context") {
        tabBody = \`<pre class="pre-block">\${esc(doc.contextMarkdown || "(No context.md)")}</pre>\`;
      } else {
        tabBody = doc.artifacts.length
          ? doc.artifacts.map(a => \`
            <div style="border:1px solid var(--border);border-radius:6px;padding:12px;margin-bottom:10px;max-width:76ch">
              <div style="display:flex;justify-content:space-between;align-items:center;gap:10px">
                <span class="mono" style="font-weight:500">\${esc(a.relativeName)}</span>
                <div style="display:flex;gap:8px;align-items:center">
                  <span class="pill">\${a.sizeBytes} B\${a.isBlobPointer ? " · blob" : ""}</span>
                  \${a.isBlobPointer && a.sha256 ? \`<a class="btn btn-sm" href="/api/v1/objects/blobs/sha256/\${esc(a.sha256.slice(0,2))}/\${esc(a.sha256)}" download="\${esc(a.relativeName)}">Download</a>\` : ""}
                </div>
              </div>
              \${a.inlinePreview ? \`<pre class="pre-block" style="margin-top:8px">\${esc(a.inlinePreview)}</pre>\` : ""}
            </div>\`).join("")
          : '<div class="empty">No artifacts attached to this session.</div>';
      }

      main.innerHTML = \`
        <div class="panel-header">
          <div>
            <h2>\${esc(doc.meta.title)}</h2>
            <div style="display:flex;gap:8px;flex-wrap:wrap;margin-top:4px">
              <span class="pill">\${esc(doc.projectName)}</span>
              <span class="pill">\${esc(doc.meta.sourceHarness)}</span>
              <span class="pill">@\${esc(doc.meta.sourceDevice)}</span>
              \${doc.meta.codeBranch ? \`<span class="pill">\${esc(doc.meta.codeBranch)}\${doc.meta.codeCommitSha ? "@" + esc(doc.meta.codeCommitSha.slice(0,7)) : ""}</span>\` : ""}
            </div>
          </div>
          <div style="display:flex;gap:8px;flex-wrap:wrap">
            <button class="btn btn-primary btn-sm" onclick="copyText('\${esc(checkoutCmd)}')">Copy Checkout</button>
            <button class="btn btn-sm" onclick="copyText('\${esc(claudeCmd)}')">Copy Claude Handoff</button>
          </div>
        </div>
        <div class="tabs">
          <button class="tab-btn \${state.activeTab === "turns" ? "active" : ""}" onclick="state.activeTab='turns';renderMain()">Turns (\${doc.turns.length})</button>
          <button class="tab-btn \${state.activeTab === "context" ? "active" : ""}" onclick="state.activeTab='context';renderMain()">context.md</button>
          <button class="tab-btn \${state.activeTab === "artifacts" ? "active" : ""}" onclick="state.activeTab='artifacts';renderMain()">Artifacts (\${doc.artifacts.length})</button>
        </div>
        \${tabBody}
      \`;
    }

    function renderConnectView(main) {
      const loginCmd = \`huma login \${hostOrigin} --clone\`;
      const fullCmd = state.freshToken
        ? \`huma login \${hostOrigin} --token \${state.freshToken} --clone && huma daemon start\`
        : \`huma login \${hostOrigin} --clone && huma daemon start\`;

      main.innerHTML = \`
        <div style="max-width:700px">
          <div class="panel-header"><div><h2>Connect a New Computer</h2><p style="margin:4px 0 0;color:var(--muted)">One command authenticates via browser approval and pulls all synced sessions.</p></div></div>

          <h3 style="font-size:14px;margin:0 0 8px">Option 1: Browser 1-Click Approval (Recommended)</h3>
          <div class="cmd-box">
            <code>\${esc(loginCmd)}</code>
            <button class="btn btn-sm" onclick="copyText('\${esc(loginCmd)}')">Copy</button>
          </div>
          <p style="color:var(--muted);font-size:12.5px">Opens this Huma Hub in your browser to approve the device with one click — no token copy-pasting required.</p>

          <h3 style="font-size:14px;margin:22px 0 8px">Option 2: Headless / SSH Device Token</h3>
          <div style="display:flex;gap:8px;margin-bottom:10px">
            <input id="quick-tok-name" placeholder="Device label (e.g. MacBook Air)" style="flex:1" />
            <button class="btn btn-primary" onclick="mintDeviceToken('quick-tok-name')">Generate Token</button>
          </div>
          \${state.freshToken ? \`
            <div class="cmd-box" style="border-color:var(--success)">
              <code>\${esc(fullCmd)}</code>
              <button class="btn btn-sm btn-primary" onclick="copyText('\${esc(fullCmd)}')">Copy</button>
            </div>
            <p style="color:var(--warning);font-size:12px">Token is displayed once. Save or run it now.</p>
          \` : ""}
        </div>\`;
    }

    function renderTokensView(main) {
      const rows = state.tokens.map(t => \`
        <div class="token-row">
          <div>
            <div style="font-weight:500">\${esc(t.name)} \${t.revokedAt ? '<span class="pill pill-warn">revoked</span>' : '<span class="pill pill-ok">active</span>'}</div>
            <div class="nav-sub">\${esc(t.prefix)}… · created \${esc(t.createdAt.slice(0,10))}</div>
          </div>
          \${t.revokedAt ? "" : \`<button class="btn btn-sm btn-danger" onclick="revokeToken('\${esc(t.id)}')">Revoke</button>\`}
        </div>\`).join("") || '<div class="empty">No device tokens created yet.</div>';

      main.innerHTML = \`
        <div style="max-width:700px">
          <div class="panel-header"><div><h2>Device API Tokens</h2><p style="margin:4px 0 0;color:var(--muted)">Each laptop gets its own revocable device token.</p></div></div>
          <div style="display:flex;gap:8px;margin-bottom:14px">
            <input id="new-tok-name" placeholder="New device name (e.g. Work Linux)" style="flex:1" />
            <button class="btn btn-primary" onclick="mintDeviceToken('new-tok-name')">Create Token</button>
          </div>
          \${state.freshToken ? \`<div class="cmd-box" style="margin-bottom:14px"><code>huma login \${esc(hostOrigin)} --token \${esc(state.freshToken)} --clone</code><button class="btn btn-sm" onclick="copyText('huma login \${esc(hostOrigin)} --token \${esc(state.freshToken)} --clone')">Copy</button></div>\` : ""}
          \${rows}
        </div>\`;
    }

    async function mintDeviceToken(inputId) {
      const name = (document.getElementById(inputId)?.value || "").trim() || "New Device";
      const res = await api("/api/v1/tokens", { method: "POST", body: JSON.stringify({ name }) });
      if (!res.ok) { toast("Failed to create token"); return; }
      const data = await res.json();
      state.freshToken = data.token;
      const listRes = await api("/api/v1/tokens");
      if (listRes.ok) state.tokens = (await listRes.json()).tokens || [];
      renderMain();
      toast(\`Created token for "\${name}"\`);
    }

    async function revokeToken(id) {
      const res = await api(\`/api/v1/tokens/\${encodeURIComponent(id)}\`, { method: "DELETE" });
      if (res.ok) {
        toast("Token revoked");
        await openView("tokens");
      }
    }

    (async () => {
      try {
        const res = await fetch("/api/v1/auth/whoami", { credentials: "same-origin" });
        if (res.ok) {
          showApp();
          await refreshCatalog();
        } else {
          showLogin();
        }
      } catch {
        showLogin();
      }
    })();
  </script>
</body>
</html>`;
}

export function renderApproveDeviceHtml(requestId: string): string {
  const safeId = requestId.replace(/[^a-zA-Z0-9_-]/g, "");
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>Approve Device — Huma Hub</title>
  <style>
    :root { --bg:#ffffff; --card:#ffffff; --border:#e4e6eb; --fg:#111318; --muted:#5d6472; --primary:#2563eb; --ok:#16a34a; --err:#dc2626; }
    @media (prefers-color-scheme: dark) {
      :root { --bg:#0d1017; --card:#161b26; --border:#252c3b; --fg:#eef1f7; --muted:#8b94a8; --primary:#3b82f6; --ok:#22c55e; --err:#ef4444; }
    }
    * { box-sizing: border-box; }
    body { margin:0; min-height:100vh; display:flex; align-items:center; justify-content:center; background:var(--bg); color:var(--fg); font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Inter,sans-serif; padding:20px; }
    .box { width:100%; max-width:420px; background:var(--card); border:1px solid var(--border); border-radius:10px; padding:28px; }
    h1 { margin:0 0 8px; font-size:18px; }
    p { margin:0 0 16px; color:var(--muted); font-size:13.5px; line-height:1.5; }
    .code { font-family:ui-monospace,Menlo,monospace; font-size:22px; font-weight:700; letter-spacing:0.12em; text-align:center; padding:14px; border-radius:8px; border:1px solid var(--border); margin:16px 0; }
    input { width:100%; padding:8px 10px; border-radius:6px; border:1px solid var(--border); background:var(--bg); color:var(--fg); margin-bottom:12px; font-size:13.5px; }
    .row { display:flex; gap:10px; }
    button { flex:1; padding:9px 14px; border-radius:6px; border:1px solid var(--border); background:var(--bg); color:var(--fg); font-weight:500; cursor:pointer; font-size:13.5px; }
    button.primary { background:var(--primary); color:#fff; border-color:transparent; }
    .msg { font-size:13px; margin-top:12px; }
    .hidden { display:none; }
  </style>
</head>
<body>
  <div class="box">
    <h1>Authorize CLI Device</h1>
    <p id="desc">Loading device login request…</p>
    <div id="user-code" class="code">----</div>
    <div id="auth-needed" class="hidden">
      <p>Sign in with your Admin Token to authorize this device:</p>
      <input id="adm-tok" type="password" placeholder="huma_adm_..." />
    </div>
    <input id="dev-label" type="text" placeholder="Device label" />
    <div class="row" id="action-row">
      <button onclick="decide('deny')">Deny</button>
      <button class="primary" onclick="decide('approve')">Approve Device</button>
    </div>
    <div id="status-msg" class="msg"></div>
  </div>
  <script>
    const reqId = ${JSON.stringify(safeId)};
    let isAuthed = false;

    async function load() {
      const [whoRes, reqRes] = await Promise.all([
        fetch("/api/v1/auth/whoami", { credentials: "same-origin" }),
        fetch("/api/v1/auth/device-flow/info/" + encodeURIComponent(reqId))
      ]);
      isAuthed = whoRes.ok;
      if (!isAuthed) document.getElementById("auth-needed").classList.remove("hidden");

      if (!reqRes.ok) {
        document.getElementById("desc").textContent = "Login request not found or expired.";
        document.getElementById("action-row").classList.add("hidden");
        return;
      }
      const info = await reqRes.json();
      document.getElementById("user-code").textContent = info.userCode;
      document.getElementById("dev-label").value = info.deviceName;
      document.getElementById("desc").textContent = "Verify this code matches your terminal before authorizing " + info.deviceName + ":";
      if (info.status !== "pending") {
        document.getElementById("status-msg").textContent = "This request is already " + info.status + ".";
        document.getElementById("action-row").classList.add("hidden");
      }
    }

    async function decide(action) {
      const msg = document.getElementById("status-msg");
      msg.textContent = "";
      if (!isAuthed) {
        const token = document.getElementById("adm-tok").value.trim();
        const loginRes = await fetch("/api/v1/auth/login", {
          method: "POST",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ token })
        });
        if (!loginRes.ok) {
          msg.style.color = "var(--err)";
          msg.textContent = "Invalid Admin Token.";
          return;
        }
        isAuthed = true;
      }

      const label = document.getElementById("dev-label").value.trim();
      const res = await fetch("/api/v1/auth/device-flow/" + action, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: reqId, label })
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        msg.style.color = "var(--err)";
        msg.textContent = data.error || "Operation failed.";
        return;
      }
      document.getElementById("action-row").classList.add("hidden");
      msg.style.color = action === "approve" ? "var(--ok)" : "var(--muted)";
      msg.textContent = action === "approve"
        ? "Approved! You can close this tab and return to your terminal."
        : "Denied device login request.";
    }

    load();
  </script>
</body>
</html>`;
}
