import { useEffect, useRef, useState } from "react";
import {
  IconAlert,
  IconChevronDown,
  IconChevronRight,
  IconCopy,
  IconExternalLink,
  IconLock,
  IconMoreHorizontal,
  IconSync,
  IconTailscale,
} from "../components/Icons.tsx";
import "../styles/manage-spotify.css";
import { formatRelativeTime, type TranslationBundle } from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import type {
  Locale,
  TailscalePeerNode,
  TailscalePeerSyncProgress,
  TailscaleSettingsPatch,
  TailscaleStatusReport,
} from "../lib/types.ts";

interface TailscaleViewProps {
  status: TailscaleStatusReport | null;
  syncProgress: TailscalePeerSyncProgress | null;
  locale: Locale;
  tr: TranslationBundle;
  onStatusUpdated: (next: TailscaleStatusReport) => void;
  onSessionsSynced: () => Promise<void>;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

export function TailscaleView({
  status,
  syncProgress,
  locale,
  tr,
  onStatusUpdated,
  onSessionsSynced,
  onNotify,
}: TailscaleViewProps) {
  const ts = tr.tailscale;
  const [connecting, setConnecting] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [probing, setProbing] = useState(false);
  const [syncingTarget, setSyncingTarget] = useState<string | null>(null);
  const [savingSetting, setSavingSetting] = useState<string | null>(null);

  // Advanced join options
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [hostnameDraft, setHostnameDraft] = useState(status?.settings.hostname ?? "");
  const [controlUrlDraft, setControlUrlDraft] = useState(status?.settings.controlUrl ?? "");
  const [authKeyDraft, setAuthKeyDraft] = useState("");
  const [showOtherPeers, setShowOtherPeers] = useState(false);

  // Overflow menu & P0 destructive logout confirmation modal
  const [overflowOpen, setOverflowOpen] = useState(false);
  const [confirmLogoutOpen, setConfirmLogoutOpen] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const overflowRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!status) return;
    setHostnameDraft((prev) => (prev ? prev : status.settings.hostname || ""));
    setControlUrlDraft((prev) => (prev ? prev : status.settings.controlUrl || ""));
  }, [status?.settings.hostname, status?.settings.controlUrl]);

  useEffect(() => {
    if (!overflowOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (overflowRef.current && !overflowRef.current.contains(e.target as Node)) {
        setOverflowOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOverflowOpen(false);
    };
    document.addEventListener("mousedown", onDocClick);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDocClick);
      document.removeEventListener("keydown", onKey);
    };
  }, [overflowOpen]);

  useEffect(() => {
    if (!confirmLogoutOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !loggingOut) setConfirmLogoutOpen(false);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [confirmLogoutOpen, loggingOut]);

  const backendState = status?.backendState ?? "Stopped";
  const isRunning = backendState === "Running";
  const isWaitingAuth =
    backendState === "Starting" ||
    backendState === "NeedsLogin" ||
    backendState === "NeedsMachineAuth";
  const sidecarAvailable = status?.sidecarAvailable ?? true;

  const allPeers = status?.peers ?? [];
  const humaPeers = allPeers.filter((p) => p.sameUser && p.isHumaPeer);
  const otherPeers = allPeers.filter((p) => p.sameUser && !p.isHumaPeer);
  const onlineHumaPeers = humaPeers.filter((p) => p.online);

  const handleJoin = async () => {
    if (connecting) return;
    setConnecting(true);
    try {
      const next = await humaApi.tailscaleConnect({
        hostname: hostnameDraft.trim() || undefined,
        controlUrl: controlUrlDraft.trim() || undefined,
        authKey: authKeyDraft.trim() || undefined,
        saveAuthKey: Boolean(authKeyDraft.trim()),
        openBrowser: true,
      });
      setAuthKeyDraft("");
      onStatusUpdated(next);
      if (next.backendState === "Running") {
        onNotify(ts.toastConnected, "success");
      } else if (next.backendState === "NeedsLogin" || next.authUrl) {
        onNotify(ts.toastNeedsLogin, "info");
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setConnecting(false);
    }
  };

  const handleDisconnect = async () => {
    if (disconnecting) return;
    setDisconnecting(true);
    try {
      const next = await humaApi.tailscaleDisconnect();
      onStatusUpdated(next);
      onNotify(ts.toastDisconnected, "info");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setDisconnecting(false);
    }
  };

  const handleConfirmLogout = async () => {
    if (loggingOut) return;
    setLoggingOut(true);
    try {
      const next = await humaApi.tailscaleLogout();
      setConfirmLogoutOpen(false);
      setOverflowOpen(false);
      setAuthKeyDraft("");
      onStatusUpdated(next);
      onNotify(ts.toastLoggedOut, "info");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setLoggingOut(false);
    }
  };

  const handleRefreshPeers = async () => {
    if (probing) return;
    setProbing(true);
    try {
      const next = await humaApi.tailscaleRefreshPeers();
      onStatusUpdated(next);
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setProbing(false);
    }
  };

  const handleSyncPeer = async (peer?: TailscalePeerNode) => {
    const key = peer ? peer.id : "__all__";
    if (syncingTarget) return;
    setSyncingTarget(key);
    try {
      const res = await humaApi.tailscaleSyncPeer(peer?.id);
      if (res.syncedPeers === 0 && res.errors.length === 0) {
        onNotify(ts.toastNoOnlinePeers, "info");
      } else if (res.errors.length > 0 && res.syncedPeers === 0) {
        onNotify(res.errors[0] ?? "Tailscale sync failed", "error");
      } else {
        onNotify(
          ts.toastSyncDone(res.totalPulledSessions, res.totalPulledTurns, res.syncedPeers),
          "success",
        );
        if (res.totalPulledSessions > 0 || res.totalPulledTurns > 0) {
          await onSessionsSynced();
        }
      }
      const latest = await humaApi.tailscaleStatus();
      onStatusUpdated(latest);
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setSyncingTarget(null);
    }
  };

  const handleToggleSetting = async (key: keyof TailscaleSettingsPatch, value: boolean) => {
    setSavingSetting(key);
    try {
      const next = await humaApi.tailscaleUpdateSettings({ [key]: value });
      onStatusUpdated(next);
      onNotify(ts.toastSettingsSaved, "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setSavingSetting(null);
    }
  };

  const copyText = async (text: string, toastMsg: string) => {
    try {
      await navigator.clipboard.writeText(text);
      onNotify(toastMsg, "success");
    } catch {
      onNotify(text, "info");
    }
  };

  const selfIp = status?.selfNode?.tailscaleIps?.[0] ?? null;

  return (
    <div className="mg-view ts-mesh-view">
      {!isRunning && !isWaitingAuth && (
        <section className="ts-hero-card">
          <div className="ts-hero-head">
            <div className="ts-hero-mark" aria-hidden="true">
              <IconTailscale size={22} />
            </div>
            <div className="ts-hero-copy">
              <h2 className="ts-hero-title">{ts.heroTitle}</h2>
              <p className="ts-hero-subtitle">{ts.heroSubtitle}</p>
            </div>
          </div>

          {!sidecarAvailable && (
            <div className="ts-alert-banner" role="alert">
              <IconAlert size={15} />
              <div>
                <div className="ts-alert-title">{ts.sidecarMissingTitle}</div>
                <div className="ts-alert-desc">{ts.sidecarMissingDesc}</div>
              </div>
            </div>
          )}

          {status?.lastError && (
            <div className="ts-alert-banner" role="alert">
              <IconAlert size={15} />
              <div className="ts-alert-desc">{status.lastError}</div>
            </div>
          )}

          <div className="ts-hero-actions">
            <button
              type="button"
              className="mg-cta-btn ts-join-cta"
              disabled={connecting || !sidecarAvailable}
              onClick={handleJoin}
            >
              <IconTailscale size={15} />
              <span>{connecting ? ts.joiningBtn : ts.joinBtn}</span>
            </button>

            <button
              type="button"
              className="ts-advanced-trigger"
              aria-expanded={showAdvanced}
              onClick={() => setShowAdvanced((v) => !v)}
            >
              {showAdvanced ? <IconChevronDown size={14} /> : <IconChevronRight size={14} />}
              <span>{ts.advancedToggle}</span>
            </button>
          </div>

          {showAdvanced && (
            <div className="ts-advanced-panel">
              <div className="ts-field-grid">
                <label className="ts-field">
                  <span className="ts-field-label">{ts.hostnameLabel}</span>
                  <input
                    type="text"
                    className="ts-input"
                    value={hostnameDraft}
                    placeholder={ts.hostnamePlaceholder}
                    onChange={(e) => setHostnameDraft(e.target.value)}
                  />
                </label>

                <label className="ts-field">
                  <span className="ts-field-label">{ts.controlUrlLabel}</span>
                  <input
                    type="url"
                    className="ts-input"
                    value={controlUrlDraft}
                    placeholder={ts.controlUrlPlaceholder}
                    onChange={(e) => setControlUrlDraft(e.target.value)}
                  />
                </label>

                <label className="ts-field ts-field-full">
                  <span className="ts-field-label">{ts.authKeyLabel}</span>
                  <input
                    type="password"
                    className="ts-input"
                    value={authKeyDraft}
                    placeholder={
                      status?.hasSavedAuthKey ? ts.authKeySavedHint : ts.authKeyPlaceholder
                    }
                    onChange={(e) => setAuthKeyDraft(e.target.value)}
                  />
                </label>
              </div>
            </div>
          )}
        </section>
      )}

      {isWaitingAuth && (
        <section className="ts-auth-card">
          <div className="ts-auth-head">
            <div className="ts-hero-mark ts-mark-pulse" aria-hidden="true">
              <IconTailscale size={20} />
            </div>
            <div className="ts-hero-copy">
              <h2 className="ts-hero-title">
                {backendState === "NeedsMachineAuth"
                  ? ts.needsApprovalTitle
                  : ts.authWaitingTitle}
              </h2>
              <p className="ts-hero-subtitle">
                {backendState === "NeedsMachineAuth" ? ts.needsApprovalDesc : ts.authWaitingDesc}
              </p>
            </div>
          </div>

          {status?.authUrl && (
            <div className="ts-auth-url-row">
              <code className="ts-auth-url-code">{status.authUrl}</code>
            </div>
          )}

          <div className="ts-auth-actions">
            {status?.authUrl && (
              <>
                <button
                  type="button"
                  className="mg-cta-btn"
                  onClick={() => void humaApi.openExternalUrl(status.authUrl!)}
                >
                  <IconExternalLink size={14} />
                  <span>{ts.openAuthPageBtn}</span>
                </button>
                <button
                  type="button"
                  className="ts-quiet-btn"
                  onClick={() => void copyText(status.authUrl!, ts.copiedUrlToast)}
                >
                  <IconCopy size={14} />
                  <span>{ts.copyAuthUrlBtn}</span>
                </button>
              </>
            )}
            <button
              type="button"
              className="ts-quiet-btn"
              disabled={disconnecting}
              onClick={handleDisconnect}
            >
              <span>{ts.cancelConnectBtn}</span>
            </button>
          </div>
        </section>
      )}

      {isRunning && (
        <>
          {/* Self Node Status Sheet */}
          <section className="ts-self-card">
            <div className="ts-self-top">
              <div className="ts-self-identity">
                <div className="ts-self-title-row">
                  <span className="ts-live-dot" aria-hidden="true" />
                  <h2 className="ts-self-hostname">
                    {status?.selfNode?.hostname || status?.settings.hostname || "huma"}
                  </h2>
                  <span className="ts-pill ts-pill-live">{ts.statusRunning}</span>
                </div>
                <div className="ts-self-meta">
                  {selfIp && (
                    <button
                      type="button"
                      className="ts-ip-chip tabular"
                      title={ts.selfIpLabel}
                      onClick={() => void copyText(selfIp, ts.copiedIpToast)}
                    >
                      <span>{selfIp}</span>
                      <IconCopy size={11} />
                    </button>
                  )}
                  {status?.selfNode?.loginName && (
                    <span className="ts-meta-sep">{status.selfNode.loginName}</span>
                  )}
                  {status?.selfNode?.tailnetName && (
                    <span className="ts-meta-sep">{status.selfNode.tailnetName}</span>
                  )}
                </div>
              </div>

              <div className="ts-self-actions">
                <button
                  type="button"
                  className="ts-quiet-btn"
                  disabled={probing}
                  onClick={handleRefreshPeers}
                >
                  <IconSync size={13} className={probing ? "spin" : undefined} />
                  <span>{probing ? ts.refreshingBtn : ts.refreshPeersBtn}</span>
                </button>

                <button
                  type="button"
                  className="mg-cta-btn"
                  disabled={Boolean(syncingTarget) || onlineHumaPeers.length === 0}
                  onClick={() => void handleSyncPeer()}
                >
                  <IconSync size={13} className={syncingTarget ? "spin" : undefined} />
                  <span>{syncingTarget ? ts.syncingBtn : ts.syncAllBtn}</span>
                </button>

                <button
                  type="button"
                  className="ts-quiet-btn"
                  disabled={disconnecting}
                  onClick={handleDisconnect}
                >
                  <span>{ts.disconnectBtn}</span>
                </button>

                <div className="sp-overflow-wrap" ref={overflowRef}>
                  <button
                    type="button"
                    className="sp-overflow-trigger"
                    aria-label={tr.common.moreActions}
                    aria-expanded={overflowOpen}
                    onClick={() => setOverflowOpen((v) => !v)}
                  >
                    <IconMoreHorizontal size={15} />
                  </button>
                  {overflowOpen && (
                    <div className="sp-overflow-menu" role="menu">
                      <button
                        type="button"
                        role="menuitem"
                        className="sp-overflow-item is-danger"
                        onClick={() => {
                          setOverflowOpen(false);
                          setConfirmLogoutOpen(true);
                        }}
                      >
                        {ts.logoutMenuItem}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            </div>
          </section>

          {/* Discovered Huma Peers */}
          <section className="ts-section">
            <div className="ts-section-head">
              <h3 className="ts-section-title">
                {ts.humaPeersTitle} ({humaPeers.length})
              </h3>
              <span className="ts-section-hint">
                <IconLock size={12} />
                <span>WireGuard E2EE</span>
              </span>
            </div>

            {humaPeers.length === 0 ? (
              <div className="ts-empty-box">
                <div className="ts-empty-title">{ts.humaPeersEmptyTitle}</div>
                <div className="ts-empty-desc">{ts.humaPeersEmptyDesc}</div>
              </div>
            ) : (
              <div className="ts-peer-list">
                {humaPeers.map((peer) => {
                  const peerIp = peer.tailscaleIps[0] ?? "";
                  const peerSyncing =
                    peer.syncing || syncingTarget === peer.id || syncingTarget === "__all__";
                  const activeProg =
                    syncProgress && syncProgress.peerId === peer.id ? syncProgress : null;
                  return (
                    <div key={peer.id} className="ts-peer-row">
                      <div className="ts-peer-main">
                        <div className="ts-peer-title-row">
                          <span
                            className={`ts-dot ${peer.online ? "online" : "offline"}`}
                            aria-hidden="true"
                          />
                          <span className="ts-peer-name">
                            {peer.humaDeviceName || peer.hostname}
                          </span>
                          <span
                            className={`ts-pill ${
                              peer.online
                                ? peer.connectionKind === "direct"
                                  ? "ts-pill-live"
                                  : "ts-pill-blue"
                                : "ts-pill-muted"
                            }`}
                          >
                            {!peer.online
                              ? ts.connOffline
                              : peer.connectionKind === "direct"
                                ? ts.connDirect
                                : ts.connRelay(peer.relay)}
                          </span>
                        </div>

                        <div className="ts-peer-sub tabular">
                          {peerIp && <span>{peerIp}</span>}
                          {peer.latencyMs !== null && peer.latencyMs !== undefined && peer.online && (
                            <span className="ts-meta-sep">{ts.latencyMeta(peer.latencyMs)}</span>
                          )}
                          {peer.humaSessionCount !== null &&
                            peer.humaSessionCount !== undefined && (
                              <span className="ts-meta-sep">
                                {ts.sessionsMeta(peer.humaSessionCount)}
                              </span>
                            )}
                          {peer.lastSyncedAt && (
                            <span className="ts-meta-sep">
                              {ts.lastSyncedMeta(formatRelativeTime(peer.lastSyncedAt, locale))}
                            </span>
                          )}
                        </div>

                        {peerSyncing && activeProg && (
                          <div className="ts-peer-progress">
                            {ts.syncingPeerStage(
                              activeProg.stage,
                              activeProg.completedObjects,
                              activeProg.totalObjects,
                            )}
                          </div>
                        )}
                      </div>

                      <div className="ts-peer-actions">
                        <button
                          type="button"
                          className="ts-quiet-btn"
                          disabled={!peer.online || Boolean(syncingTarget)}
                          onClick={() => void handleSyncPeer(peer)}
                        >
                          <IconSync size={13} className={peerSyncing ? "spin" : undefined} />
                          <span>{peerSyncing ? ts.syncingBtn : ts.syncPeerBtn}</span>
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {otherPeers.length > 0 && (
              <div className="ts-other-peers">
                <button
                  type="button"
                  className="ts-advanced-trigger"
                  aria-expanded={showOtherPeers}
                  onClick={() => setShowOtherPeers((v) => !v)}
                >
                  {showOtherPeers ? <IconChevronDown size={13} /> : <IconChevronRight size={13} />}
                  <span>{ts.otherPeersToggle(otherPeers.length)}</span>
                </button>
                {showOtherPeers && (
                  <div className="ts-other-peer-list">
                    {otherPeers.map((peer) => (
                      <div key={peer.id} className="ts-other-peer-row tabular">
                        <span className={`ts-dot ${peer.online ? "online" : "offline"}`} />
                        <span className="ts-other-peer-name">{peer.hostname}</span>
                        <span className="ts-other-peer-ip">
                          {peer.tailscaleIps[0] ?? peer.dnsName}
                        </span>
                        {peer.os && <span className="ts-other-peer-os">{peer.os}</span>}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </section>

          {/* Mesh & Sync Policy Toggles */}
          <section className="ts-section">
            <div className="ts-section-head">
              <h3 className="ts-section-title">{ts.optionsSectionTitle}</h3>
            </div>
            <div className="ts-policy-list">
              <div className="ts-policy-row">
                <div className="ts-policy-copy">
                  <div className="ts-policy-title">{ts.optInboundTitle}</div>
                  <div className="ts-policy-desc">{ts.optInboundDesc}</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label={ts.optInboundTitle}
                  aria-checked={status?.settings.allowPeerInbound ?? true}
                  disabled={savingSetting === "allowPeerInbound"}
                  className={`mac-switch ${status?.settings.allowPeerInbound ? "checked" : ""}`}
                  onClick={() =>
                    void handleToggleSetting(
                      "allowPeerInbound",
                      !(status?.settings.allowPeerInbound ?? true),
                    )
                  }
                >
                  <span className="mac-switch-thumb" />
                </button>
              </div>

              <div className="ts-policy-row">
                <div className="ts-policy-copy">
                  <div className="ts-policy-title">{ts.optAutoSyncTitle}</div>
                  <div className="ts-policy-desc">{ts.optAutoSyncDesc}</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label={ts.optAutoSyncTitle}
                  aria-checked={status?.settings.autoSync ?? true}
                  disabled={savingSetting === "autoSync"}
                  className={`mac-switch ${status?.settings.autoSync ? "checked" : ""}`}
                  onClick={() =>
                    void handleToggleSetting("autoSync", !(status?.settings.autoSync ?? true))
                  }
                >
                  <span className="mac-switch-thumb" />
                </button>
              </div>

              <div className="ts-policy-row">
                <div className="ts-policy-copy">
                  <div className="ts-policy-title">{ts.optTunnelTitle}</div>
                  <div className="ts-policy-desc">{ts.optTunnelDesc}</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label={ts.optTunnelTitle}
                  aria-checked={status?.settings.tunnelPrivateRemotes ?? true}
                  disabled={savingSetting === "tunnelPrivateRemotes"}
                  className={`mac-switch ${status?.settings.tunnelPrivateRemotes ? "checked" : ""}`}
                  onClick={() =>
                    void handleToggleSetting(
                      "tunnelPrivateRemotes",
                      !(status?.settings.tunnelPrivateRemotes ?? true),
                    )
                  }
                >
                  <span className="mac-switch-thumb" />
                </button>
              </div>
            </div>
            <p className="ts-offline-notice">{ts.offlineNotice}</p>
          </section>
        </>
      )}

      {/* P0 Destructive Confirmation Modal for Logout */}
      {confirmLogoutOpen && (
        <div
          className="sp-confirm-backdrop"
          role="presentation"
          onClick={() => !loggingOut && setConfirmLogoutOpen(false)}
        >
          <div
            className="sp-confirm-modal"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="ts-logout-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 id="ts-logout-modal-title" className="sp-confirm-title">
              {ts.logoutConfirmTitle}
            </h3>
            <p className="sp-confirm-desc">{ts.logoutConfirmDesc}</p>
            <div className="sp-confirm-actions">
              <button
                type="button"
                className="ts-quiet-btn"
                disabled={loggingOut}
                onClick={() => setConfirmLogoutOpen(false)}
              >
                {tr.common.cancel}
              </button>
              <button
                type="button"
                className="ts-danger-btn"
                disabled={loggingOut}
                onClick={handleConfirmLogout}
              >
                {ts.logoutConfirmBtn}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
