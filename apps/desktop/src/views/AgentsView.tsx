import { useState, type KeyboardEvent } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconLayers,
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

export function resolveAutoMirrorSupportsCrossAgent(
  agent: Pick<DetectedHarnessInfo, "harness" | "supportsCrossAgentMirror">,
): boolean {
  if (typeof agent.supportsCrossAgentMirror === "boolean") {
    return agent.supportsCrossAgentMirror;
  }
  return agent.harness !== "antigravity" && agent.harness !== "agy-cli";
}

export function getAutoMirrorScopeCopy(
  agent: Pick<DetectedHarnessInfo, "harness" | "supportsCrossAgentMirror">,
  tr: TranslationBundle,
): string {
  return resolveAutoMirrorSupportsCrossAgent(agent)
    ? tr.agents.autoMirrorScopeCrossAgent
    : tr.agents.autoMirrorScopeSameFamily;
}

export function shouldShowMirrorBadge(
  agent: Pick<DetectedHarnessInfo, "autoMirror" | "mirroredSessionsCount">,
): boolean {
  return Boolean(agent.autoMirror) || (agent.mirroredSessionsCount ?? 0) > 0;
}

export function shouldShowMirrorSubrow(
  agent: Pick<DetectedHarnessInfo, "autoMirror" | "mirroredSessionsCount">,
): boolean {
  return Boolean(agent.autoMirror) || (agent.mirroredSessionsCount ?? 0) > 0;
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
  tr: TranslationBundle;
  onToggleHarness: (harness: HarnessType, enabled: boolean) => Promise<void>;
  onToggleAutoMirror: (harness: HarnessType, autoMirror: boolean) => Promise<void>;
  onRunAutoMirrorNow: (harness?: HarnessType) => Promise<AutoMirrorRunReport | null>;
  onClearAutoMirrors: (harness: HarnessType) => Promise<ClearAutoMirrorReport | null>;
  onRescanHarnesses: () => Promise<void>;
  onOpenAgentSessions: (harness: HarnessType) => void;
}

export function AgentsView({
  bootstrap,
  harnesses,
  sessionCountsByHarness,
  tr,
  onToggleHarness,
  onToggleAutoMirror,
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

  const handleToggleAutoMirror = async (harness: HarnessType, nextAutoMirror: boolean) => {
    setConfirmingClear((prev) => (prev === harness ? null : prev));
    setTogglingMirror((prev) => ({ ...prev, [harness]: true }));
    try {
      await onToggleAutoMirror(harness, nextAutoMirror);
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
                      const autoMirrorOn = Boolean(agent.autoMirror);
                      const mirroredCount = agent.mirroredSessionsCount ?? 0;
                      const showBadge = shouldShowMirrorBadge(agent);
                      const showSubrow = shouldShowMirrorSubrow(agent);
                      const isConfirmingClear =
                        confirmingClear === agent.harness && mirroredCount > 0;
                      const supportsCrossAgent = resolveAutoMirrorSupportsCrossAgent(agent);
                      const scopeCopy = getAutoMirrorScopeCopy(agent, tr);
                      const offRetainedHint =
                        mirroredCount > 0
                          ? tr.agents.autoMirrorOffRetainedHint(mirroredCount)
                          : "";
                      const pathTip = agent.dataDir
                        ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                        : undefined;

                      return (
                        <div
                          key={agent.harness}
                          className={`list-row agent-connect-row connected${
                            autoMirrorOn ? " has-automirror" : ""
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
                                    <span
                                      className={`agent-mirror-badge tabular ${
                                        mirroredCount > 0
                                          ? autoMirrorOn
                                            ? "mirrored"
                                            : "mirrored retained"
                                          : "active"
                                      }`}
                                    >
                                      {mirroredCount > 0 ? (
                                        <IconCheck size={10} />
                                      ) : (
                                        <span
                                          className="agent-mirror-badge-dot"
                                          aria-hidden="true"
                                        />
                                      )}
                                      <span>
                                        {mirroredCount > 0
                                          ? tr.agents.autoMirrorMirroredBadge(mirroredCount)
                                          : tr.agents.autoMirrorActiveBadge}
                                      </span>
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
                              <button
                                type="button"
                                role="switch"
                                aria-checked={autoMirrorOn}
                                aria-label={tr.agents.autoMirrorToggleAria(name)}
                                title={scopeCopy}
                                disabled={busy || mirrorBusy || clearBusy}
                                className={`agent-mirror-toggle chrome${autoMirrorOn ? " on" : ""}`}
                                onClick={() =>
                                  void handleToggleAutoMirror(agent.harness, !autoMirrorOn)
                                }
                              >
                                <span className="agent-mirror-toggle-label">
                                  {tr.agents.autoMirrorLabel}
                                </span>
                                <span className="agent-mirror-mini-track" aria-hidden="true">
                                  <span className="agent-mirror-mini-thumb" />
                                </span>
                              </button>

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
                              ) : autoMirrorOn ? (
                                <>
                                  <div className="agent-mirror-scope" title={scopeCopy}>
                                    <span
                                      className={`agent-mirror-scope-dot ${
                                        supportsCrossAgent ? "cross-agent" : "same-family"
                                      }`}
                                      aria-hidden="true"
                                    />
                                    <span className="agent-mirror-scope-text">{scopeCopy}</span>
                                  </div>

                                  <div className="agent-mirror-subrow-actions">
                                    <button
                                      type="button"
                                      className="agent-mirror-now-btn chrome"
                                      aria-label={tr.agents.autoMirrorNowAria(name)}
                                      disabled={runBusy || clearBusy || mirrorBusy || busy}
                                      onClick={() => void handleRunAutoMirror(agent.harness)}
                                    >
                                      <IconSync
                                        size={11}
                                        className={runBusy ? "spin" : undefined}
                                      />
                                      <span>
                                        {runBusy
                                          ? tr.agents.autoMirrorRunning
                                          : tr.agents.autoMirrorNow}
                                      </span>
                                    </button>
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
                                        <span>{tr.agents.clearMirrors}</span>
                                      </button>
                                    )}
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
                                      disabled={clearBusy || mirrorBusy || busy}
                                      onClick={() => setConfirmingClear(agent.harness)}
                                    >
                                      <IconTrashMini />
                                      <span>{tr.agents.clearMirrors}</span>
                                    </button>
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
                                          {tr.agents.autoMirrorMirroredBadge(mirroredCount)}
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
                                        <span>{tr.agents.clearMirrors}</span>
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
