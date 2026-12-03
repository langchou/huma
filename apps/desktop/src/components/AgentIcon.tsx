import type { CSSProperties } from "react";
import { getAgentVisual, type SvgPrimitive } from "../lib/agent-icons-data.ts";
import type { HarnessType } from "../lib/types.ts";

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

export function AgentIcon({
  harness,
  variant = "bare",
  size,
  inheritColor = false,
  className,
  style,
  title,
}: AgentIconProps) {
  const spec = getAgentVisual(harness);
  const svgSize = size ?? (variant === "badge" ? 15 : 14);
  const fgColor = inheritColor ? "currentColor" : spec.fgVar;

  const glyph = (
    <svg
      width={svgSize}
      height={svgSize}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className={variant === "bare" ? ["agent-icon-bare", className].filter(Boolean).join(" ") : undefined}
      style={
        variant === "bare"
          ? { color: fgColor, flexShrink: 0, ...style }
          : { flexShrink: 0 }
      }
    >
      {spec.elements.map(renderSvgPrimitive)}
    </svg>
  );

  if (variant === "bare") {
    return title ? (
      <span
        className="agent-icon-bare-wrap"
        title={title}
        style={{ display: "inline-flex", alignItems: "center", flexShrink: 0 }}
      >
        {glyph}
      </span>
    ) : (
      glyph
    );
  }

  return (
    <span
      className={["agent-icon-badge", className].filter(Boolean).join(" ")}
      title={title}
      aria-hidden="true"
      style={{
        background: spec.softVar,
        color: fgColor,
        borderColor: `color-mix(in srgb, ${spec.fgVar} 18%, var(--line))`,
        ...style,
      }}
    >
      {glyph}
    </span>
  );
}
