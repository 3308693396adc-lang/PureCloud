import {
  Children,
  Fragment,
  isValidElement,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type KeyboardEvent,
  type ReactElement,
  type ReactNode,
  type SelectHTMLAttributes,
} from "react";
import { createPortal } from "react-dom";
import { AnimatePresence, motion } from "framer-motion";
import { Check, ChevronDown } from "lucide-react";
import {
  DRIVE_META,
  isCoreDriveBrand,
  SPRING_SHEET_ELASTIC,
  type CloudDriveKind,
  type MountedDriveSummary,
} from "../../types/cloud";
import { triggerHaptic } from "../../utils/haptics";
import {
  DesktopWindowControls,
  useRegisterModalWindowOverlay,
} from "../Layout/DesktopWindowControls";
import { DriveBrandIcon } from "./FileTypeIcon";

/** 下拉菜单与折叠展开区专用 Q 弹液态弹簧曲线（仅驱动 GPU transform / opacity） */
export const SPRING_SELECT_ELASTIC = {
  type: "spring",
  stiffness: 430,
  damping: 27,
  mass: 0.68,
} as const;

/**
 * 统一弹性下拉折叠容器：替代生硬的 `{open && <div/>}` 闪现，提供与整机一致的液态弹簧开合过渡
 */
export function CgCollapse({
  open,
  children,
  className = "",
  "data-testid": testId,
}: {
  open: boolean;
  children: ReactNode;
  className?: string;
  "data-testid"?: string;
}) {
  return (
    <AnimatePresence initial={false}>
      {open && (
        <motion.div
          key="cg-collapse-body"
          data-testid={testId}
          data-cg-collapse-spring="true"
          initial={{ opacity: 0, height: 0, y: -6 }}
          animate={{ opacity: 1, height: "auto", y: 0 }}
          exit={{ opacity: 0, height: 0, y: -4 }}
          transition={SPRING_SELECT_ELASTIC}
          className={`overflow-hidden ${className}`}
        >
          {children}
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/**
 * 精密微晶拨动开关（仅驱动 GPU transform，Q 弹弹性回弹 + 双态高对比度）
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
        backgroundColor: checked
          ? "var(--cg-accent)"
          : "var(--cg-switch-off-bg)",
      }}
      className={`cg-tap relative inline-flex h-[24px] w-[42px] shrink-0 items-center rounded-full p-[2px] shadow-inner transition-colors duration-150 ${
        disabled ? "opacity-45" : "cursor-pointer"
      }`}
    >
      <span
        style={{
          transform: `translate3d(${checked ? 18 : 0}px, 0, 0)`,
          backgroundColor: checked ? "var(--cg-on-accent)" : "#FFFFFF",
          transition: "transform 190ms cubic-bezier(0.22, 1, 0.36, 1)",
        }}
        className="h-[20px] w-[20px] rounded-full shadow-[0_1px_4px_rgba(24,32,50,0.22)]"
      />
    </span>
  );
}

interface ParsedSelectOption {
  type: "option";
  value: string;
  label: string;
  disabled: boolean;
}

interface ParsedSelectGroup {
  type: "group";
  label: string;
  items: ParsedSelectOption[];
}

type ParsedSelectEntry = ParsedSelectOption | ParsedSelectGroup;

function extractNodeText(node: ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(extractNodeText).join("");
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return extractNodeText(node.props.children);
  }
  return "";
}

function parseSelectChildren(children: ReactNode): {
  entries: ParsedSelectEntry[];
  flat: ParsedSelectOption[];
} {
  const entries: ParsedSelectEntry[] = [];
  const flat: ParsedSelectOption[] = [];

  const pushOption = (
    el: ReactElement<{ value?: string | number | readonly string[]; disabled?: boolean; children?: ReactNode }>,
    target: ParsedSelectOption[]
  ) => {
    const label = extractNodeText(el.props.children).trim();
    const rawVal = el.props.value;
    const value =
      rawVal !== undefined && rawVal !== null
        ? Array.isArray(rawVal)
          ? String(rawVal[0] ?? "")
          : String(rawVal)
        : label;
    const opt: ParsedSelectOption = {
      type: "option",
      value,
      label: label || value,
      disabled: Boolean(el.props.disabled),
    };
    target.push(opt);
    flat.push(opt);
  };

  const walk = (nodes: ReactNode) => {
    Children.forEach(nodes, (child) => {
      if (!isValidElement(child)) return;
      if (child.type === Fragment) {
        walk((child.props as { children?: ReactNode }).children);
        return;
      }
      if (child.type === "option") {
        const tmp: ParsedSelectOption[] = [];
        pushOption(
          child as ReactElement<{ value?: string | number | readonly string[]; disabled?: boolean; children?: ReactNode }>,
          tmp
        );
        if (tmp[0]) entries.push(tmp[0]);
        return;
      }
      if (child.type === "optgroup") {
        const props = child.props as { label?: string; disabled?: boolean; children?: ReactNode };
        const groupItems: ParsedSelectOption[] = [];
        const walkGroup = (groupNodes: ReactNode) => {
          Children.forEach(groupNodes, (gc) => {
            if (!isValidElement(gc)) return;
            if (gc.type === Fragment) {
              walkGroup((gc.props as { children?: ReactNode }).children);
              return;
            }
            if (gc.type === "option") {
              const el = gc as ReactElement<{ value?: string | number | readonly string[]; disabled?: boolean; children?: ReactNode }>;
              const beforeLen = groupItems.length;
              pushOption(el, groupItems);
              if (props.disabled && groupItems[beforeLen]) {
                groupItems[beforeLen].disabled = true;
              }
            }
          });
        };
        walkGroup(props.children);
        if (groupItems.length > 0) {
          entries.push({
            type: "group",
            label: props.label ?? "",
            items: groupItems,
          });
        }
      }
    });
  };

  walk(children);
  return { entries, flat };
}

/**
 * Pure 风格统一主题液态下拉选择器：
 * - 自定义 Portal 主题浮层菜单，100% 随浅/深双态与全局主题色联动，彻底告别操作系统原生白底弹窗
 * - 底层保留不可交互镜像 <select>，确保现有调用方 `<option>`/`<optgroup>` 写法与无障碍/测试协议 100% 兼容
 */
export function CgSelect({
  className = "",
  wrapperClassName = "",
  children,
  value,
  defaultValue,
  disabled = false,
  onChange,
  ...rest
}: SelectHTMLAttributes<HTMLSelectElement> & {
  wrapperClassName?: string;
}) {
  const triggerRef = useRef<HTMLDivElement | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const hiddenSelectRef = useRef<HTMLSelectElement | null>(null);
  const [open, setOpen] = useState(false);
  const [uncontrolledValue, setUncontrolledValue] = useState<string>(() =>
    defaultValue !== undefined && defaultValue !== null ? String(defaultValue) : ""
  );
  const [highlightIdx, setHighlightIdx] = useState(-1);
  const [menuPos, setMenuPos] = useState<{
    top: number;
    left: number;
    width: number;
    maxHeight: number;
    openUpward: boolean;
  } | null>(null);

  const { entries, flat } = useMemo(() => parseSelectChildren(children), [children]);

  const currentValue =
    value !== undefined && value !== null
      ? Array.isArray(value)
        ? String(value[0] ?? "")
        : String(value)
      : uncontrolledValue || flat[0]?.value || "";

  const selectedOption = useMemo(
    () => flat.find((opt) => opt.value === currentValue) ?? flat[0] ?? null,
    [flat, currentValue]
  );

  const updateMenuPosition = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger || typeof window === "undefined") return;
    const rect = trigger.getBoundingClientRect();
    const viewportW = window.innerWidth;
    const viewportH = window.innerHeight;
    const margin = 10;
    const gap = 6;
    const menuWidth = Math.min(
      Math.max(rect.width, 164),
      Math.max(164, Math.min(340, viewportW - margin * 2))
    );
    let left = rect.left;
    if (left + menuWidth > viewportW - margin) {
      left = Math.max(margin, rect.right - menuWidth);
    }
    if (left < margin) {
      left = margin;
    }

    const spaceBelow = viewportH - rect.bottom - margin - gap;
    const spaceAbove = rect.top - margin - gap;
    const estimatedHeight = Math.min(280, Math.max(88, entries.length * 36 + 16));
    const openUpward = spaceBelow < Math.min(estimatedHeight, 180) && spaceAbove > spaceBelow;
    const maxHeight = Math.max(
      110,
      Math.min(280, openUpward ? spaceAbove : spaceBelow)
    );
    const top = openUpward
      ? Math.max(margin, rect.top - gap)
      : Math.min(viewportH - margin, rect.bottom + gap);

    setMenuPos({ top, left, width: menuWidth, maxHeight, openUpward });
  }, [entries.length]);

  useLayoutEffect(() => {
    if (!open) return;
    updateMenuPosition();
  }, [open, updateMenuPosition]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (triggerRef.current?.contains(target) || menuRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
    };
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    const onViewportChange = (e: Event) => {
      if (e.type === "scroll" && menuRef.current?.contains(e.target as Node | null)) {
        return;
      }
      updateMenuPosition();
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", onViewportChange, { passive: true });
    window.addEventListener("scroll", onViewportChange, true);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", onViewportChange);
      window.removeEventListener("scroll", onViewportChange, true);
    };
  }, [open, updateMenuPosition]);

  const commitValue = useCallback(
    (nextVal: string) => {
      if (disabled) return;
      if (value === undefined) {
        setUncontrolledValue(nextVal);
      }
      const selectEl = hiddenSelectRef.current;
      if (selectEl && selectEl.value !== nextVal) {
        selectEl.value = nextVal;
      }
      if (onChange) {
        const syntheticTarget = selectEl ?? ({ value: nextVal } as HTMLSelectElement);
        const evt = {
          target: syntheticTarget,
          currentTarget: syntheticTarget,
          preventDefault() {},
          stopPropagation() {},
        } as unknown as ChangeEvent<HTMLSelectElement>;
        onChange(evt);
      }
      setOpen(false);
    },
    [disabled, value, onChange]
  );

  const toggleOpen = () => {
    if (disabled) return;
    triggerHaptic("light");
    setOpen((prev) => {
      const next = !prev;
      if (next) {
        const curIdx = flat.findIndex((o) => o.value === currentValue);
        setHighlightIdx(curIdx >= 0 ? curIdx : 0);
      }
      return next;
    });
  };

  const handleTriggerKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (disabled) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      if (open && highlightIdx >= 0 && flat[highlightIdx] && !flat[highlightIdx].disabled) {
        commitValue(flat[highlightIdx].value);
      } else {
        toggleOpen();
      }
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!open) {
        setOpen(true);
        const curIdx = flat.findIndex((o) => o.value === currentValue);
        setHighlightIdx(curIdx >= 0 ? curIdx : 0);
        return;
      }
      if (flat.length === 0) return;
      const step = e.key === "ArrowDown" ? 1 : -1;
      let nextIdx = highlightIdx;
      for (let i = 0; i < flat.length; i += 1) {
        nextIdx = (nextIdx + step + flat.length) % flat.length;
        if (!flat[nextIdx].disabled) {
          setHighlightIdx(nextIdx);
          break;
        }
      }
      return;
    }
    if (e.key === "Escape" && open) {
      e.preventDefault();
      setOpen(false);
    }
  };

  let flatCursor = -1;

  return (
    <div className={`relative ${wrapperClassName}`} data-no-drag="true">
      {/* 不可交互镜像 select：保持 .options / optgroup / 自动化协议与几何尺寸 100% 兼容，永不弹出系统原生白框 */}
      <select
        ref={hiddenSelectRef}
        {...rest}
        value={value}
        defaultValue={value === undefined ? defaultValue : undefined}
        disabled={disabled}
        onChange={(e) => {
          if (value === undefined) {
            setUncontrolledValue(e.target.value);
          }
          onChange?.(e);
        }}
        tabIndex={-1}
        aria-hidden="true"
        className="pointer-events-none absolute inset-0 h-full w-full opacity-0"
      >
        {children}
      </select>

      {/* 可见 Pure 液态微晶触发器 */}
      <div
        ref={triggerRef}
        role="combobox"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-disabled={disabled || undefined}
        aria-label={rest["aria-label"]}
        tabIndex={disabled ? -1 : 0}
        data-cg-select-trigger="true"
        data-value={currentValue}
        onClick={toggleOpen}
        onKeyDown={handleTriggerKeyDown}
        className={`cg-well cg-text cg-tap relative flex w-full items-center justify-between gap-2 rounded-xl py-2 pr-2.5 pl-3 text-xs font-medium outline-none select-none focus-visible:ring-2 focus-visible:ring-[var(--cg-accent)] ${
          disabled ? "cursor-not-allowed opacity-50" : "cursor-pointer"
        } ${open ? "ring-1 ring-[var(--cg-accent)]" : ""} ${className}`}
      >
        <span className="min-w-0 flex-1 truncate text-left">
          {selectedOption?.label ?? ""}
        </span>
        <motion.span
          animate={{ rotate: open ? 180 : 0 }}
          transition={SPRING_SELECT_ELASTIC}
          className="inline-flex shrink-0 items-center justify-center"
        >
          <ChevronDown
            className={`h-3.5 w-3.5 shrink-0 transition-colors duration-150 ${
              open ? "cg-accent-text" : "cg-text-muted"
            }`}
          />
        </motion.span>
      </div>

      {/* Portal 统一主题液态下拉浮层菜单（带方向感知弹簧弹性开合过渡） */}
      {typeof document !== "undefined" &&
        createPortal(
          <AnimatePresence>
            {open && menuPos && (
              <motion.div
                key="cg-select-portal-anchor"
                data-no-drag="true"
                initial={{ opacity: 1 }}
                animate={{ opacity: 1 }}
                exit={{
                  opacity: 0,
                  transition: { duration: 0.065, ease: [0.32, 0, 0.67, 0] },
                }}
                style={{
                  position: "fixed",
                  top: menuPos.top,
                  left: menuPos.left,
                  width: menuPos.width,
                  y: menuPos.openUpward ? "-100%" : 0,
                }}
                className="pointer-events-none z-[120]"
              >
                <motion.div
                  ref={menuRef}
                  role="listbox"
                  aria-label={rest["aria-label"]}
                  data-cg-select-menu="true"
                  data-cg-select-spring="true"
                  data-cg-select-direction={menuPos.openUpward ? "up" : "down"}
                  data-no-drag="true"
                  initial={{
                    opacity: 0,
                    scale: 0.92,
                    y: menuPos.openUpward ? 10 : -10,
                  }}
                  animate={{ opacity: 1, scale: 1, y: 0 }}
                  exit={{
                    opacity: 0,
                    scale: 0.95,
                    y: menuPos.openUpward ? 5 : -5,
                    transition: { duration: 0.065, ease: [0.32, 0, 0.67, 0] },
                  }}
                  transition={SPRING_SELECT_ELASTIC}
                  style={{
                    maxHeight: menuPos.maxHeight,
                    transformOrigin: menuPos.openUpward
                      ? "bottom center"
                      : "top center",
                  }}
                  className="pointer-events-auto cg-gpu-layer overflow-y-auto rounded-2xl bg-[var(--cg-surface-card-solid)] p-1.5 text-[var(--cg-text-primary)] shadow-[0_16px_42px_rgba(15,23,42,0.16)] ring-1 ring-[var(--cg-border)]"
                >
                  {entries.map((entry, entryIdx) => {
                    if (entry.type === "group") {
                      return (
                        <div
                          key={`g-${entry.label}-${entryIdx}`}
                          className={
                            entryIdx > 0
                              ? "mt-1 border-t border-[var(--cg-border)] pt-1"
                              : ""
                          }
                        >
                          {entry.label && (
                            <div className="cg-text-subtle px-2.5 pt-1 pb-1 text-[10.5px] font-semibold tracking-wide">
                              {entry.label}
                            </div>
                          )}
                          <div className="space-y-0.5">
                            {entry.items.map((opt) => {
                              flatCursor += 1;
                              const myIdx = flatCursor;
                              const selected = opt.value === currentValue;
                              const highlighted = myIdx === highlightIdx;
                              return (
                                <div
                                  key={`${opt.value}-${myIdx}`}
                                  role="option"
                                  aria-selected={selected}
                                  aria-disabled={opt.disabled || undefined}
                                  data-cg-select-option={opt.value}
                                  onMouseEnter={() =>
                                    !opt.disabled && setHighlightIdx(myIdx)
                                  }
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    if (!opt.disabled) commitValue(opt.value);
                                  }}
                                  className={`cg-tap flex items-center justify-between gap-2 rounded-xl px-2.5 py-2 text-xs transition-colors select-none ${
                                    opt.disabled
                                      ? "cg-text-subtle cursor-not-allowed opacity-50"
                                      : selected
                                        ? "cg-icon-tray cg-accent-text cursor-pointer font-semibold"
                                        : highlighted
                                          ? "cg-text cursor-pointer bg-[var(--cg-hover-fill)]"
                                          : "cg-text cursor-pointer hover:bg-[var(--cg-hover-fill)]"
                                  }`}
                                >
                                  <span className="min-w-0 flex-1 truncate">
                                    {opt.label}
                                  </span>
                                  {selected && (
                                    <Check className="h-3.5 w-3.5 shrink-0" />
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      );
                    }
                    flatCursor += 1;
                    const myIdx = flatCursor;
                    const selected = entry.value === currentValue;
                    const highlighted = myIdx === highlightIdx;
                    return (
                      <div
                        key={`${entry.value}-${myIdx}`}
                        role="option"
                        aria-selected={selected}
                        aria-disabled={entry.disabled || undefined}
                        data-cg-select-option={entry.value}
                        onMouseEnter={() =>
                          !entry.disabled && setHighlightIdx(myIdx)
                        }
                        onClick={(e) => {
                          e.stopPropagation();
                          if (!entry.disabled) commitValue(entry.value);
                        }}
                        className={`cg-tap flex items-center justify-between gap-2 rounded-xl px-2.5 py-2 text-xs transition-colors select-none ${
                          entry.disabled
                            ? "cg-text-subtle cursor-not-allowed opacity-50"
                            : selected
                              ? "cg-icon-tray cg-accent-text cursor-pointer font-semibold"
                              : highlighted
                                ? "cg-text cursor-pointer bg-[var(--cg-hover-fill)]"
                                : "cg-text cursor-pointer hover:bg-[var(--cg-hover-fill)]"
                        }`}
                      >
                        <span className="min-w-0 flex-1 truncate">
                          {entry.label}
                        </span>
                        {selected && <Check className="h-3.5 w-3.5 shrink-0" />}
                      </div>
                    );
                  })}
                </motion.div>
              </motion.div>
            )}
          </AnimatePresence>,
          document.body
        )}
    </div>
  );
}

/**
 * 响应式高定光学对话框外框：
 * - 桌面端 (>=640px)：居中悬浮水滴微晶模态窗 + 顶缘高光棱线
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
  useRegisterModalWindowOverlay(true);
  return (
    <div className="cg-safe-modal-frame pointer-events-none fixed inset-0 z-50 flex items-end justify-center sm:items-center">
      <motion.div
        initial={{ opacity: 0 }}
        animate={{ opacity: 1, pointerEvents: "auto" }}
        exit={{ opacity: 0, pointerEvents: "none" }}
        transition={{ duration: 0.16 }}
        onClick={() => {
          triggerHaptic("light");
          onClose();
        }}
        className="cg-overlay fixed inset-0"
      />
      <DesktopWindowControls floating />
      <motion.div
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0, pointerEvents: "auto" }}
        exit={{ opacity: 0, y: 12, pointerEvents: "none" }}
        transition={SPRING_SHEET_ELASTIC}
        onClick={(e) => e.stopPropagation()}
        className={`liquid-glass-elevated cg-gpu-layer cg-text relative z-10 max-h-full w-full ${maxWidthClass} overflow-y-auto rounded-t-[28px] p-5 pb-[calc(1.5rem+var(--cg-safe-bottom,0px))] sm:rounded-[26px] sm:p-6`}
      >
        <div
          aria-hidden="true"
          className="liquid-refract-rim absolute inset-x-8 top-0 h-[1px]"
        />
        <div className="mx-auto mb-4 h-1 w-10 rounded-full bg-slate-400/30 sm:hidden" />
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
            style={
              active
                ? { boxShadow: "0 0 0 1.5px var(--cg-accent)" }
                : undefined
            }
            className={`cg-tap inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] disabled:opacity-50 ${
              active
                ? "cg-nav-active font-semibold"
                : "cg-pill-white cg-text-muted opacity-85 hover:opacity-100"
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
