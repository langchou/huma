import { useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconSync,
} from "../components/Icons.tsx";
import {
  shortenHomePath,
  splitCatalogAgents,
  splitDetectedByConnection,
} from "../lib/agent-icons-data.ts";
import { getHarnessMeta, type TranslationBundle } from "../lib/i18n.ts";
import type { AppBootstrap, DetectedHarnessInfo, HarnessType } from "../lib/types.ts";

interface AgentsViewProps {
  bootstrap: AppBootstrap | null;
  harnesses: DetectedHarnessInfo[];
  sessionCountsByHarness: Record<string, number>;
  tr: TranslationBundle;
  onToggleHarness: (harness: HarnessType, enabled: boolean) => Promise<void>;
  onRescanHarnesses: () => Promise<void>;
  onOpenAgentSessions: (harness: HarnessType) => void;
}

export function AgentsView({
  bootstrap,
  harnesses,
  sessionCountsByHarness,
  tr,
  onToggleHarness,
  onRescanHarnesses,
  onOpenAgentSessions,
}: AgentsViewProps) {
  const [rescanning, setRescanning] = useState(false);
  const [toggling, setToggling] = useState<Partial<Record<HarnessType, boolean>>>({});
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
    setToggling((prev) => ({ ...prev, [harness]: true }));
    try {
      await onToggleHarness(harness, nextEnabled);
    } finally {
      setToggling((prev) => ({ ...prev, [harness]: false }));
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
                  sortedConnected.map((agent) => {
                    const vis = getHarnessMeta(agent.harness);
                    const name = agent.displayName || vis.displayName;
                    const count = sessionCountsByHarness[agent.harness] ?? 0;
                    const busy = Boolean(toggling[agent.harness]);
                    const pathTip = agent.dataDir
                      ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                      : undefined;

                    return (
                      <div key={agent.harness} className="list-row agent-connect-row" title={pathTip}>
                        <div className="agent-connect-main">
                          <AgentIcon harness={agent.harness} variant="badge" size={22} />
                          <div className="agent-connect-copy">
                            <div className="agent-connect-name truncate">{name}</div>
                            <div className="agent-connect-status tabular">
                              <span className="status-dot green" style={{ width: 6, height: 6 }} />
                              <span className="truncate">{tr.agents.connectedStatus(count)}</span>
                            </div>
                          </div>
                        </div>

                        <div className="agent-connect-actions">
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
                            disabled={busy}
                            className="mac-switch on chrome"
                            onClick={() => void handleToggle(agent.harness, false)}
                          >
                            <span className="mac-switch-thumb" />
                          </button>
                        </div>
                      </div>
                    );
                  })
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
                        const pathTip = agent.dataDir
                          ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                          : undefined;

                        return (
                          <div
                            key={agent.harness}
                            className="list-row agent-connect-row disconnected"
                            title={pathTip}
                          >
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={22} />
                              <div className="agent-connect-copy">
                                <div className="agent-connect-name truncate">{name}</div>
                                <div className="agent-connect-status">
                                  <span
                                    className="status-dot muted"
                                    style={{ width: 6, height: 6 }}
                                  />
                                  <span className="truncate">{tr.agents.disconnectedStatus}</span>
                                </div>
                              </div>
                            </div>

                            <div className="agent-connect-actions">
                              <button
                                type="button"
                                role="switch"
                                aria-checked={false}
                                aria-label={name}
                                disabled={busy}
                                className="mac-switch chrome"
                                onClick={() => void handleToggle(agent.harness, true)}
                              >
                                <span className="mac-switch-thumb" />
                              </button>
                            </div>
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
