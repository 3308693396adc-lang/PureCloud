import { invoke } from "@tauri-apps/api/core";

export interface WriteCloudFileResult {
  full_path: string;
  size: number;
  overwritten: boolean;
}

export function decodeBase64ToUint8(b64: string): Uint8Array {
  const clean = b64.trim();
  const binary = atob(clean);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

export function encodeUint8ToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
    let bin = "";
    for (let j = 0; j < slice.length; j++) {
      bin += String.fromCharCode(slice[j]);
    }
    parts.push(bin);
  }
  return btoa(parts.join(""));
}

/**
 * 双通道高速读取云端文件字节（供 PDF 与 Word 在线阅读/编辑使用）：
 * 1. 优先通过本地 `127.0.0.1` MediaGateway 拉取原始二进制（零 Base64 膨胀）；
 * 2. 若因跨域/混合内容/网络策略失败或返回异常内容，自动无缝回退至 Rust IPC `fs_read_file_bytes`
 *    （Rust 端同样复用 MediaGateway 防盗链、代理与夸克直链）。
 */
export async function fetchCloudFileBytes(
  fullPath: string,
  maxMb = 120
): Promise<Uint8Array> {
  const maxBytes = maxMb * 1_048_576;
  if (fullPath.startsWith("/local/.read-imports/")) {
    const { localBlob } = await import("../library/store");
    const file = await localBlob("books",fullPath);
    if (!file || file.size>maxBytes) throw new Error("本地副本不存在或超过大小限制");
    return new Uint8Array(await file.arrayBuffer());
  }
  let gwErr: string | null = null;
  try {
    const gwUrl = await invoke<string>("fs_get_gateway_stream_url", {
      fullPath,
    });
    const resp = await fetch(gwUrl, { cache: "no-store" });
    if (resp.ok) {
      const contentLen = Number(resp.headers.get("content-length") || "0");
      if (contentLen > maxBytes) {
        throw new Error(
          `文件大小 (${(contentLen / 1_048_576).toFixed(1)} MB) 超出在线加载上限 (${maxMb} MB)`
        );
      }
      const buf = await resp.arrayBuffer();
      if (buf.byteLength > maxBytes) {
        throw new Error(`文件实际体积超出在线加载上限 (${maxMb} MB)`);
      }
      if (buf.byteLength > 0 || resp.headers.get("content-length") === "0") {
        return new Uint8Array(buf);
      }
      gwErr = "本地网关返回空文件体";
    } else {
      gwErr = `本地网关返回 HTTP ${resp.status}`;
    }
  } catch (err) {
    gwErr = String(err);
    if (gwErr.includes("超出在线加载上限")) {
      throw err;
    }
  }

  try {
    const b64 = await invoke<string>("fs_read_file_bytes", {
      fullPath,
      maxMb,
    });
    return decodeBase64ToUint8(b64);
  } catch (ipcErr) {
    const detail = gwErr ? `${ipcErr}（网关尝试：${gwErr}）` : String(ipcErr);
    throw new Error(detail);
  }
}

/**
 * 将编辑后的文档字节安全写回云盘（支持覆盖原文件或另存为新文件，自动清理本地网关旧缓存）
 */
export async function saveCloudFileBytes(params: {
  parentDir: string;
  fileName: string;
  bytes: Uint8Array;
  overwrite?: boolean;
}): Promise<WriteCloudFileResult> {
  const contentBase64 = encodeUint8ToBase64(params.bytes);
  return invoke<WriteCloudFileResult>("fs_write_file_bytes", {
    parentDir: params.parentDir,
    fileName: params.fileName,
    contentBase64,
    overwrite: params.overwrite ?? true,
  });
}

/** 校验字节流是否具备有效 PDF 头部特征 `%PDF-`（允许前导最多 1024 字节空白或杂项头） */
export function hasPdfSignature(bytes: Uint8Array): boolean {
  if (!bytes || bytes.byteLength < 5) return false;
  const searchEnd = Math.min(bytes.byteLength - 4, 1024);
  for (let i = 0; i <= searchEnd; i++) {
    if (
      bytes[i] === 0x25 && // %
      bytes[i + 1] === 0x50 && // P
      bytes[i + 2] === 0x44 && // D
      bytes[i + 3] === 0x46 && // F
      bytes[i + 4] === 0x2d // -
    ) {
      return true;
    }
  }
  return false;
}

/** 诊断疑似非目标二进制内容（例如网盘 403/过期返回了 HTML 或 JSON 报错文本） */
export function sniffUnexpectedTextError(bytes: Uint8Array): string | null {
  if (!bytes || bytes.byteLength === 0) return "云端返回了 0 字节空文件";
  const head = bytes.subarray(0, Math.min(bytes.byteLength, 512));
  let text = "";
  try {
    text = new TextDecoder("utf-8", { fatal: false }).decode(head).trim();
  } catch {
    return null;
  }
  const lower = text.toLowerCase();
  if (
    lower.startsWith("<!doctype html") ||
    lower.startsWith("<html") ||
    lower.startsWith("<?xml") && lower.includes("<error")
  ) {
    return "网盘接口返回了网页/授权拒绝页，请刷新目录或检查对应网盘登录态是否过期";
  }
  if (lower.startsWith("{") && (lower.includes('"code"') || lower.includes('"error"') || lower.includes('"message"'))) {
    const snippet = text.slice(0, 140);
    return `网盘返回了接口错误信息而非文档内容：${snippet}`;
  }
  return null;
}

export function splitParentAndName(fullPath: string): {
  parentDir: string;
  fileName: string;
  stem: string;
  ext: string;
} {
  const norm = fullPath.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  const parentDir = idx <= 0 ? "/" : norm.slice(0, idx);
  const fileName = idx < 0 ? norm : norm.slice(idx + 1);
  const dot = fileName.lastIndexOf(".");
  const stem = dot > 0 ? fileName.slice(0, dot) : fileName;
  const ext = dot > 0 ? fileName.slice(dot + 1).toLowerCase() : "";
  return { parentDir, fileName, stem, ext };
}

export function isPdfFile(name: string): boolean {
  return /\.pdf$/i.test(name);
}

export function isDocxFile(name: string): boolean {
  return /\.docx$/i.test(name);
}

export function isLegacyDocFile(name: string): boolean {
  return /\.doc$/i.test(name);
}

export function isWordFile(name: string): boolean {
  return /\.(docx|doc)$/i.test(name);
}

export function isPptxFile(name: string): boolean {
  return /\.(pptx|ppsx)$/i.test(name);
}

export function isLegacyPptFile(name: string): boolean {
  return /\.(ppt|pps)$/i.test(name);
}

export function isPptFile(name: string): boolean {
  return /\.(pptx|ppt|ppsx|pps)$/i.test(name);
}

export function isArchiveFile(name: string): boolean {
  return /\.(zip|tar|tgz|tar\.gz|7z|rar|bz2|xz|zst)$/i.test(name);
}
