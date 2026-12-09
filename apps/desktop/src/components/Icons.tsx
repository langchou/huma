import type { SVGProps } from "react";
import type { KubaiIconComponent, KubaiIconProps } from "kubai-icons-react/line";
import ArrowDown from "kubai-icons-react/line/icons/arrow-down";
import ArrowUp from "kubai-icons-react/line/icons/arrow-up";
import ArrowUpRight from "kubai-icons-react/line/icons/arrow-up-right";
import Camera from "kubai-icons-react/line/icons/camera";
import Check from "kubai-icons-react/line/icons/check";
import ChevronDown from "kubai-icons-react/line/icons/chevron-down";
import ChevronLeft from "kubai-icons-react/line/icons/chevron-left";
import ChevronRight from "kubai-icons-react/line/icons/chevron-right";
import ChevronUp from "kubai-icons-react/line/icons/chevron-up";
import CircleAlert from "kubai-icons-react/line/icons/circle-alert";
import Cloud from "kubai-icons-react/line/icons/cloud";
import CloudBackup from "kubai-icons-react/line/icons/cloud-backup";
import CloudCheck from "kubai-icons-react/line/icons/cloud-check";
import CloudDownload from "kubai-icons-react/line/icons/cloud-download";
import CloudUpload from "kubai-icons-react/line/icons/cloud-upload";
import Copy from "kubai-icons-react/line/icons/copy";
import Download from "kubai-icons-react/line/icons/download";
import ExternalLink from "kubai-icons-react/line/icons/external-link";
import Folder from "kubai-icons-react/line/icons/folder";
import FolderOutput from "kubai-icons-react/line/icons/folder-output";
import GitBranch from "kubai-icons-react/line/icons/git-branch";
import GitMerge from "kubai-icons-react/line/icons/git-merge";
import Keyboard from "kubai-icons-react/line/icons/keyboard";
import Layers from "kubai-icons-react/line/icons/layers";
import LayoutGrid from "kubai-icons-react/line/icons/layout-grid";
import Lock from "kubai-icons-react/line/icons/lock";
import MessageSquare from "kubai-icons-react/line/icons/message-square";
import Monitor from "kubai-icons-react/line/icons/monitor";
import Moon from "kubai-icons-react/line/icons/moon";
import MoreHorizontal from "kubai-icons-react/line/icons/more-horizontal";
import Pause from "kubai-icons-react/line/icons/pause";
import Pin from "kubai-icons-react/line/icons/pin";
import Play from "kubai-icons-react/line/icons/play";
import Plus from "kubai-icons-react/line/icons/plus";
import Power from "kubai-icons-react/line/icons/power";
import Radio from "kubai-icons-react/line/icons/radio";
import RotateCw from "kubai-icons-react/line/icons/rotate-cw";
import Search from "kubai-icons-react/line/icons/search";
import Settings from "kubai-icons-react/line/icons/settings";
import Shield from "kubai-icons-react/line/icons/shield";
import ShieldCheck from "kubai-icons-react/line/icons/shield-check";
import KubaiSidebar from "kubai-icons-react/line/icons/sidebar";
import Sliders from "kubai-icons-react/line/icons/sliders";
import Sun from "kubai-icons-react/line/icons/sun";
import Tag from "kubai-icons-react/line/icons/tag";
import Terminal from "kubai-icons-react/line/icons/terminal";
import Trash from "kubai-icons-react/line/icons/trash";
import Upload from "kubai-icons-react/line/icons/upload";
import X from "kubai-icons-react/line/icons/x";

const DEFAULT_STROKE_WIDTH = 1.85;

export type IconProps = Omit<SVGProps<SVGSVGElement>, "ref" | "color" | "strokeWidth"> & {
  size?: number;
  color?: string;
  strokeWidth?: number | string;
  trigger?: KubaiIconProps["trigger"];
  variant?: KubaiIconProps["variant"];
  hover?: boolean;
};

type BrandIconProps = SVGProps<SVGSVGElement> & {
  size?: number;
};

function resolveStrokeWidth(strokeWidth?: number | string): number {
  if (typeof strokeWidth === "number" && Number.isFinite(strokeWidth) && strokeWidth > 0) {
    return strokeWidth;
  }
  if (typeof strokeWidth === "string") {
    const parsed = Number(strokeWidth);
    if (Number.isFinite(parsed) && parsed > 0) {
      return parsed;
    }
  }
  return DEFAULT_STROKE_WIDTH;
}

function renderKubaiLine(
  Component: KubaiIconComponent,
  defaultSize: number,
  {
    size = defaultSize,
    strokeWidth,
    trigger = "parent",
    style,
    ...rest
  }: IconProps,
) {
  return (
    <Component
      size={size}
      strokeWidth={resolveStrokeWidth(strokeWidth)}
      trigger={trigger}
      style={style ? { flexShrink: 0, ...style } : { flexShrink: 0 }}
      {...rest}
    />
  );
}

export function HumaBirdMark({ size = 20, ...rest }: BrandIconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      stroke="currentColor"
      strokeWidth="3.6"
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

export function IconOverview(props: IconProps) {
  return renderKubaiLine(LayoutGrid, 16, props);
}

export function IconAgents(props: IconProps) {
  return renderKubaiLine(Terminal, 16, props);
}

export function IconSessions(props: IconProps) {
  return renderKubaiLine(MessageSquare, 16, props);
}

export function IconHistory(props: IconProps) {
  return renderKubaiLine(GitBranch, 15, props);
}

export function IconRemotes(props: IconProps) {
  return renderKubaiLine(CloudBackup, 16, props);
}

export function IconSettings(props: IconProps) {
  return renderKubaiLine(Settings, 16, props);
}

export function IconSync(props: IconProps) {
  return renderKubaiLine(RotateCw, 14, props);
}

export function IconLock(props: IconProps) {
  return renderKubaiLine(Lock, 12, props);
}

export function IconBranch(props: IconProps) {
  return renderKubaiLine(GitBranch, 13, props);
}

export function IconGitBranch(props: IconProps) {
  return renderKubaiLine(GitBranch, 14, props);
}

export function IconTag(props: IconProps) {
  return renderKubaiLine(Tag, 13, props);
}

export function IconArrowDown(props: IconProps) {
  return renderKubaiLine(ArrowDown, 13, props);
}

export function IconArrowUp(props: IconProps) {
  return renderKubaiLine(ArrowUp, 13, props);
}

export function IconDownload(props: IconProps) {
  return renderKubaiLine(Download, 14, props);
}

export function IconUpload(props: IconProps) {
  return renderKubaiLine(Upload, 14, props);
}

export function IconCamera(props: IconProps) {
  return renderKubaiLine(Camera, 14, props);
}

export function IconCheck(props: IconProps) {
  return renderKubaiLine(Check, 13, props);
}

export function IconX(props: IconProps) {
  return renderKubaiLine(X, 12, props);
}

export function IconPlus(props: IconProps) {
  return renderKubaiLine(Plus, 13, props);
}

export function IconSearch(props: IconProps) {
  return renderKubaiLine(Search, 14, props);
}

export function IconCopy(props: IconProps) {
  return renderKubaiLine(Copy, 13, props);
}

export function IconTrash(props: IconProps) {
  return renderKubaiLine(Trash, 14, props);
}

export function IconArrowUpRight(props: IconProps) {
  return renderKubaiLine(ArrowUpRight, 13, props);
}

export function IconFolder(props: IconProps) {
  return renderKubaiLine(Folder, 13, props);
}

export function IconFolderExport(props: IconProps) {
  return renderKubaiLine(FolderOutput, 14, props);
}

export function IconAlert(props: IconProps) {
  return renderKubaiLine(CircleAlert, 14, props);
}

export function IconSun(props: IconProps) {
  return renderKubaiLine(Sun, 14, props);
}

export function IconMoon(props: IconProps) {
  return renderKubaiLine(Moon, 14, props);
}

export function IconMonitor(props: IconProps) {
  return renderKubaiLine(Monitor, 14, props);
}

export function IconSidebar(props: IconProps) {
  return renderKubaiLine(KubaiSidebar, 15, props);
}

export function IconShield(props: IconProps) {
  return renderKubaiLine(Shield, 14, props);
}

export function IconShieldCheck(props: IconProps) {
  return renderKubaiLine(ShieldCheck, 14, props);
}

export function IconExternalLink(props: IconProps) {
  return renderKubaiLine(ExternalLink, 13, props);
}

export function IconSliders(props: IconProps) {
  return renderKubaiLine(Sliders, 13, props);
}

export function IconChevronDown(props: IconProps) {
  return renderKubaiLine(ChevronDown, 12, props);
}

export function IconChevronUp(props: IconProps) {
  return renderKubaiLine(ChevronUp, 12, props);
}

export function IconChevronLeft(props: IconProps) {
  return renderKubaiLine(ChevronLeft, 12, props);
}

export function IconChevronRight(props: IconProps) {
  return renderKubaiLine(ChevronRight, 12, props);
}

export function IconPin({
  filled = false,
  variant,
  ...rest
}: IconProps & { filled?: boolean }) {
  return renderKubaiLine(Pin, 13, {
    variant: variant ?? (filled ? "fill" : "outline"),
    ...rest,
  });
}

export function IconLayers(props: IconProps) {
  return renderKubaiLine(Layers, 14, props);
}

export function IconMoreHorizontal(props: IconProps) {
  return renderKubaiLine(MoreHorizontal, 15, props);
}

export function IconPause(props: IconProps) {
  return renderKubaiLine(Pause, 13, props);
}

export function IconPlay({
  filled = false,
  variant,
  ...rest
}: IconProps & { filled?: boolean }) {
  return renderKubaiLine(Play, 13, {
    variant: variant ?? (filled ? "fill" : "outline"),
    ...rest,
  });
}

export function IconExternalWindow(props: IconProps) {
  return renderKubaiLine(ExternalLink, 14, props);
}

export function IconKeyboard(props: IconProps) {
  return renderKubaiLine(Keyboard, 14, props);
}

export function IconPower(props: IconProps) {
  return renderKubaiLine(Power, 13, props);
}

export function IconCloudDownload(props: IconProps) {
  return renderKubaiLine(CloudDownload, 13, props);
}

export function IconCloud(props: IconProps) {
  return renderKubaiLine(Cloud, 14, props);
}

export function IconCloudCheck(props: IconProps) {
  return renderKubaiLine(CloudCheck, 14, props);
}

export function IconCloudUpload(props: IconProps) {
  return renderKubaiLine(CloudUpload, 14, props);
}

export function IconRadio(props: IconProps) {
  return renderKubaiLine(Radio, 14, props);
}

export function IconSynthesize(props: IconProps) {
  return renderKubaiLine(GitMerge, 13, props);
}

/**
 * Official multi-tone Google Drive geometric mark, optically centered inside a
 * square viewBox so it aligns cleanly with 14px–20px UI labels in Light & Dark modes.
 */
export function IconGoogleDrive({ size = 16, ...rest }: BrandIconProps) {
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
export function IconCloudflare({ size = 18, ...rest }: BrandIconProps) {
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
export function IconS3Bucket({ size = 17, ...rest }: BrandIconProps) {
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
export function IconWebDavNas({ size = 17, ...rest }: BrandIconProps) {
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
export function IconLocalFolderColor({ size = 17, ...rest }: BrandIconProps) {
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
export function IconRclone({ size = 17, ...rest }: BrandIconProps) {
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
 * Multi-tone Aliyun OSS cloud object storage mark (#FF6A00 / #FF9436).
 */
export function IconOssCloud({ size = 17, ...rest }: BrandIconProps) {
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

/**
 * Tailscale 3x3 mesh dot-matrix mark (adapts cleanly to monochrome / dark & light surfaces).
 */
export function IconTailscale({ size = 16, ...rest }: BrandIconProps) {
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
      <circle cx="5.5" cy="5.5" r="2.1" fill="currentColor" fillOpacity="0.32" />
      <circle cx="12" cy="5.5" r="2.1" fill="currentColor" fillOpacity="0.32" />
      <circle cx="18.5" cy="5.5" r="2.1" fill="currentColor" fillOpacity="0.32" />
      <circle cx="5.5" cy="12" r="2.1" fill="currentColor" />
      <circle cx="12" cy="12" r="2.1" fill="currentColor" />
      <circle cx="18.5" cy="12" r="2.1" fill="currentColor" />
      <circle cx="5.5" cy="18.5" r="2.1" fill="currentColor" fillOpacity="0.32" />
      <circle cx="12" cy="18.5" r="2.1" fill="currentColor" />
      <circle cx="18.5" cy="18.5" r="2.1" fill="currentColor" fillOpacity="0.32" />
    </svg>
  );
}
