import { useEffect, useMemo, useState } from "react";
import {
  IconAlert,
  IconArrowUpRight,
  IconCamera,
  IconCheck,
  IconCopy,
  IconSearch,
} from "../components/Icons.tsx";
import {
  formatBytes,
  formatRelativeTime,
  formatShortClock,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import type {
  CheckoutResult,
  DetectedHarnessInfo,
  HarnessType,
  ListSessionsResult,
  LiveSyncState,
  Locale,
  SessionDetail,
} from "../lib/types.ts";

export interface UnifiedSessionRow {
  key: string;
  projectFingerprint: string;
  projectName: string;
  slug: string;
  title: string;
  harness: HarnessType;
  state: LiveSyncState;
  turnsCount: number;
  mergesCount: number;
  updatedAt: string;
  conversationId: string | null;
  isUntrackedLive: boolean;
}

interface SessionsViewProps {
  sessionsData: ListSessionsResult | null;
  harnesses: DetectedHarnessInfo[];
  selectedAgent: HarnessType | "all";
  selectedSessionKey: string | null;
  locale: Locale;
  tr: TranslationBundle;
  onSelectAgent: (agent: HarnessType | "all") => void;
  onSelectSessionKey: (key: string | null) => void;
  onJumpToCommit: (shaOrShort: string) => void;
  onSnapshotSession: (row: UnifiedSessionRow) => Promise<void>;
  onCopyText: (text: string) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
  refreshToken: number;
}

const CROSS_IMPORT_TARGETS: HarnessType[] = [
  "antigravity",
  "claude-code",
  "codex",
  "pi",
  "agy-cli",
  "kimi",
];

type DetailTab = "merges" | "overview" | "restore";
type RestoreMode = "native" | "handoff" | "cross";

export function buildUnifiedSessions(data: ListSessionsResult | null): UnifiedSessionRow[] {
  if (!data) return [];
  const liveBySlug = new Map<string, LiveSyncState>();
  const liveByConvId = new Map<string, LiveSyncState>();

  for (const live of data.liveSessions) {
    if (live.trackedSlug) {
      liveBySlug.set(`${live.projectFingerprint}/${live.trackedSlug}`, live.syncState);
    }
    if (live.summary.conversationId) {
      liveByConvId.set(
        `${live.summary.harness}:${live.summary.conversationId}`,
        live.syncState,
      );
    }
  }

  const rows: UnifiedSessionRow[] = data.sessions.map((s) => {
    const key = `${s.projectFingerprint}/${s.meta.slug}`;
    const convKey = s.meta.sourceConversationId
      ? `${s.meta.sourceHarness}:${s.meta.sourceConversationId}`
      : "";
    const liveState =
      liveBySlug.get(key) ?? (convKey ? liveByConvId.get(convKey) : undefined) ?? "synced";
    return {
      key,
      projectFingerprint: s.projectFingerprint,
      projectName: s.projectName || s.projectFingerprint,
      slug: s.meta.slug,
      title: s.meta.title || s.meta.slug,
      harness: s.meta.sourceHarness,
      state: liveState,
      turnsCount: s.turnCount,
      mergesCount: s.mergeCount,
      updatedAt: s.lastTurnAt || s.meta.updatedAt,
      conversationId: s.meta.sourceConversationId,
      isUntrackedLive: false,
    };
  });

  for (const untracked of data.untrackedLiveSessions) {
    const slug = `${untracked.summary.harness}-${untracked.summary.conversationId.slice(0, 8)}`;
    rows.push({
      key: `live:${untracked.projectFingerprint}/${untracked.summary.conversationId}`,
      projectFingerprint: untracked.projectFingerprint,
      projectName: untracked.projectName || untracked.projectFingerprint,
      slug,
      title: untracked.summary.title || slug,
      harness: untracked.summary.harness,
      state: "untracked",
      turnsCount: untracked.summary.stepCount ?? 0,
      mergesCount: 0,
      updatedAt: untracked.summary.updatedAt,
      conversationId: untracked.summary.conversationId,
      isUntrackedLive: true,
    });
  }

  rows.sort((a, b) => Date.parse(b.updatedAt || "0") - Date.parse(a.updatedAt || "0"));
  return rows;
}

export function SessionsView({
  sessionsData,
  harnesses,
  selectedAgent,
  selectedSessionKey,
  locale,
  tr,
  onSelectAgent,
  onSelectSessionKey,
  onJumpToCommit,
  onSnapshotSession,
  onCopyText,
  onNotify,
  refreshToken,
}: SessionsViewProps) {
  const [search, setSearch] = useState("");
  const [stateFilter, setStateFilter] = useState<"all" | LiveSyncState>("all");
  const [detailTab, setDetailTab] = useState<DetailTab>("merges");
  const [restoreMode, setRestoreMode] = useState<RestoreMode>("native");
  const [crossTarget, setCrossTarget] = useState<HarnessType>("claude-code");
  const [detail, setDetail] = useState<SessionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [snapshotting, setSnapshotting] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const [restoreResult, setRestoreResult] = useState<CheckoutResult | null>(null);

  const allRows = useMemo(() => buildUnifiedSessions(sessionsData), [sessionsData]);

  const countsByAgent = useMemo(() => {
    const map: Record<string, number> = {};
    for (const row of allRows) {
      map[row.harness] = (map[row.harness] ?? 0) + 1;
    }
    return map;
  }, [allRows]);

  const visibleHarnesses = useMemo(() => {
    const detectedIds = new Set(harnesses.filter((h) => h.detected).map((h) => h.harness));
    for (const row of allRows) detectedIds.add(row.harness);
    const ordered = harnesses.filter((h) => detectedIds.has(h.harness));
    const known = new Set(ordered.map((h) => h.harness));
    for (const id of detectedIds) {
      if (!known.has(id)) {
        const meta = getHarnessMeta(id);
        ordered.push({
          harness: id,
          displayName: meta.displayName,
          detected: true,
          enabled: true,
          dataDir: null,
        });
      }
    }
    return ordered;
  }, [harnesses, allRows]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return allRows.filter((row) => {
      if (selectedAgent !== "all" && row.harness !== selectedAgent) return false;
      if (stateFilter !== "all" && row.state !== stateFilter) return false;
      if (
        q &&
        !(
          row.title.toLowerCase().includes(q) ||
          row.projectName.toLowerCase().includes(q) ||
          row.slug.toLowerCase().includes(q)
        )
      ) {
        return false;
      }
      return true;
    });
  }, [allRows, selectedAgent, stateFilter, search]);

  const currentRow = useMemo(() => {
    if (filtered.length === 0) return null;
    if (selectedSessionKey) {
      const exact = filtered.find(
        (r) => r.key === selectedSessionKey || r.slug === selectedSessionKey,
      );
      if (exact) return exact;
    }
    return filtered[0];
  }, [filtered, selectedSessionKey]);

  useEffect(() => {
    if (currentRow && currentRow.key !== selectedSessionKey) {
      onSelectSessionKey(currentRow.key);
    }
  }, [currentRow, selectedSessionKey, onSelectSessionKey]);

  useEffect(() => {
    setRestoreResult(null);
    if (!currentRow || currentRow.isUntrackedLive) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLoadingDetail(true);
    humaApi
      .getSessionDetail({
        projectFingerprint: currentRow.projectFingerprint,
        sessionSlug: currentRow.slug,
      })
      .then((res) => {
        if (!cancelled) setDetail(res);
      })
      .catch((err) => {
        if (!cancelled) {
          setDetail(null);
          onNotify(formatIpcError(err), "error");
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingDetail(false);
      });
    return () => {
      cancelled = true;
    };
  }, [currentRow?.key, refreshToken]);

  const timelineEntries = useMemo(() => {
    if (!detail) return [];
    const seen = new Set<string>();
    const items: Array<{
      id: string;
      shortSha: string;
      sha: string;
      isMerge: boolean;
      branch: string;
      time: string;
      device: string;
      subject: string;
      turnsDelta?: string;
      strategy: string;
    }> = [];

    for (const c of detail.commits ?? []) {
      const key = c.shortSha || c.sha;
      seen.add(key);
      items.push({
        id: `c-${c.sha}`,
        shortSha: c.shortSha || c.sha.slice(0, 7),
        sha: c.sha,
        isMerge: Boolean(c.isMerge || c.parents.length > 1),
        branch: c.fromBranch || "main",
        time: c.authoredAt,
        device: c.device || c.authorName,
        subject: c.subject,
        turnsDelta: c.turnsDelta,
        strategy: c.strategy || (c.isMerge ? tr.sessions.conflictResolved : tr.sessions.snapshotBadge),
      });
    }

    for (const m of detail.merges ?? []) {
      const shaRef = m.oursCommit || m.theirsCommit || m.id;
      const short = shaRef.slice(0, 7);
      if (seen.has(short) || items.some((it) => it.isMerge && it.branch === m.theirsBranch && it.time === m.mergedAt)) {
        continue;
      }
      items.push({
        id: `m-${m.id}`,
        shortSha: short,
        sha: shaRef,
        isMerge: true,
        branch: m.theirsBranch,
        time: m.mergedAt,
        device: m.oursBranch,
        subject: `Auto-merge ${m.theirsBranch} → ${m.oursBranch}`,
        strategy: m.summary || tr.sessions.conflictResolved,
      });
    }

    items.sort((a, b) => Date.parse(b.time || "0") - Date.parse(a.time || "0"));
    return items;
  }, [detail, tr]);

  const renderStatePill = (st: LiveSyncState) => {
    if (st === "synced") return <span className="pill pill-green">{tr.sessions.stateSynced}</span>;
    if (st === "modified") return <span className="pill pill-amber">{tr.sessions.stateModified}</span>;
    return <span className="pill">{tr.sessions.stateUntracked}</span>;
  };

  const buildCheckoutCommand = (row: UnifiedSessionRow): string => {
    if (restoreMode === "handoff") {
      return `huma checkout ${row.slug} --mode handoff`;
    }
    if (restoreMode === "cross") {
      return `huma checkout ${row.slug} --to ${crossTarget}`;
    }
    return row.harness === "antigravity"
      ? `huma checkout ${row.slug} --mode native`
      : `huma checkout ${row.slug}`;
  };

  const handleRestore = async (row: UnifiedSessionRow) => {
    setRestoring(true);
    try {
      const res = await humaApi.checkoutSession({
        target: row.slug,
        projectFingerprint: row.projectFingerprint,
        sessionSlug: row.slug,
        mode: restoreMode === "handoff" ? "handoff" : restoreMode === "native" ? "native" : "auto",
        to: restoreMode === "cross" ? crossTarget : restoreMode === "handoff" ? "handoff" : undefined,
      });
      setRestoreResult(res);
      onNotify(`${tr.sessions.restoreSuccess}: ${row.slug}`, "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setRestoring(false);
    }
  };

  const handleSnapshot = async (row: UnifiedSessionRow) => {
    setSnapshotting(true);
    try {
      await onSnapshotSession(row);
    } finally {
      setSnapshotting(false);
    }
  };

  return (
    <div className="sessions-layout">
      {/* Top Horizontal Agent Filter Pills + Search + Sync-State Filter */}
      <div className="sessions-toolbar">
        <div className="agent-filter-row chrome">
          <button
            type="button"
            className={`agent-pill ${selectedAgent === "all" ? "active" : ""}`}
            onClick={() => onSelectAgent("all")}
          >
            <span>{tr.sessions.allAgents}</span>
            <span className="tabular" style={{ opacity: 0.78 }}>
              {allRows.length}
            </span>
          </button>

          {visibleHarnesses.map((agent) => {
            const vis = getHarnessMeta(agent.harness);
            const active = selectedAgent === agent.harness;
            const cnt = countsByAgent[agent.harness] ?? 0;
            return (
              <button
                key={agent.harness}
                type="button"
                className={`agent-pill ${active ? "active" : ""}`}
                onClick={() => onSelectAgent(agent.harness)}
              >
                <span
                  className="status-dot"
                  style={{
                    width: 6,
                    height: 6,
                    background: active ? "currentColor" : vis.color,
                  }}
                />
                <span>{agent.displayName || vis.displayName}</span>
                <span className="tabular" style={{ opacity: 0.78 }}>
                  {cnt}
                </span>
              </button>
            );
          })}
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 8, flexShrink: 0 }}>
          <div className="search-wrap" style={{ width: 220 }}>
            <IconSearch size={13} />
            <input
              type="text"
              className="input input-sm"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder={tr.sessions.searchPlaceholder}
            />
          </div>
          <select
            className="select select-sm"
            value={stateFilter}
            onChange={(e) => setStateFilter(e.target.value as "all" | LiveSyncState)}
          >
            <option value="all">{tr.sessions.stateAll}</option>
            <option value="synced">{tr.sessions.stateSynced}</option>
            <option value="modified">{tr.sessions.stateModified}</option>
            <option value="untracked">{tr.sessions.stateUntracked}</option>
          </select>
        </div>
      </div>

      {/* Master-Detail Split */}
      <div className="sessions-split">
        <div className="sessions-list-pane">
          {filtered.length === 0 ? (
            <div className="empty-state">
              <div className="empty-state-title">{tr.sessions.emptyTitle}</div>
              <div className="empty-state-desc">{tr.sessions.emptyDesc}</div>
            </div>
          ) : (
            filtered.map((row) => {
              const vis = getHarnessMeta(row.harness);
              const selected = currentRow?.key === row.key;
              return (
                <button
                  key={row.key}
                  type="button"
                  className={`session-row ${selected ? "selected" : ""}`}
                  onClick={() => onSelectSessionKey(row.key)}
                >
                  <div
                    style={{
                      display: "flex",
                      alignItems: "flex-start",
                      justifyContent: "space-between",
                      gap: 8,
                    }}
                  >
                    <div
                      className="truncate"
                      style={{ fontSize: 13, fontWeight: 560, color: "var(--fg)" }}
                    >
                      {row.title}
                    </div>
                    <span
                      className="tabular"
                      style={{ fontSize: 11.5, color: "var(--muted)", flexShrink: 0 }}
                    >
                      {formatRelativeTime(row.updatedAt, locale)}
                    </span>
                  </div>

                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      gap: 6,
                      fontSize: 11.5,
                    }}
                  >
                    <span className="tag-chip">
                      <span
                        className="status-dot"
                        style={{ width: 6, height: 6, background: vis.color }}
                      />
                      <span>{vis.displayName}</span>
                    </span>
                    <span className="mono" style={{ color: "var(--muted)" }}>
                      {row.projectName}
                    </span>
                    <span className="tabular" style={{ color: "var(--muted)" }}>
                      · {row.turnsCount} {tr.sessions.turnsUnit}
                    </span>
                    {row.mergesCount > 0 && (
                      <span
                        className="tabular"
                        style={{ color: "var(--accent)", fontWeight: 540 }}
                      >
                        · {row.mergesCount} {tr.sessions.mergesUnit}
                      </span>
                    )}
                  </div>

                  <div
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 8,
                    }}
                  >
                    <span
                      className="mono truncate"
                      style={{ fontSize: 11.5, color: "var(--muted)" }}
                    >
                      {row.slug}
                    </span>
                    {renderStatePill(row.state)}
                  </div>
                </button>
              );
            })
          )}
        </div>

        {/* Detail Pane */}
        <div className="session-detail-pane">
          {!currentRow ? (
            <div className="empty-state">
              <div className="empty-state-title">{tr.sessions.emptyTitle}</div>
            </div>
          ) : (
            <>
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "flex-start",
                  justifyContent: "space-between",
                  gap: 10,
                }}
              >
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      gap: 7,
                      marginBottom: 6,
                    }}
                  >
                    <span className="tag-chip">
                      <span
                        className="status-dot"
                        style={{
                          width: 6,
                          height: 6,
                          background: getHarnessMeta(currentRow.harness).color,
                        }}
                      />
                      <span>{getHarnessMeta(currentRow.harness).displayName}</span>
                    </span>
                    <span
                      className="mono selectable"
                      style={{ fontSize: 11.5, color: "var(--muted)" }}
                    >
                      {currentRow.projectName} / {currentRow.slug}
                    </span>
                    {renderStatePill(currentRow.state)}
                  </div>
                  <h2
                    style={{
                      margin: 0,
                      fontSize: 15,
                      fontWeight: 620,
                      letterSpacing: "-0.015em",
                    }}
                  >
                    {currentRow.title}
                  </h2>
                </div>

                <button
                  type="button"
                  className="btn btn-sm chrome"
                  onClick={() => handleSnapshot(currentRow)}
                  disabled={snapshotting}
                >
                  <IconCamera size={13} />
                  <span>
                    {snapshotting ? tr.sessions.snapshotting : tr.sessions.snapshotSingle}
                  </span>
                </button>
              </div>

              {/* 3-Tab Segmented Switcher */}
              <div className="segmented chrome" style={{ alignSelf: "flex-start" }}>
                <button
                  type="button"
                  className={`seg-btn ${detailTab === "merges" ? "active" : ""}`}
                  onClick={() => setDetailTab("merges")}
                >
                  {tr.sessions.tabMerges}{" "}
                  <span className="tabular" style={{ opacity: 0.72 }}>
                    ({timelineEntries.length})
                  </span>
                </button>
                <button
                  type="button"
                  className={`seg-btn ${detailTab === "overview" ? "active" : ""}`}
                  onClick={() => setDetailTab("overview")}
                >
                  {tr.sessions.tabOverview}
                </button>
                <button
                  type="button"
                  className={`seg-btn ${detailTab === "restore" ? "active" : ""}`}
                  onClick={() => setDetailTab("restore")}
                >
                  {tr.sessions.tabRestore}
                </button>
              </div>

              {loadingDetail ? (
                <div style={{ fontSize: 12.5, color: "var(--muted)", padding: "12px 0" }}>
                  {tr.sessions.loadingDetail}
                </div>
              ) : currentRow.isUntrackedLive ? (
                <div className="list" style={{ background: "var(--bg)" }}>
                  <div className="empty-state">
                    <div className="empty-state-desc">{tr.sessions.untrackedHint}</div>
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      style={{ marginTop: 8 }}
                      onClick={() => handleSnapshot(currentRow)}
                      disabled={snapshotting}
                    >
                      <IconCamera size={13} />
                      <span>{tr.sessions.snapshotSingle}</span>
                    </button>
                  </div>
                </div>
              ) : detailTab === "merges" ? (
                <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                  <div style={{ fontSize: 12, color: "var(--muted)" }}>
                    {tr.sessions.sessionHistoryDesc}
                  </div>

                  {timelineEntries.length === 0 ? (
                    <div className="list" style={{ background: "var(--bg)" }}>
                      <div className="empty-state">
                        <div className="empty-state-desc">{tr.sessions.noHistory}</div>
                        <button
                          type="button"
                          className="btn btn-primary btn-sm"
                          style={{ marginTop: 8 }}
                          onClick={() => handleSnapshot(currentRow)}
                          disabled={snapshotting}
                        >
                          {tr.sessions.snapshotSingle}
                        </button>
                      </div>
                    </div>
                  ) : (
                    <div className="list" style={{ background: "var(--bg)" }}>
                      {timelineEntries.map((item) => (
                        <div
                          key={item.id}
                          className="list-row"
                          style={{
                            flexDirection: "column",
                            alignItems: "stretch",
                            gap: 7,
                            padding: "11px 14px",
                          }}
                        >
                          <div
                            style={{
                              display: "flex",
                              flexWrap: "wrap",
                              alignItems: "center",
                              justifyContent: "space-between",
                              gap: 8,
                            }}
                          >
                            <div
                              style={{
                                display: "flex",
                                flexWrap: "wrap",
                                alignItems: "center",
                                gap: 6,
                              }}
                            >
                              <span className="tag-chip mono selectable tabular">
                                {item.shortSha}
                              </span>
                              {item.isMerge ? (
                                <span className="pill pill-accent">
                                  {tr.sessions.conflictResolved}
                                </span>
                              ) : (
                                <span className="pill">{tr.sessions.snapshotBadge}</span>
                              )}
                              <span
                                className="mono"
                                style={{ fontSize: 11.5, color: "var(--muted)" }}
                              >
                                {item.branch}
                              </span>
                            </div>
                            <span
                              className="tabular"
                              style={{ fontSize: 11.5, color: "var(--muted)" }}
                            >
                              {formatRelativeTime(item.time, locale)} · {item.device}
                            </span>
                          </div>

                          <div style={{ fontSize: 13, fontWeight: 520 }}>{item.subject}</div>

                          <div
                            style={{
                              display: "flex",
                              flexWrap: "wrap",
                              alignItems: "center",
                              justifyContent: "space-between",
                              gap: 8,
                              fontSize: 12,
                              color: "var(--muted)",
                            }}
                          >
                            <div
                              className="tabular"
                              style={{ display: "flex", alignItems: "center", gap: 8 }}
                            >
                              {item.turnsDelta && (
                                <span style={{ color: "var(--green)", fontWeight: 540 }}>
                                  {tr.sessions.turnsAdded} {item.turnsDelta}
                                </span>
                              )}
                              <span>{item.strategy}</span>
                            </div>
                            <button
                              type="button"
                              className="btn-link chrome"
                              onClick={() => onJumpToCommit(item.sha)}
                            >
                              <span>{tr.sessions.openInHistory}</span>
                              <IconArrowUpRight size={12} />
                            </button>
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              ) : detailTab === "overview" ? (
                <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
                  <div>
                    <div className="section-bar">
                      <span className="section-label">{tr.sessions.contextHeading}</span>
                    </div>
                    <div
                      className="list selectable"
                      style={{
                        background: "var(--bg)",
                        padding: "11px 14px",
                        fontSize: 13,
                        lineHeight: 1.55,
                        whiteSpace: "pre-wrap",
                      }}
                    >
                      {detail?.context?.trim() || (
                        <span style={{ color: "var(--muted)" }}>{tr.sessions.noContext}</span>
                      )}
                    </div>
                  </div>

                  <div>
                    <div className="section-bar">
                      <span className="section-label tabular">
                        {tr.sessions.recentTurnsHeading} ({detail?.turns.length ?? 0})
                      </span>
                    </div>
                    {!detail || detail.turns.length === 0 ? (
                      <div style={{ fontSize: 12, color: "var(--muted)" }}>
                        {tr.sessions.noTurns}
                      </div>
                    ) : (
                      <div className="list" style={{ background: "var(--bg)" }}>
                        {detail.turns.slice(-20).map((turn) => (
                          <div
                            key={turn.id}
                            className="list-row"
                            style={{
                              flexDirection: "column",
                              alignItems: "stretch",
                              gap: 4,
                              padding: "10px 14px",
                            }}
                          >
                            <div
                              style={{
                                display: "flex",
                                alignItems: "center",
                                justifyContent: "space-between",
                                fontSize: 11.5,
                              }}
                            >
                              <span
                                style={{
                                  fontWeight: 580,
                                  color:
                                    turn.role === "user"
                                      ? "var(--fg)"
                                      : turn.role === "assistant"
                                        ? "var(--accent)"
                                        : "var(--muted)",
                                }}
                              >
                                {turn.role === "user"
                                  ? "User"
                                  : turn.role === "assistant"
                                    ? getHarnessMeta(currentRow.harness).displayName
                                    : turn.role}
                              </span>
                              <span className="tabular" style={{ color: "var(--muted)" }}>
                                #{turn.sequence} · {formatShortClock(turn.createdAt)}
                              </span>
                            </div>
                            <div
                              className="selectable"
                              style={{
                                fontSize: 13,
                                lineHeight: 1.5,
                                whiteSpace: "pre-wrap",
                                wordBreak: "break-word",
                              }}
                            >
                              {turn.content}
                            </div>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div>
                    <div className="section-bar">
                      <span className="section-label tabular">
                        {tr.sessions.artifactsHeading} ({detail?.artifacts.length ?? 0})
                      </span>
                    </div>
                    {!detail || detail.artifacts.length === 0 ? (
                      <div style={{ fontSize: 12, color: "var(--muted)" }}>
                        {tr.sessions.noArtifacts}
                      </div>
                    ) : (
                      <div className="list" style={{ background: "var(--bg)" }}>
                        {detail.artifacts.map((art) => (
                          <div
                            key={art.relativeName}
                            className="list-row"
                            style={{ minHeight: 38, padding: "7px 14px" }}
                          >
                            <span className="mono selectable truncate" style={{ fontSize: 12 }}>
                              {art.relativeName}
                            </span>
                            <div
                              className="tabular"
                              style={{ display: "inline-flex", alignItems: "center", gap: 8, flexShrink: 0 }}
                            >
                              {art.isBlobPointer && (
                                <span className="tag-chip">{tr.sessions.blobPointer}</span>
                              )}
                              <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                {formatBytes(art.sizeBytes)}
                              </span>
                            </div>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              ) : (
                /* Tab 3: Restore & Handoff */
                <div className="list" style={{ background: "var(--bg)", padding: "14px 16px" }}>
                  <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                    <div style={{ fontSize: 13.5, fontWeight: 580 }}>
                      {tr.sessions.restoreTitle}
                    </div>

                    <div className="form-grid">
                      <label className="field">
                        <span className="field-label">{tr.sessions.targetMode}</span>
                        <select
                          className="select"
                          style={{ background: "var(--card)" }}
                          value={restoreMode}
                          onChange={(e) => setRestoreMode(e.target.value as RestoreMode)}
                        >
                          <option value="native">{tr.sessions.modeNative}</option>
                          <option value="handoff">{tr.sessions.modeHandoff}</option>
                          <option value="cross">{tr.sessions.modeCross}</option>
                        </select>
                      </label>

                      {restoreMode === "cross" && (
                        <label className="field">
                          <span className="field-label">{tr.sessions.targetAgent}</span>
                          <select
                            className="select"
                            style={{ background: "var(--card)" }}
                            value={crossTarget}
                            onChange={(e) => setCrossTarget(e.target.value as HarnessType)}
                          >
                            {CROSS_IMPORT_TARGETS.map((h) => (
                              <option key={h} value={h}>
                                {getHarnessMeta(h).displayName}
                              </option>
                            ))}
                          </select>
                        </label>
                      )}
                    </div>

                    {currentRow.harness === "antigravity" && restoreMode === "native" && (
                      <div className="notice-box notice-amber">
                        <IconAlert size={14} />
                        <span>{tr.sessions.restoreNativeNote}</span>
                      </div>
                    )}

                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <button
                        type="button"
                        className="btn btn-primary chrome"
                        onClick={() => handleRestore(currentRow)}
                        disabled={restoring}
                      >
                        {restoring ? tr.sessions.restoring : tr.sessions.restoreBtn}
                      </button>
                      <button
                        type="button"
                        className="btn chrome"
                        onClick={() => onCopyText(buildCheckoutCommand(currentRow))}
                      >
                        <IconCopy size={13} />
                        <span>{tr.sessions.copyCmd}</span>
                      </button>
                    </div>

                    <div className="code-block-line selectable" style={{ background: "var(--card)" }}>
                      {buildCheckoutCommand(currentRow)}
                    </div>

                    {restoreResult?.restore && (
                      <div className="notice-box notice-green">
                        <IconCheck size={14} />
                        <div style={{ display: "flex", flexDirection: "column", gap: 4, minWidth: 0 }}>
                          <div style={{ fontWeight: 560 }}>{tr.sessions.restoreSuccess}</div>
                          {restoreResult.restore.instructions && (
                            <div>{restoreResult.restore.instructions}</div>
                          )}
                          {restoreResult.restore.launchCommand && (
                            <div
                              style={{
                                display: "flex",
                                alignItems: "center",
                                gap: 8,
                                marginTop: 2,
                              }}
                            >
                              <span className="mono selectable" style={{ fontSize: 11.5 }}>
                                {restoreResult.restore.launchCommand}
                              </span>
                              <button
                                type="button"
                                className="btn-link"
                                onClick={() =>
                                  onCopyText(restoreResult.restore!.launchCommand!)
                                }
                              >
                                {tr.sessions.copyCmd}
                              </button>
                            </div>
                          )}
                        </div>
                      </div>
                    )}
                  </div>
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
