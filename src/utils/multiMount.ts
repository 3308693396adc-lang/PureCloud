import {
  DRIVE_META,
  isCoreDriveBrand,
  normalizeCloudPath,
  type CoreDriveBrand,
  type MountedDriveSummary,
} from "../types/cloud";

/** 判断一条挂载记录是否属于云盘（排除本机 /local、远程电脑 /computer 与桌面共享 /pc_*） */
export function isCloudMountDrive(d: Pick<MountedDriveSummary, "kind" | "mount_path">): boolean {
  const lower = (d.mount_path || "").trim().toLowerCase();
  return (
    d.kind !== "local" &&
    d.kind !== "computer" &&
    lower !== "/" &&
    lower !== "/local" &&
    !lower.startsWith("/local/") &&
    lower !== "/computer" &&
    !lower.startsWith("/computer/") &&
    !lower.startsWith("/pc_")
  );
}

/** 校验用户输入的自定义挂载路径片段（仅保留安全 ASCII / 中文 / 数字 / `-` / `_`） */
export function sanitizeMountPathSegment(raw: string): string {
  const cleaned = (raw || "")
    .trim()
    .replace(/^\/+/, "")
    .replace(/[\\/]+/g, "-")
    .replace(/[^a-zA-Z0-9_\-\u4e00-\u9fa5]/g, "")
    .replace(/-+/g, "-")
    .replace(/^-+|-+$/g, "");
  return cleaned;
}

/**
 * 为核心网盘品牌分配唯一且不与已有挂载点冲突的虚拟路径：
 * - 首个实例优先使用默认标准路径（如 `/gdrive`、`/aliyun`、`/quark`、`/baidu`、`/123pan`）；
 * - 后续新增实例自动顺序分配 `/gdrive-2`、`/gdrive-3`...（大小写不敏感查重）。
 */
export function allocateUniqueMountPath(
  brand: CoreDriveBrand,
  existingMountPaths: Iterable<string>,
  preferredRawPath?: string
): string {
  const used = new Set<string>();
  for (const raw of existingMountPaths) {
    const norm = normalizeCloudPath(raw).toLowerCase();
    if (norm !== "/") used.add(norm);
  }

  if (preferredRawPath && preferredRawPath.trim()) {
    const seg = sanitizeMountPathSegment(preferredRawPath);
    if (seg) {
      const candidate = `/${seg}`;
      if (!used.has(candidate.toLowerCase())) {
        return candidate;
      }
    }
  }

  const base = DRIVE_META[brand].mountPath;
  if (!used.has(base.toLowerCase())) {
    return base;
  }

  let seq = 2;
  while (seq < 999) {
    const candidate = `${base}-${seq}`;
    if (!used.has(candidate.toLowerCase())) {
      return candidate;
    }
    seq += 1;
  }
  return `${base}-${Date.now().toString(36)}`;
}

/**
 * 为新增网盘实例生成直观不重名的显示名称建议：
 * 例如首次挂载 Google Drive 建议 `"Google Drive"`，已有 1 个则建议 `"Google Drive 2"`，
 * 已有 2 个则建议 `"Google Drive 3"`。
 */
export function suggestNextDriveRemark(
  brand: CoreDriveBrand,
  existingDrives: readonly MountedDriveSummary[],
  reservedRemarks?: Iterable<string>,
  extraSuffix?: string
): string {
  const base = extraSuffix
    ? `${DRIVE_META[brand].label} · ${extraSuffix}`
    : DRIVE_META[brand].label;

  const used = new Set<string>();
  for (const d of existingDrives) {
    if (d.remark?.trim()) {
      used.add(d.remark.trim().toLowerCase());
    }
  }
  if (reservedRemarks) {
    for (const r of reservedRemarks) {
      if (r.trim()) used.add(r.trim().toLowerCase());
    }
  }

  const sameKindCount = existingDrives.filter((d) => d.kind === brand).length;
  if (sameKindCount === 0 && !used.has(base.toLowerCase())) {
    return base;
  }

  let seq = Math.max(2, sameKindCount + 1);
  while (seq < 999) {
    const candidate = `${base} ${seq}`;
    if (!used.has(candidate.toLowerCase())) {
      return candidate;
    }
    seq += 1;
  }
  return `${base} ${Date.now().toString(36).slice(-3)}`;
}

export interface BatchMountPlanItem {
  remark: string;
  mountPath: string;
}

/**
 * 为一次批量挂载多个同类型网盘（如一次挂载 3 个 Google Drive）预分配互不冲突的 `(mountPath, remark)` 列表。
 */
export function allocateBatchMountPlan(
  brand: CoreDriveBrand,
  existingDrives: readonly MountedDriveSummary[],
  requestedItems: ReadonlyArray<{ remark?: string; mountPath?: string }>
): BatchMountPlanItem[] {
  const usedPaths = new Set<string>(
    existingDrives.map((d) => normalizeCloudPath(d.mount_path).toLowerCase())
  );
  const usedRemarks = new Set<string>(
    existingDrives
      .map((d) => (d.remark || "").trim().toLowerCase())
      .filter(Boolean)
  );

  const plan: BatchMountPlanItem[] = [];
  const baseLabel = DRIVE_META[brand].label;
  const totalWillExist = existingDrives.filter((d) => d.kind === brand).length + requestedItems.length;

  for (let i = 0; i < requestedItems.length; i += 1) {
    const req = requestedItems[i];
    const mountPath = allocateUniqueMountPath(brand, usedPaths, req.mountPath);
    usedPaths.add(mountPath.toLowerCase());

    let remark = (req.remark || "").trim();
    if (!remark) {
      if (totalWillExist <= 1 && !usedRemarks.has(baseLabel.toLowerCase())) {
        remark = baseLabel;
      } else {
        let seq = existingDrives.filter((d) => d.kind === brand).length + i + 1;
        while (usedRemarks.has(`${baseLabel} ${seq}`.toLowerCase())) {
          seq += 1;
        }
        remark = `${baseLabel} ${seq}`;
      }
    }
    usedRemarks.add(remark.toLowerCase());
    plan.push({ remark, mountPath });
  }

  return plan;
}

/**
 * 推导侧边栏 / 导航抽屉 / 设置页中的网盘展示名：
 * - 只要用户设置了自定义名称（`remark` 非空且非空白），优先忠实显示用户设置的名称（例如把阿里云盘改成 `XXX`）；
 * - 未填名称时回退为品牌标准名或挂载路径 ID。
 */
export function resolveDriveMenuLabel(
  drive: MountedDriveSummary,
  allCloudDrives: readonly MountedDriveSummary[]
): string {
  const sameKindCount = allCloudDrives.filter((d) => d.kind === drive.kind).length;
  const trimmedRemark = (drive.remark || "").trim();
  if (trimmedRemark) {
    if (sameKindCount > 1) return trimmedRemark;
    if (isCoreDriveBrand(drive.kind)) {
      const metaLabel = DRIVE_META[drive.kind].label;
      if (trimmedRemark === metaLabel) return metaLabel;
      return trimmedRemark;
    }
    return trimmedRemark;
  }
  if (isCoreDriveBrand(drive.kind) && sameKindCount <= 1) {
    return DRIVE_META[drive.kind].label;
  }
  return drive.mount_path.replace(/^\//, "") || drive.driver;
}
