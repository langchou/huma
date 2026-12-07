import { useState, type KeyboardEvent } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconLayers,
  IconPause,
  IconPlay,
  IconSync,
} from "../components/Icons.tsx";
import {
  shortenHomePath,
  splitCatalogAgents,
  splitDetectedByConnection,
} from "../lib/agent-icons-data.ts";
import { formatBytes, getHarnessMeta, type TranslationBundle } from "../lib/i18n.ts";
import type {
  AppBootstrap,
  AutoMirrorMode,
  AutoMirrorProgressEvent,
  AutoMirrorRunReport,
  ClearAutoMirrorReport,
  DetectedHarnessInfo,
  HarnessType,
} from "../lib/types.ts";

function IconTrashMini() {
  return (
    <svg
      width={11}
      height={11}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3 6h18" />
      <path d="M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2" />
      <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
    </svg>
  );
}

const TEXT_NATIVE_CROSS_AGENT_HARNESSES: ReadonlySet<HarnessType> = new Set([
  "claude-code",
  "codex",
  "gemini-cli",
  "kimi",
  "opencode",
  "pi",
  "pi-desktop",
  "cursor",
  "qoder",
  "qoder-cn",
  "omp",
  "stepcode",
  "workbuddy",
  "workbuddy-ai",
  "codebuddy",
  "zcode",
]);

const NATIVE_BINARY_MIRROR_HARNESSES: ReadonlySet<HarnessType> = new Set([
  "antigravity",
  "agy-cli",
]);

export function resolveAutoMirrorSupportsCrossAgent(
  agent: Pick<DetectedHarnessInfo, "harness" | "supportsCrossAgentMirror">,
): boolean {
  if (typeof agent.supportsCrossAgentMirror === "boolean") {
    return agent.supportsCrossAgentMirror;
  }
  return TEXT_NATIVE_CROSS_AGENT_HARNESSES.has(agent.harness);
}

export function resolveAutoMirrorSupportsNative(
  agent: Pick<
    DetectedHarnessInfo,
    "harness" | "supportsNativeAutoMirror" | "supportsCrossAgentMirror"
  >,
): boolean {
  if (typeof agent.supportsNativeAutoMirror === "boolean") {
    return agent.supportsNativeAutoMirror;
  }
  if (resolveAutoMirrorSupportsCrossAgent(agent)) {
    return true;
  }
  return NATIVE_BINARY_MIRROR_HARNESSES.has(agent.harness);
}

export function resolveAutoMirrorMode(
  agent: Pick<
    DetectedHarnessInfo,
    | "harness"
    | "autoMirrorMode"
    | "autoMirror"
    | "supportsNativeAutoMirror"
    | "supportsCrossAgentMirror"
  >,
): AutoMirrorMode {
  if (!resolveAutoMirrorSupportsNative(agent)) {
    return "off";
  }
  const supportsCross = resolveAutoMirrorSupportsCrossAgent(agent);
  if (
    agent.autoMirrorMode === "off" ||
    agent.autoMirrorMode === "same-harness" ||
    agent.autoMirrorMode === "cross-agent"
  ) {
    if (agent.autoMirrorMode === "cross-agent" && !supportsCross) {
      return "same-harness";
    }
    return agent.autoMirrorMode;
  }
  if (typeof agent.autoMirror === "boolean") {
    if (!agent.autoMirror) return "off";
    return supportsCross ? "cross-agent" : "same-harness";
  }
  return "same-harness";
}

export function getAutoMirrorScopeCopy(
  agent: Pick<
    DetectedHarnessInfo,
    | "harness"
    | "autoMirrorMode"
    | "autoMirror"
    | "supportsCrossAgentMirror"
    | "supportsNativeAutoMirror"
    | "pendingAntigravityRestart"
    | "mirroredSessionsCount"
  >,
  tr: TranslationBundle,
): string {
  const mode = resolveAutoMirrorMode(agent);
  const mirroredCount = agent.mirroredSessionsCount ?? 0;
  if (mode === "off") {
    return mirroredCount > 0
      ? tr.agents.autoMirrorOffRetainedHint(mirroredCount)
      : tr.agents.autoMirrorPausedHint;
  }
  if (mode === "cross-agent") {
    return tr.agents.autoMirrorScopeCrossAgent;
  }
  if (agent.harness === "antigravity") {
    return agent.pendingAntigravityRestart
      ? tr.agents.antigravityRestartPendingHint
      : tr.agents.autoMirrorScopeSameFamily;
  }
  return tr.agents.autoMirrorScopeSameHarness;
}

export function shouldShowMirrorToggle(
  agent: Pick<
    DetectedHarnessInfo,
    "harness" | "supportsNativeAutoMirror" | "supportsCrossAgentMirror"
  >,
): boolean {
  return resolveAutoMirrorSupportsNative(agent);
}

export function shouldShowMirrorBadge(
  agent: Pick<
    DetectedHarnessInfo,
    | "harness"
    | "autoMirrorMode"
    | "autoMirror"
    | "supportsNativeAutoMirror"
    | "supportsCrossAgentMirror"
    | "mirroredSessionsCount"
  >,
  progress?: AutoMirrorProgressEvent | null,
): boolean {
  if (progress && progress.active && progress.total > 0) {
    return true;
  }
  const mode = resolveAutoMirrorMode(agent);
  return mode !== "off" || (agent.mirroredSessionsCount ?? 0) > 0;
}

export function shouldShowMirrorSubrow(
  agent: Pick<
    DetectedHarnessInfo,
    | "harness"
    | "autoMirrorMode"
    | "autoMirror"
    | "supportsNativeAutoMirror"
    | "supportsCrossAgentMirror"
    | "mirroredSessionsCount"
  > & { enabled?: boolean },
  progress?: AutoMirrorProgressEvent | null,
): boolean {
  if (progress && progress.active && progress.total > 0) {
    return true;
  }
  const mode = resolveAutoMirrorMode(agent);
  const mirroredCount = agent.mirroredSessionsCount ?? 0;
  if (mode !== "off" || mirroredCount > 0) {
    return true;
  }
  return agent.enabled !== false && resolveAutoMirrorSupportsCrossAgent(agent);
}

export function formatClearAutoMirrorToast(
  report: ClearAutoMirrorReport,
  displayName: string,
  tr: TranslationBundle,
): { text: string; tone: "success" | "info" } {
  if (report.antigravityRunning) {
    return {
      text: tr.toasts.clearMirrorsAntigravityRunning(displayName),
      tone: "info",
    };
  }
  const freed = formatBytes(report.freedBytes);
  if (report.removedCount > 0 && report.keptModifiedCount > 0) {
    return {
      text: tr.toasts.clearMirrorsRemovedWithKept(
        displayName,
        report.removedCount,
        freed,
        report.keptModifiedCount,
      ),
      tone: "success",
    };
  }
  if (report.removedCount > 0) {
    return {
      text: tr.toasts.clearMirrorsRemoved(displayName, report.removedCount, freed),
      tone: "success",
    };
  }
  if (report.keptModifiedCount > 0) {
    return {
      text: tr.toasts.clearMirrorsOnlyKept(report.keptModifiedCount, displayName),
      tone: "info",
    };
  }
  return {
    text: tr.toasts.clearMirrorsNothing(displayName),
    tone: "info",
  };
}

interface AgentsViewProps {
  bootstrap: AppBootstrap | null;
  harnesses: DetectedHarnessInfo[];
  sessionCountsByHarness: Record<string, number>;
  mirrorProgressByHarness?: Partial<Record<HarnessType, AutoMirrorProgressEvent>>;
  tr: TranslationBundle;
  onToggleHarness: (harness: HarnessType, enabled: boolean) => Promise<void>;
  onSetAutoMirrorMode: (harness: HarnessType, mode: AutoMirrorMode) => Promise<void>;
  onRunAutoMirrorNow: (harness?: HarnessType) => Promise<AutoMirrorRunReport | null>;
  onClearAutoMirrors: (harness: HarnessType) => Promise<ClearAutoMirrorReport | null>;
  onRescanHarnesses: () => Promise<void>;
  onOpenAgentSessions: (harness: HarnessType) => void;
}

export function AgentsView({
  bootstrap,
  harnesses,
  sessionCountsByHarness,
  mirrorProgressByHarness,
  tr,
  onToggleHarness,
  onSetAutoMirrorMode,
  onRunAutoMirrorNow,
  onClearAutoMirrors,
  onRescanHarnesses,
  onOpenAgentSessions,
}: AgentsViewProps) {
  const [rescanning, setRescanning] = useState(false);
  const [toggling, setToggling] = useState<Partial<Record<HarnessType, boolean>>>({});
  const [togglingMirror, setTogglingMirror] = useState<Partial<Record<HarnessType, boolean>>>({});
  const [mirroringNow, setMirroringNow] = useState<Partial<Record<HarnessType, boolean>>>({});
  const [clearingMirror, setClearingMirror] = useState<Partial<Record<HarnessType, boolean>>>({});
  const [confirmingClear, setConfirmingClear] = useState<HarnessType | null>(null);
  const [showDisconnected, setShowDisconnected] = useState(true);
  const [showOtherSupported, setShowOtherSupported] = useState(false);

  const { connected, disconnected } = splitDetectedByConnection(
    harnesses,
    sessionCountsByHarness,
  );
  const { otherSupported } = splitCatalogAgents(harnesses, sessionCountsByHarness);

  const sortedConnected = [...connected].sort(
    (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
  );
  const sortedDisconnected = [...disconnected].sort(
    (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
  );

  const handleToggle = async (harness: HarnessType, nextEnabled: boolean) => {
    setConfirmingClear((prev) => (prev === harness ? null : prev));
    setToggling((prev) => ({ ...prev, [harness]: true }));
    try {
      await onToggleHarness(harness, nextEnabled);
    } finally {
      setToggling((prev) => ({ ...prev, [harness]: false }));
    }
  };

  const handleSetMode = async (harness: HarnessType, nextMode: AutoMirrorMode) => {
    setConfirmingClear((prev) => (prev === harness ? null : prev));
    setTogglingMirror((prev) => ({ ...prev, [harness]: true }));
    try {
      await onSetAutoMirrorMode(harness, nextMode);
    } finally {
      setTogglingMirror((prev) => ({ ...prev, [harness]: false }));
    }
  };

  const handleRunAutoMirror = async (harness: HarnessType) => {
    setConfirmingClear((prev) => (prev === harness ? null : prev));
    setMirroringNow((prev) => ({ ...prev, [harness]: true }));
    try {
      await onRunAutoMirrorNow(harness);
    } finally {
      setMirroringNow((prev) => ({ ...prev, [harness]: false }));
    }
  };

  const handleConfirmClearMirrors = async (harness: HarnessType) => {
    setClearingMirror((prev) => ({ ...prev, [harness]: true }));
    try {
      await onClearAutoMirrors(harness);
    } finally {
      setClearingMirror((prev) => ({ ...prev, [harness]: false }));
      setConfirmingClear((prev) => (prev === harness ? null : prev));
    }
  };

  const handleConfirmKeyDown = (e: KeyboardEvent<HTMLButtonElement>, busy: boolean) => {
    if (e.key === "Escape" && !busy) {
      e.stopPropagation();
      setConfirmingClear(null);
    }
  };

  const handleRescan = async () => {
    setRescanning(true);
    try {
      await onRescanHarnesses();
    } finally {
      setRescanning(false);
    }
  };

  const hasAnyInstalled = sortedConnected.length > 0 || sortedDisconnected.length > 0;

  return (
    <div className="page-scroll">
      <div className="page-wrap narrow">
        <div className="page-header">
          <div>
            <h1 className="page-title">{tr.agents.title}</h1>
            <p className="page-subtitle">{tr.agents.subtitle}</p>
          </div>
          <button
            type="button"
            className="btn btn-sm chrome"
            disabled={rescanning}
            onClick={() => void handleRescan()}
          >
            <IconSync size={12} className={rescanning ? "spin" : undefined} />
            <span>{tr.agents.rescan}</span>
          </button>
        </div>

        {!hasAnyInstalled ? (
          <div className="list">
            <div className="empty-state">
              <div className="empty-state-title">{tr.agents.noInstalledTitle}</div>
              <div className="empty-state-desc">{tr.agents.noInstalledDesc}</div>
            </div>
          </div>
        ) : (
          <>
            {/* Tier 1: Connected Agents (已接入) */}
            <section>
              <div className="section-bar">
                <h2 className="section-label tabular">
                  {tr.agents.connectedHeading} ({sortedConnected.length})
                </h2>
              </div>

              <div className="list">
                {sortedConnected.length === 0 ? (
                  <div className="list-row" style={{ color: "var(--muted)", fontSize: 12.5 }}>
                    {tr.agents.emptyConnectedHint}
                  </div>
                ) : (
                  <>
                    <div className="agents-mirror-banner">
                      <IconLayers size={13} className="agents-mirror-banner-icon" />
                      <span>{tr.agents.autoMirrorBanner}</span>
                    </div>
                    {sortedConnected.map((agent) => {
                      const vis = getHarnessMeta(agent.harness);
                      const name = agent.displayName || vis.displayName;
                      const count = sessionCountsByHarness[agent.harness] ?? 0;
                      const busy = Boolean(toggling[agent.harness]);
                      const mirrorBusy = Boolean(togglingMirror[agent.harness]);
                      const runBusy = Boolean(mirroringNow[agent.harness]);
                      const clearBusy = Boolean(clearingMirror[agent.harness]);
                      const progress = mirrorProgressByHarness?.[agent.harness] ?? null;
                      const progressActive = Boolean(
                        progress && progress.active && progress.total > 0,
                      );
                      const supportsCrossAgent = resolveAutoMirrorSupportsCrossAgent(agent);
                      const showToggle = shouldShowMirrorToggle(agent);
                      const mode = resolveAutoMirrorMode(agent);
                      const mirroredCount = agent.mirroredSessionsCount ?? 0;
                      const showBadge = shouldShowMirrorBadge(agent, progress);
                      const showSubrow = shouldShowMirrorSubrow(agent, progress);
                      const isConfirmingClear =
                        confirmingClear === agent.harness && mirroredCount > 0;
                      const isCrossAgent = mode === "cross-agent";
                      const isSameHarness = mode === "same-harness";
                      const isRestartPending =
                        agent.harness === "antigravity" &&
                        Boolean(agent.pendingAntigravityRestart) &&
                        mode !== "off";
                      const scopeCopy = getAutoMirrorScopeCopy(agent, tr);

                      // Main row pill toggle:
                      // - Text-native harnesses toggle opt-in Cross-Agent Mirror ("same-harness" <-> "cross-agent", or "off" -> "cross-agent")
                      // - Same-family binary harnesses toggle Device Sync ("same-harness" <-> "off")
                      const mainToggleChecked = supportsCrossAgent
                        ? isCrossAgent
                        : isSameHarness;
                      const mainToggleNextMode: AutoMirrorMode = supportsCrossAgent
                        ? isCrossAgent
                          ? "same-harness"
                          : "cross-agent"
                        : isSameHarness
                          ? "off"
                          : "same-harness";
                      const mainToggleLabel = supportsCrossAgent
                        ? tr.agents.crossAgentMirrorLabel
                        : tr.agents.sameHarnessSyncLabel;
                      const mainToggleAria = supportsCrossAgent
                        ? tr.agents.crossAgentMirrorToggleAria(name)
                        : tr.agents.sameHarnessSyncToggleAria(name);

                      // Badge state & copy
                      let badgeClass = "agent-mirror-badge tabular ";
                      let badgeLabel = "";
                      if (progressActive && progress) {
                        badgeClass += "syncing";
                        badgeLabel = tr.agents.autoMirrorProgressBadge(
                          progress.completed,
                          progress.total,
                        );
                      } else if (isCrossAgent) {
                        badgeClass +=
                          mirroredCount > 0 ? "mirrored cross-agent" : "active cross-agent";
                        badgeLabel =
                          mirroredCount > 0
                            ? tr.agents.autoMirrorMirroredBadge(mirroredCount)
                            : tr.agents.autoMirrorActiveBadge;
                      } else if (isSameHarness) {
                        badgeClass +=
                          mirroredCount > 0 ? "mirrored same-harness" : "active same-harness";
                        badgeLabel =
                          mirroredCount > 0
                            ? tr.agents.autoMirrorSyncedBadge(mirroredCount)
                            : tr.agents.autoMirrorSameHarnessBadge;
                      } else {
                        badgeClass += "mirrored retained";
                        badgeLabel = tr.agents.autoMirrorRetainedBadge(mirroredCount);
                      }

                      const pathTip = agent.dataDir
                        ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                        : undefined;

                      return (
                        <div
                          key={agent.harness}
                          data-harness={agent.harness}
                          data-auto-mirror-mode={mode}
                          className={`list-row agent-connect-row connected${
                            mode !== "off" ? " has-automirror" : ""
                          }${showSubrow ? " has-mirror-subrow" : ""}`}
                          title={pathTip}
                        >
                          <div className="agent-connect-row-top">
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={22} />
                              <div className="agent-connect-copy">
                                <div className="agent-connect-name-row">
                                  <span className="agent-connect-name truncate">{name}</span>
                                  {showBadge && (
                                    <span className={badgeClass}>
                                      {progressActive ? (
                                        <IconSync size={10} className="spin" />
                                      ) : mirroredCount > 0 ? (
                                        <IconCheck size={10} />
                                      ) : (
                                        <span
                                          className="agent-mirror-badge-dot"
                                          aria-hidden="true"
                                        />
                                      )}
                                      <span>{badgeLabel}</span>
                                    </span>
                                  )}
                                </div>
                                <div className="agent-connect-status tabular">
                                  <span className="status-dot green" style={{ width: 6, height: 6 }} />
                                  <span className="truncate">{tr.agents.connectedStatus(count)}</span>
                                </div>
                              </div>
                            </div>

                            <div className="agent-connect-actions">
                              {showToggle && (
                                <button
                                  type="button"
                                  role="switch"
                                  aria-checked={mainToggleChecked}
                                  aria-label={mainToggleAria}
                                  title={scopeCopy}
                                  disabled={busy || mirrorBusy || clearBusy}
                                  className={`agent-mirror-toggle chrome${
                                    mainToggleChecked ? " on" : ""
                                  }${supportsCrossAgent ? " cross-agent" : " same-harness"}`}
                                  onClick={() =>
                                    void handleSetMode(agent.harness, mainToggleNextMode)
                                  }
                                >
                                  <span className="agent-mirror-toggle-label">
                                    {mainToggleLabel}
                                  </span>
                                  <span className="agent-mirror-mini-track" aria-hidden="true">
                                    <span className="agent-mirror-mini-thumb" />
                                  </span>
                                </button>
                              )}

                              <button
                                type="button"
                                className="agent-sessions-link chrome"
                                onClick={() => onOpenAgentSessions(agent.harness)}
                              >
                                <span>{tr.agents.viewSessions}</span>
                                <IconChevronRight size={12} />
                              </button>

                              <button
                                type="button"
                                role="switch"
                                aria-checked={true}
                                aria-label={name}
                                disabled={busy || clearBusy}
                                className="mac-switch on chrome"
                                onClick={() => void handleToggle(agent.harness, false)}
                              >
                                <span className="mac-switch-thumb" />
                              </button>
                            </div>
                          </div>

                          {showSubrow && (
                            <div
                              className={`agent-mirror-subrow${
                                isConfirmingClear ? " is-confirming" : ""
                              }${isRestartPending && !isConfirmingClear ? " is-restart-pending" : ""}`}
                            >
                              {isConfirmingClear ? (
                                <>
                                  <div
                                    className="agent-mirror-scope"
                                    title={tr.agents.clearMirrorsTooltip}
                                  >
                                    <span
                                      className="agent-mirror-scope-dot confirm"
                                      aria-hidden="true"
                                    />
                                    <span className="agent-mirror-scope-text confirm">
                                      {tr.agents.clearMirrorsConfirmHint}
                                    </span>
                                  </div>

                                  <div className="agent-mirror-subrow-actions">
                                    <button
                                      type="button"
                                      className="agent-mirror-confirm-btn chrome"
                                      aria-label={tr.agents.clearMirrorsConfirmAria(name)}
                                      title={tr.agents.clearMirrorsTooltip}
                                      disabled={clearBusy || mirrorBusy || busy}
                                      onClick={() => void handleConfirmClearMirrors(agent.harness)}
                                      onKeyDown={(e) => handleConfirmKeyDown(e, clearBusy)}
                                    >
                                      {clearBusy ? (
                                        <IconSync size={11} className="spin" />
                                      ) : (
                                        <IconTrashMini />
                                      )}
                                      <span>
                                        {clearBusy
                                          ? tr.agents.clearMirrorsRunning
                                          : tr.agents.clearMirrorsConfirm}
                                      </span>
                                    </button>
                                    <button
                                      type="button"
                                      className="agent-mirror-cancel-btn chrome"
                                      aria-label={tr.agents.clearMirrorsCancelAria(name)}
                                      disabled={clearBusy}
                                      onClick={() => setConfirmingClear(null)}
                                      onKeyDown={(e) => handleConfirmKeyDown(e, clearBusy)}
                                    >
                                      {tr.agents.clearMirrorsCancel}
                                    </button>
                                  </div>
                                </>
                              ) : mode !== "off" ? (
                                <>
                                  <div
                                    className={`agent-mirror-scope${
                                      isRestartPending ? " restart-pending" : ""
                                    }`}
                                    title={scopeCopy}
                                  >
                                    <span
                                      className={`agent-mirror-scope-dot ${
                                        isRestartPending
                                          ? "restart"
                                          : isCrossAgent
                                            ? "cross-agent"
                                            : "same-family"
                                      }`}
                                      aria-hidden="true"
                                    />
                                    <span
                                      className={`agent-mirror-scope-text${
                                        isRestartPending ? " restart" : ""
                                      }`}
                                    >
                                      {scopeCopy}
                                    </span>
                                  </div>

                                  <div className="agent-mirror-subrow-actions">
                                    <button
                                      type="button"
                                      className="agent-mirror-now-btn chrome"
                                      aria-label={
                                        isCrossAgent
                                          ? tr.agents.autoMirrorNowAria(name)
                                          : tr.agents.sameHarnessSyncNowAria(name)
                                      }
                                      disabled={runBusy || progressActive || clearBusy || mirrorBusy || busy}
                                      onClick={() => void handleRunAutoMirror(agent.harness)}
                                    >
                                      <IconSync
                                        size={11}
                                        className={runBusy || progressActive ? "spin" : undefined}
                                      />
                                      <span>
                                        {runBusy || progressActive
                                          ? isCrossAgent
                                            ? tr.agents.autoMirrorRunning
                                            : tr.agents.sameHarnessSyncRunning
                                          : isCrossAgent
                                            ? tr.agents.autoMirrorNow
                                            : tr.agents.sameHarnessSyncNow}
                                      </span>
                                    </button>

                                    {supportsCrossAgent && (
                                      <button
                                        type="button"
                                        className="agent-mirror-pause-btn chrome"
                                        aria-label={tr.agents.pauseLocalSyncAria(name)}
                                        title={tr.agents.pauseLocalSyncTooltip}
                                        disabled={runBusy || clearBusy || mirrorBusy || busy}
                                        onClick={() => void handleSetMode(agent.harness, "off")}
                                      >
                                        <IconPause size={10} />
                                        <span>{tr.agents.pauseLocalSync}</span>
                                      </button>
                                    )}

                                    {mirroredCount > 0 && (
                                      <button
                                        type="button"
                                        className="agent-mirror-clear-btn chrome"
                                        aria-label={tr.agents.clearMirrorsAria(name)}
                                        title={tr.agents.clearMirrorsTooltip}
                                        disabled={runBusy || clearBusy || mirrorBusy || busy}
                                        onClick={() => setConfirmingClear(agent.harness)}
                                      >
                                        <IconTrashMini />
                                        <span>
                                          {isCrossAgent
                                            ? tr.agents.clearMirrors
                                            : tr.agents.clearCopies}
                                        </span>
                                      </button>
                                    )}
                                  </div>
                                </>
                              ) : (
                                <>
                                  <div className="agent-mirror-scope" title={scopeCopy}>
                                    <span
                                      className="agent-mirror-scope-dot retained"
                                      aria-hidden="true"
                                    />
                                    <span className="agent-mirror-scope-text">{scopeCopy}</span>
                                  </div>

                                  <div className="agent-mirror-subrow-actions">
                                    {supportsCrossAgent && (
                                      <button
                                        type="button"
                                        className="agent-mirror-resume-btn chrome"
                                        aria-label={tr.agents.enableSameHarnessSyncAria(name)}
                                        disabled={clearBusy || mirrorBusy || busy}
                                        onClick={() =>
                                          void handleSetMode(agent.harness, "same-harness")
                                        }
                                      >
                                        <IconPlay size={10} />
                                        <span>{tr.agents.enableSameHarnessSync}</span>
                                      </button>
                                    )}
                                    {mirroredCount > 0 && (
                                      <button
                                        type="button"
                                        className="agent-mirror-clear-btn chrome"
                                        aria-label={tr.agents.clearMirrorsAria(name)}
                                        title={tr.agents.clearMirrorsTooltip}
                                        disabled={clearBusy || mirrorBusy || busy}
                                        onClick={() => setConfirmingClear(agent.harness)}
                                      >
                                        <IconTrashMini />
                                        <span>{tr.agents.clearCopies}</span>
                                      </button>
                                    )}
                                  </div>
                                </>
                              )}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </>
                )}
              </div>
            </section>

            {/* Collapsible Section Divider + Tier 2: Not Connected (未接入) */}
            {sortedDisconnected.length > 0 && (
              <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                <div className="agents-divider-bar">
                  <span className="agents-divider-line" aria-hidden="true" />
                  <button
                    type="button"
                    className="agents-divider-btn chrome tabular"
                    aria-expanded={showDisconnected}
                    onClick={() => setShowDisconnected((v) => !v)}
                  >
                    <span>
                      {showDisconnected
                        ? tr.agents.collapseDisconnected
                        : tr.agents.expandDisconnected(sortedDisconnected.length)}
                    </span>
                    {showDisconnected ? <IconChevronUp size={12} /> : <IconChevronDown size={12} />}
                  </button>
                  <span className="agents-divider-line" aria-hidden="true" />
                </div>

                {showDisconnected && (
                  <div>
                    <div className="section-bar">
                      <h2 className="section-label tabular">
                        {tr.agents.disconnectedHeading} ({sortedDisconnected.length})
                      </h2>
                    </div>

                    <div className="list">
                      {sortedDisconnected.map((agent) => {
                        const vis = getHarnessMeta(agent.harness);
                        const name = agent.displayName || vis.displayName;
                        const busy = Boolean(toggling[agent.harness]);
                        const clearBusy = Boolean(clearingMirror[agent.harness]);
                        const mirroredCount = agent.mirroredSessionsCount ?? 0;
                        const hasRetainedMirrors = mirroredCount > 0;
                        const isConfirmingClear =
                          confirmingClear === agent.harness && hasRetainedMirrors;
                        const offRetainedHint = hasRetainedMirrors
                          ? tr.agents.autoMirrorOffRetainedHint(mirroredCount)
                          : "";
                        const pathTip = agent.dataDir
                          ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                          : undefined;

                        return (
                          <div
                            key={agent.harness}
                            data-harness={agent.harness}
                            className={`list-row agent-connect-row disconnected${
                              hasRetainedMirrors ? " has-mirror-subrow" : ""
                            }`}
                            title={pathTip}
                          >
                            <div className="agent-connect-row-top">
                              <div className="agent-connect-main">
                                <AgentIcon harness={agent.harness} variant="badge" size={22} />
                                <div className="agent-connect-copy">
                                  <div className="agent-connect-name-row">
                                    <span className="agent-connect-name truncate">{name}</span>
                                    {hasRetainedMirrors && (
                                      <span className="agent-mirror-badge tabular mirrored retained">
                                        <IconCheck size={10} />
                                        <span>
                                          {tr.agents.autoMirrorRetainedBadge(mirroredCount)}
                                        </span>
                                      </span>
                                    )}
                                  </div>
                                  <div className="agent-connect-status">
                                    <span
                                      className="status-dot muted"
                                      style={{ width: 6, height: 6 }}
                                    />
                                    <span className="truncate">
                                      {tr.agents.disconnectedStatus}
                                    </span>
                                  </div>
                                </div>
                              </div>

                              <div className="agent-connect-actions">
                                <button
                                  type="button"
                                  role="switch"
                                  aria-checked={false}
                                  aria-label={name}
                                  disabled={busy || clearBusy}
                                  className="mac-switch chrome"
                                  onClick={() => void handleToggle(agent.harness, true)}
                                >
                                  <span className="mac-switch-thumb" />
                                </button>
                              </div>
                            </div>

                            {hasRetainedMirrors && (
                              <div
                                className={`agent-mirror-subrow${
                                  isConfirmingClear ? " is-confirming" : ""
                                }`}
                              >
                                {isConfirmingClear ? (
                                  <>
                                    <div
                                      className="agent-mirror-scope"
                                      title={tr.agents.clearMirrorsTooltip}
                                    >
                                      <span
                                        className="agent-mirror-scope-dot confirm"
                                        aria-hidden="true"
                                      />
                                      <span className="agent-mirror-scope-text confirm">
                                        {tr.agents.clearMirrorsConfirmHint}
                                      </span>
                                    </div>
                                    <div className="agent-mirror-subrow-actions">
                                      <button
                                        type="button"
                                        className="agent-mirror-confirm-btn chrome"
                                        aria-label={tr.agents.clearMirrorsConfirmAria(name)}
                                        title={tr.agents.clearMirrorsTooltip}
                                        disabled={clearBusy || busy}
                                        onClick={() =>
                                          void handleConfirmClearMirrors(agent.harness)
                                        }
                                        onKeyDown={(e) => handleConfirmKeyDown(e, clearBusy)}
                                      >
                                        {clearBusy ? (
                                          <IconSync size={11} className="spin" />
                                        ) : (
                                          <IconTrashMini />
                                        )}
                                        <span>
                                          {clearBusy
                                            ? tr.agents.clearMirrorsRunning
                                            : tr.agents.clearMirrorsConfirm}
                                        </span>
                                      </button>
                                      <button
                                        type="button"
                                        className="agent-mirror-cancel-btn chrome"
                                        aria-label={tr.agents.clearMirrorsCancelAria(name)}
                                        disabled={clearBusy}
                                        onClick={() => setConfirmingClear(null)}
                                        onKeyDown={(e) => handleConfirmKeyDown(e, clearBusy)}
                                      >
                                        {tr.agents.clearMirrorsCancel}
                                      </button>
                                    </div>
                                  </>
                                ) : (
                                  <>
                                    <div className="agent-mirror-scope" title={offRetainedHint}>
                                      <span
                                        className="agent-mirror-scope-dot retained"
                                        aria-hidden="true"
                                      />
                                      <span className="agent-mirror-scope-text">
                                        {offRetainedHint}
                                      </span>
                                    </div>
                                    <div className="agent-mirror-subrow-actions">
                                      <button
                                        type="button"
                                        className="agent-mirror-clear-btn chrome"
                                        aria-label={tr.agents.clearMirrorsAria(name)}
                                        title={tr.agents.clearMirrorsTooltip}
                                        disabled={clearBusy || busy}
                                        onClick={() => setConfirmingClear(agent.harness)}
                                      >
                                        <IconTrashMini />
                                        <span>{tr.agents.clearCopies}</span>
                                      </button>
                                    </div>
                                  </>
                                )}
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </section>
            )}
          </>
        )}

        {/* Collapsed Disclosure for Other Uninstalled Supported Agents */}
        {otherSupported.length > 0 && (
          <div className="list">
            <button
              type="button"
              className="list-row list-row-btn disclosure-row chrome"
              aria-expanded={showOtherSupported}
              onClick={() => setShowOtherSupported((v) => !v)}
            >
              <span style={{ display: "inline-flex", alignItems: "center", gap: 7, minWidth: 0 }}>
                {showOtherSupported ? <IconChevronDown size={12} /> : <IconChevronRight size={12} />}
                <span className="tabular">
                  {showOtherSupported
                    ? tr.settings.hideOtherSupportedAgents(otherSupported.length)
                    : tr.settings.showOtherSupportedAgents(otherSupported.length)}
                </span>
              </span>
            </button>

            {showOtherSupported &&
              otherSupported.map((agent) => {
                const vis = getHarnessMeta(agent.harness);
                const pathTip = agent.dataDir
                  ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                  : undefined;
                return (
                  <div
                    key={agent.harness}
                    className="list-row agent-row-compact disclosure-item"
                    title={pathTip}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 11, minWidth: 0 }}>
                      <AgentIcon harness={agent.harness} variant="badge" size={18} />
                      <span className="truncate" style={{ fontWeight: 500, color: "var(--fg-2)" }}>
                        {agent.displayName || vis.displayName}
                      </span>
                    </div>
                    <span className="pill">{tr.overview.notDetected}</span>
                  </div>
                );
              })}
          </div>
        )}
      </div>
    </div>
  );
}
