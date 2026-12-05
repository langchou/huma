import {
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { getHarnessMeta } from "../lib/i18n.ts";
import type { DetectedHarnessInfo, HarnessType } from "../lib/types.ts";
import { AgentIcon } from "./AgentIcon.tsx";
import { IconCheck, IconChevronDown, IconLayers, IconSearch, IconX } from "./Icons.tsx";

export interface AgentSelectProps {
  value: HarnessType | "all";
  agents: DetectedHarnessInfo[];
  countsByAgent: Readonly<Record<string, number>>;
  totalCount: number;
  allLabel: string;
  ariaLabel: string;
  onChange: (value: HarnessType | "all") => void;
  /** Enable inline search filtering at the top of the dropdown panel (scales cleanly to 34+ agents). */
  searchable?: boolean;
  /** Placeholder text for the inline search input when `searchable` is true. */
  searchPlaceholder?: string;
  /** Empty-match message when search yields 0 agents. */
  emptySearchLabel?: string;
  /** Visual styling variant: `"default"` for Desktop pages, `"popover"` for the 368x468 Menubar Popover. */
  variant?: "default" | "popover";
  /** Optional custom icon rendered for the `"all"` option (defaults to `<IconLayers />`). */
  allIcon?: ReactNode;
  /** Optional secondary pill text shown on the trigger (e.g. `"10 个 Agent"`). Defaults to selected option count. */
  triggerMeta?: string;
  /** Optional max height (in px) for the scrollable options list inside the dropdown menu. */
  maxHeight?: number;
  /** Optional extra CSS class on the root container. */
  className?: string;
}

export interface AgentSelectOption {
  value: HarnessType | "all";
  label: string;
  count: number;
  searchText: string;
}

/**
 * Pure filter helper for searchable `AgentSelect` matching against both localized display names
 * and canonical harness slugs (case-insensitive substring match).
 */
export function filterAgentSelectOptions(
  options: ReadonlyArray<AgentSelectOption>,
  query: string,
): AgentSelectOption[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...options];
  return options.filter((opt) => opt.searchText.includes(q));
}

export function AgentSelect({
  value,
  agents,
  countsByAgent,
  totalCount,
  allLabel,
  ariaLabel,
  onChange,
  searchable = false,
  searchPlaceholder = "Search agents…",
  emptySearchLabel = "No matching agents",
  variant = "default",
  allIcon,
  triggerMeta,
  maxHeight,
  className,
}: AgentSelectProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const [alignRight, setAlignRight] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const prevOpenRef = useRef(false);
  const listboxId = useId();

  const options = useMemo<AgentSelectOption[]>(() => {
    const items: AgentSelectOption[] = [
      {
        value: "all",
        label: allLabel,
        count: totalCount,
        searchText: `${allLabel} all overview 总览 全部`.toLowerCase(),
      },
    ];
    for (const agent of agents) {
      const vis = getHarnessMeta(agent.harness);
      const label = agent.displayName || vis.displayName;
      items.push({
        value: agent.harness,
        label,
        count: countsByAgent[agent.harness] ?? 0,
        searchText: `${label} ${agent.harness} ${vis.displayName}`.toLowerCase(),
      });
    }
    // Preserve current selection label if selected externally even if list is temporarily empty
    if (value !== "all" && !items.some((opt) => opt.value === value)) {
      const vis = getHarnessMeta(value);
      items.push({
        value,
        label: vis.displayName,
        count: countsByAgent[value] ?? 0,
        searchText: `${vis.displayName} ${value}`.toLowerCase(),
      });
    }
    return items;
  }, [agents, allLabel, countsByAgent, totalCount, value]);

  const filteredOptions = useMemo(
    () => (searchable ? filterAgentSelectOptions(options, query) : options),
    [options, query, searchable],
  );

  const selectedOption = options.find((opt) => opt.value === value) ?? options[0];

  // Reset search & highlighted option ONLY on open transition (never clobber keyboard navigation during
  // background daemon polls that refresh `options`), and anchor right when near the right edge.
  useLayoutEffect(() => {
    const justOpened = open && !prevOpenRef.current;
    const justClosed = !open && prevOpenRef.current;
    prevOpenRef.current = open;

    if (justClosed) {
      setQuery("");
      return;
    }
    if (!justOpened) return;

    setQuery("");
    const idx = Math.max(
      0,
      options.findIndex((opt) => opt.value === value),
    );
    setActiveIndex(idx);

    if (variant === "popover") {
      setAlignRight(false);
      return;
    }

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
  }, [open, options, value, variant]);

  // Focus inline search box right when searchable dropdown opens
  useEffect(() => {
    if (!open || !searchable) return;
    const frame = requestAnimationFrame(() => {
      searchInputRef.current?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [open, searchable]);

  // Clamp activeIndex if filtered options shrink while open
  useEffect(() => {
    if (!open) return;
    setActiveIndex((prev) => {
      if (filteredOptions.length === 0) return 0;
      return prev >= filteredOptions.length ? filteredOptions.length - 1 : prev;
    });
  }, [open, filteredOptions.length]);

  // Close cleanly on outside click or Escape key (stop propagation so Popover Esc doesn't hide window)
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
        ev.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };

    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown, true);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [open]);

  // Keep active option visible inside scrollable popover list
  useEffect(() => {
    if (!open || !listRef.current || filteredOptions.length === 0) return;
    const item = listRef.current.querySelector<HTMLElement>(
      `[data-option-index="${activeIndex}"]`,
    );
    item?.scrollIntoView({ block: "nearest" });
  }, [open, activeIndex, filteredOptions.length]);

  const commitSelection = (nextValue: HarnessType | "all") => {
    onChange(nextValue);
    setOpen(false);
    setQuery("");
    triggerRef.current?.focus();
  };

  const handleKeyNavigation = (ev: React.KeyboardEvent) => {
    const isSearchInput =
      ev.target instanceof HTMLInputElement || ev.target instanceof HTMLTextAreaElement;

    if (!open) {
      if (ev.key === "ArrowDown" || ev.key === "ArrowUp" || ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        setOpen(true);
      }
      return;
    }

    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
      return;
    }

    switch (ev.key) {
      case "ArrowDown":
        ev.preventDefault();
        if (filteredOptions.length > 0) {
          setActiveIndex((idx) => (idx + 1) % filteredOptions.length);
        }
        break;
      case "ArrowUp":
        ev.preventDefault();
        if (filteredOptions.length > 0) {
          setActiveIndex((idx) => (idx - 1 + filteredOptions.length) % filteredOptions.length);
        }
        break;
      case "Home":
        if (isSearchInput) return;
        ev.preventDefault();
        setActiveIndex(0);
        break;
      case "End":
        if (isSearchInput) return;
        ev.preventDefault();
        setActiveIndex(Math.max(0, filteredOptions.length - 1));
        break;
      case "Enter": {
        ev.preventDefault();
        const opt = filteredOptions[activeIndex];
        if (opt) commitSelection(opt.value);
        break;
      }
      case " ": {
        if (isSearchInput) return;
        ev.preventDefault();
        const opt = filteredOptions[activeIndex];
        if (opt) commitSelection(opt.value);
        break;
      }
      case "Tab":
        setOpen(false);
        break;
    }
  };

  const activeOptionId =
    open && filteredOptions[activeIndex] ? `${listboxId}-option-${activeIndex}` : undefined;

  const renderAllGlyph = () => (
    <span className="agent-select-all-glyph" aria-hidden="true">
      {allIcon ?? <IconLayers size={13} />}
    </span>
  );

  const rootClassName = [
    "agent-select",
    "chrome",
    variant === "popover" ? "is-popover" : "",
    open ? "open" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");

  const triggerPillText =
    triggerMeta !== undefined ? triggerMeta : String(selectedOption.count);

  return (
    <div ref={rootRef} className={rootClassName} onKeyDown={handleKeyNavigation}>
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
            renderAllGlyph()
          ) : (
            <AgentIcon harness={selectedOption.value} variant="bare" size={14} />
          )}
          <span className="agent-select-label truncate">{selectedOption.label}</span>
          {triggerMeta !== undefined ? (
            <span className="agent-select-meta tabular">{triggerPillText}</span>
          ) : (
            <span className="agent-select-count tabular">{triggerPillText}</span>
          )}
        </span>
        <span className={`agent-select-chevron ${open ? "flipped" : ""}`} aria-hidden="true">
          <IconChevronDown size={12} />
        </span>
      </button>

      {open && (
        <div
          className={`agent-select-popover ${alignRight ? "align-right" : "align-left"}${
            variant === "popover" ? " is-popover" : ""
          }${searchable ? " is-searchable" : ""}`}
        >
          {searchable && (
            <div className="agent-select-search">
              <IconSearch size={12} className="agent-select-search-icon" aria-hidden="true" />
              <input
                ref={searchInputRef}
                type="text"
                className="agent-select-search-input"
                value={query}
                onChange={(e) => {
                  setQuery(e.target.value);
                  setActiveIndex(0);
                }}
                placeholder={searchPlaceholder}
                aria-label={searchPlaceholder}
                aria-controls={listboxId}
                aria-activedescendant={activeOptionId}
                spellCheck={false}
                autoComplete="off"
              />
              {query.length > 0 && (
                <button
                  type="button"
                  className="agent-select-search-clear"
                  tabIndex={-1}
                  aria-label="Clear search"
                  onClick={() => {
                    setQuery("");
                    setActiveIndex(0);
                    searchInputRef.current?.focus();
                  }}
                >
                  <IconX size={10} />
                </button>
              )}
            </div>
          )}

          <div
            ref={listRef}
            id={listboxId}
            role="listbox"
            aria-label={ariaLabel}
            className="agent-select-list"
            style={maxHeight ? { maxHeight: `${maxHeight}px` } : undefined}
          >
            {filteredOptions.length === 0 ? (
              <div className="agent-select-empty" role="status">
                {emptySearchLabel}
              </div>
            ) : (
              filteredOptions.map((opt, idx) => {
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
                          renderAllGlyph()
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
                    {opt.value === "all" && filteredOptions.length > 1 && (
                      <div className="agent-select-divider" role="separator" />
                    )}
                  </div>
                );
              })
            )}
          </div>
        </div>
      )}
    </div>
  );
}
