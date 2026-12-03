import type { CSSProperties } from "react";
import { getAgentVisual, type SvgPrimitive } from "../lib/agent-icons-data.ts";
import type { HarnessType } from "../lib/types.ts";
import { BUNDLED_AGENT_ICONS } from "./agent-icon-assets.ts";

export interface AgentIconProps {
  harness: HarnessType | string;
  variant?: "badge" | "bare";
  size?: number;
  inheritColor?: boolean;
  className?: string;
  style?: CSSProperties;
  title?: string;
}

function renderSvgPrimitive(el: SvgPrimitive, idx: number) {
  switch (el.tag) {
    case "path":
      return (
        <path
          key={idx}
          d={el.d}
          fill={el.fill ?? "none"}
          fillOpacity={el.fillOpacity}
          stroke={el.stroke ?? "currentColor"}
          strokeWidth={el.strokeWidth}
        />
      );
    case "circle":
      return (
        <circle
          key={idx}
          cx={el.cx}
          cy={el.cy}
          r={el.r}
          fill={el.fill ?? "none"}
          fillOpacity={el.fillOpacity}
          stroke={el.stroke ?? "currentColor"}
          strokeWidth={el.strokeWidth}
        />
      );
    case "rect":
      return (
        <rect
          key={idx}
          x={el.x}
          y={el.y}
          width={el.width}
          height={el.height}
          rx={el.rx}
          fill={el.fill ?? "none"}
          fillOpacity={el.fillOpacity}
          stroke={el.stroke ?? "currentColor"}
          strokeWidth={el.strokeWidth}
        />
      );
    case "line":
      return (
        <line
          key={idx}
          x1={el.x1}
          y1={el.y1}
          x2={el.x2}
          y2={el.y2}
          strokeWidth={el.strokeWidth}
        />
      );
    case "polyline":
      return <polyline key={idx} points={el.points} strokeWidth={el.strokeWidth} />;
    case "polygon":
      return (
        <polygon
          key={idx}
          points={el.points}
          fill={el.fill ?? "none"}
          fillOpacity={el.fillOpacity}
          stroke={el.stroke ?? "currentColor"}
          strokeWidth={el.strokeWidth}
        />
      );
  }
}

/**
 * Renders every AI coding agent's authentic official brand icon (bare & crisp,
 * matching Magpie — zero generic square frames):
 * - Color SVGs render via `<img>` (isolating internal `<linearGradient>` IDs)
 * - Monochrome SVGs render via CSS `mask-image` + `currentColor` (theme-adaptive)
 * - Opaque raster PNGs render via `<img>` with crisp rounded corners
 * - Remaining minimal agents (`raft`, `manual`) fall back to bare `currentColor` SVG
 */
export function AgentIcon({
  harness,
  variant = "bare",
  size,
  inheritColor = false,
  className,
  style,
  title,
}: AgentIconProps) {
  const iconSize = size ?? (variant === "badge" ? 20 : 15);
  const bundled = BUNDLED_AGENT_ICONS[harness];
  const fgColor = inheritColor ? "currentColor" : "var(--fg)";

  const renderGraphic = () => {
    if (bundled?.kind === "color") {
      return (
        <img
          src={bundled.src}
          alt=""
          width={iconSize}
          height={iconSize}
          draggable={false}
          aria-hidden="true"
          className="agent-icon-img"
          style={{ width: iconSize, height: iconSize }}
        />
      );
    }

    if (bundled?.kind === "raster") {
      return (
        <img
          src={bundled.src}
          alt=""
          width={iconSize}
          height={iconSize}
          draggable={false}
          aria-hidden="true"
          className="agent-icon-img agent-icon-raster"
          style={{ width: iconSize, height: iconSize }}
        />
      );
    }

    if (bundled?.kind === "mask") {
      const maskUrl = `url("${bundled.src}")`;
      return (
        <span
          aria-hidden="true"
          className="agent-icon-mask"
          style={{
            width: iconSize,
            height: iconSize,
            color: fgColor,
            maskImage: maskUrl,
            WebkitMaskImage: maskUrl,
          }}
        />
      );
    }

    // Minimal monochrome SVG fallback (raft, manual, future agents)
    const spec = getAgentVisual(harness);
    return (
      <svg
        width={iconSize}
        height={iconSize}
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.75}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        className="agent-icon-bare"
        style={{ color: fgColor }}
      >
        {spec.elements.map(renderSvgPrimitive)}
      </svg>
    );
  };

  if (variant === "badge") {
    const slotSize = Math.max(22, iconSize + 2);
    return (
      <span
        className={["agent-icon-slot", className].filter(Boolean).join(" ")}
        title={title}
        aria-hidden="true"
        style={{
          width: slotSize,
          height: slotSize,
          ...style,
        }}
      >
        {renderGraphic()}
      </span>
    );
  }

  return (
    <span
      className={["agent-icon-bare-wrap", className].filter(Boolean).join(" ")}
      title={title}
      aria-hidden="true"
      style={{
        width: iconSize,
        height: iconSize,
        ...style,
      }}
    >
      {renderGraphic()}
    </span>
  );
}
