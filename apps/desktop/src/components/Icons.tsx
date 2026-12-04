import type { SVGProps } from "react";

type IconProps = SVGProps<SVGSVGElement> & {
  size?: number;
};

const baseProps = (size: number): SVGProps<SVGSVGElement> => ({
  width: size,
  height: size,
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.5,
  strokeLinecap: "round",
  strokeLinejoin: "round",
  "aria-hidden": true,
});

export function HumaBirdMark({ size = 20, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      stroke="currentColor"
      strokeWidth="3.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      {...rest}
    >
      <path d="M23 12c2.5-1.5 6-2.5 10-2.5 13 0 22 9.5 22 22.5 0 13-9.5 22.5-22.5 22.5-6 0-11-1.2-15.5-2.5 1.5-6 4.5-10 9-12" />
      <path d="M24 21c-2-5.5-2.5-9.5-1-12 3.5 1.8 6.5 5 8.5 8.2 8.5 0 14.5 6.5 14.5 15 0 8.5-6.5 14.5-15 14.5-6.2 0-11-3.5-13-8.5" />
      <path d="M22 28c-6.5 1-11 6.5-10.5 13.5 2 3.2 4.5 3.5 6.5.5 1.5-2.2 4.5-3.8 8-4.2-2.5-3-3.5-6.2-4-9.8Z" />
      <circle cx="29.5" cy="28" r="3.4" />
      <path d="M36 10.5v7M45 14.5l-4.5 5.2M51.5 23l-6.2 2.5M54 33l-6.8-.5M51 43l-6-3.2M43 50.5l-4-5.5" />
    </svg>
  );
}

export function IconOverview({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="3" y="3" width="7" height="9" rx="1.5" />
      <rect x="14" y="3" width="7" height="5" rx="1.5" />
      <rect x="14" y="12" width="7" height="9" rx="1.5" />
      <rect x="3" y="16" width="7" height="5" rx="1.5" />
    </svg>
  );
}

export function IconAgents({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="4 17 10 11 4 5" />
      <line x1="12" y1="19" x2="20" y2="19" />
    </svg>
  );
}

export function IconSessions({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
      <path d="M8 9h8M8 13h5" />
    </svg>
  );
}

export function IconHistory({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="6" cy="6" r="3" />
      <circle cx="18" cy="6" r="3" />
      <circle cx="6" cy="18" r="3" />
      <path d="M6 9v6" />
      <path d="M18 9a9 9 0 0 1-9 9" />
    </svg>
  );
}

export function IconRemotes({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z" />
    </svg>
  );
}

export function IconSettings({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z" />
    </svg>
  );
}

export function IconSync({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" />
      <path d="M3 3v5h5" />
      <path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16" />
      <path d="M16 16h5v5" />
    </svg>
  );
}

export function IconLock({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="3" y="11" width="18" height="11" rx="2" />
      <path d="M7 11V7a5 5 0 0 1 10 0v4" />
    </svg>
  );
}

export function IconBranch({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <line x1="6" y1="3" x2="6" y2="15" />
      <circle cx="18" cy="6" r="3" />
      <circle cx="6" cy="18" r="3" />
      <path d="M18 9a9 9 0 0 1-9 9" />
    </svg>
  );
}

export function IconTag({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M20.59 13.41l-7.17 7.17a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82z" />
      <line x1="7" y1="7" x2="7.01" y2="7" />
    </svg>
  );
}

export function IconArrowDown({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M12 5v14" />
      <path d="m19 12-7 7-7-7" />
    </svg>
  );
}

export function IconArrowUp({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M12 19V5" />
      <path d="m5 12 7-7 7 7" />
    </svg>
  );
}

export function IconCamera({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3z" />
      <circle cx="12" cy="13" r="3" />
    </svg>
  );
}

export function IconCheck({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="20 6 9 17 4 12" />
    </svg>
  );
}

export function IconX({ size = 11, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} strokeWidth={2} {...rest}>
      <line x1="18" y1="6" x2="6" y2="18" />
      <line x1="6" y1="6" x2="18" y2="18" />
    </svg>
  );
}

export function IconPlus({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <line x1="12" y1="5" x2="12" y2="19" />
      <line x1="5" y1="12" x2="19" y2="12" />
    </svg>
  );
}

export function IconSearch({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="11" cy="11" r="8" />
      <line x1="21" y1="21" x2="16.65" y2="16.65" />
    </svg>
  );
}

export function IconCopy({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="9" y="9" width="13" height="13" rx="2" />
      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
    </svg>
  );
}

export function IconArrowUpRight({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <line x1="7" y1="17" x2="17" y2="7" />
      <polyline points="7 7 17 7 17 17" />
    </svg>
  );
}

export function IconFolder({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
    </svg>
  );
}

export function IconAlert({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="12" cy="12" r="10" />
      <line x1="12" y1="8" x2="12" y2="12" />
      <line x1="12" y1="16" x2="12.01" y2="16" />
    </svg>
  );
}

export function IconSun({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
    </svg>
  );
}

export function IconMoon({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
    </svg>
  );
}

export function IconMonitor({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="2" y="3" width="20" height="14" rx="2" />
      <line x1="8" y1="21" x2="16" y2="21" />
      <line x1="12" y1="17" x2="12" y2="21" />
    </svg>
  );
}

export function IconSidebar({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="3" y="3" width="18" height="18" rx="2" />
      <line x1="9" y1="3" x2="9" y2="21" />
    </svg>
  );
}

export function IconShield({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
    </svg>
  );
}

export function IconShieldCheck({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
      <polyline points="9 12 11 14 15 10" />
    </svg>
  );
}

export function IconExternalLink({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
      <polyline points="15 3 21 3 21 9" />
      <line x1="10" y1="14" x2="21" y2="3" />
    </svg>
  );
}

export function IconSliders({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <line x1="4" y1="21" x2="4" y2="14" />
      <line x1="4" y1="10" x2="4" y2="3" />
      <line x1="12" y1="21" x2="12" y2="12" />
      <line x1="12" y1="8" x2="12" y2="3" />
      <line x1="20" y1="21" x2="20" y2="16" />
      <line x1="20" y1="12" x2="20" y2="3" />
      <line x1="1" y1="14" x2="7" y2="14" />
      <line x1="9" y1="8" x2="15" y2="8" />
      <line x1="17" y1="16" x2="23" y2="16" />
    </svg>
  );
}

export function IconChevronDown({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="6 9 12 15 18 9" />
    </svg>
  );
}

export function IconChevronUp({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="18 15 12 9 6 15" />
    </svg>
  );
}

export function IconChevronLeft({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="15 18 9 12 15 6" />
    </svg>
  );
}

export function IconChevronRight({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polyline points="9 6 15 12 9 18" />
    </svg>
  );
}

export function IconPin({ size = 13, filled = false, ...rest }: IconProps & { filled?: boolean }) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path
        d="M9 3h6l-1 5.5 2.5 2.5v1.5h-9V11L10 8.5 9 3Z"
        fill={filled ? "currentColor" : "none"}
      />
      <line x1="12" y1="12.5" x2="12" y2="21" />
    </svg>
  );
}

export function IconLayers({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polygon points="12 2 2 7 12 12 22 7 12 2" />
      <polyline points="2 12 12 17 22 12" />
      <polyline points="2 17 12 22 22 17" />
    </svg>
  );
}

export function IconMoreHorizontal({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="5" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="12" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="19" cy="12" r="1.4" fill="currentColor" stroke="none" />
    </svg>
  );
}

export function IconPause({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <rect x="6" y="4" width="4" height="16" rx="1" />
      <rect x="14" y="4" width="4" height="16" rx="1" />
    </svg>
  );
}

export function IconPlay({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <polygon points="6 4 20 12 6 20 6 4" />
    </svg>
  );
}

export function IconPower({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M18.36 6.64a9 9 0 1 1-12.73 0" />
      <line x1="12" y1="2" x2="12" y2="12" />
    </svg>
  );
}

/**
 * Official multi-tone Google Drive geometric mark, optically centered inside a
 * square viewBox so it aligns cleanly with 14px–20px UI labels in Light & Dark modes.
 */
export function IconGoogleDrive({ size = 16, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="-2 -6.65 91.3 91.3"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M6.6 66.85 10.45 73.5c.8 1.4 1.95 2.5 3.3 3.3L27.5 53H0c0 1.55.4 3.1 1.2 4.5z"
        fill="#0066DA"
      />
      <path
        d="M43.65 25 29.9 1.2c-1.35.8-2.5 1.9-3.3 3.3L1.2 48.5A9.06 9.06 0 0 0 0 53h27.5z"
        fill="#00AC47"
      />
      <path
        d="M73.55 76.8c1.35-.8 2.5-1.9 3.3-3.3l1.6-2.75L86.1 57.5c.8-1.4 1.2-2.95 1.2-4.5H59.8l5.85 11.5z"
        fill="#EA4335"
      />
      <path
        d="M43.65 25 57.4 1.2c-1.35-.8-2.9-1.2-4.5-1.2H34.4c-1.6 0-3.15.45-4.5 1.2z"
        fill="#00832D"
      />
      <path
        d="M59.8 53H27.5L13.75 76.8c1.35.8 2.9 1.2 4.5 1.2h50.8c1.6 0 3.15-.45 4.5-1.2z"
        fill="#2684FC"
      />
      <path
        d="M73.4 26.5 60.7 4.5c-.8-1.4-1.95-2.5-3.3-3.3L43.65 25 59.8 53h27.45c0-1.55-.4-3.1-1.2-4.5z"
        fill="#FFBA00"
      />
    </svg>
  );
}

/**
 * Official two-tone Cloudflare cloud brand mark (#F38020 primary cloud + #FAAE40 right lobe).
 */
export function IconCloudflare({ size = 18, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M16.58 17.5H4.15a2.65 2.65 0 0 1-.42-5.27 4.78 4.78 0 0 1 9.25-2.07 3.45 3.45 0 0 1 3.74 2.13c.08.22.02.47-.16.62l-.18.14a2.24 2.24 0 0 1 .2 4.45Z"
        fill="#F38020"
      />
      <path
        d="M17.28 11.42a2.62 2.62 0 0 1 2.52 1.72h.56a2.18 2.18 0 0 1 0 4.36h-2.98a.35.35 0 0 1-.33-.46c.35-1.08.28-2.36-.34-3.42a2.2 2.2 0 0 1 .57-2.2Z"
        fill="#FAAE40"
      />
    </svg>
  );
}

/**
 * Authentic multi-tone S3 object-storage bucket mark (#E25A3C body + #F08A5D rim).
 */
export function IconS3Bucket({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M7.5 6.8a4.5 4.5 0 0 1 9 0"
        stroke="#C94429"
        strokeWidth="1.7"
        strokeLinecap="round"
      />
      <path
        d="M5 8.1h14l-1.35 10.65a2.2 2.2 0 0 1-2.18 1.92H8.53a2.2 2.2 0 0 1-2.18-1.92L5 8.1Z"
        fill="#E25A3C"
      />
      <path
        d="M12 8.1h7l-1.35 10.65a2.2 2.2 0 0 1-2.18 1.92H12V8.1Z"
        fill="#C94429"
        fillOpacity="0.42"
      />
      <ellipse cx="12" cy="8.1" rx="7" ry="2.25" fill="#F08A5D" />
      <ellipse cx="12" cy="8.1" rx="4.7" ry="1.15" fill="#C94429" fillOpacity="0.45" />
    </svg>
  );
}

/**
 * Multi-tone WebDAV / NAS network storage enclosure mark (#0284C7 / #38BDF8).
 */
export function IconWebDavNas({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <rect x="3.5" y="4" width="17" height="6.8" rx="2.1" fill="#38BDF8" />
      <rect x="3.5" y="13.2" width="17" height="6.8" rx="2.1" fill="#0284C7" />
      <circle cx="7.1" cy="7.4" r="1.05" fill="#FFFFFF" />
      <rect x="10.2" y="6.6" width="7.2" height="1.6" rx="0.8" fill="#E0F2FE" fillOpacity="0.9" />
      <circle cx="7.1" cy="16.6" r="1.05" fill="#7DD3FC" />
      <rect x="10.2" y="15.8" width="7.2" height="1.6" rx="0.8" fill="#BAE6FD" fillOpacity="0.75" />
    </svg>
  );
}

/**
 * macOS Finder-inspired multi-tone blue local folder mark (#2997EE / #38A3F1 / #64BFFC).
 */
export function IconLocalFolderColor({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M3.2 7.2A2.2 2.2 0 0 1 5.4 5h4.05c.56 0 1.09.24 1.46.66l1.14 1.29c.23.26.56.41.9.41h5.65a2.2 2.2 0 0 1 2.2 2.2v1.6H3.2V7.2Z"
        fill="#2997EE"
      />
      <rect x="2.6" y="8.6" width="18.8" height="11.1" rx="2.3" fill="#38A3F1" />
      <path
        d="M4.9 8.6h14.2a2.3 2.3 0 0 1 2.3 2.3v.45H2.6v-.45a2.3 2.3 0 0 1 2.3-2.3Z"
        fill="#64BFFC"
      />
    </svg>
  );
}

/**
 * Official rclone dual-tone swirling arrows mark (#38BDF8 cyan + #2563EB royal blue).
 */
export function IconRclone({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M18.6 8.3A7.2 7.2 0 0 0 6.2 7.6L4.6 9.2"
        stroke="#38BDF8"
        strokeWidth="2.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M15.4 9.1h4.1V5"
        stroke="#38BDF8"
        strokeWidth="2.3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M5.4 15.7a7.2 7.2 0 0 0 12.4.7l1.6-1.6"
        stroke="#2563EB"
        strokeWidth="2.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M8.6 14.9H4.5V19"
        stroke="#2563EB"
        strokeWidth="2.3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/**
 * Multi-tone Enterprise Huma Server rack mark (Obsidian Slate + Sage live LED).
 */
export function IconEnterpriseServer({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <rect x="3.5" y="3.5" width="17" height="5.2" rx="1.6" fill="#334155" />
      <rect x="3.5" y="9.8" width="17" height="5.2" rx="1.6" fill="#1E293B" />
      <rect x="3.5" y="16.1" width="17" height="4.4" rx="1.5" fill="#0F172A" />
      <circle cx="6.8" cy="6.1" r="1.0" fill="#6BC497" />
      <rect x="9.6" y="5.4" width="8.0" height="1.4" rx="0.7" fill="#CBD5E1" fillOpacity="0.85" />
      <circle cx="6.8" cy="12.4" r="1.0" fill="#6BC497" />
      <rect x="9.6" y="11.7" width="6.2" height="1.4" rx="0.7" fill="#94A3B8" fillOpacity="0.8" />
      <circle cx="6.8" cy="18.3" r="0.9" fill="#94A3B8" />
      <rect x="9.6" y="17.7" width="4.8" height="1.2" rx="0.6" fill="#64748B" />
    </svg>
  );
}

/**
 * Multi-tone Aliyun OSS cloud object storage mark (#FF6A00 / #FF9436).
 */
export function IconOssCloud({ size = 17, ...rest }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, display: "block" }}
      {...rest}
    >
      <path
        d="M7.5 18.2h9.3a3.7 3.7 0 0 0 .5-7.36 5.2 5.2 0 0 0-9.95-1.45A4.1 4.1 0 0 0 7.5 18.2Z"
        fill="#FF6A00"
      />
      <rect x="7.4" y="12.4" width="9.2" height="1.7" rx="0.85" fill="#FFF7ED" fillOpacity="0.92" />
      <rect x="9.2" y="15.0" width="5.6" height="1.5" rx="0.75" fill="#FFEDD5" fillOpacity="0.82" />
    </svg>
  );
}

export function IconCloudDownload({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <path d="M12 13v8" />
      <path d="m9 18 3 3 3-3" />
      <path d="M20.39 18.39A5 5 0 0 0 18 9h-1.26A8 8 0 1 0 3 16.3" />
    </svg>
  );
}

export function IconSynthesize({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size)} {...rest}>
      <circle cx="6" cy="6" r="2.5" />
      <circle cx="18" cy="6" r="2.5" />
      <circle cx="12" cy="18" r="2.5" />
      <path d="M7.5 8.2 10.7 15.8" />
      <path d="M16.5 8.2 13.3 15.8" />
    </svg>
  );
}
