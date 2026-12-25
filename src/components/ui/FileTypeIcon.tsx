import { memo } from "react";
import appIconUrl from "../../assets/cloudglass-app-icon.png";
import aliyunIconUrl from "../../assets/icons/aliyun.png";
import baiduIconUrl from "../../assets/icons/baidu.png";
import gdriveIconUrl from "../../assets/icons/gdrive.png";
import pan123IconUrl from "../../assets/icons/pan123.png";
import quarkIconUrl from "../../assets/icons/quark.png";
import { isCoreDriveBrand, type CloudDriveKind, type CoreDriveBrand, type FsEntry } from "../../types/cloud";

/**
 * Pure Cloud 软件实体图标（直接复用应用图标，圆润微晶边框衬托）
 */
export function CloudGlassLogo({ size = 32 }: { size?: number }) {
  const radius = Math.max(8, Math.round(size * 0.28));
  return (
    <div
      style={{
        width: size,
        height: size,
        borderRadius: radius,
        boxShadow:
          "0 2px 8px rgba(15, 23, 42, 0.12), inset 0 1px 0 rgba(255, 255, 255, 0.9)",
      }}
      className="relative flex shrink-0 items-center justify-center overflow-hidden bg-white ring-1 ring-slate-900/[0.08]"
    >
      <img
        src={appIconUrl}
        alt="PureCloud"
        width={size}
        height={size}
        draggable={false}
        decoding="async"
        className="h-full w-full scale-[1.06] object-cover select-none"
      />
    </div>
  );
}

const BRAND_IMAGE_MAP: Record<
  CoreDriveBrand,
  { src: string; alt: string }
> = {
  aliyun: { src: aliyunIconUrl, alt: "阿里云盘" },
  quark: { src: quarkIconUrl, alt: "夸克网盘" },
  gdrive: { src: gdriveIconUrl, alt: "Google Drive" },
  baidu: { src: baiduIconUrl, alt: "百度网盘" },
  pan123: { src: pan123IconUrl, alt: "123云盘" },
};

const BRAND_TILE_STYLES: Record<
  CoreDriveBrand,
  { imgClass: string; bg: string }
> = {
  aliyun: {
    imgClass: "h-full w-full scale-[1.04] object-cover",
    bg: "#FFFFFF",
  },
  quark: {
    imgClass: "h-full w-full scale-[1.12] object-cover",
    bg: "#FFFFFF",
  },
  gdrive: {
    imgClass: "h-[70%] w-[70%] object-contain",
    bg: "#FFFFFF",
  },
  baidu: {
    imgClass: "h-[76%] w-[76%] object-contain",
    bg: "#FFFFFF",
  },
  pan123: {
    imgClass: "h-full w-full scale-[1.04] object-cover",
    bg: "#FFFFFF",
  },
};

/**
 * 统一规格微晶圆角网盘品牌图标底托：
 * - 对阿里云盘、夸克、Google Drive、百度网盘、123云盘进行光学归一化缩放，
 *   消除透明底/满画幅/内置白边引起的视觉大小参差与深色背景对比度不足问题。
 */
export const DriveBrandTile = memo(function DriveBrandTile({
  kind,
  size = 34,
  className = "",
}: {
  kind: CloudDriveKind | "all";
  size?: number;
  className?: string;
}) {
  const radius = Math.max(8, Math.round(size * 0.28));
  if (isCoreDriveBrand(kind)) {
    const brandImg = BRAND_IMAGE_MAP[kind];
    const cfg = BRAND_TILE_STYLES[kind];
    return (
      <span
        data-drive-tile={kind}
        style={{
          width: size,
          height: size,
          borderRadius: radius,
          backgroundColor: cfg.bg,
          boxShadow: "0 1px 4px rgba(15, 23, 42, 0.08)",
        }}
        className={`inline-flex shrink-0 items-center justify-center overflow-hidden ring-1 ring-slate-900/[0.08] ${className}`}
      >
        <img
          src={brandImg.src}
          alt={brandImg.alt}
          width={size}
          height={size}
          draggable={false}
          decoding="async"
          className={`select-none ${cfg.imgClass}`}
        />
      </span>
    );
  }
  return (
    <span
      data-drive-tile={kind}
      style={{
        width: size,
        height: size,
        borderRadius: radius,
      }}
      className={`cg-icon-lens inline-flex shrink-0 items-center justify-center overflow-hidden ${className}`}
    >
      <DriveBrandIcon kind={kind} size={Math.round(size * 0.6)} />
    </span>
  );
});

/**
 * 云盘品牌官方高清图标（256×256 LANCZOS 无损重采样 PNG + 矢量回退图标）：
 * - `aliyun` / `quark` / `gdrive` / `baidu` / `pan123` 使用 256×256 RGBA PNG，严格 `object-contain` 严禁拉伸变形；
 * - `all`：极简线性首页屋宇图标。
 */
export const DriveBrandIcon = memo(function DriveBrandIcon({
  kind,
  size = 18,
  className = "",
}: {
  kind: CloudDriveKind | "all";
  size?: number;
  className?: string;
}) {
  if (isCoreDriveBrand(kind)) {
    const brandImg = BRAND_IMAGE_MAP[kind];
    return (
      <img
        src={brandImg.src}
        alt={brandImg.alt}
        width={size}
        height={size}
        style={{ width: size, height: size }}
        draggable={false}
        decoding="async"
        className={`shrink-0 object-contain select-none ${className}`}
      />
    );
  }

  if (kind === "onedrive") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <rect
          x="2"
          y="3.5"
          width="20"
          height="17"
          rx="5.5"
          fill="#EFF6FF"
          stroke="#3B82F6"
          strokeOpacity="0.45"
          strokeWidth="1.3"
        />
        <path
          d="M7.2 15.2H16.8C18.1 15.2 19 14.3 19 13.1C19 12 18.2 11.1 17.1 11C16.6 9.2 15 8 13.1 8C11.4 8 9.9 9 9.3 10.5C9.1 10.4 8.8 10.4 8.5 10.4C6.9 10.4 5.6 11.6 5.6 13.1C5.6 14.3 6.3 15.2 7.2 15.2Z"
          fill="#0078D4"
        />
      </svg>
    );
  }

  if (kind === "local") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <rect
          x="2.5"
          y="4.5"
          width="19"
          height="15"
          rx="4.5"
          fill="#ECFDF5"
          stroke="#34D399"
          strokeOpacity="0.6"
          strokeWidth="1.35"
        />
        <path d="M6.8 14.5H17.2" stroke="#059669" strokeWidth="1.75" strokeLinecap="round" />
        <circle cx="15.5" cy="10" r="1.3" fill="#059669" />
      </svg>
    );
  }

  if (kind === "computer") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <rect
          x="2.5"
          y="3.5"
          width="19"
          height="13.5"
          rx="3.8"
          fill="#EFF6FF"
          stroke="#60A5FA"
          strokeOpacity="0.65"
          strokeWidth="1.35"
        />
        <path d="M8.5 20H15.5M12 17V20" stroke="#2563EB" strokeWidth="1.75" strokeLinecap="round" />
        <circle cx="12" cy="10.2" r="2.2" fill="#2563EB" fillOpacity="0.18" stroke="#2563EB" strokeWidth="1.4" />
      </svg>
    );
  }

  if (kind === "all") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <path
          d="M3.5 10.6L12 3.8L20.5 10.6V19.2C20.5 20.05 19.82 20.75 18.96 20.75H5.04C4.18 20.75 3.5 20.05 3.5 19.2V10.6Z"
          fill="currentColor"
          fillOpacity="0.1"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        <path
          d="M9.4 20.75V14.4C9.4 13.75 9.92 13.2 10.58 13.2H13.42C14.08 13.2 14.6 13.75 14.6 14.4V20.75"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <rect
        x="2"
        y="3.5"
        width="20"
        height="17"
        rx="5.5"
        fill="#F1F5F9"
        stroke="#94A3B8"
        strokeOpacity="0.55"
        strokeWidth="1.35"
      />
      <path
        d="M8 12H16M12 8.5V15.5"
        stroke="#475569"
        strokeWidth="1.8"
        strokeLinecap="round"
      />
    </svg>
  );
});

function getExtLower(name: string): string {
  const idx = name.lastIndexOf(".");
  if (idx <= 0 || idx === name.length - 1) return "";
  return name.slice(idx + 1).toLowerCase();
}

export function getFileTypeLabel(entry: FsEntry, isMountRoot = false): string {
  if (isMountRoot) {
    const lowerPath = (entry.full_path || "").trim().toLowerCase();
    const kind = entry.drive_kind;
    if (
      kind === "computer" ||
      lowerPath === "/computer" ||
      lowerPath.startsWith("/computer/")
    ) {
      return "我的电脑";
    }
    if (
      kind === "local" ||
      lowerPath === "/local" ||
      lowerPath.startsWith("/local/")
    ) {
      const fsHintMatch = `${entry.name || ""} ${entry.sign || ""}`.match(
        /\b(NTFS|exFAT|FAT32|APFS|ext4)\b/i
      );
      return fsHintMatch
        ? `本地磁盘 (${fsHintMatch[1].toUpperCase()})`
        : "本地磁盘";
    }
    if (kind === "aliyun" || lowerPath.startsWith("/aliyun")) return "阿里云盘";
    if (kind === "quark" || lowerPath.startsWith("/quark")) return "夸克网盘";
    if (kind === "gdrive" || lowerPath.startsWith("/gdrive")) return "Google Drive";
    if (kind === "baidu" || lowerPath.startsWith("/baidu")) return "百度网盘";
    if (kind === "pan123" || lowerPath.startsWith("/123")) return "123云盘";
    if (kind === "pan115" || lowerPath.startsWith("/115")) return "115网盘";
    if (kind === "onedrive" || lowerPath.startsWith("/onedrive")) return "OneDrive";
    if (
      kind === "tianyi" ||
      lowerPath.startsWith("/tianyi") ||
      lowerPath.startsWith("/189")
    ) {
      return "天翼云盘";
    }
    if (kind === "pikpak" || lowerPath.startsWith("/pikpak")) return "PikPak";
    if (kind === "webdav" || lowerPath.startsWith("/webdav")) return "WebDAV";
    if (lowerPath.startsWith("/smb")) return "SMB 共享";
    return "云端存储";
  }
  if (entry.is_dir) return "文件夹";
  const ext = getExtLower(entry.name);
  if (ext === "pdf") return "PDF 文档";
  if (ext === "docx" || ext === "doc") return "Word 文档";
  if (ext === "xlsx" || ext === "xls" || ext === "csv") return "电子表格";
  if (ext === "pptx" || ext === "ppt") return "演示文稿";
  if (ext === "md" || ext === "markdown") return "Markdown";
  if (ext === "txt" || ext === "log") return "纯文本";
  switch (entry.category) {
    case "image":
      return ext ? `${ext.toUpperCase()} 图像` : "图像";
    case "video":
      return ext ? `${ext.toUpperCase()} 视频` : "视频";
    case "audio":
      return ext ? `${ext.toUpperCase()} 音频` : "音频";
    case "code":
      return ext ? `${ext.toUpperCase()} 源码` : "源码";
    case "archive":
      return ext ? `${ext.toUpperCase()} 归档包` : "归档包";
    case "document":
      return ext ? `${ext.toUpperCase()} 文档` : "文档";
    default:
      return ext ? `${ext.toUpperCase()} 文件` : "文件";
  }
}

export function getDriveLabelByKind(kind: CloudDriveKind): string {
  switch (kind) {
    case "local":
      return "本地磁盘";
    case "computer":
      return "我的电脑";
    case "aliyun":
      return "阿里云盘";
    case "quark":
      return "夸克网盘";
    case "gdrive":
      return "Google Drive";
    case "baidu":
      return "百度网盘";
    case "pan123":
      return "123云盘";
    case "pan115":
      return "115网盘";
    case "onedrive":
      return "OneDrive";
    case "tianyi":
      return "天翼云盘";
    case "pikpak":
      return "PikPak";
    case "webdav":
      return "WebDAV";
    default:
      return "云盘";
  }
}

/**
 * 光学雕塑感文件与目录视觉徽标（支持列表 38px 与画廊网格 58px 双规格）
 */
export const FileTypeGlyph = memo(function FileTypeGlyph({
  entry,
  isMountRoot = false,
  size = "row",
}: {
  entry: FsEntry;
  isMountRoot?: boolean;
  size?: "row" | "grid";
}) {
  const px = size === "grid" ? 58 : 38;

  if (isMountRoot) {
    const lowerPath = (entry.full_path || "").trim().toLowerCase();
    const k: CloudDriveKind =
      entry.drive_kind !== "other"
        ? entry.drive_kind
        : lowerPath === "/computer" || lowerPath.startsWith("/computer/")
          ? "computer"
          : lowerPath === "/local" || lowerPath.startsWith("/local/")
            ? "local"
            : lowerPath.startsWith("/aliyun")
              ? "aliyun"
              : lowerPath.startsWith("/quark")
                ? "quark"
                : lowerPath.startsWith("/gdrive")
                  ? "gdrive"
                  : lowerPath.startsWith("/baidu")
                    ? "baidu"
                    : lowerPath.startsWith("/123")
                      ? "pan123"
                      : lowerPath.startsWith("/115")
                        ? "pan115"
                        : lowerPath.startsWith("/onedrive")
                          ? "onedrive"
                          : lowerPath.startsWith("/tianyi") || lowerPath.startsWith("/189")
                            ? "tianyi"
                            : lowerPath.startsWith("/pikpak")
                              ? "pikpak"
                              : lowerPath.startsWith("/webdav")
                                ? "webdav"
                                : entry.drive_kind;
    return (
      <div
        className={`cg-icon-lens flex shrink-0 items-center justify-center ${
          size === "grid" ? "h-15 w-15 rounded-[18px]" : "h-9.5 w-9.5 rounded-xl"
        }`}
      >
        <DriveBrandIcon kind={k} size={size === "grid" ? 32 : 22} />
      </div>
    );
  }

  // 立体双层光学微晶文件夹（后背深托 + 内部微白纸夹 + 前盖清透天蓝微渐变）
  if (entry.is_dir) {
    return (
      <svg
        width={px}
        height={px}
        viewBox="0 0 44 44"
        fill="none"
        className="shrink-0"
        aria-hidden="true"
      >
        {/* 后背托板 */}
        <path
          d="M5 11.5C5 9.3 6.8 7.5 9 7.5H16.6C17.8 7.5 18.9 8.1 19.6 9L21.4 11.2H35C37.2 11.2 39 13 39 15.2V31.5C39 33.7 37.2 35.5 35 35.5H9C6.8 35.5 5 33.7 5 31.5V11.5Z"
          fill="#93C5FD"
        />
        {/* 夹层微白纸页 */}
        <rect
          x="8.5"
          y="11.5"
          width="27"
          height="8"
          rx="2"
          fill="#FFFFFF"
          fillOpacity="0.9"
        />
        {/* 前盖立体微晶层 */}
        <path
          d="M4.5 16.4C4.5 14.5 6 13 7.9 13H36.1C38 13 39.5 14.5 39.5 16.4L38.8 31.8C38.7 34 36.9 35.8 34.7 35.8H9.3C7.1 35.8 5.3 34 5.2 31.8L4.5 16.4Z"
          fill="#3B82F6"
        />
        <path
          d="M4.5 16.4C4.5 14.5 6 13 7.9 13H36.1C38 13 39.5 14.5 39.5 16.4L39.1 24.5H4.9L4.5 16.4Z"
          fill="#60A5FA"
          fillOpacity="0.45"
        />
        {/* 顶棱镜面高光 */}
        <path
          d="M7.5 13.9H36.5"
          stroke="#FFFFFF"
          strokeOpacity="0.72"
          strokeWidth="1.15"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  const ext = getExtLower(entry.name);

  let badgeBg = "#F1F5F9";
  let badgeFg = "#334155";
  let accent = "#64748B";
  let borderStroke = "rgba(15, 23, 42, 0.13)";
  let tag = ext.slice(0, 4).toUpperCase() || "FILE";

  if (ext === "pdf") {
    badgeBg = "#FEE2E2";
    badgeFg = "#B91C1C";
    accent = "#EF4444";
    borderStroke = "rgba(239, 68, 68, 0.24)";
    tag = "PDF";
  } else if (ext === "docx" || ext === "doc") {
    badgeBg = "#DBEAFE";
    badgeFg = "#1D4ED8";
    accent = "#3B82F6";
    borderStroke = "rgba(59, 130, 246, 0.24)";
    tag = "DOCX";
  } else if (ext === "xlsx" || ext === "xls" || ext === "csv") {
    badgeBg = "#D1FAE5";
    badgeFg = "#047857";
    accent = "#10B981";
    borderStroke = "rgba(16, 185, 129, 0.25)";
    tag = ext === "csv" ? "CSV" : "XLSX";
  } else if (ext === "pptx" || ext === "ppt") {
    badgeBg = "#FFEDD5";
    badgeFg = "#C2410C";
    accent = "#F97316";
    borderStroke = "rgba(249, 115, 22, 0.24)";
    tag = "PPT";
  } else if (entry.category === "video") {
    badgeBg = "#EDE9FE";
    badgeFg = "#5B21B6";
    accent = "#7C3AED";
    borderStroke = "rgba(124, 58, 237, 0.24)";
    tag = ext ? ext.slice(0, 4).toUpperCase() : "MP4";
  } else if (entry.category === "audio") {
    badgeBg = "#FCE7F3";
    badgeFg = "#BE185D";
    accent = "#EC4899";
    borderStroke = "rgba(236, 72, 153, 0.24)";
    tag = ext ? ext.slice(0, 4).toUpperCase() : "AUD";
  } else if (entry.category === "image") {
    badgeBg = "#CFFAFE";
    badgeFg = "#0E7490";
    accent = "#06B6D4";
    borderStroke = "rgba(6, 182, 212, 0.24)";
    tag = ext ? ext.slice(0, 4).toUpperCase() : "IMG";
  } else if (entry.category === "archive") {
    badgeBg = "#FEF3C7";
    badgeFg = "#B45309";
    accent = "#D97706";
    borderStroke = "rgba(217, 119, 6, 0.25)";
    tag = ext ? ext.slice(0, 4).toUpperCase() : "ZIP";
  } else if (entry.category === "code" || ext === "md" || ext === "markdown") {
    badgeBg = "#E4E4E7";
    badgeFg = "#18181B";
    accent = "#27272A";
    borderStroke = "rgba(39, 39, 42, 0.2)";
    tag = ext === "markdown" ? "MD" : ext ? ext.slice(0, 4).toUpperCase() : "CODE";
  }

  return (
    <svg
      width={px}
      height={px}
      viewBox="0 0 44 44"
      fill="none"
      className="shrink-0"
      aria-hidden="true"
    >
      {/* 纸张微投影与纯白微晶主体 */}
      <path
        d="M9 7.2C9 5.4 10.4 4 12.2 4H25.8L35 13.2V36.8C35 38.6 33.6 40 31.8 40H12.2C10.4 40 9 38.6 9 36.8V7.2Z"
        fill="#FFFFFF"
        stroke={borderStroke}
        strokeWidth="1.35"
      />
      {/* 折角页耳 */}
      <path
        d="M25.6 4V10.8C25.6 12.1 26.7 13.2 28 13.2H35"
        fill={badgeBg}
        stroke={borderStroke}
        strokeWidth="1.2"
        strokeLinejoin="round"
      />
      {/* 中心内容符号 */}
      {entry.category === "video" ? (
        <g>
          <circle cx="22" cy="19.2" r="4.8" fill={badgeBg} />
          <path d="M20.6 16.9L24.8 19.2L20.6 21.5V16.9Z" fill={accent} />
        </g>
      ) : entry.category === "audio" ? (
        <g stroke={accent} strokeWidth="1.85" strokeLinecap="round">
          <path d="M16.2 20.5V17.8" />
          <path d="M19.8 22.8V15.5" />
          <path d="M23.4 21.2V17" />
          <path d="M27 19.8V18.2" />
        </g>
      ) : entry.category === "image" ? (
        <g>
          <circle cx="17.5" cy="16.4" r="1.7" fill={accent} />
          <path
            d="M14.5 22.8L18.8 18.6L21.8 21.3L24.4 19L29.2 22.8H14.5Z"
            fill={accent}
            fillOpacity="0.85"
          />
        </g>
      ) : (
        <g stroke={accent} strokeOpacity="0.35" strokeWidth="1.6" strokeLinecap="round">
          <path d="M14.5 16.8H24.5" />
          <path d="M14.5 20.8H28.8" />
        </g>
      )}
      {/* 底部格式铭牌胶囊 */}
      <rect x="12.2" y="26.2" width="19.6" height="9.4" rx="3.4" fill={badgeBg} />
      <text
        x="22"
        y="32.9"
        textAnchor="middle"
        fill={badgeFg}
        fontSize="6.3"
        fontWeight="700"
        letterSpacing="0.03em"
        fontFamily="ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
      >
        {tag}
      </text>
    </svg>
  );
});
