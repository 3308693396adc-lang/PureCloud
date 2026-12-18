import type { MountedDriveSummary } from "../types/cloud";
import type { RecentActivityItem } from "../utils/recentActivity";
import { cloudRef, exportable, type Item } from "./model";

const sources = new Set(["opened", "saved", "converted", "uploaded"]);
const categories = new Set([
  "video",
  "image",
  "audio",
  "document",
  "code",
  "archive",
  "other",
]);
export const cleanPath = (path: string) =>
  /^\/[^/]+\/.+/.test(path) &&
  !/[\\\u0000-\u001f]/.test(path) &&
  !path
    .split("/")
    .slice(1)
    .some((part) => !part || part === "." || part === "..") &&
  !/^\/(local|computer|\.pure-offline|pc_[^/]+)\//i.test(path);

export function syncable(item: Item) {
  return (
    cleanPath(item.ref.full_path) &&
    (exportable(item) ||
      (item.kind === "video" && item.position.at > 0 && cloudRef(item.ref)))
  );
}

// Never transfer media URLs, cookies, previews, local paths or offline copies.
export function recentMetadata(raw: unknown): RecentActivityItem | undefined {
  if (!raw || typeof raw !== "object") return;
  const {
    full_path,
    name,
    size,
    modified,
    category,
    drive_kind,
    source,
    updatedAt,
  } = raw as RecentActivityItem;
  if (
    typeof full_path !== "string" ||
    full_path.length > 4096 ||
    !cleanPath(full_path) ||
    typeof name !== "string" ||
    name.length > 512 ||
    name !== full_path.split("/").at(-1) ||
    !Number.isSafeInteger(size) ||
    size < 0 ||
    typeof modified !== "string" ||
    modified.length > 128 ||
    !categories.has(category) ||
    !sources.has(source) ||
    !cloudRef({ drive_kind, full_path }) ||
    !Number.isSafeInteger(updatedAt) ||
    updatedAt <= 0 ||
    updatedAt > Date.now() + 300000
  )
    return;
  return {
    full_path,
    name,
    size,
    modified,
    category,
    drive_kind,
    source,
    updatedAt,
    is_dir: false,
    thumb: "",
    stream_url: "",
  };
}

export function needsAttention(
  d: Pick<
    MountedDriveSummary,
    "status" | "disabled" | "status_message" | "auth_expired"
  >,
) {
  if (d.disabled) return false;
  if (d.auth_expired) return true;
  const status = (d.status || "").trim();
  return (
    !/^(work|working|connected|online|ok|success|已连接)$/i.test(status) &&
    !(
      d.status_message?.trim() === "已连接" &&
      !/fail|error|offline|expired|401|403|失败|异常|断开/i.test(status)
    )
  );
}

export function deviceCode(input: string) {
  const compact = input.replace(/[\s\u200B-\u200D\uFEFF]/g, "");
  if (compact.startsWith("pure-library://"))
    return { kind: "library" as const, value: compact };
  if (/^cgbridge:/i.test(compact))
    throw new Error("无效的设备码格式，请在「同步」顶部重新生成 PureCloud 设备码");
  if (compact.includes("#k=") && !/^(CGV2|CGVAULT1)\./.test(compact)) {
    throw new Error(
      "离线配置码开头缺失，请重新复制完整配置码，或使用设备码同步书影音",
    );
  }
  return { kind: "settings" as const, value: compact };
}

export function describeSyncRoot(
  name: string,
  listing: { items: { name: string; is_dir: boolean }[]; total: number },
) {
  const entries = listing.items.filter(
    (row) => row.name.toLowerCase() === name.toLowerCase(),
  );
  if (entries.length > 1)
    return `发现 ${entries.length} 个同名项。请在网盘中核对内容，给其余目录改名，只保留一个 ${name}。未移动或删除文件。`;
  if (listing.items.length !== listing.total)
    return "网盘返回的列表不完整，暂时无法确认。";
  if (!entries.length) return "网盘未返回同名目录。检查不会创建文件夹。";
  return entries[0].is_dir && entries[0].name === name
    ? "网盘返回了一个同名目录，写入前会再次检查。"
    : "存在同名文件或大小写不同的目录，请先核对。";
}
