import type { ReactNode, SelectHTMLAttributes } from "react";
import { motion } from "framer-motion";
import { ChevronDown } from "lucide-react";
import {
  DRIVE_META,
  isCoreDriveBrand,
  SPRING_SHEET_ELASTIC,
  type CloudDriveKind,
  type MountedDriveSummary,
} from "../../types/cloud";
import { triggerHaptic } from "../../utils/haptics";
import { DriveBrandIcon } from "./FileTypeIcon";

/**
 * 精密微晶拨动开关（仅驱动 GPU transform，Q 弹弹性回弹 + 线性马达微震感）
 */
export function CgSwitch({
  checked,
  onChange,
  disabled = false,
  label,
}: {
  checked: boolean;
  onChange?: (next: boolean) => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <span
      role="switch"
      aria-checked={checked}
      aria-label={label}
      onClick={(e) => {
        if (!onChange || disabled) return;
        e.stopPropagation();
        triggerHaptic("medium");
        onChange(!checked);
      }}
      style={{
        backgroundColor: checked ? "var(--cg-ink)" : "rgba(15, 23, 42, 0.13)",
      }}
      className={`cg-tap relative inline-flex h-[24px] w-[42px] shrink-0 items-center rounded-full p-[2px] shadow-inner transition-colors duration-150 ${
        disabled ? "opacity-45" : "cursor-pointer"
      }`}
    >
      <span
        style={{
          transform: `translate3d(${checked ? 18 : 0}px, 0, 0)`,
          transition: "transform 190ms cubic-bezier(0.22, 1, 0.36, 1)",
        }}
        className="h-[20px] w-[20px] rounded-full bg-white shadow-[0_1px_3px_rgba(15,23,42,0.22),inset_0_1px_0_#FFF]"
      />
    </span>
  );
}

/**
 * Pure 风格统一收纳下拉选择器（原生 <select> 内核，桌面/移动端零卡顿、零 backdrop-filter）
 */
export function CgSelect({
  className = "",
  wrapperClassName = "",
  children,
  ...rest
}: SelectHTMLAttributes<HTMLSelectElement> & {
  wrapperClassName?: string;
}) {
  return (
    <div className={`relative ${wrapperClassName}`}>
      <select
        {...rest}
        className={`cg-well cg-text w-full appearance-none rounded-xl bg-white py-2 pr-8 pl-3 text-xs font-medium outline-none focus:border-[var(--cg-ink)] disabled:opacity-50 ${className}`}
      >
        {children}
      </select>
      <ChevronDown className="cg-text-muted pointer-events-none absolute top-1/2 right-2.5 h-3.5 w-3.5 -translate-y-1/2" />
    </div>
  );
}

/**
 * 响应式高定光学对话框外框：
 * - 桌面端 (>=640px)：居中悬浮切割微晶模态窗 + 顶缘高光棱线
 * - 移动端 (<640px)：贴底原生手感 Bottom Sheet（Q 弹弹性阻尼展开）
 */
export function CgDialogFrame({
  onClose,
  maxWidthClass = "max-w-sm",
  children,
}: {
  onClose: () => void;
  maxWidthClass?: string;
  children: ReactNode;
}) {
  return (
    <div className="fixed inset-0 z-50 flex items-end justify-center p-0 sm:items-center sm:p-4">
      <motion.div
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        exit={{ opacity: 0 }}
        transition={{ duration: 0.16 }}
        onClick={() => {
          triggerHaptic("light");
          onClose();
        }}
        className="cg-overlay fixed inset-0"
      />
      <motion.div
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        exit={{ opacity: 0, y: 12 }}
        transition={SPRING_SHEET_ELASTIC}
        onClick={(e) => e.stopPropagation()}
        className={`liquid-glass-elevated cg-gpu-layer cg-text relative z-10 w-full ${maxWidthClass} overflow-hidden rounded-t-[28px] p-5 pb-8 sm:rounded-[26px] sm:p-6`}
      >
        <div
          aria-hidden="true"
          className="liquid-refract-rim absolute inset-x-8 top-0 h-[1px]"
        />
        <div className="mx-auto mb-4 h-1 w-10 rounded-full bg-slate-900/14 sm:hidden" />
        {children}
      </motion.div>
    </div>
  );
}

const DEFAULT_DRIVE_TARGETS: {
  kind: CloudDriveKind;
  label: string;
  mountPath: string;
}[] = [
  { kind: "aliyun", label: "阿里云盘", mountPath: "/aliyun" },
  { kind: "quark", label: "夸克网盘", mountPath: "/quark" },
  { kind: "gdrive", label: "Google", mountPath: "/gdrive" },
];

/**
 * 紧凑网盘目标快捷切换胶囊（供 PDF 拆合、格式转换等小工具复用）
 */
export function QuickDriveTargetPills({
  drives,
  targetDir,
  disabled = false,
  onSelectRoot,
}: {
  drives?: MountedDriveSummary[];
  targetDir: string;
  disabled?: boolean;
  onSelectRoot: (mountPath: string) => void;
}) {
  const options =
    drives && drives.some((d) => !d.disabled && d.mount_path)
      ? drives
          .filter((d) => !d.disabled && d.mount_path)
          .map((d) => ({
            kind: d.kind,
            label:
              d.kind === "gdrive"
                ? "Google"
                : isCoreDriveBrand(d.kind)
                  ? DRIVE_META[d.kind].shortLabel
                  : d.remark?.trim() || d.mount_path.replace(/^\//, ""),
            mountPath: d.mount_path,
          }))
      : DEFAULT_DRIVE_TARGETS;

  const trimmed = targetDir.trim();

  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {options.map((item) => {
        const active =
          trimmed === item.mountPath ||
          trimmed.startsWith(`${item.mountPath}/`);
        return (
          <button
            key={item.mountPath}
            type="button"
            disabled={disabled}
            onClick={() => {
              triggerHaptic("light");
              onSelectRoot(item.mountPath);
            }}
            className={`cg-tap inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] disabled:opacity-50 ${
              active
                ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                : "cg-divider cg-text-muted bg-white/85"
            }`}
          >
            <DriveBrandIcon kind={item.kind} size={13} />
            <span>{item.label}</span>
          </button>
        );
      })}
    </div>
  );
}
