export interface TauriMockOptions {
  isPopover?: boolean;
  locale?: "zh-CN" | "en";
  updateState?: Record<string, unknown>;
}

/**
 * Generates an inline browser init script injected via CDP `Page.addScriptToEvaluateOnNewDocument`
 * that mocks `window.__TAURI_INTERNALS__` & `window.__TAURI_EVENT_PLUGIN_INTERNALS__` with
 * realistic Huma v2.3.0 state:
 * - 850 multi-device sessions (22 duplicate `(projectFingerprint, slug)` groups of 3 copies each)
 * - Remote devices: `yskj0849-9927`, `Mac-Studio`, `Work-MBP` (local: `MacBook-Pro`)
 * - Multi-head fork trees, DLP audit events, FTS5 search hits, active pull/upload transitions
 * - 10 connected agents (incl. Antigravity & Claude Code) + 2 disconnected + 3 uninstalled
 * - 2 personal Mode A remotes: `origin` (Cloudflare R2) & `gdrive` (Google Drive)
 */
export function buildTauriMockInitScript(options: TauriMockOptions = {}): string {
  const isPopover = Boolean(options.isPopover);
  const locale = options.locale ?? "zh-CN";
  const initialUpdateState = options.updateState ?? null;

  return `(() => {
  const IS_POPOVER = ${JSON.stringify(isPopover)};
  const DEFAULT_LOCALE = ${JSON.stringify(locale)};
  const INITIAL_UPDATE_STATE = ${JSON.stringify(initialUpdateState)};

  // ---------------------------------------------------------------------------
  // Tauri v2 Callback & Event Plugin Bridge
  // ---------------------------------------------------------------------------
  let nextCbId = 1;
  let nextEventId = 1;
  let lastSessionsUpdatedAt = 0;
  const callbacks = new Map();
  // eventName -> Map<eventId, callbackId>
  const eventListeners = new Map();
  const ipcCalls = [];

  function transformCallback(cb, once = false) {
    const id = nextCbId++;
    callbacks.set(id, { cb, once: Boolean(once) });
    return id;
  }

  function unregisterCallback(id) {
    callbacks.delete(id);
  }

  function unregisterListener(eventName, eventId) {
    const bucket = eventListeners.get(eventName);
    if (!bucket) return;
    const cbId = bucket.get(eventId);
    bucket.delete(eventId);
    if (cbId !== undefined) callbacks.delete(cbId);
  }

  function emitTauriEvent(eventName, payload) {
    if (eventName === "sessions:updated" || eventName === "sync:pulled") {
      lastSessionsUpdatedAt = Date.now();
    }
    const bucket = eventListeners.get(eventName);
    if (!bucket) return;
    for (const [eventId, cbId] of Array.from(bucket.entries())) {
      const entry = callbacks.get(cbId);
      if (!entry) continue;
      if (entry.once) {
        callbacks.delete(cbId);
        bucket.delete(eventId);
      }
      try {
        entry.cb({ event: eventName, id: eventId, payload: structuredClone(payload) });
      } catch (err) {
        console.error("[E2E mock event dispatch error]", eventName, err);
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Deterministic 850-Session Multi-Device Fixture Store
  // ---------------------------------------------------------------------------
  const NOW = Date.now();
  const minsAgo = (m) => new Date(NOW - m * 60000).toISOString();
  const hoursAgo = (h) => new Date(NOW - h * 3600000).toISOString();

  const LOCAL_DEVICE_ID = "macbook-pro";
  const LOCAL_DEVICE_NAME = "MacBook-Pro";
  const REMOTE_DEVICES = ["yskj0849-9927", "Mac-Studio", "Work-MBP"];

  const CONNECTED_HARNESSES = [
    "antigravity",
    "claude-code",
    "codex",
    "pi",
    "agy-cli",
    "kimi",
    "opencode",
    "zcode",
    "claude-desktop",
    "workbuddy",
  ];

  const harnesses = [
    { harness: "antigravity", displayName: "Antigravity", detected: true, enabled: true, dataDir: "~/.gemini/antigravity", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: false, supportsNativeAutoMirror: true, pendingAntigravityRestart: false, mirroredSessionsCount: 0 },
    { harness: "claude-code", displayName: "Claude Code", detected: true, enabled: true, dataDir: "~/.claude/projects", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "codex", displayName: "Codex", detected: true, enabled: true, dataDir: "~/.codex/sessions", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "pi", displayName: "Pi", detected: true, enabled: true, dataDir: "~/.pi/agent/sessions", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "agy-cli", displayName: "Antigravity CLI", detected: true, enabled: true, dataDir: "~/.gemini/antigravity-cli", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: false, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "kimi", displayName: "Kimi Code", detected: true, enabled: true, dataDir: "~/.kimi-code/sessions", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "opencode", displayName: "OpenCode", detected: true, enabled: true, dataDir: "~/.local/share/opencode", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "zcode", displayName: "ZCode", detected: true, enabled: true, dataDir: "~/.zcode/cli/db", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "claude-desktop", displayName: "Claude Desktop", detected: true, enabled: true, dataDir: "~/Library/Application Support/Claude", autoMirror: false, autoMirrorMode: "off", supportsCrossAgentMirror: false, supportsNativeAutoMirror: false, mirroredSessionsCount: 0 },
    { harness: "workbuddy", displayName: "WorkBuddy", detected: true, enabled: true, dataDir: "~/.workbuddy/projects", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "cursor", displayName: "Cursor", detected: true, enabled: false, dataDir: "~/.cursor/chats", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "gemini-cli", displayName: "Gemini CLI", detected: true, enabled: false, dataDir: "~/.gemini/tmp", autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
    { harness: "cline", displayName: "Cline", detected: false, enabled: false, dataDir: null, autoMirror: false, autoMirrorMode: "off", supportsCrossAgentMirror: false, supportsNativeAutoMirror: false, mirroredSessionsCount: 0 },
    { harness: "droid", displayName: "Factory Droid", detected: false, enabled: false, dataDir: null, autoMirror: false, autoMirrorMode: "off", supportsCrossAgentMirror: false, supportsNativeAutoMirror: false, mirroredSessionsCount: 0 },
    { harness: "qoder", displayName: "Qoder", detected: false, enabled: false, dataDir: null, autoMirror: true, autoMirrorMode: "same-harness", supportsCrossAgentMirror: true, supportsNativeAutoMirror: true, mirroredSessionsCount: 0 },
  ];

  const projects = [
    { meta: { schemaVersion: 2, fingerprint: "huma-4f91a2", name: "/Users/dev/code/huma", kind: "git", gitRootCommit: "87af7c54b199", gitRemoteUrl: "git@github.com:langchou/huma.git", harnesses: ["antigravity", "claude-code", "codex", "agy-cli"], createdAt: hoursAgo(420), updatedAt: minsAgo(2) }, sessionCount: 340, localPaths: ["/Users/dev/code/huma"] },
    { meta: { schemaVersion: 2, fingerprint: "vault-88c1e0", name: "/Users/dev/code/vault-sync", kind: "git", gitRootCommit: "aa12ff009811", gitRemoteUrl: null, harnesses: ["claude-code", "pi", "opencode"], createdAt: hoursAgo(320), updatedAt: minsAgo(15) }, sessionCount: 220, localPaths: ["/Users/dev/code/vault-sync"] },
    { meta: { schemaVersion: 2, fingerprint: "glass-92b0c4", name: "/Users/dev/code/liquid-glass-ui", kind: "git", gitRootCommit: "bb33ee110022", gitRemoteUrl: null, harnesses: ["antigravity", "kimi", "zcode"], createdAt: hoursAgo(260), updatedAt: minsAgo(28) }, sessionCount: 180, localPaths: ["/Users/dev/code/liquid-glass-ui"] },
    { meta: { schemaVersion: 2, fingerprint: "ops-31d7f9", name: "/Users/dev/code/edge-worker-r2", kind: "directory", gitRootCommit: null, gitRemoteUrl: null, harnesses: ["codex", "workbuddy", "claude-desktop"], createdAt: hoursAgo(200), updatedAt: minsAgo(45) }, sessionCount: 110, localPaths: ["/Users/dev/code/edge-worker-r2"] },
  ];

  // Build 22 duplicate (projectFingerprint, slug) groups (3 copies each = 66 sessions)
  // Placed deterministically across indices 15..752 (group g at baseIdx = 15 + g * 35)
  const duplicateIndexMap = new Map();
  const duplicateGroups = [];
  for (let g = 0; g < 22; g += 1) {
    const baseIdx = 15 + g * 35;
    const proj = projects[g % projects.length].meta;
    const slug = "shared-dup-slug-" + String(g + 1).padStart(2, "0");
    const entries = [];
    for (let copy = 0; copy < 3; copy += 1) {
      const idx = baseIdx + copy;
      const sessionId = "0195a8f0-dup0-7c00-8" + String(g + 1).padStart(3, "0") + "-00000000000" + (copy + 1);
      const title = "[重复分组 #" + String(g + 1).padStart(2, "0") + " · 副本 " + (copy + 1) + "/3] FastCDC 并发拉取与多分支校验 (" + slug + ")";
      const harness = copy === 0 ? "antigravity" : copy === 1 ? "claude-code" : "codex";
      const device = copy === 0 ? LOCAL_DEVICE_NAME : REMOTE_DEVICES[(g + copy) % REMOTE_DEVICES.length];
      const info = { group: g + 1, copy: copy + 1, index: idx, sessionId, projectFingerprint: proj.fingerprint, projectName: proj.name, slug, title, harness, device };
      duplicateIndexMap.set(idx, info);
      entries.push(info);
    }
    duplicateGroups.push({ group: g + 1, projectFingerprint: proj.fingerprint, slug, entries });
  }

  const TOTAL_SESSIONS = 850;
  const sessions = [];
  const liveSessions = [];
  const sessionById = new Map();
  const sessionBySlugKey = new Map();
  const dlpAuditBySessionId = new Map();

  // Weighted harness distribution so Antigravity & Claude Code lead the list cleanly
  function pickHarness(i) {
    if (i % 4 === 0) return "antigravity";
    if (i % 4 === 1) return "claude-code";
    return CONNECTED_HARNESSES[2 + (i % (CONNECTED_HARNESSES.length - 2))];
  }

  const TOPICS = [
    "Liquid Glass 光学材质与双端同步",
    "FastCDC 内容去重与批量 .hpak 拉取优化",
    "Antigravity 原生二进制镜像 project_id 重映射",
    "Per-Writer WAL 并发写入与零锁冲突回放",
    "HUMAENC2 端到端加密口令与密钥轮转",
    "SQLite FTS5 全文检索与 Trigram 索引调优",
    "Virtualizer 固定行高防抖与 850 会话滚轮压测",
    "Google Drive OAuth 2.0 最小权限与配额探测",
  ];

  for (let i = 0; i < TOTAL_SESSIONS; i += 1) {
    const tsIso = new Date(NOW - (2 + i * 195) * 60000).toISOString();
    const createdIso = new Date(NOW - (240 + i * 210) * 60000).toISOString();
    const dup = duplicateIndexMap.get(i);

    let sessionId;
    let projectFingerprint;
    let projectName;
    let slug;
    let title;
    let harness;
    let originDeviceId;
    let heads;
    let dlpEvents = [];
    let turnCount;
    let artifactCount;
    let mergeCount;

    if (i === 0) {
      sessionId = "0195a8f0-main-7c00-8000-000000000001";
      projectFingerprint = "huma-4f91a2";
      projectName = "/Users/dev/code/huma";
      slug = "antigravity-v230-glass-mirror";
      title = "Huma v2.3.0 Liquid Glass 与 Antigravity 自动镜像全链路联调";
      harness = "antigravity";
      originDeviceId = LOCAL_DEVICE_ID;
      turnCount = 68;
      artifactCount = 4;
      mergeCount = 2;
      heads = [
        {
          headId: "head-pc1-antigravity",
          sessionId,
          ownerDeviceId: LOCAL_DEVICE_NAME,
          harness: "antigravity",
          sourceConversationId: "23ff7628-176c-4118-bae2-57091f45ce76",
          headSnapshotHash: "snap-agy-c7ccb69",
          tipTurnHash: "turn-068-a91f02",
          status: "active",
          turnCount: 44,
          artifactCount: 3,
          hasNativeMirror: true,
          nativeMirrorHydrated: true,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        },
        {
          headId: "head-pc2-claude",
          sessionId,
          ownerDeviceId: "Mac-Studio",
          harness: "claude-code",
          sourceConversationId: "claude-fork-8a91",
          headSnapshotHash: "snap-claude-9b4e10",
          tipTurnHash: "turn-060b-d14e22",
          forkedFromHeadId: "head-pc1-antigravity",
          forkedFromTurnHash: "turn-044-f102c8",
          forkReason: "Cross-agent handoff to Claude Code",
          status: "active",
          turnCount: 16,
          artifactCount: 1,
          hasNativeMirror: true,
          nativeMirrorHydrated: false,
          nativeMirrorRedacted: false,
          lastTurnAt: minsAgo(24),
          updatedAt: minsAgo(24),
        },
        {
          headId: "head-work-codex",
          sessionId,
          ownerDeviceId: "Work-MBP",
          harness: "codex",
          sourceConversationId: "codex-fork-4b11",
          headSnapshotHash: "snap-codex-77ee10",
          tipTurnHash: "turn-052c-10ab44",
          forkedFromHeadId: "head-pc1-antigravity",
          forkedFromTurnHash: "turn-044-f102c8",
          forkReason: "Parallel CI test triage",
          status: "active",
          turnCount: 8,
          artifactCount: 1,
          hasNativeMirror: true,
          nativeMirrorHydrated: false,
          nativeMirrorRedacted: true,
          lastTurnAt: hoursAgo(2),
          updatedAt: hoursAgo(2),
        },
      ];
      dlpEvents = [
        { id: "dlp-evt-001", sessionId, headId: "head-pc1-antigravity", targetKind: "turn", targetRef: "turn-067-b10c92", ruleId: "OPENAI_API_KEY", actionTaken: "redacted", matchCount: 1, createdAt: minsAgo(25) },
        { id: "dlp-evt-002", sessionId, headId: "head-work-codex", targetKind: "native_mirror", targetRef: "conversations/codex-fork-4b11.jsonl", ruleId: "AWS_SECRET_ACCESS_KEY", actionTaken: "stripped", matchCount: 2, createdAt: hoursAgo(2) },
        { id: "dlp-evt-003", sessionId, headId: "head-pc2-claude", targetKind: "user_artifact", targetRef: "r2-bench-report.json", ruleId: "CLOUDFLARE_API_TOKEN", actionTaken: "redacted", matchCount: 1, createdAt: hoursAgo(3) },
      ];
    } else if (i === 1) {
      // Top visible remote session with descender-rich device name yskj0849-9927
      sessionId = "0195a8f0-main-7c00-8000-000000000002";
      projectFingerprint = "huma-4f91a2";
      projectName = "/Users/dev/code/huma";
      slug = "claude-yskj-remote-fastcdc";
      title = "跨设备 FastCDC 批量 .hpak 拉取与 yskj0849-9927 同步回归验证";
      harness = "claude-code";
      originDeviceId = "yskj0849-9927";
      turnCount = 52;
      artifactCount = 2;
      mergeCount = 1;
      heads = [
        {
          headId: "head-yskj-main",
          sessionId,
          ownerDeviceId: "yskj0849-9927",
          harness: "claude-code",
          sourceConversationId: "claude-yskj-002",
          headSnapshotHash: "snap-yskj-002",
          tipTurnHash: "turn-052-yskj",
          status: "active",
          turnCount: 38,
          artifactCount: 2,
          hasNativeMirror: true,
          nativeMirrorHydrated: false,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        },
        {
          headId: "head-mbp-cont",
          sessionId,
          ownerDeviceId: LOCAL_DEVICE_NAME,
          harness: "claude-code",
          sourceConversationId: "claude-mbp-002",
          headSnapshotHash: "snap-mbp-002",
          tipTurnHash: "turn-014-mbp",
          forkedFromHeadId: "head-yskj-main",
          forkedFromTurnHash: "turn-038-yskj",
          forkReason: "Continued on MacBook-Pro",
          status: "active",
          turnCount: 14,
          artifactCount: 0,
          hasNativeMirror: true,
          nativeMirrorHydrated: true,
          nativeMirrorRedacted: false,
          lastTurnAt: minsAgo(10),
          updatedAt: minsAgo(10),
        },
      ];
      dlpEvents = [
        { id: "dlp-evt-yskj-1", sessionId, headId: "head-yskj-main", targetKind: "turn", targetRef: "turn-031-secret", ruleId: "GITHUB_PAT", actionTaken: "redacted", matchCount: 1, createdAt: minsAgo(40) },
      ];
    } else if (dup) {
      sessionId = dup.sessionId;
      projectFingerprint = dup.projectFingerprint;
      projectName = dup.projectName;
      slug = dup.slug;
      title = dup.title;
      harness = dup.harness;
      originDeviceId = dup.device === LOCAL_DEVICE_NAME ? LOCAL_DEVICE_ID : dup.device;
      turnCount = 14 + dup.group * 2 + dup.copy * 7;
      artifactCount = 1 + (dup.copy % 3);
      mergeCount = dup.copy - 1;
      heads = [
        {
          headId: "head-" + sessionId + "-1",
          sessionId,
          ownerDeviceId: dup.device,
          harness,
          sourceConversationId: "conv-" + sessionId,
          status: "active",
          turnCount,
          artifactCount,
          hasNativeMirror: true,
          nativeMirrorHydrated: dup.copy === 1,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        },
      ];
      if (dup.copy === 2) {
        heads.push({
          headId: "head-" + sessionId + "-2",
          sessionId,
          ownerDeviceId: REMOTE_DEVICES[dup.group % REMOTE_DEVICES.length],
          harness: "claude-code",
          forkedFromHeadId: "head-" + sessionId + "-1",
          forkReason: "Duplicate group branch verification",
          status: "active",
          turnCount: 6,
          artifactCount: 1,
          hasNativeMirror: true,
          nativeMirrorHydrated: false,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        });
      }
    } else {
      const proj = projects[i % projects.length].meta;
      sessionId = "0195a8f0-sess-7c00-9000-" + String(i).padStart(12, "0");
      projectFingerprint = proj.fingerprint;
      projectName = proj.name;
      harness = pickHarness(i);
      slug = harness + "-task-" + String(i).padStart(4, "0");
      title = TOPICS[i % TOPICS.length] + " #" + i;
      const isRemote = i % 3 === 0 || i % 5 === 0;
      const remoteDev = REMOTE_DEVICES[i % REMOTE_DEVICES.length];
      originDeviceId = isRemote ? remoteDev : LOCAL_DEVICE_ID;
      const isMultiHead = i % 7 === 0;
      const hasDlp = i % 19 === 0;
      const hasUnhydrated = isRemote && i % 4 === 0;
      turnCount = 6 + ((i * 13) % 74);
      artifactCount = i % 4;
      mergeCount = isMultiHead ? 1 : 0;

      heads = [
        {
          headId: "head-" + i + "-root",
          sessionId,
          ownerDeviceId: isRemote ? remoteDev : LOCAL_DEVICE_NAME,
          harness,
          sourceConversationId: "conv-" + i,
          status: "active",
          turnCount: isMultiHead ? Math.max(4, turnCount - 5) : turnCount,
          artifactCount,
          hasNativeMirror: i % 2 === 0,
          nativeMirrorHydrated: !hasUnhydrated,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        },
      ];
      if (isMultiHead) {
        heads.push({
          headId: "head-" + i + "-fork",
          sessionId,
          ownerDeviceId: isRemote ? LOCAL_DEVICE_NAME : REMOTE_DEVICES[(i + 1) % REMOTE_DEVICES.length],
          harness: CONNECTED_HARNESSES[(i + 1) % CONNECTED_HARNESSES.length],
          forkedFromHeadId: "head-" + i + "-root",
          forkReason: "Cross-device continuation",
          status: "active",
          turnCount: 5,
          artifactCount: 1,
          hasNativeMirror: true,
          nativeMirrorHydrated: false,
          nativeMirrorRedacted: false,
          lastTurnAt: tsIso,
          updatedAt: tsIso,
        });
      }
      if (hasDlp) {
        dlpEvents = [
          {
            id: "dlp-" + i,
            sessionId,
            headId: heads[0].headId,
            targetKind: "turn",
            targetRef: "turn-" + i + "-redacted",
            ruleId: "GENERIC_SECRET_TOKEN",
            actionTaken: "redacted",
            matchCount: 1,
            createdAt: tsIso,
          },
        ];
      }
    }

    const summary = {
      projectFingerprint,
      projectName,
      meta: {
        schemaVersion: 2,
        id: sessionId,
        slug,
        title,
        sourceHarness: harness,
        sourceConversationId: heads[0]?.sourceConversationId ?? "conv-" + i,
        sourceDevice: originDeviceId === LOCAL_DEVICE_ID ? LOCAL_DEVICE_NAME : originDeviceId,
        codeCommitSha: i < 10 ? "c7ccb69" : null,
        codeBranch: "main",
        tags: i % 5 === 0 ? ["v2", "sync"] : ["v2"],
        createdAt: createdIso,
        updatedAt: tsIso,
      },
      turnCount,
      artifactCount,
      mergeCount,
      lastTurnAt: tsIso,
      sessionId,
      originDeviceId,
      headCount: heads.length,
      heads,
      dlpRedactionsCount: dlpEvents.length,
      hasUnhydratedMirror: heads.some((h) => h.hasNativeMirror && !h.nativeMirrorHydrated && !h.nativeMirrorRedacted),
    };

    sessions.push(summary);
    sessionById.set(sessionId, summary);
    if (!sessionBySlugKey.has(projectFingerprint + "/" + slug)) {
      sessionBySlugKey.set(projectFingerprint + "/" + slug, summary);
    }
    if (dlpEvents.length > 0) {
      dlpAuditBySessionId.set(sessionId, dlpEvents);
    }

    if (i > 0 && i <= 12 && i % 4 === 0) {
      liveSessions.push({
        summary: {
          harness,
          conversationId: summary.meta.sourceConversationId,
          title,
          projectPath: projectName,
          workspacePaths: [projectName],
          updatedAt: tsIso,
          stepCount: turnCount,
          hasTranscript: true,
          hasNativeStore: true,
        },
        projectFingerprint,
        projectName,
        syncState: "modified",
        trackedSlug: slug,
        trackedTurnCount: Math.max(1, turnCount - 1),
        trackedUpdatedAt: tsIso,
      });
    }
  }

  function buildSessionDetail(summary, requestedHeadId) {
    const sid = summary.sessionId || summary.meta.id;
    const heads = structuredClone(summary.heads || []);
    const activeHead =
      (requestedHeadId && heads.find((h) => h.headId === requestedHeadId)) || heads[0] || null;
    const dlpEvents = structuredClone(dlpAuditBySessionId.get(sid) || []);

    const turnTotal = sid === "0195a8f0-main-7c00-8000-000000000001" ? 14 : 6;
    const turns = [];
    for (let t = 0; t < turnTotal; t += 1) {
      turns.push({
        id: "turn-" + sid + "-" + (t + 1),
        sequence: t + 1,
        role: t % 2 === 0 ? "user" : "assistant",
        sourceHarness: activeHead?.harness ?? summary.meta.sourceHarness,
        sourceDevice: activeHead?.ownerDeviceId ?? summary.meta.sourceDevice,
        createdAt: summary.meta.updatedAt,
        content:
          t % 2 === 0
            ? "验证会话 " + summary.meta.title + " 的第 " + (t + 1) + " 轮上下文：确认 FastCDC 分块、Liquid Glass 布局与多设备 Head 谱系完整。"
            : "已完成第 " + (t + 1) + " 轮处理（Session ID: " + sid + "，分支 " + (activeHead?.headId ?? "main") + "），所有断言与校验通过。",
      });
    }

    const artifacts = [
      {
        relativeName: "native_mirror/" + summary.meta.sourceHarness + ".pb",
        isBlobPointer: true,
        sizeBytes: 1_840_000,
        artifactKind: "native_mirror",
        hydrated: activeHead ? activeHead.nativeMirrorHydrated : true,
        dlpStatus: activeHead?.nativeMirrorRedacted ? "stripped_by_policy" : "clean",
        isNativeMirror: true,
        dlpRedacted: Boolean(activeHead?.nativeMirrorRedacted),
      },
      {
        relativeName: "implementation-plan.md",
        isBlobPointer: false,
        sizeBytes: 12_480,
        artifactKind: "user_artifact",
        hydrated: true,
        dlpStatus: "clean",
        isNativeMirror: false,
        dlpRedacted: false,
      },
    ];

    const commits = [
      {
        sha: "c7ccb69d8e390c8bf532023a748d38a1d6e1be18",
        shortSha: "c7ccb69",
        parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c", "9b4e10a441ef8d99a01b72c184550c0e1123a812"],
        isMerge: true,
        authoredAt: minsAgo(18),
        authorName: LOCAL_DEVICE_NAME,
        device: LOCAL_DEVICE_NAME,
        fromBranch: "device/mac-studio",
        branches: ["main", "origin/main"],
        subject: "Auto-merge device/mac-studio: " + summary.meta.slug,
        turnsDelta: "+12",
        strategy: "Per-Writer WAL 3-way structural merge",
        filesCount: 4,
      },
      {
        sha: "9b4e10a441ef8d99a01b72c184550c0e1123a812",
        shortSha: "9b4e10a",
        parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c"],
        isMerge: false,
        authoredAt: hoursAgo(2),
        authorName: "Mac-Studio",
        device: "Mac-Studio",
        fromBranch: "device/mac-studio",
        branches: ["device/mac-studio"],
        subject: "Snapshot " + summary.meta.slug + " (" + sid.slice(-6) + ")",
        turnsDelta: "+8",
        strategy: "Auto snapshot",
        filesCount: 3,
      },
      {
        sha: "71a2d883f2bc001c7f1941ae9c2b81a0e922014c",
        shortSha: "71a2d88",
        parents: ["d151fb30c849f2a1d28e882a91a44f003cc1198a"],
        isMerge: false,
        authoredAt: hoursAgo(5),
        authorName: "Work-MBP",
        device: "Work-MBP",
        fromBranch: "device/work-mbp",
        branches: ["main"],
        subject: "Initial capture for " + summary.meta.title,
        turnsDelta: "+24",
        strategy: "Initial ingest",
        filesCount: 5,
      },
    ];

    const merges = [
      {
        id: "merge-" + sid + "-1",
        mergedAt: minsAgo(18),
        baseCommit: "71a2d883f2bc001c7f1941ae9c2b81a0e922014c",
        oursBranch: "main",
        oursCommit: "c7ccb69d8e390c8bf532023a748d38a1d6e1be18",
        theirsBranch: "device/mac-studio",
        theirsCommit: "9b4e10a441ef8d99a01b72c184550c0e1123a812",
        strategy: "structural",
        conflictsResolved: [],
        summary: "无损合并多端对话轮次与原生镜像索引",
      },
    ];

    return {
      projectFingerprint: summary.projectFingerprint,
      meta: structuredClone(summary.meta),
      turns,
      artifacts,
      context: "# " + summary.meta.title + "\\n\\n- Session ID: \`" + sid + "\`\\n- Project: \`" + summary.projectName + "\`\\n- Device: \`" + summary.meta.sourceDevice + "\`\\n- FastCDC + HUMAENC2 verified cleanly.",
      merges,
      commits,
      sessionId: sid,
      activeHeadId: activeHead?.headId,
      heads,
      dlpAuditEvents: dlpEvents,
    };
  }

  // 2 Personal Mode A Remotes (origin Cloudflare R2 + gdrive Google Drive)
  const remotes = [
    {
      name: "origin",
      url: "r2://huma-storage/main",
      kind: "s3",
      providerHint: "r2",
      endpoint: "https://8a4f9d0e1c2b3a4f5e6d7c8b9a0f1e2d.r2.cloudflarestorage.com",
      region: "auto",
      accountId: "8a4f9d0e1c2b3a4f5e6d7c8b9a0f1e2d",
      hydrationMode: "on-demand",
      encTier: "e2ee-passphrase",
      quota: {
        preset: "r2-free",
        maxBytes: 9_500_000_000,
        warnPercent: 80,
        onExceed: "rotate",
        rotate: { compactBundles: true, keepRecentBundles: 2, pruneOrphanBlobs: true, evictOldestBlobs: false, targetPercent: 80 },
      },
      hasStoredCredentials: true,
      hasEncryptionPassphrase: true,
      isDefault: true,
      updatedAt: minsAgo(3),
    },
    {
      name: "gdrive",
      url: "gdrive://HumaSync",
      kind: "gdrive",
      providerHint: "gdrive",
      hydrationMode: "on-demand",
      encTier: "e2ee-passphrase",
      quota: {
        preset: "gdrive-free",
        maxBytes: 14_000_000_000,
        warnPercent: 80,
        onExceed: "warn",
      },
      hasStoredCredentials: true,
      hasEncryptionPassphrase: true,
      isDefault: false,
      updatedAt: minsAgo(28),
    },
  ];

  const remoteQuotas = {
    origin: {
      remoteName: "origin",
      remoteUrl: "r2://huma-storage/main",
      kind: "s3",
      supported: true,
      measuredAt: minsAgo(2),
      cachedAt: minsAgo(2),
      fromCache: true,
      manifestGeneration: 18,
      totalUsedBytes: 1_420_000_000,
      bundlesBytes: 420_000_000,
      bundleCount: 4,
      activeBundlesBytes: 380_000_000,
      supersededBundlesBytes: 40_000_000,
      supersededBundleCount: 1,
      blobsBytes: 998_000_000,
      blobCount: 120,
      referencedBlobsBytes: 980_000_000,
      orphanBlobsBytes: 18_000_000,
      orphanBlobCount: 3,
      manifestBytes: 2_000_000,
      reclaimableBytes: 58_000_000,
      activeRefCount: 3,
      packsBytes: 860_000_000,
      chunksBytes: 480_000_000,
      walsBytes: 60_000_000,
      epochsBytes: 20_000_000,
      walCount: 14,
      epochCount: 2,
      packfilesBytes: 860_000_000,
      packfileCount: 28,
      freeTier: {
        provider: "cloudflare-r2",
        storageLimitBytes: 10_000_000_000,
        safeRecommendedCapBytes: 9_500_000_000,
        classALimitMonthly: 1_000_000,
        classBLimitMonthly: 10_000_000,
        usagePercent: 14.2,
      },
      policy: remotes[0].quota,
      capUsagePercent: 14.9,
      overWarning: false,
      overCap: false,
      unfetchedRefs: [],
    },
    gdrive: {
      remoteName: "gdrive",
      remoteUrl: "gdrive://HumaSync",
      kind: "gdrive",
      supported: true,
      measuredAt: minsAgo(15),
      cachedAt: minsAgo(15),
      fromCache: true,
      manifestGeneration: 9,
      totalUsedBytes: 2_180_000_000,
      bundlesBytes: 640_000_000,
      bundleCount: 3,
      activeBundlesBytes: 640_000_000,
      supersededBundlesBytes: 0,
      supersededBundleCount: 0,
      blobsBytes: 1_536_000_000,
      blobCount: 180,
      referencedBlobsBytes: 1_536_000_000,
      orphanBlobsBytes: 0,
      orphanBlobCount: 0,
      manifestBytes: 4_000_000,
      reclaimableBytes: 0,
      activeRefCount: 3,
      packsBytes: 1_450_000_000,
      chunksBytes: 620_000_000,
      walsBytes: 90_000_000,
      epochsBytes: 20_000_000,
      walCount: 11,
      epochCount: 1,
      packfilesBytes: 1_450_000_000,
      packfileCount: 36,
      freeTier: {
        provider: "google-drive",
        storageLimitBytes: 15_000_000_000,
        safeRecommendedCapBytes: 14_000_000_000,
        usagePercent: 14.5,
      },
      providerTotalBytes: 15_000_000_000,
      providerUsedBytes: 4_800_000_000,
      providerFreeBytes: 10_200_000_000,
      providerUnlimited: false,
      policy: remotes[1].quota,
      capUsagePercent: 15.6,
      overWarning: false,
      overCap: false,
      unfetchedRefs: [],
    },
  };

  // Multi-lane DAG Commits (3 merge commits -> hollow merge dots in HistoryView)
  const commits = [
    {
      sha: "c7ccb69d8e390c8bf532023a748d38a1d6e1be18",
      shortSha: "c7ccb69",
      parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c", "9b4e10a441ef8d99a01b72c184550c0e1123a812"],
      refs: ["HEAD -> main", "origin/main", "tag: checkpoint/v2.3.0"],
      branches: ["main", "origin/main"],
      checkpoints: ["checkpoint/v2.3.0"],
      authorName: LOCAL_DEVICE_NAME,
      authorEmail: "macbook-pro@huma.local",
      authoredAt: minsAgo(12),
      subject: "Auto-merge device/mac-studio: Liquid Glass & Antigravity auto-mirror",
      body: "Lossless 3-way structural merge across MacBook-Pro and Mac-Studio.",
      trailers: { "Huma-Device": LOCAL_DEVICE_NAME, "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-v230-glass-mirror"],
      filesCount: 6,
      insertions: 184,
      deletions: 22,
    },
    {
      sha: "9b4e10a441ef8d99a01b72c184550c0e1123a812",
      shortSha: "9b4e10a",
      parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c"],
      refs: ["device/mac-studio", "origin/device/mac-studio"],
      branches: ["device/mac-studio", "origin/device/mac-studio"],
      checkpoints: [],
      authorName: "Mac-Studio",
      authorEmail: "mac-studio@huma.local",
      authoredAt: hoursAgo(1),
      subject: "Snapshot antigravity-v230-glass-mirror: proto reconciler & LS watcher",
      body: "",
      trailers: { "Huma-Device": "Mac-Studio", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-v230-glass-mirror"],
      filesCount: 4,
      insertions: 112,
      deletions: 9,
    },
    {
      sha: "71a2d883f2bc001c7f1941ae9c2b81a0e922014c",
      shortSha: "71a2d88",
      parents: ["d151fb30c849f2a1d28e882a91a44f003cc1198a", "87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: LOCAL_DEVICE_NAME,
      authorEmail: "macbook-pro@huma.local",
      authoredAt: hoursAgo(3),
      subject: "Auto-merge device/yskj0849-9927: Mode A batch .hpak hydration",
      body: "",
      trailers: { "Huma-Device": LOCAL_DEVICE_NAME, "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["claude-yskj-remote-fastcdc"],
      filesCount: 5,
      insertions: 145,
      deletions: 14,
    },
    {
      sha: "d151fb30c849f2a1d28e882a91a44f003cc1198a",
      shortSha: "d151fb3",
      parents: ["87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
      refs: ["tag: checkpoint/native-sync-ok"],
      branches: [],
      checkpoints: ["checkpoint/native-sync-ok"],
      authorName: "yskj0849-9927",
      authorEmail: "yskj@huma.local",
      authoredAt: hoursAgo(6),
      subject: "Snapshot claude-yskj-remote-fastcdc: FastCDC chunk batch copy",
      body: "",
      trailers: { "Huma-Device": "yskj0849-9927", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["claude-yskj-remote-fastcdc"],
      filesCount: 3,
      insertions: 96,
      deletions: 11,
    },
    {
      sha: "87af7c54b199a0e4d23c1b2980f7730c1824ef01",
      shortSha: "87af7c5",
      parents: ["52ce01a94d1e2b8f77c30e1129aa43bc8910de01", "41bd02f83c0d1a7e66b20d00189932ab7801cd02"],
      refs: ["device/work-mbp"],
      branches: ["device/work-mbp"],
      checkpoints: [],
      authorName: "Work-MBP",
      authorEmail: "work-mbp@huma.local",
      authoredAt: hoursAgo(12),
      subject: "Auto-merge device/work-mbp: 850-row virtualizer zero-anchor scroll",
      body: "",
      trailers: { "Huma-Device": "Work-MBP", "Huma-Project": "vault-88c1e0" },
      projectsTouched: ["vault-88c1e0"],
      sessionsTouched: ["shared-dup-slug-01"],
      filesCount: 4,
      insertions: 132,
      deletions: 28,
    },
    {
      sha: "52ce01a94d1e2b8f77c30e1129aa43bc8910de01",
      shortSha: "52ce01a",
      parents: ["41bd02f83c0d1a7e66b20d00189932ab7801cd02"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: LOCAL_DEVICE_NAME,
      authorEmail: "macbook-pro@huma.local",
      authoredAt: hoursAgo(18),
      subject: "Snapshot glass-92b0c4: Menubar popover Liquid Glass fusion",
      body: "",
      trailers: { "Huma-Device": LOCAL_DEVICE_NAME, "Huma-Project": "glass-92b0c4" },
      projectsTouched: ["glass-92b0c4"],
      sessionsTouched: ["antigravity-task-0004"],
      filesCount: 3,
      insertions: 74,
      deletions: 19,
    },
    {
      sha: "41bd02f83c0d1a7e66b20d00189932ab7801cd02",
      shortSha: "41bd02f",
      parents: [],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: LOCAL_DEVICE_NAME,
      authorEmail: "macbook-pro@huma.local",
      authoredAt: hoursAgo(30),
      subject: "Initial Huma v2 pure-Rust Mode A vault bootstrap",
      body: "",
      trailers: { "Huma-Device": LOCAL_DEVICE_NAME, "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-v230-glass-mirror"],
      filesCount: 8,
      insertions: 310,
      deletions: 0,
    },
  ];

  const gitRefs = {
    headBranch: "main",
    headCommit: commits[0].sha,
    isClean: true,
    localBranches: [
      { name: "main", isCurrent: true, commitSha: commits[0].sha, shortSha: commits[0].shortSha, subject: commits[0].subject, committedAt: commits[0].authoredAt, isDeviceBranch: false, upstream: "origin/main", ahead: 0, behind: 0 },
      { name: "device/mac-studio", isCurrent: false, commitSha: commits[1].sha, shortSha: commits[1].shortSha, subject: commits[1].subject, committedAt: commits[1].authoredAt, isDeviceBranch: true, upstream: "origin/device/mac-studio", ahead: 1, behind: 0 },
      { name: "device/work-mbp", isCurrent: false, commitSha: commits[4].sha, shortSha: commits[4].shortSha, subject: commits[4].subject, committedAt: commits[4].authoredAt, isDeviceBranch: true, ahead: 0, behind: 2 },
    ],
    remoteBranches: [
      { remote: "origin", name: "main", fullName: "origin/main", commitSha: commits[0].sha, shortSha: commits[0].shortSha, subject: commits[0].subject, committedAt: commits[0].authoredAt, isDeviceBranch: false },
      { remote: "origin", name: "device/mac-studio", fullName: "origin/device/mac-studio", commitSha: commits[1].sha, shortSha: commits[1].shortSha, subject: commits[1].subject, committedAt: commits[1].authoredAt, isDeviceBranch: true },
    ],
    checkpoints: [
      { name: "v2.3.0", tagName: "checkpoint/v2.3.0", commitSha: commits[0].sha, shortSha: commits[0].shortSha, subject: commits[0].subject, createdAt: commits[0].authoredAt },
      { name: "native-sync-ok", tagName: "checkpoint/native-sync-ok", commitSha: commits[3].sha, shortSha: commits[3].shortSha, subject: commits[3].subject, createdAt: commits[3].authoredAt },
    ],
  };

  function buildCommitDetail(sha) {
    const commit = commits.find((c) => c.sha === sha || c.shortSha === sha) || commits[0];
    const targetSlug = commit.sessionsTouched[0] || "antigravity-v230-glass-mirror";
    const targetProj = commit.projectsTouched[0] || "huma-4f91a2";
    return {
      commit: structuredClone(commit),
      files: [
        { status: "M", path: "projects/" + targetProj + "/sessions/" + targetSlug + "/context.md", insertions: 38, deletions: 4, binary: false },
        { status: "A", path: "projects/" + targetProj + "/sessions/" + targetSlug + "/turns/0068.json", insertions: 94, deletions: 0, binary: false },
        { status: "M", path: "projects/" + targetProj + "/sessions/" + targetSlug + "/meta.json", insertions: 10, deletions: 2, binary: false },
      ],
      rawDiff: "diff --git a/context.md b/context.md\\n--- a/context.md\\n+++ b/context.md\\n@@ -1,3 +1,5 @@\\n # " + commit.subject + "\\n+Verified commit " + commit.shortSha + " across " + commit.authorName + "\\n+Zero conflicts.",
      semanticDiff: {
        refA: commit.parents[0] || "empty",
        refB: commit.sha,
        mergeBase: commit.parents[0] || null,
        hasChanges: true,
        totalFilesChanged: commit.filesCount,
        projects: [
          {
            fingerprint: targetProj,
            kind: "modified",
            metaBefore: null,
            metaAfter: projects[0].meta,
            sessions: [
              {
                projectFingerprint: targetProj,
                sessionSlug: targetSlug,
                kind: commit.parents.length > 1 ? "modified" : "added",
                title: commit.subject,
                metaBefore: null,
                metaAfter: sessions[0].meta,
                metaChanges: [],
                turns: [
                  {
                    kind: "added",
                    projectFingerprint: targetProj,
                    sessionSlug: targetSlug,
                    filename: "0068.json",
                    path: "turns/0068.json",
                    before: null,
                    after: null,
                    contentPreview: "Committed via " + commit.shortSha + " (" + commit.authorName + ")",
                  },
                ],
                artifacts: [
                  {
                    kind: "modified",
                    projectFingerprint: targetProj,
                    sessionSlug: targetSlug,
                    artifactName: "context.md",
                    path: "context.md",
                    isBlobPointer: false,
                    beforeSizeBytes: 1024,
                    afterSizeBytes: 2048,
                  },
                ],
                contextChanged: true,
                contextDiff: "+Updated context for " + commit.shortSha,
                mergesAdded: commit.parents.length > 1 ? [{ id: "m-" + commit.shortSha, mergedAt: commit.authoredAt, baseCommit: commit.parents[0], oursBranch: "main", oursCommit: commit.sha, theirsBranch: "device/mac-studio", theirsCommit: commit.parents[1], strategy: "structural", conflictsResolved: [], summary: "3-way lossless merge" }] : [],
              },
            ],
          },
        ],
        otherFiles: [],
        rawDiff: "",
      },
    };
  }

  const remoteSessionsTotal = sessions.filter((s) => s.originDeviceId !== LOCAL_DEVICE_ID || (s.heads && s.heads.some((h) => h.ownerDeviceId !== LOCAL_DEVICE_NAME))).length;

  const store = {
    bootstrap: {
      initialized: true,
      onboardingCompleted: true,
      humaHome: "/Users/dev/.huma",
      repoDir: "/Users/dev/.huma/v2",
      appVersion: "2.3.0",
      cliVersion: "2.3.0",
      platform: "macos",
      arch: "aarch64",
      locale: DEFAULT_LOCALE,
      savedLanguage: DEFAULT_LOCALE,
      closeToTray: true,
      v2Engine: true,
      v1RepoExists: false,
      v2Migrated: true,
      migrationPromptNeeded: false,
    },
    config: {
      schemaVersion: 2,
      deviceId: LOCAL_DEVICE_ID,
      deviceName: LOCAL_DEVICE_NAME,
      defaultBranch: "main",
      autoSync: true,
      defaultRemote: "origin",
      language: DEFAULT_LOCALE,
      closeToTray: true,
      idleSeconds: 45,
      intervalSeconds: 10,
      resourceProfile: "balanced",
      update: { autoCheck: true, checkIntervalHours: 6, autoDownload: false, mirror: null, proxy: null },
      harnesses: Object.fromEntries(
        harnesses.map((h) => [h.harness, { detected: h.detected, enabled: h.enabled, autoMirror: h.autoMirror, autoMirrorMode: h.autoMirrorMode, dataDir: h.dataDir }]),
      ),
      remotes: Object.fromEntries(
        remotes.map((r) => [r.name, { url: r.url, kind: r.kind, endpoint: r.endpoint, region: r.region, accountId: r.accountId, hydrationMode: r.hydrationMode, encTier: r.encTier, quota: r.quota, updatedAt: r.updatedAt }]),
      ),
      createdAt: hoursAgo(420),
      updatedAt: minsAgo(2),
    },
    status: {
      humaHome: "/Users/dev/.huma",
      deviceId: LOCAL_DEVICE_ID,
      branch: "main",
      headCommit: commits[0].sha,
      headShortSha: commits[0].shortSha,
      isClean: true,
      totalProjects: projects.length,
      totalSessions: sessions.length,
      pendingFilesCount: 0,
      detectedHarnesses: Object.fromEntries(
        harnesses.map((h) => [h.harness, { detected: h.detected, enabled: h.enabled, autoMirror: h.autoMirror, autoMirrorMode: h.autoMirrorMode, dataDir: h.dataDir }]),
      ),
      liveSessionsCount: liveSessions.length,
    },
    harnesses,
    remotes,
    remoteQuotas,
    daemon: {
      running: true,
      stalePidCleaned: false,
      pid: 48291,
      logPath: "/Users/dev/.huma/logs/sync.log",
      state: {
        status: "running",
        pid: 48291,
        startedAt: hoursAgo(6),
        stoppedAt: null,
        intervalMs: 10000,
        remoteName: "origin",
        autoPush: true,
        totalTicks: 412,
        totalCommits: 34,
        totalSyncs: 28,
        lastTickAt: minsAgo(1),
        lastSync: {
          at: minsAgo(2),
          ok: true,
          trigger: "idle-auto",
          ingestedCreated: 1,
          ingestedUpdated: 3,
          turnsAdded: 18,
          artifactsWritten: 2,
          committed: true,
          commitSha: commits[0].sha,
          remoteName: "origin",
          pushed: true,
          pulled: true,
          eventsPulled: 12,
          turnsIndexed: 18,
          diverged: false,
        },
        lastError: null,
        phase: "idle",
        paused: false,
        idleSeconds: 45,
        pendingUpload: false,
        pendingUploadCommits: 0,
        pendingUploadSessions: 0,
        lastActivityAt: minsAgo(2),
        lastUploadAt: minsAgo(2),
        lastPullAt: minsAgo(1),
        lastPullSessions: 4,
        lastPullTurns: 36,
        remoteSessionsCount: remoteSessionsTotal,
        remoteDevicesCount: REMOTE_DEVICES.length,
        trackedSessionsCount: sessions.length,
        lastSyncNowNonce: null,
        uploadProgress: null,
        pullProgress: null,
        activeRemote: null,
      },
    },
    daemonLogs: [
      "2026-12-05T09:50:12Z [daemon] started pure-Rust SyncService (pid=48291, profile=balanced)",
      "2026-12-05T09:52:04Z [pull] origin: downloaded 2 waves (14 WAL segments, 4 .hpak packfiles) from 3 remote devices",
      "2026-12-05T09:55:19Z [auto-mirror] reconciler verified Antigravity agyhub_summaries_proto.pb (0 missing)",
      "2026-12-05T09:58:44Z [upload] origin: uploaded 18 chunks (FastCDC dedup ratio 3.4x) -> commit c7ccb69",
      "2026-12-05T10:00:02Z [daemon] idle watch active; 850 sessions indexed in SQLite+FTS5",
    ],
    autostart: {
      appAutostartEnabled: true,
      daemonLaunchAgentSupported: true,
      daemonLaunchAgentInstalled: true,
      daemonLaunchAgentLoaded: true,
    },
    permissions: {
      platform: "macos",
      onboardingCompleted: true,
      fullDiskAccess: "granted",
      loginItemEnabled: true,
      anyDirectoryDenied: false,
      directories: [
        { id: "antigravity", label: "Antigravity", path: "~/.gemini/antigravity", status: "readable" },
        { id: "claude-code", label: "Claude Code", path: "~/.claude/projects", status: "readable" },
        { id: "codex", label: "Codex", path: "~/.codex/sessions", status: "readable" },
      ],
      requestedAuxiliaryPermissions: [],
    },
    tools: { git: true, humaCli: true, humaCliPath: "/Users/dev/.local/bin/huma", wrangler: false, rclone: true, gdriveOauthReady: true },
    updateState: INITIAL_UPDATE_STATE
      ? structuredClone(INITIAL_UPDATE_STATE)
      : { phase: "upToDate", currentVersion: "2.3.0", latestVersion: "2.3.0", canSelfUpdate: true, lastCheckedAt: minsAgo(30) },
    migrationStatus: { v1RepoExists: false, v1HomePath: "~/.huma/repo", v2HomePath: "~/.huma/v2", migrated: true, report: null },
    popoverPinned: false,
  };

  function formatLocalYmd(dt) {
    return dt.getFullYear() + "-" + String(dt.getMonth() + 1).padStart(2, "0") + "-" + String(dt.getDate()).padStart(2, "0");
  }

  function buildHeatmap(rawHarness, rawDays) {
    const harness = rawHarness && String(rawHarness).trim() ? String(rawHarness).trim() : null;
    const totalDays = Math.max(1, Math.min(366, Math.round(Number(rawDays) || 182)));
    const scale = harness ? (harness === "antigravity" ? 0.45 : harness === "claude-code" ? 0.38 : 0.25) : 1.0;
    const today = new Date(NOW);
    const days = [];
    let totalSessions = 0;
    let totalTurns = 0;
    let peakDailyTurns = 0;

    for (let offset = totalDays - 1; offset >= 0; offset -= 1) {
      const dt = new Date(today.getFullYear(), today.getMonth(), today.getDate() - offset, 12, 0, 0, 0);
      const isEdge = offset === totalDays - 1 || offset <= 2;
      const wave = ((offset * 37 + (harness ? harness.length * 13 : 7)) % 100) / 100;
      const quiet = !isEdge && wave < 0.18;
      const turns = quiet ? 0 : Math.max(8, Math.round((24 + wave * 180) * scale));
      const sess = quiet ? 0 : Math.max(1, Math.round(turns / 16));
      days.push({ date: formatLocalYmd(dt), sessions: sess, turns, bytes: turns * 4200 });
      totalSessions += sess;
      totalTurns += turns;
      if (turns > peakDailyTurns) peakDailyTurns = turns;
    }

    const last30 = days.slice(-30);
    let last30dSessions = 0;
    let last30dTurns = 0;
    let activeDays30d = 0;
    for (const d of last30) {
      last30dSessions += d.sessions;
      last30dTurns += d.turns;
      if (d.turns > 0) activeDays30d += 1;
    }
    const todayEntry = days[days.length - 1];
    return {
      harness,
      days,
      todaySessions: todayEntry.sessions,
      todayTurns: todayEntry.turns,
      last30dSessions,
      last30dTurns,
      totalSessions,
      totalTurns,
      activeDays30d,
      peakDailyTurns,
    };
  }

  async function handleInvoke(cmd, args = {}) {
    // Tauri v2 event plugin commands
    if (cmd === "plugin:event|listen") {
      const eventName = String(args.event ?? "");
      const handlerId = Number(args.handler);
      const eventId = nextEventId++;
      let bucket = eventListeners.get(eventName);
      if (!bucket) {
        bucket = new Map();
        eventListeners.set(eventName, bucket);
      }
      bucket.set(eventId, handlerId);
      return eventId;
    }
    if (cmd === "plugin:event|unlisten") {
      unregisterListener(String(args.event ?? ""), Number(args.eventId));
      return null;
    }
    if (cmd === "plugin:event|emit" || cmd === "plugin:event|emit_to") {
      emitTauriEvent(String(args.event ?? ""), args.payload);
      return null;
    }

    ipcCalls.push({ cmd, args: structuredClone(args), ts: Date.now() });

    switch (cmd) {
      case "get_app_bootstrap":
        return structuredClone(store.bootstrap);
      case "get_status":
        return structuredClone(store.status);
      case "get_config":
        return structuredClone(store.config);
      case "update_config": {
        const patch = args.patch || {};
        Object.assign(store.config, patch);
        store.config.updatedAt = new Date().toISOString();
        return structuredClone(store.config);
      }
      case "set_language": {
        const pref = args.locale;
        const resolved = pref === "auto" ? DEFAULT_LOCALE : pref;
        const saved = pref === "auto" ? null : pref;
        store.bootstrap.locale = resolved;
        store.bootstrap.savedLanguage = saved;
        store.config.language = saved ?? undefined;
        return { locale: resolved, savedLanguage: saved };
      }
      case "detect_harnesses":
        return { harnesses: structuredClone(store.harnesses) };
      case "set_harness_enabled": {
        const h = store.harnesses.find((item) => item.harness === args.harness);
        if (h) h.enabled = Boolean(args.enabled);
        if (store.config.harnesses[args.harness]) {
          store.config.harnesses[args.harness].enabled = Boolean(args.enabled);
        }
        emitTauriEvent("harnesses:changed", null);
        return structuredClone(store.config);
      }
      case "set_harness_auto_mirror_mode": {
        const h = store.harnesses.find((item) => item.harness === args.harness);
        const rawMode = String(args.mode ?? "same-harness");
        let resolvedMode = "off";
        if (h && h.supportsNativeAutoMirror) {
          if (rawMode === "off") resolvedMode = "off";
          else if (rawMode === "cross-agent") resolvedMode = h.supportsCrossAgentMirror ? "cross-agent" : "same-harness";
          else resolvedMode = "same-harness";
        }
        const autoMirror = resolvedMode !== "off";
        if (h) {
          h.autoMirrorMode = resolvedMode;
          h.autoMirror = autoMirror;
        }
        if (store.config.harnesses[args.harness]) {
          store.config.harnesses[args.harness].autoMirrorMode = resolvedMode;
          store.config.harnesses[args.harness].autoMirror = autoMirror;
        }
        if (store.status.detectedHarnesses[args.harness]) {
          store.status.detectedHarnesses[args.harness].autoMirrorMode = resolvedMode;
          store.status.detectedHarnesses[args.harness].autoMirror = autoMirror;
        }
        store.config.updatedAt = new Date().toISOString();
        emitTauriEvent("harnesses:changed", null);
        emitTauriEvent("auto-mirror:updated", { harness: args.harness, mode: resolvedMode });
        return structuredClone(store.config);
      }
      case "set_harness_auto_mirror": {
        const h = store.harnesses.find((item) => item.harness === args.harness);
        const autoMirrorReq = Boolean(args.autoMirror);
        const resolvedMode = !h || !h.supportsNativeAutoMirror || !autoMirrorReq
          ? "off"
          : h.supportsCrossAgentMirror
            ? "cross-agent"
            : "same-harness";
        const autoMirror = resolvedMode !== "off";
        if (h) {
          h.autoMirror = autoMirror;
          h.autoMirrorMode = resolvedMode;
        }
        if (store.config.harnesses[args.harness]) {
          store.config.harnesses[args.harness].autoMirror = autoMirror;
          store.config.harnesses[args.harness].autoMirrorMode = resolvedMode;
        }
        if (store.status.detectedHarnesses[args.harness]) {
          store.status.detectedHarnesses[args.harness].autoMirror = autoMirror;
          store.status.detectedHarnesses[args.harness].autoMirrorMode = resolvedMode;
        }
        store.config.updatedAt = new Date().toISOString();
        emitTauriEvent("harnesses:changed", null);
        emitTauriEvent("auto-mirror:updated", { harness: args.harness, mode: resolvedMode });
        return structuredClone(store.config);
      }
      case "run_auto_mirror_now": {
        const requested = typeof args.harness === "string" && args.harness.trim() ? args.harness.trim() : null;
        const targets = requested
          ? store.harnesses.filter((h) => h.harness === requested && h.enabled)
          : store.harnesses.filter((h) => h.enabled && h.autoMirrorMode !== "off");
        let mirroredCount = 0;
        let skippedCount = 0;
        let pendingAntigravityRestart = false;
        const byHarness = {};
        for (const t of targets) {
          if (!t.supportsNativeAutoMirror || t.autoMirrorMode === "off") continue;
          const prev = t.mirroredSessionsCount || 0;
          const targetTotal = t.autoMirrorMode === "cross-agent" && t.supportsCrossAgentMirror ? 6 : t.supportsCrossAgentMirror ? 3 : 4;
          const delta = Math.max(0, targetTotal - prev);
          if (delta > 0) {
            t.mirroredSessionsCount = prev + delta;
            mirroredCount += delta;
            byHarness[t.harness] = delta;
            if (t.harness === "antigravity") {
              t.pendingAntigravityRestart = true;
              pendingAntigravityRestart = true;
            }
          } else {
            skippedCount += prev;
          }
        }
        if (mirroredCount > 0) {
          store.daemonLogs.push(new Date().toISOString().slice(0, 19) + "Z [auto-mirror] mirrored=" + mirroredCount + " skipped=" + skippedCount + " failed=0");
          emitTauriEvent("harnesses:changed", null);
          emitTauriEvent("auto-mirror:updated", { mirroredCount, pendingAntigravityRestart });
          emitTauriEvent("sessions:updated", null);
        }
        return { mirroredCount, skippedCount, failedCount: 0, byHarness, pendingAntigravityRestart };
      }
      case "clear_harness_auto_mirrors": {
        const h = store.harnesses.find((item) => item.harness === args.harness);
        const removedCount = Math.max(0, (h && h.mirroredSessionsCount) || 0);
        const freedBytes = removedCount > 0 ? removedCount * 1_648_200 : 0;
        if (h && removedCount > 0) {
          h.mirroredSessionsCount = 0;
          if (args.harness === "antigravity") {
            h.pendingAntigravityRestart = false;
          }
          store.daemonLogs.push(
            new Date().toISOString().slice(0, 19) +
              "Z [auto-mirror] cleared harness=" +
              args.harness +
              " removed=" +
              removedCount +
              " keptModified=0 freedBytes=" +
              freedBytes,
          );
          emitTauriEvent("harnesses:changed", null);
          emitTauriEvent("sessions:updated", null);
        }
        return {
          harness: args.harness,
          removedCount,
          keptModifiedCount: 0,
          freedBytes,
          antigravityRunning: false,
        };
      }
      case "setup_antigravity_skill":
        return { action: args.uninstall ? "uninstalled" : "installed", skillPath: "~/.gemini/config/skills/huma" };
      case "get_daemon_status":
        return structuredClone(store.daemon);
      case "daemon_start":
        store.daemon.running = true;
        store.daemon.state.status = "running";
        store.daemon.state.paused = false;
        store.daemon.state.phase = "idle";
        emitTauriEvent("daemon:state-changed", store.daemon);
        return structuredClone(store.daemon);
      case "daemon_stop":
        store.daemon.running = false;
        store.daemon.state.status = "stopped";
        store.daemon.state.phase = "idle";
        emitTauriEvent("daemon:state-changed", store.daemon);
        return { stopped: true, wasRunning: true, pid: null };
      case "daemon_pause":
        store.daemon.state.paused = true;
        store.daemon.state.phase = "paused";
        emitTauriEvent("daemon:state-changed", store.daemon);
        return { running: store.daemon.running, pid: store.daemon.pid, paused: true, state: structuredClone(store.daemon.state) };
      case "daemon_resume":
        store.daemon.state.paused = false;
        store.daemon.state.phase = "idle";
        emitTauriEvent("daemon:state-changed", store.daemon);
        return { running: store.daemon.running, pid: store.daemon.pid, paused: false, state: structuredClone(store.daemon.state) };
      case "daemon_sync_now": {
        const remoteName = args.remoteName || "origin";
        store.daemon.state.phase = "pulling";
        store.daemon.state.activeRemote = remoteName;
        store.daemon.state.pullProgress = {
          remoteName,
          stage: "downloading-packs",
          completedWaves: 1,
          totalWaves: 2,
          completedObjects: 16,
          totalObjects: 32,
          downloadedBytes: 6_400_000,
          totalBytes: 12_800_000,
          pulledEvents: 8,
          pulledSessions: 2,
          pulledTurns: 14,
          remoteDevices: 3,
        };
        emitTauriEvent("daemon:state-changed", store.daemon);
        await new Promise((r) => setTimeout(r, 30));
        store.daemon.state.pullProgress = null;
        store.daemon.state.phase = "uploading";
        store.daemon.state.uploadProgress = {
          remoteName,
          stage: "uploading",
          completedObjects: 12,
          totalObjects: 24,
          completedBytes: 4_200_000,
          totalBytes: 8_400_000,
          completedEvents: 6,
          totalEvents: 12,
          waveIndex: 1,
          totalWaves: 2,
          detail: null,
        };
        emitTauriEvent("daemon:state-changed", store.daemon);
        await new Promise((r) => setTimeout(r, 30));
        const nowIso = new Date().toISOString();
        store.daemon.state.phase = "idle";
        store.daemon.state.uploadProgress = null;
        store.daemon.state.activeRemote = null;
        store.daemon.state.lastPullAt = nowIso;
        store.daemon.state.lastUploadAt = nowIso;
        store.daemon.state.totalSyncs += 1;
        emitTauriEvent("daemon:state-changed", store.daemon);
        return { mode: "daemon", triggered: true, completed: true, alreadyInProgress: false, pid: store.daemon.pid, summary: structuredClone(store.daemon.state.lastSync), state: structuredClone(store.daemon.state) };
      }
      case "get_daemon_logs": {
        const tail = typeof args.tailLines === "number" ? args.tailLines : 120;
        return { logPath: store.daemon.logPath, lines: store.daemonLogs.slice(-tail) };
      }
      case "get_autostart_status":
        return structuredClone(store.autostart);
      case "set_app_autostart":
        store.autostart.appAutostartEnabled = Boolean(args.enabled);
        return { enabled: store.autostart.appAutostartEnabled };
      case "list_sessions":
        return {
          projects: structuredClone(projects),
          sessions: structuredClone(sessions),
          liveSessions: args.includeLive === false ? [] : structuredClone(liveSessions),
          untrackedLiveSessions: [],
        };
      case "get_session_detail": {
        const sid = typeof args.sessionId === "string" && args.sessionId.trim() ? args.sessionId.trim() : null;
        const key = String(args.projectFingerprint ?? "") + "/" + String(args.sessionSlug ?? "");
        const summary = (sid && sessionById.get(sid)) || sessionBySlugKey.get(key) || sessions[0];
        return buildSessionDetail(summary, args.headId || null);
      }
      case "get_dlp_audit": {
        const sid = typeof args.sessionId === "string" ? args.sessionId : null;
        if (sid) return structuredClone(dlpAuditBySessionId.get(sid) || []);
        return [];
      }
      case "hydrate_head":
        return { sessionId: String(args.sessionId ?? ""), headId: String(args.headId ?? ""), chunksDownloaded: 12, bytesDownloaded: 1_480_000, hydrated: true };
      case "synthesize_heads":
        return { sessionId: String(args.sessionId ?? ""), newHeadId: "head-synth-" + Date.now().toString(16), turnHash: "turn-synth-01", snapshotHash: "snap-synth-01" };
      case "search_sessions": {
        const q = String(args.query ?? "").trim().toLowerCase();
        const limit = typeof args.limit === "number" ? args.limit : 40;
        const harnessFilter = args.harness || null;
        const sessionHits = [];
        const turnHits = [];
        if (q) {
          for (const s of sessions) {
            if (harnessFilter && s.meta.sourceHarness !== harnessFilter) continue;
            const hay = (s.meta.title + " " + s.meta.slug + " " + s.projectName + " " + (s.originDeviceId || "")).toLowerCase();
            if (hay.includes(q)) {
              sessionHits.push({
                sessionId: s.sessionId || s.meta.id,
                projectFingerprint: s.projectFingerprint,
                title: s.meta.title,
                displaySlug: s.meta.slug,
                snippet: "…FTS5 命中 [" + String(args.query).trim() + "] — " + s.meta.title.slice(0, 48) + "…",
              });
              turnHits.push({
                turnHash: "turn-hit-" + (s.sessionId || s.meta.id),
                sessionId: s.sessionId || s.meta.id,
                role: "assistant",
                snippet: "匹配轮次内容: " + String(args.query).trim() + " 已通过校验",
                createdAt: s.meta.updatedAt,
              });
              if (sessionHits.length >= limit) break;
            }
          }
        }
        return { query: String(args.query ?? ""), durationMs: 2, sessionHits, turnHits };
      }
      case "snapshot_now":
        return { committed: true, sha: commits[0].sha, shortSha: commits[0].shortSha, branch: "main", message: "Manual snapshot", filesCommitted: 2, ingestion: { created: 0, updated: 1, unchanged: 849, totalTurnsAdded: 2, totalArtifactsWritten: 0, artifactsSkipped: 0 } };
      case "checkout_session":
        return { kind: "session_restored", restore: { harness: String(args.to || "antigravity"), mode: String(args.mode || "native"), launchCommand: "huma resume " + String(args.sessionSlug || ""), restoredFiles: ["native.pb"] } };
      case "git_list_refs":
        return structuredClone(gitRefs);
      case "git_log": {
        const skip = typeof args.skip === "number" ? args.skip : 0;
        const limit = typeof args.limit === "number" ? args.limit : 160;
        return { entries: structuredClone(commits.slice(skip, skip + limit)), hasMore: skip + limit < commits.length };
      }
      case "git_commit_detail":
        return buildCommitDetail(String(args.sha ?? ""));
      case "git_diff":
        return { refA: String(args.refA ?? "HEAD~1"), refB: String(args.refB ?? "HEAD"), mergeBase: null, hasChanges: false, totalFilesChanged: 0, projects: [], otherFiles: [], rawDiff: "" };
      case "git_switch_branch":
        return { name: String(args.name ?? "main"), commitSha: commits[0].sha, isCurrent: true };
      case "git_create_branch":
        return { name: String(args.name ?? "feature"), commitSha: commits[0].sha, isCurrent: Boolean(args.checkout) };
      case "git_delete_branch":
        return { deleted: String(args.name ?? "") };
      case "git_create_checkpoint":
        return { name: String(args.name ?? "cp-e2e"), tagName: "checkpoint/" + String(args.name ?? "cp-e2e"), commitSha: commits[0].sha };
      case "git_merge":
        return { status: "merged", merged: true, mergeCommit: commits[0].sha };
      case "git_pull":
        return { remote: args.remoteName || "origin", branch: "main", updated: false, pulled: true, pulledSessions: 0, pulledTurns: 0 };
      case "git_push":
        return { remote: args.remoteName || "origin", branch: "main", pushed: true, pushedSessions: 0 };
      case "git_sync":
        return { remote: args.remoteName || "origin", branch: "main", pulled: true, pushed: true, pulledSessions: 0, pushedSessions: 0 };
      case "list_remotes":
        return { defaultRemote: store.config.defaultRemote, remotes: structuredClone(store.remotes) };
      case "upsert_remote": {
        const existingIdx = store.remotes.findIndex((r) => r.name === args.name);
        const updated = {
          name: String(args.name || "remote"),
          url: String(args.url || ""),
          kind: args.provider === "gdrive" ? "gdrive" : args.provider === "local-folder" ? "local" : "s3",
          providerHint: args.provider || "r2",
          endpoint: args.endpoint,
          region: args.region,
          accountId: args.accountId,
          hydrationMode: args.hydrationMode || "on-demand",
          encTier: args.encTier || "e2ee-passphrase",
          quota: args.quota,
          hasStoredCredentials: true,
          hasEncryptionPassphrase: !args.clearEncryption,
          isDefault: Boolean(args.setAsDefault),
          updatedAt: new Date().toISOString(),
        };
        if (updated.isDefault) {
          for (const r of store.remotes) r.isDefault = false;
          store.config.defaultRemote = updated.name;
        }
        if (existingIdx >= 0) store.remotes[existingIdx] = updated;
        else store.remotes.push(updated);
        return structuredClone(updated);
      }
      case "remove_remote": {
        const idx = store.remotes.findIndex((r) => r.name === args.name);
        if (idx >= 0) store.remotes.splice(idx, 1);
        return { removed: String(args.name ?? ""), nextDefault: store.remotes[0]?.name ?? null };
      }
      case "set_default_remote":
        for (const r of store.remotes) r.isDefault = r.name === args.name;
        store.config.defaultRemote = String(args.name ?? "");
        return { defaultRemote: store.config.defaultRemote };
      case "verify_remote": {
        const target = store.remotes.find((r) => r.name === args.name) || store.remotes[0];
        return { remote: target?.name || "origin", kind: target?.kind || "s3", url: target?.url || "", ok: true, message: "OK (18ms)" };
      }
      case "clear_remote_credentials":
        return { remote: String(args.name ?? ""), removedCredentials: true, removedPassphrase: false };
      case "mount_cloudflare_oauth":
        return { bucket: String(args.bucket || "huma-storage"), bucketCreated: false, authenticatedViaBrowser: true, remote: structuredClone(store.remotes[0]) };
      case "mount_google_drive_oauth":
        return { remote: structuredClone(store.remotes[1]), folder: "HumaSync", accountEmail: "dev@example.com", authenticatedViaBrowser: true, message: "Google Drive 已挂载" };
      case "cancel_google_drive_oauth":
        return true;
      case "get_remote_quota": {
        const name = args.remoteName || store.config.defaultRemote || "origin";
        const rep = store.remoteQuotas[name] || store.remoteQuotas.origin;
        return structuredClone(rep);
      }
      case "set_remote_quota":
        return structuredClone(args.policy || {});
      case "rotate_remote":
        return { remoteName: args.remoteName || "origin", dryRun: Boolean(args.dryRun), beforeBytes: 1_420_000_000, afterBytes: 1_362_000_000, freedBytes: 58_000_000, bundlesRemoved: 1, bundlesFreedBytes: 40_000_000, orphanBlobsRemoved: 3, orphanBlobsFreedBytes: 18_000_000, evictedBlobsRemoved: 0, evictedBlobsFreedBytes: 0, skippedUnfetchedRefs: [], quotaAfter: structuredClone(store.remoteQuotas.origin) };
      case "compact_remote":
        return { dryRun: Boolean(args.dryRun), epochId: "ep-e2e-01", walSegmentsCompacted: 4, eventsCompacted: 28, bytesWritten: 180_000 };
      case "gc_remote":
        return { dryRun: Boolean(args.dryRun), walsDeleted: 2, chunksDeleted: 3, bytesReclaimed: 18_000_000, skippedWithinGrace: 4 };
      case "check_tool_availability":
        return structuredClone(store.tools);
      case "get_v1_migration_status":
        return structuredClone(store.migrationStatus);
      case "run_v1_migration":
        return { projectsMigrated: 0, sessionsMigrated: 0, headsMigrated: 0, turnsMigrated: 0, artifactsMigrated: 0, missingBlobsCount: 0, v1Untouched: true, migratedAt: new Date().toISOString() };
      case "export_git_layout":
        return { outDir: String(args.outDir || "/tmp/huma-export"), projectsExported: 4, sessionsExported: 850, headsExported: 920, turnsExported: 12400, artifactsExported: 420, skippedUnhydrated: 0 };
      case "compact_local_storage":
        return { dryRun: Boolean(args.dryRun), snapshotsRemoved: 0, identicalSnapshotsRemoved: 0, outboxEventsPruned: 0, orphanPacksRemoved: 0, orphanChunksRemoved: 0, bytesReclaimed: 0 };
      case "update_get_state":
      case "update_check":
      case "update_download":
      case "update_cancel":
      case "update_snooze":
      case "update_skip_version":
        return structuredClone(store.updateState);
      case "update_install_and_restart":
        return { launched: true };
      case "pick_directory":
        return { path: "/Users/dev/HumaVault" };
      case "open_external_url":
      case "reveal_in_file_manager":
        return { ok: true };
      case "get_permissions_status":
        return structuredClone(store.permissions);
      case "open_system_permission_settings":
        return { opened: true, pane: String(args.pane ?? "privacySecurity") };
      case "complete_onboarding":
        store.bootstrap.onboardingCompleted = true;
        return { onboardingCompleted: true, initialized: true, daemonStarted: true, autostartEnabled: true };
      case "reset_onboarding":
        store.bootstrap.onboardingCompleted = false;
        return { onboardingCompleted: false };
      case "preview_uninstall":
        return { items: [], appBundlePath: "/Applications/Huma.app", humaHome: "/Users/dev/.huma", dataSizeBytes: 0 };
      case "execute_uninstall":
        return { started: true, removedImmediately: [], scheduledForExit: [] };
      case "open_main_window":
        if (args.view || args.openUpdateModal) {
          emitTauriEvent("huma:navigate", args);
          emitTauriEvent("nav:navigate", args);
        }
        return null;
      case "hide_popover":
      case "quit_app":
      case "set_popover_appearance":
        return null;
      case "set_popover_pinned":
        store.popoverPinned = Boolean(args.pinned);
        return { pinned: store.popoverPinned };
      case "get_activity_heatmap":
        return buildHeatmap(args.harness ?? null, args.days ?? 182);
      case "tailscale_status": {
        if (!store.tailscale) {
          store.tailscale = {
            sidecarAvailable: true,
            sidecarPath: "/Applications/Huma.app/Contents/MacOS/huma-tsnet",
            backendState: "Stopped",
            authUrl: null,
            lastError: null,
            settings: {
              enabled: false,
              autoConnect: true,
              autoSync: true,
              allowPeerInbound: true,
              tunnelPrivateRemotes: true,
              hostname: "huma-macbook-e2e",
              controlUrl: "",
              meshPort: 24862,
            },
            hasSavedAuthKey: false,
            health: [],
            selfNode: null,
            peers: [],
            lastSyncAt: null,
            syncingPeerId: null,
          };
        }
        return structuredClone(store.tailscale);
      }
      case "tailscale_connect": {
        const req = args.request || {};
        const cur = await handleInvoke("tailscale_status", {});
        const hostname = (req.hostname || cur.settings.hostname || "huma-macbook-e2e").trim();
        const controlUrl = (req.controlUrl || cur.settings.controlUrl || "").trim();
        store.tailscale = {
          ...cur,
          backendState: "Running",
          authUrl: null,
          lastError: null,
          settings: {
            ...cur.settings,
            enabled: true,
            hostname,
            controlUrl,
            allowPeerInbound: req.allowPeerInbound ?? cur.settings.allowPeerInbound,
            tunnelPrivateRemotes: req.tunnelPrivateRemotes ?? cur.settings.tunnelPrivateRemotes,
          },
          hasSavedAuthKey: Boolean(req.authKey && req.authKey.trim()) || cur.hasSavedAuthKey,
          selfNode: {
            id: "n-self-e2e",
            hostname,
            dnsName: hostname + ".tail9f2c.ts.net",
            tailscaleIps: ["100.64.0.10"],
            online: true,
            tailnetName: controlUrl ? "headscale.local" : "jonty.github",
            loginName: "jonty@github",
            displayName: "Jonty",
            userId: 1001,
          },
          peers: [
            {
              id: "n-peer-macstudio",
              hostname: "huma-mac-studio",
              dnsName: "huma-mac-studio.tail9f2c.ts.net",
              tailscaleIps: ["100.64.0.18"],
              online: true,
              sameUser: true,
              os: "macOS",
              curAddr: "192.168.1.42:41641",
              relay: "hkg",
              connectionKind: "direct",
              lastSeen: new Date().toISOString(),
              isHumaPeer: true,
              humaDeviceId: "yskj0849-9927",
              humaDeviceName: "Mac Studio (Home)",
              humaVersion: "2.4.2",
              humaSessionCount: 164,
              humaHeadCount: 218,
              humaLatestHlc: "0000000000000000000000",
              latencyMs: 9,
              probeError: null,
              lastSyncedAt: null,
              syncing: false,
            },
            {
              id: "n-peer-nas",
              hostname: "home-nas",
              dnsName: "home-nas.tail9f2c.ts.net",
              tailscaleIps: ["100.64.0.50"],
              online: true,
              sameUser: true,
              os: "linux",
              curAddr: "192.168.1.50:41641",
              relay: "hkg",
              connectionKind: "direct",
              lastSeen: new Date().toISOString(),
              isHumaPeer: false,
              lastSyncedAt: null,
              syncing: false,
            },
          ],
        };
        emitTauriEvent("tailscale:state-changed", structuredClone(store.tailscale));
        return structuredClone(store.tailscale);
      }
      case "tailscale_disconnect": {
        const cur = await handleInvoke("tailscale_status", {});
        store.tailscale = {
          ...cur,
          backendState: "Stopped",
          authUrl: null,
          settings: { ...cur.settings, enabled: false },
          selfNode: null,
          peers: [],
          syncingPeerId: null,
        };
        emitTauriEvent("tailscale:state-changed", structuredClone(store.tailscale));
        return structuredClone(store.tailscale);
      }
      case "tailscale_logout": {
        const cur = await handleInvoke("tailscale_status", {});
        store.tailscale = {
          ...cur,
          backendState: "Stopped",
          authUrl: null,
          lastError: null,
          hasSavedAuthKey: false,
          settings: { ...cur.settings, enabled: false },
          selfNode: null,
          peers: [],
          lastSyncAt: null,
          syncingPeerId: null,
        };
        emitTauriEvent("tailscale:state-changed", structuredClone(store.tailscale));
        return structuredClone(store.tailscale);
      }
      case "tailscale_update_settings": {
        const patch = args.patch || {};
        const cur = await handleInvoke("tailscale_status", {});
        store.tailscale = {
          ...cur,
          settings: { ...cur.settings, ...patch },
        };
        emitTauriEvent("tailscale:state-changed", structuredClone(store.tailscale));
        return structuredClone(store.tailscale);
      }
      case "tailscale_refresh_peers": {
        const cur = await handleInvoke("tailscale_status", {});
        emitTauriEvent("tailscale:state-changed", structuredClone(cur));
        return structuredClone(cur);
      }
      case "tailscale_sync_peer": {
        const peerId = args.peerId || null;
        const cur = await handleInvoke("tailscale_status", {});
        const nowIso = new Date().toISOString();
        const targets = (cur.peers || []).filter((p) =>
          peerId ? p.id === peerId : p.sameUser && p.online && p.isHumaPeer,
        );
        store.tailscale = {
          ...cur,
          lastSyncAt: nowIso,
          peers: (cur.peers || []).map((p) =>
            targets.some((t) => t.id === p.id) ? { ...p, lastSyncedAt: nowIso } : p,
          ),
        };
        emitTauriEvent("tailscale:state-changed", structuredClone(store.tailscale));
        return {
          syncedPeers: targets.length,
          totalPulledEvents: targets.length * 4,
          totalPulledSessions: targets.length * 2,
          totalPulledTurns: targets.length * 6,
          totalDownloadedBytes: targets.length * 14200,
          reports: targets.map((p) => ({
            peerId: p.id,
            peerName: p.humaDeviceName || p.hostname,
            peerDeviceId: p.humaDeviceId || p.id,
            pulledEvents: 4,
            pulledSessions: 2,
            pulledTurns: 6,
            downloadedPacks: 2,
            downloadedChunks: 1,
            downloadedBytes: 14200,
            nudgedPeer: true,
            serverLatestHlc: p.humaLatestHlc || null,
          })),
          errors: [],
        };
      }
      default:
        console.error("[E2E mock] Unhandled Tauri IPC command:", cmd, args);
        throw { code: "UNMOCKED_COMMAND", message: "Unhandled E2E mock command: " + cmd };
    }
  }

  window.__TAURI_INTERNALS__ = {
    invoke: handleInvoke,
    transformCallback,
    unregisterCallback,
    convertFileSrc: (filePath, protocol = "asset") => protocol + "://localhost/" + encodeURIComponent(filePath),
    metadata: {
      currentWindow: { label: IS_POPOVER ? "popover" : "main" },
      currentWebview: { label: IS_POPOVER ? "popover" : "main" },
    },
  };

  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener,
  };

  window.__HUMA_E2E__ = {
    ipcCalls,
    duplicateGroups,
    sessionCount: sessions.length,
    remoteDevices: REMOTE_DEVICES,
    emitEvent: emitTauriEvent,
    setUpdateState: (next) => {
      store.updateState = structuredClone(next);
      emitTauriEvent("update:state-changed", store.updateState);
    },
    setPendingAntigravityRestart: (pending) => {
      const agy = store.harnesses.find((h) => h.harness === "antigravity");
      if (agy) agy.pendingAntigravityRestart = Boolean(pending);
      emitTauriEvent("auto-mirror:reconciled", { pendingAntigravityRestart: Boolean(pending) });
    },
    getHarnessState: (slug) => store.harnesses.find((h) => h.harness === slug) || null,
    getLastSessionsUpdatedAt: () => lastSessionsUpdatedAt,
  };
})();`;
}
