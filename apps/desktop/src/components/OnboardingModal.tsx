import { useCallback, useEffect, useRef, useState } from "react";
import { AgentIcon } from "./AgentIcon.tsx";
import {
  HumaBirdMark,
  IconCheck,
  IconExternalLink,
  IconFolder,
  IconShieldCheck,
  IconSync,
  IconX,
} from "./Icons.tsx";
import { filterDetectedAgents, shortenHomePath } from "../lib/agent-icons-data.ts";
import { getHarnessMeta, type TranslationBundle } from "../lib/i18n.ts";
import type {
  AppBootstrap,
  DetectedHarnessInfo,
  HarnessType,
  Locale,
  PermissionPane,
  PermissionsStatusReport,
} from "../lib/types.ts";

type OnboardingStep = 1 | 2 | 3;

export interface OnboardingFinishOptions {
  startDaemon: boolean;
  enableAutostart: boolean;
  destination: "overview" | "remotes";
  pendingHarnessOverrides: Partial<Record<HarnessType, boolean>>;
}

interface OnboardingModalProps {
  open: boolean;
  bootstrap: AppBootstrap | null;
  permissions: PermissionsStatusReport | null;
  harnesses: DetectedHarnessInfo[];
  locale: Locale;
  tr: TranslationBundle;
  onChangeLanguage: (locale: Locale) => Promise<void>;
  onRefreshPermissions: () => Promise<PermissionsStatusReport | null>;
  onOpenPermissionSettings: (pane: PermissionPane) => Promise<void>;
  onScanHarnesses: () => Promise<DetectedHarnessInfo[]>;
  onToggleHarness: (harness: HarnessType, enabled: boolean) => Promise<void>;
  onFinish: (options: OnboardingFinishOptions) => Promise<void>;
  onSkip?: () => Promise<void> | void;
}

export function OnboardingModal({
  open,
  bootstrap,
  permissions,
  harnesses,
  locale,
  tr,
  onChangeLanguage,
  onRefreshPermissions,
  onOpenPermissionSettings,
  onScanHarnesses,
  onToggleHarness,
  onFinish,
  onSkip,
}: OnboardingModalProps) {
  const [step, setStep] = useState<OnboardingStep>(1);
  const [startDaemon, setStartDaemon] = useState(true);
  const [enableAutostart, setEnableAutostart] = useState(false);
  const [checkingPerm, setCheckingPerm] = useState(false);
  const [scanningAgents, setScanningAgents] = useState(false);
  const [finishingDest, setFinishingDest] = useState<"overview" | "remotes" | "skip" | null>(null);
  const [pendingOverrides, setPendingOverrides] = useState<Partial<Record<HarnessType, boolean>>>(
    {},
  );

  const scannedInSessionRef = useRef(false);
  const wasOpenRef = useRef(false);

  // Reset wizard cleanly whenever modal opens
  useEffect(() => {
    if (open && !wasOpenRef.current) {
      setStep(1);
      setStartDaemon(true);
      setEnableAutostart(false);
      setFinishingDest(null);
      setPendingOverrides({});
      scannedInSessionRef.current = false;
    }
    wasOpenRef.current = open;
  }, [open]);

  // Trigger user-initiated Agent scan ONLY upon entering Step 3
  useEffect(() => {
    if (!open || step !== 3 || scannedInSessionRef.current) return;
    scannedInSessionRef.current = true;
    let active = true;
    setScanningAgents(true);
    void onScanHarnesses().finally(() => {
      if (active) setScanningAgents(false);
    });
    return () => {
      active = false;
    };
  }, [open, step, onScanHarnesses]);

  const handleSkip = useCallback(async () => {
    if (finishingDest) return;
    setFinishingDest("skip");
    try {
      if (onSkip) {
        await onSkip();
      } else {
        await onFinish({
          startDaemon: true,
          enableAutostart: false,
          destination: "overview",
          pendingHarnessOverrides: {},
        });
      }
    } finally {
      setFinishingDest(null);
    }
  }, [finishingDest, onFinish, onSkip]);

  // Esc key always exits Onboarding cleanly (never trap user on Step 1)
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void handleSkip();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, handleSkip]);

  if (!open) return null;

  const platform = permissions?.platform ?? bootstrap?.platform ?? "macos";
  const isMac = platform === "macos";
  const fdaGranted = permissions?.fullDiskAccess === "granted";
  const humaHomeRaw = bootstrap?.humaHome ?? "~/.huma";
  const humaHome = shortenHomePath(humaHomeRaw, humaHomeRaw);
  const initialized = Boolean(bootstrap?.initialized);
  const om = tr.onboardingModal;

  const stepItems: Array<{ id: OnboardingStep; label: string }> = [
    { id: 1, label: om.steps.welcome },
    { id: 2, label: om.steps.permissions },
    { id: 3, label: om.steps.agents },
  ];

  const handleRecheckPermissions = async () => {
    setCheckingPerm(true);
    try {
      await onRefreshPermissions();
    } finally {
      setCheckingPerm(false);
    }
  };

  const handleManualRescan = async () => {
    setScanningAgents(true);
    try {
      await onScanHarnesses();
    } finally {
      setScanningAgents(false);
    }
  };

  const handleHarnessSwitch = async (harness: HarnessType, enabled: boolean) => {
    if (initialized) {
      await onToggleHarness(harness, enabled);
      return;
    }
    // Store locally until completeOnboarding runs init_huma
    setPendingOverrides((prev) => ({ ...prev, [harness]: enabled }));
  };

  const handleComplete = async (destination: "overview" | "remotes") => {
    if (finishingDest) return;
    setFinishingDest(destination);
    try {
      await onFinish({
        startDaemon,
        enableAutostart,
        destination,
        pendingHarnessOverrides: pendingOverrides,
      });
    } finally {
      setFinishingDest(null);
    }
  };

  const detectedAgents = filterDetectedAgents(harnesses);

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="huma-onboarding-title"
    >
      <div className="onboarding-modal" onClick={(e) => e.stopPropagation()}>
        {/* Crisp 3-step indicator + always-reachable Skip & Close controls */}
        <div className="onboarding-header chrome">
          <nav className="onboarding-stepper" aria-label="Onboarding steps">
            {stepItems.map((item, idx) => {
              const isDone = step > item.id;
              const isCurrent = step === item.id;
              const canJumpBack = isDone && !finishingDest;
              return (
                <div key={item.id} className="onboarding-step-wrap">
                  <button
                    type="button"
                    className={`onboarding-step-item ${
                      isCurrent ? "active" : isDone ? "done" : ""
                    }`}
                    disabled={!canJumpBack}
                    aria-current={isCurrent ? "step" : undefined}
                    onClick={() => {
                      if (canJumpBack) setStep(item.id);
                    }}
                  >
                    <span className="onboarding-step-mark" aria-hidden="true">
                      {isDone ? (
                        <IconCheck size={10} />
                      ) : (
                        <span className="onboarding-step-dot" />
                      )}
                    </span>
                    <span>{item.label}</span>
                  </button>
                  {idx < stepItems.length - 1 && (
                    <span className="onboarding-step-sep" aria-hidden="true" />
                  )}
                </div>
              );
            })}
          </nav>

          <button
            type="button"
            className="icon-btn plain onboarding-close-btn"
            disabled={Boolean(finishingDest)}
            onClick={() => void handleSkip()}
            title={`${om.skipSetup} (Esc)`}
            aria-label={om.skipSetupAria}
          >
            <IconX size={13} />
          </button>
        </div>

        {/* Scrollable Step Body */}
        <div className="onboarding-body">
          {/* Step 1: Welcome & Privacy Transparency */}
          {step === 1 && (
            <div className="onboarding-step-content">
              <div className="onboarding-hero">
                <div className="onboarding-mark" aria-hidden="true">
                  <HumaBirdMark size={26} />
                </div>
                <div style={{ minWidth: 0 }}>
                  <h2 id="huma-onboarding-title" className="onboarding-title">
                    {om.welcomeTitle}
                  </h2>
                  <p className="onboarding-desc">{om.welcomeDesc}</p>
                </div>
              </div>

              {/* Language Selector */}
              <div className="onboard-section-list">
                <div className="onboard-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <div className="onboard-row-title">{om.languageLabel}</div>
                    <div className="onboard-row-sub">{om.languageHint}</div>
                  </div>
                  <div className="segmented chrome">
                    <button
                      type="button"
                      className={`seg-btn ${locale === "zh-CN" ? "active" : ""}`}
                      onClick={() => void onChangeLanguage("zh-CN")}
                    >
                      简体中文
                    </button>
                    <button
                      type="button"
                      className={`seg-btn ${locale === "en" ? "active" : ""}`}
                      onClick={() => void onChangeLanguage("en")}
                    >
                      English
                    </button>
                  </div>
                </div>
              </div>

              {/* Privacy Transparency Table */}
              <div className="privacy-table">
                <div className="privacy-col">
                  <div className="privacy-col-head">
                    <span style={{ color: "var(--green)", display: "inline-flex" }}>
                      <IconFolder size={13} />
                    </span>
                    <span>{om.readsHeading}</span>
                  </div>
                  <ul className="privacy-list">
                    {om.readsItems.map((line) => (
                      <li key={line}>
                        <span className="privacy-bullet ok" aria-hidden="true">
                          <IconCheck size={10} />
                        </span>
                        <span>{line}</span>
                      </li>
                    ))}
                  </ul>
                </div>

                <div className="privacy-col">
                  <div className="privacy-col-head">
                    <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                      <IconShieldCheck size={13} />
                    </span>
                    <span>{om.neverHeading}</span>
                  </div>
                  <ul className="privacy-list">
                    {om.neverItems.map((line) => (
                      <li key={line}>
                        <span className="privacy-bullet off" aria-hidden="true">
                          <IconX size={8} />
                        </span>
                        <span>{line}</span>
                      </li>
                    ))}
                  </ul>
                </div>
              </div>

              <div className="onboarding-footnote">
                <IconShieldCheck size={13} />
                <span>{om.zeroServerNote}</span>
              </div>
            </div>
          )}

          {/* Step 2: Compliant System Permissions Guide */}
          {step === 2 && (
            <div className="onboarding-step-content">
              <div>
                <h2 id="huma-onboarding-title" className="onboarding-title">
                  {om.permTitle}
                </h2>
                <p className="onboarding-desc">
                  {isMac ? om.permSubtitleMac : om.permSubtitleOther}
                </p>
              </div>

              {isMac ? (
                <div className="onboard-section-list">
                  <div className="onboard-row onboard-row-stack">
                    <div className="onboard-row-head">
                      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 7 }}>
                        <span className="onboard-row-title">{om.fdaTitle}</span>
                        <span className="pill">{om.fdaOptionalBadge}</span>
                        <span className={`pill ${fdaGranted ? "pill-green" : ""}`}>
                          <span
                            className={`status-dot ${fdaGranted ? "green" : "muted"}`}
                            style={{ width: 6, height: 6 }}
                          />
                          <span>{fdaGranted ? om.fdaGranted : om.fdaNotGranted}</span>
                        </span>
                      </div>
                      <button
                        type="button"
                        className="btn btn-sm chrome"
                        onClick={() => void handleRecheckPermissions()}
                        disabled={checkingPerm}
                      >
                        <IconSync size={11} className={checkingPerm ? "spin" : undefined} />
                        <span>{checkingPerm ? om.fdaRechecking : om.fdaRecheck}</span>
                      </button>
                    </div>

                    <p className="onboard-explain">{om.fdaExplain}</p>

                    <ol className="fda-guide-list">
                      {om.fdaSteps.map((guideLine) => (
                        <li key={guideLine}>{guideLine}</li>
                      ))}
                    </ol>

                    <div className="fda-action-bar">
                      <button
                        type="button"
                        className="btn btn-primary chrome"
                        onClick={() => void onOpenPermissionSettings("fullDiskAccess")}
                      >
                        <IconExternalLink size={12} />
                        <span>{om.fdaOpenBtn}</span>
                      </button>
                    </div>

                    <div className="onboard-subtle-note">{om.fdaReopenNote}</div>
                  </div>
                </div>
              ) : (
                <div className="onboard-section-list">
                  <div className="onboard-row onboard-row-stack">
                    <div style={{ display: "flex", alignItems: "center", gap: 7 }}>
                      <span style={{ color: "var(--green)", display: "inline-flex" }}>
                        <IconShieldCheck size={14} />
                      </span>
                      <span className="onboard-row-title">{om.nonMacStorageTitle}</span>
                    </div>
                    <p className="onboard-explain">{om.nonMacStorageDesc}</p>
                  </div>
                </div>
              )}

              {/* Explicit Opt-In Toggles (Unified Accessible Switches) */}
              <div className="onboard-section-list">
                <div className="onboard-row">
                  <div>
                    <div className="onboard-row-title">{om.optStartDaemon}</div>
                    <div className="onboard-row-sub">{om.optStartDaemonDesc}</div>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={startDaemon}
                    aria-label={om.optStartDaemon}
                    className={`mac-switch ${startDaemon ? "on" : ""} chrome`}
                    onClick={() => setStartDaemon((v) => !v)}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>

                <div className="onboard-row">
                  <div>
                    <div className="onboard-row-title">{om.optAutostart}</div>
                    <div className="onboard-row-sub">{om.optAutostartDesc}</div>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={enableAutostart}
                    aria-label={om.optAutostart}
                    className={`mac-switch ${enableAutostart ? "on" : ""} chrome`}
                    onClick={() => setEnableAutostart((v) => !v)}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>
              </div>
            </div>
          )}

          {/* Step 3: User-Initiated Agent Scan & Finish */}
          {step === 3 && (
            <div className="onboarding-step-content">
              <div className="onboard-row-head" style={{ alignItems: "flex-start" }}>
                <div>
                  <h2 id="huma-onboarding-title" className="onboarding-title">
                    {om.agentsTitle}
                  </h2>
                  <p className="onboarding-desc">{om.agentsDesc}</p>
                </div>
                <button
                  type="button"
                  className="btn btn-sm chrome"
                  onClick={() => void handleManualRescan()}
                  disabled={scanningAgents || Boolean(finishingDest)}
                >
                  <IconSync size={11} className={scanningAgents ? "spin" : undefined} />
                  <span>{om.rescanAgents}</span>
                </button>
              </div>

              {!scanningAgents && detectedAgents.length > 0 && (
                <div className="tabular" style={{ fontSize: 12, color: "var(--muted)" }}>
                  {om.detectedOnlySummary(detectedAgents.length)}
                </div>
              )}

              <div className="onboard-section-list onboard-agent-list">
                {scanningAgents && detectedAgents.length === 0 ? (
                  <div className="onboard-row" style={{ justifyContent: "center", padding: "22px 14px" }}>
                    <div style={{ display: "inline-flex", alignItems: "center", gap: 8, color: "var(--muted)" }}>
                      <IconSync size={13} className="spin" />
                      <span>{om.scanningAgents}</span>
                    </div>
                  </div>
                ) : detectedAgents.length === 0 ? (
                  <div className="onboard-row" style={{ justifyContent: "center", padding: "20px 14px", color: "var(--muted)", fontSize: 12 }}>
                    {om.noDetectedAgents}
                  </div>
                ) : (
                  detectedAgents.map((agent) => {
                    const vis = getHarnessMeta(agent.harness);
                    const effectiveEnabled =
                      pendingOverrides[agent.harness] ?? agent.enabled;
                    const pathTip = agent.dataDir
                      ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                      : undefined;
                    return (
                      <div
                        key={agent.harness}
                        className="onboard-row"
                        title={pathTip}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 11, minWidth: 0 }}>
                          <AgentIcon harness={agent.harness} variant="badge" size={20} />
                          <span className="onboard-row-title truncate">
                            {agent.displayName || vis.displayName}
                          </span>
                        </div>
                        <button
                          type="button"
                          role="switch"
                          aria-checked={effectiveEnabled}
                          aria-label={agent.displayName || vis.displayName}
                          className={`mac-switch ${effectiveEnabled ? "on" : ""} chrome`}
                          disabled={Boolean(finishingDest)}
                          onClick={() =>
                            void handleHarnessSwitch(agent.harness, !effectiveEnabled)
                          }
                        >
                          <span className="mac-switch-thumb" />
                        </button>
                      </div>
                    );
                  })
                )}
              </div>

              <div className="onboarding-footnote mono">
                <IconFolder size={13} />
                <span>
                  {initialized ? om.initAlreadyReady(humaHome) : om.initWillCreate(humaHome)}
                </span>
              </div>
            </div>
          )}
        </div>

        {/* Footer Actions — Unmistakable Skip on Step 1 + Back/Continue/Finish */}
        <div className="onboarding-footer">
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            {step > 1 ? (
              <button
                type="button"
                className="btn btn-ghost chrome"
                disabled={Boolean(finishingDest)}
                onClick={() => setStep((s) => (s === 3 ? 2 : 1))}
              >
                {om.back}
              </button>
            ) : (
              <button
                type="button"
                className="btn btn-ghost chrome"
                disabled={Boolean(finishingDest)}
                onClick={() => void handleSkip()}
                aria-label={om.skipSetupAria}
              >
                {finishingDest === "skip" ? om.finishing : om.skipSetup}
              </button>
            )}
          </div>

          <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
            {step === 1 && (
              <button
                type="button"
                className="btn btn-primary chrome"
                disabled={Boolean(finishingDest)}
                onClick={() => setStep(2)}
              >
                {om.continueBtn}
              </button>
            )}

            {step === 2 && (
              <>
                <button
                  type="button"
                  className="btn btn-ghost chrome"
                  disabled={Boolean(finishingDest)}
                  onClick={() => setStep(3)}
                >
                  {om.skipAuth}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  disabled={Boolean(finishingDest)}
                  onClick={() => setStep(3)}
                >
                  {om.continueBtn}
                </button>
              </>
            )}

            {step === 3 && (
              <>
                <button
                  type="button"
                  className="btn chrome"
                  disabled={Boolean(finishingDest)}
                  onClick={() => void handleComplete("remotes")}
                >
                  {finishingDest === "remotes" ? om.finishing : om.finishRemotes}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  disabled={Boolean(finishingDest)}
                  onClick={() => void handleComplete("overview")}
                >
                  {finishingDest === "overview" ? om.finishing : om.finishOverview}
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
