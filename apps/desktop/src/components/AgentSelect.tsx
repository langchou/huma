import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getHarnessMeta } from "../lib/i18n.ts";
import type { DetectedHarnessInfo, HarnessType } from "../lib/types.ts";
import { AgentIcon } from "./AgentIcon.tsx";
import { IconCheck, IconChevronDown, IconLayers } from "./Icons.tsx";

export interface AgentSelectProps {
  value: HarnessType | "all";
  agents: DetectedHarnessInfo[];
  countsByAgent: Readonly<Record<string, number>>;
  totalCount: number;
  allLabel: string;
  ariaLabel: string;
  onChange: (value: HarnessType | "all") => void;
}

interface SelectOption {
  value: HarnessType | "all";
  label: string;
  count: number;
}

export function AgentSelect({
  value,
  agents,
  countsByAgent,
  totalCount,
  allLabel,
  ariaLabel,
  onChange,
}: AgentSelectProps) {
  const [open, setOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  const [alignRight, setAlignRight] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const prevOpenRef = useRef(false);
  const listboxId = useId();

  const options = useMemo<SelectOption[]>(() => {
    const items: SelectOption[] = [
      { value: "all", label: allLabel, count: totalCount },
    ];
    for (const agent of agents) {
      const vis = getHarnessMeta(agent.harness);
      items.push({
        value: agent.harness,
        label: agent.displayName || vis.displayName,
        count: countsByAgent[agent.harness] ?? 0,
      });
    }
    // Preserve current selection label if selected externally even if list is temporarily empty
    if (value !== "all" && !items.some((opt) => opt.value === value)) {
      const vis = getHarnessMeta(value);
      items.push({
        value,
        label: vis.displayName,
        count: countsByAgent[value] ?? 0,
      });
    }
    return items;
  }, [agents, allLabel, countsByAgent, totalCount, value]);

  const selectedOption =
    options.find((opt) => opt.value === value) ?? options[0];

  // Reset highlighted option ONLY on open transition (never clobber keyboard navigation during
  // background daemon polls that refresh `options`), and anchor right when near the right edge.
  useLayoutEffect(() => {
    const justOpened = open && !prevOpenRef.current;
    prevOpenRef.current = open;
    if (!justOpened) return;

    const idx = Math.max(
      0,
      options.findIndex((opt) => opt.value === value),
    );
    setActiveIndex(idx);

    const rootEl = rootRef.current;
    if (rootEl) {
      const rect = rootEl.getBoundingClientRect();
      const workspace = rootEl.closest(".workspace");
      const bounds = workspace?.getBoundingClientRect();
      const containerRight = bounds ? bounds.right : window.innerWidth;
      const containerLeft = bounds ? bounds.left : 0;
      const popoverMaxWidth = 280;
      const overflowsRight = containerRight - rect.left < popoverMaxWidth;
      const fitsLeftFromRightEdge = rect.right - containerLeft >= popoverMaxWidth;
      setAlignRight(overflowsRight && fitsLeftFromRightEdge);
    }
  }, [open, options, value]);

  // Clamp activeIndex only if options shrink while open
  useEffect(() => {
    if (!open) return;
    setActiveIndex((prev) => (prev >= options.length ? Math.max(0, options.length - 1) : prev));
  }, [open, options.length]);

  // Close cleanly on outside click or Escape key
  useEffect(() => {
    if (!open) return;

    const handlePointerDown = (ev: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(ev.target as Node)) {
        setOpen(false);
      }
    };

    const handleKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        ev.preventDefault();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };

    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  // Keep active option visible inside scrollable popover
  useEffect(() => {
    if (!open || !listRef.current) return;
    const item = listRef.current.querySelector<HTMLElement>(
      `[data-option-index="${activeIndex}"]`,
    );
    item?.scrollIntoView({ block: "nearest" });
  }, [open, activeIndex]);

  const commitSelection = (nextValue: HarnessType | "all") => {
    onChange(nextValue);
    setOpen(false);
    triggerRef.current?.focus();
  };

  const handleKeyNavigation = (ev: React.KeyboardEvent) => {
    if (!open) {
      if (ev.key === "ArrowDown" || ev.key === "ArrowUp" || ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        setOpen(true);
      }
      return;
    }

    switch (ev.key) {
      case "ArrowDown":
        ev.preventDefault();
        setActiveIndex((idx) => (idx + 1) % options.length);
        break;
      case "ArrowUp":
        ev.preventDefault();
        setActiveIndex((idx) => (idx - 1 + options.length) % options.length);
        break;
      case "Home":
        ev.preventDefault();
        setActiveIndex(0);
        break;
      case "End":
        ev.preventDefault();
        setActiveIndex(options.length - 1);
        break;
      case "Enter":
      case " ": {
        ev.preventDefault();
        const opt = options[activeIndex];
        if (opt) commitSelection(opt.value);
        break;
      }
      case "Tab":
        setOpen(false);
        break;
    }
  };

  const activeOptionId =
    open && options[activeIndex] ? `${listboxId}-option-${activeIndex}` : undefined;

  return (
    <div
      ref={rootRef}
      className={`agent-select chrome ${open ? "open" : ""}`}
      onKeyDown={handleKeyNavigation}
    >
      <button
        ref={triggerRef}
        type="button"
        className="agent-select-trigger"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listboxId : undefined}
        aria-activedescendant={activeOptionId}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="agent-select-trigger-main">
          {selectedOption.value === "all" ? (
            <span className="agent-select-all-glyph" aria-hidden="true">
              <IconLayers size={13} />
            </span>
          ) : (
            <AgentIcon harness={selectedOption.value} variant="bare" size={14} />
          )}
          <span className="agent-select-label truncate">{selectedOption.label}</span>
          <span className="agent-select-count tabular">{selectedOption.count}</span>
        </span>
        <span className={`agent-select-chevron ${open ? "flipped" : ""}`} aria-hidden="true">
          <IconChevronDown size={12} />
        </span>
      </button>

      {open && (
        <div
          ref={listRef}
          id={listboxId}
          role="listbox"
          aria-label={ariaLabel}
          className={`agent-select-popover ${alignRight ? "align-right" : "align-left"}`}
        >
          {options.map((opt, idx) => {
            const isSelected = opt.value === value;
            const isActive = idx === activeIndex;
            const optionId = `${listboxId}-option-${idx}`;
            return (
              <div key={opt.value} role="presentation">
                <button
                  id={optionId}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  data-option-index={idx}
                  className={`agent-select-option ${isSelected ? "selected" : ""} ${
                    isActive ? "active" : ""
                  }`}
                  onMouseEnter={() => setActiveIndex(idx)}
                  onClick={() => commitSelection(opt.value)}
                >
                  <span className="agent-select-option-main">
                    {opt.value === "all" ? (
                      <span className="agent-select-all-glyph" aria-hidden="true">
                        <IconLayers size={13} />
                      </span>
                    ) : (
                      <AgentIcon harness={opt.value} variant="bare" size={14} />
                    )}
                    <span className="truncate">{opt.label}</span>
                  </span>
                  <span className="agent-select-option-meta">
                    <span className="agent-select-count tabular">{opt.count}</span>
                    <span className="agent-select-check" aria-hidden="true">
                      {isSelected ? <IconCheck size={12} /> : null}
                    </span>
                  </span>
                </button>
                {idx === 0 && options.length > 1 && (
                  <div className="agent-select-divider" role="separator" />
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
