import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from "react";
import { buildConcaveShellPaths } from "../lib/activity.ts";

export interface ConcaveShellProps {
  /** True on macOS for seamless zero-gap top menu-bar concave ear docking. */
  docked: boolean;
  /** Concave ear flare width on left & right top edges (default 10px). */
  shoulder?: number;
  /** Bottom corner radius (default 18px). */
  bottomRadius?: number;
  children: ReactNode;
}

const DEFAULT_DOCKED_WIDTH = 368;
const DEFAULT_DOCKED_HEIGHT = 452;

/**
 * Precision obsidian/alabaster glass container for the macOS menubar dropdown popover.
 *
 * When `docked` is true (macOS):
 * - Spans full width at `y = 0` so the top edge docks flush (`gap = 0`) into the menu bar
 * - Flares cleanly via 10px concave quadratic shoulders (`Q 10,0 10,10` & mirror right)
 * - Renders a responsive SVG obsidian/alabaster fill + ambient radial glow + open 1px
 *   luminous hairline rim along sides & bottom (ZERO top stroke!) + organic drop-shadow
 * - Clips frosted `backdrop-filter` glass strictly inside the concave silhouette
 *
 * When `docked` is false (Windows / Linux):
 * - Falls back cleanly to a 16px rounded floating glass card without top ears.
 */
export function ConcaveShell({
  docked,
  shoulder = 10,
  bottomRadius = 18,
  children,
}: ConcaveShellProps) {
  const shellRef = useRef<HTMLDivElement | null>(null);
  const [size, setSize] = useState<{ width: number; height: number }>({
    width: DEFAULT_DOCKED_WIDTH,
    height: DEFAULT_DOCKED_HEIGHT,
  });
  const uid = useId().replace(/:/g, "");

  useEffect(() => {
    if (!docked) return;
    const node = shellRef.current;
    if (!node) return;

    const measure = () => {
      const rect = node.getBoundingClientRect();
      const w = Math.round(rect.width);
      const h = Math.round(rect.height);
      if (w >= 64 && h >= 64) {
        setSize((prev) => (prev.width === w && prev.height === h ? prev : { width: w, height: h }));
      }
    };

    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [docked]);

  const geom = useMemo(
    () => buildConcaveShellPaths(size.width, size.height, shoulder, bottomRadius),
    [size.width, size.height, shoulder, bottomRadius],
  );

  const bgGradId = `pop-bg-${uid}`;
  const glowGradId = `pop-glow-${uid}`;
  const sheenGradId = `pop-sheen-${uid}`;
  const strokeGradId = `pop-stroke-${uid}`;
  const innerSheenGradId = `pop-inner-sheen-${uid}`;
  const shadowBlurId = `pop-shadow-blur-${uid}`;
  const shadowMaskId = `pop-shadow-mask-${uid}`;
  const shadowApron = 16;
  const shadowCanvasHeight = geom.height + shadowApron;
  const shadowClipTop = geom.shoulder + 2;
  const ir = Math.max(1, geom.bottomRadius - 1.5);
  const innerSheenPath = [
    `M ${geom.shoulder + 1.5},${geom.shoulder + 2}`,
    `L ${geom.shoulder + 1.5},${geom.height - geom.bottomRadius}`,
    `A ${ir},${ir} 0 0 0 ${geom.shoulder + geom.bottomRadius},${geom.height - 1.5}`,
    `L ${geom.width - geom.shoulder - geom.bottomRadius},${geom.height - 1.5}`,
    `A ${ir},${ir} 0 0 0 ${geom.width - geom.shoulder - 1.5},${geom.height - geom.bottomRadius}`,
    `L ${geom.width - geom.shoulder - 1.5},${geom.shoulder + 2}`,
  ].join(" ");

  if (!docked) {
    return (
      <div className="popover-viewport is-floating chrome">
        <div ref={shellRef} className="popover-shell is-floating">
          <div className="pop-shell-content">{children}</div>
        </div>
      </div>
    );
  }

  return (
    <div className="popover-viewport is-docked chrome">
      <div ref={shellRef} className="popover-shell is-docked">
        {/* Downward-only ambient drop shadow strictly below the top concave ears (zero ear smudge,
            punched out over the translucent glass interior so behind-window vibrancy stays pure) */}
        <svg
          className="pop-shell-shadow"
          width={geom.width}
          height={shadowCanvasHeight}
          viewBox={`0 0 ${geom.width} ${shadowCanvasHeight}`}
          fill="none"
          aria-hidden="true"
        >
          <defs>
            <filter id={shadowBlurId} x="-15%" y="-15%" width="130%" height="130%">
              <feGaussianBlur in="SourceGraphic" stdDeviation="4.5" />
            </filter>
            <mask
              id={shadowMaskId}
              maskUnits="userSpaceOnUse"
              x="0"
              y="0"
              width={geom.width}
              height={shadowCanvasHeight}
            >
              <rect
                x="0"
                y={shadowClipTop}
                width={geom.width}
                height={Math.max(0, shadowCanvasHeight - shadowClipTop)}
                fill="white"
              />
              <path d={geom.fillPath} fill="black" />
            </mask>
          </defs>
          <g mask={`url(#${shadowMaskId})`}>
            <rect
              x={geom.shoulder + 2}
              y={geom.shoulder + 16}
              width={Math.max(16, geom.bodyWidth - 4)}
              height={Math.max(16, geom.height - geom.shoulder - 11)}
              rx={geom.bottomRadius}
              ry={geom.bottomRadius}
              fill="var(--pop-shadow-fill)"
              filter={`url(#${shadowBlurId})`}
            />
          </g>
        </svg>

        {/* Backplate SVG: translucent smoked/frosted glass tint layered over native NSVisualEffectView */}
        <svg
          className="pop-shell-svg"
          width={geom.width}
          height={geom.height}
          viewBox={`0 0 ${geom.width} ${geom.height}`}
          fill="none"
          aria-hidden="true"
        >
          <defs>
            <linearGradient id={bgGradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--pop-shell-top)" />
              <stop offset="52%" stopColor="var(--pop-shell-mid)" />
              <stop offset="100%" stopColor="var(--pop-shell-bottom)" />
            </linearGradient>
            <radialGradient id={glowGradId} cx="50%" cy="0%" r="82%" fx="50%" fy="0%">
              <stop offset="0%" stopColor="var(--pop-shell-ambient)" />
              <stop offset="68%" stopColor="transparent" />
            </radialGradient>
            <linearGradient id={sheenGradId} x1="0" y1="0" x2="0.85" y2="0.65">
              <stop offset="0%" stopColor="var(--pop-shell-sheen)" />
              <stop offset="46%" stopColor="transparent" />
            </linearGradient>
          </defs>

          <path d={geom.fillPath} fill={`url(#${bgGradId})`} />
          <path d={geom.fillPath} fill={`url(#${glowGradId})`} />
          <path d={geom.fillPath} fill={`url(#${sheenGradId})`} />
        </svg>

        {/* Subtle inner clip layer (fallback frosted surface outside macOS native vibrancy) */}
        <div
          className="pop-shell-glass"
          style={{ clipPath: geom.clipPath, WebkitClipPath: geom.clipPath }}
          aria-hidden="true"
        />

        {/* Interactive content layer */}
        <div className="pop-shell-content">{children}</div>

        {/* Crisp 1px outer contact rim + inner specular catchlight (sides + bottom ONLY — ZERO top seam) */}
        <svg
          className="pop-shell-rim"
          width={geom.width}
          height={geom.height}
          viewBox={`0 0 ${geom.width} ${geom.height}`}
          fill="none"
          aria-hidden="true"
        >
          <defs>
            <linearGradient id={strokeGradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--pop-shell-rim-top)" stopOpacity="0" />
              <stop offset="3.5%" stopColor="var(--pop-shell-rim-outer)" stopOpacity="0.92" />
              <stop offset="86%" stopColor="var(--pop-shell-rim-outer)" stopOpacity="0.85" />
              <stop offset="100%" stopColor="var(--pop-shell-rim-outer)" stopOpacity="0.95" />
            </linearGradient>
            <linearGradient id={innerSheenGradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--pop-shell-rim-side)" stopOpacity="0" />
              <stop offset="10%" stopColor="var(--pop-shell-rim-side)" stopOpacity="0.88" />
              <stop offset="82%" stopColor="var(--pop-shell-rim-side)" stopOpacity="0.62" />
              <stop offset="100%" stopColor="var(--pop-shell-rim-bottom)" stopOpacity="0.92" />
            </linearGradient>
          </defs>
          <path
            d={geom.strokePath}
            stroke={`url(#${strokeGradId})`}
            strokeWidth="1"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
          <path
            d={innerSheenPath}
            stroke={`url(#${innerSheenGradId})`}
            strokeWidth="1"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </div>
    </div>
  );
}
