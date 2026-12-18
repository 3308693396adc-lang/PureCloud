import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { triggerHaptic } from "./haptics";

/** 不可变数组项重排纯函数 */
export function moveItemInArray<T>(
  list: readonly T[],
  fromIdx: number,
  toIdx: number
): T[] {
  if (
    fromIdx === toIdx ||
    fromIdx < 0 ||
    toIdx < 0 ||
    fromIdx >= list.length ||
    toIdx >= list.length
  ) {
    return list.slice();
  }
  const next = list.slice();
  const [moved] = next.splice(fromIdx, 1);
  next.splice(toIdx, 0, moved);
  return next;
}

/**
 * 根据被拖拽项原始索引、纵向位移 deltaY 与各项占位高度（含间距），
 * 计算光标越过相邻项中线后应落入的目标索引。
 */
export function computeTargetReorderIndex(
  dragIndex: number,
  deltaY: number,
  itemSlots: readonly number[]
): number {
  const len = itemSlots.length;
  if (len <= 1 || dragIndex < 0 || dragIndex >= len) return dragIndex;

  let target = dragIndex;
  if (deltaY > 0) {
    let acc = 0;
    for (let i = dragIndex + 1; i < len; i += 1) {
      const slot = Math.max(24, itemSlots[i] || 44);
      if (deltaY > acc + slot * 0.5) {
        acc += slot;
        target = i;
      } else {
        break;
      }
    }
  } else if (deltaY < 0) {
    let acc = 0;
    for (let i = dragIndex - 1; i >= 0; i -= 1) {
      const slot = Math.max(24, itemSlots[i] || 44);
      if (-deltaY > acc + slot * 0.5) {
        acc += slot;
        target = i;
      } else {
        break;
      }
    }
  }
  return target;
}

export interface LongPressReorderState {
  /** 当前正在拖拽的项键名（null 表示空闲） */
  draggingKey: string | null;
  /** 当前正在拖拽的起始索引 */
  dragIndex: number;
  /** 当前悬停的目标插入索引 */
  overIndex: number;
  /** 被拖拽项的实时纵向像素偏移 */
  dragDeltaY: number;
  /** 被拖拽项本身所占槽位高度（供其他项平滑让位计算） */
  dragSlotHeight: number;
}

interface UseLongPressReorderOptions<T> {
  items: readonly T[];
  getKey: (item: T) => string;
  /** 长按触发阈值（毫秒），默认 280ms，避免干扰常规点击与滚动 */
  longPressMs?: number;
  /** 长按判定前允许的手指/鼠标抖动容差（像素），默认 8px */
  moveTolerancePx?: number;
  /** 禁用排序（例如不足 2 项时） */
  disabled?: boolean;
  onCommitReorder: (reordered: T[]) => void;
}

const IDLE_STATE: LongPressReorderState = {
  draggingKey: null,
  dragIndex: -1,
  overIndex: -1,
  dragDeltaY: 0,
  dragSlotHeight: 0,
};

/**
 * 120Hz 原生级长按拖拽排序 Hook：
 * - 普通轻点立即透传给 onClick，0 延迟无卡顿；
 * - 长按达到阈值后轻微触觉震动、项浮起并捕获指针跟手滑动；
 * - 其余项纯 GPU `translate3d` 平滑让位，松手即刻提交新顺序并抑制误触点击。
 */
export function useLongPressReorder<T>({
  items,
  getKey,
  longPressMs = 280,
  moveTolerancePx = 8,
  disabled = false,
  onCommitReorder,
}: UseLongPressReorderOptions<T>) {
  const [dragState, setDragState] = useState<LongPressReorderState>(IDLE_STATE);

  const itemsRef = useRef(items);
  itemsRef.current = items;
  const getKeyRef = useRef(getKey);
  getKeyRef.current = getKey;
  const onCommitRef = useRef(onCommitReorder);
  onCommitRef.current = onCommitReorder;

  const itemElsRef = useRef<Map<string, HTMLElement>>(new Map());
  const suppressClickUntilRef = useRef<number>(0);

  const sessionRef = useRef<{
    pointerId: number;
    key: string;
    startIndex: number;
    startClientX: number;
    startClientY: number;
    captureEl: HTMLElement | null;
    active: boolean;
    timer: ReturnType<typeof setTimeout> | null;
    slotHeights: number[];
    dragSlotHeight: number;
    overIndex: number;
    deltaY: number;
  } | null>(null);

  const registerItemRef = useCallback(
    (key: string) => (el: HTMLElement | null) => {
      if (el) {
        itemElsRef.current.set(key, el);
      } else {
        itemElsRef.current.delete(key);
      }
    },
    []
  );

  const cancelSession = useCallback(() => {
    const s = sessionRef.current;
    if (!s) return;
    if (s.timer !== null) {
      clearTimeout(s.timer);
      s.timer = null;
    }
    if (s.captureEl) {
      try {
        if (s.captureEl.hasPointerCapture(s.pointerId)) {
          s.captureEl.releasePointerCapture(s.pointerId);
        }
      } catch {
        // ignore released capture
      }
    }
    sessionRef.current = null;
    document.body.style.userSelect = "";
    setDragState(IDLE_STATE);
  }, []);

  useEffect(() => {
    return () => {
      if (sessionRef.current?.timer) {
        clearTimeout(sessionRef.current.timer);
      }
      document.body.style.userSelect = "";
    };
  }, []);

  const measureSlotHeights = useCallback((): number[] => {
    const list = itemsRef.current;
    const rects = list.map((it) => {
      const el = itemElsRef.current.get(getKeyRef.current(it));
      return el ? el.getBoundingClientRect() : null;
    });
    return rects.map((r, idx) => {
      if (!r) return 44;
      const next = rects[idx + 1];
      if (next && next.top > r.top) {
        return Math.max(24, next.top - r.top);
      }
      if (idx > 0 && rects[idx - 1]) {
        const prev = rects[idx - 1]!;
        if (r.top > prev.top) {
          return Math.max(24, r.top - prev.top);
        }
      }
      return Math.max(24, r.height + 4);
    });
  }, []);

  const activateDrag = useCallback(() => {
    const s = sessionRef.current;
    if (!s || s.active) return;
    const slotHeights = measureSlotHeights();
    const dragSlotHeight = slotHeights[s.startIndex] ?? 44;
    s.active = true;
    s.slotHeights = slotHeights;
    s.dragSlotHeight = dragSlotHeight;
    s.overIndex = s.startIndex;
    s.deltaY = 0;

    triggerHaptic("medium");
    document.body.style.userSelect = "none";
    if (s.captureEl) {
      try {
        s.captureEl.setPointerCapture(s.pointerId);
      } catch {
        // ignore if pointer already gone
      }
    }
    setDragState({
      draggingKey: s.key,
      dragIndex: s.startIndex,
      overIndex: s.startIndex,
      dragDeltaY: 0,
      dragSlotHeight,
    });
  }, [measureSlotHeights]);

  const startPointerTracking = useCallback(
    (
      e: ReactPointerEvent<HTMLElement>,
      key: string,
      index: number,
      immediate: boolean
    ) => {
      if (disabled || itemsRef.current.length < 2) return;
      if (e.pointerType === "mouse" && e.button !== 0) return;

      // 若点击发生在内部独立操作按钮（如设置页右侧的菜单显示/暂停/删除按钮），不启动行级长按
      if (!immediate) {
        const target = e.target as HTMLElement | null;
        if (target?.closest('[data-reorder-ignore="true"]')) {
          return;
        }
      }

      cancelSession();

      const captureEl = e.currentTarget;
      const session = {
        pointerId: e.pointerId,
        key,
        startIndex: index,
        startClientX: e.clientX,
        startClientY: e.clientY,
        captureEl,
        active: false,
        timer: null as ReturnType<typeof setTimeout> | null,
        slotHeights: [] as number[],
        dragSlotHeight: 44,
        overIndex: index,
        deltaY: 0,
      };
      sessionRef.current = session;

      if (immediate) {
        e.preventDefault();
        e.stopPropagation();
        activateDrag();
      } else {
        session.timer = setTimeout(() => {
          session.timer = null;
          activateDrag();
        }, longPressMs);
      }
    },
    [disabled, cancelSession, activateDrag, longPressMs]
  );

  const handlePointerMove = useCallback(
    (e: ReactPointerEvent<HTMLElement>) => {
      const s = sessionRef.current;
      if (!s || s.pointerId !== e.pointerId) return;

      const dx = e.clientX - s.startClientX;
      const dy = e.clientY - s.startClientY;

      if (!s.active) {
        if (Math.hypot(dx, dy) > moveTolerancePx) {
          cancelSession();
        }
        return;
      }

      e.preventDefault();
      s.deltaY = dy;
      const nextOver = computeTargetReorderIndex(s.startIndex, dy, s.slotHeights);
      if (nextOver !== s.overIndex) {
        s.overIndex = nextOver;
        triggerHaptic("light");
      }
      setDragState({
        draggingKey: s.key,
        dragIndex: s.startIndex,
        overIndex: s.overIndex,
        dragDeltaY: dy,
        dragSlotHeight: s.dragSlotHeight,
      });
    },
    [moveTolerancePx, cancelSession]
  );

  const handlePointerFinish = useCallback(
    (e: ReactPointerEvent<HTMLElement>) => {
      const s = sessionRef.current;
      if (!s || s.pointerId !== e.pointerId) return;

      const wasActive = s.active;
      const fromIdx = s.startIndex;
      const toIdx = s.overIndex;
      cancelSession();

      if (wasActive) {
        suppressClickUntilRef.current = Date.now() + 260;
        if (toIdx !== fromIdx && toIdx >= 0 && toIdx < itemsRef.current.length) {
          const next = moveItemInArray(itemsRef.current, fromIdx, toIdx);
          onCommitRef.current(next);
        }
      }
    },
    [cancelSession]
  );

  const shouldSuppressClick = useCallback(() => {
    return Date.now() < suppressClickUntilRef.current;
  }, []);

  /** 计算非拖拽项的平滑让位位移（px） */
  const getItemShiftY = useCallback(
    (index: number): number => {
      const { draggingKey, dragIndex, overIndex, dragSlotHeight } = dragState;
      if (!draggingKey || index === dragIndex) return 0;
      if (dragIndex < overIndex && index > dragIndex && index <= overIndex) {
        return -dragSlotHeight;
      }
      if (dragIndex > overIndex && index >= overIndex && index < dragIndex) {
        return dragSlotHeight;
      }
      return 0;
    },
    [dragState]
  );

  return {
    dragState,
    isDragging: dragState.draggingKey !== null,
    registerItemRef,
    startLongPress: (e: ReactPointerEvent<HTMLElement>, key: string, index: number) =>
      startPointerTracking(e, key, index, false),
    startImmediateDrag: (e: ReactPointerEvent<HTMLElement>, key: string, index: number) =>
      startPointerTracking(e, key, index, true),
    handlePointerMove,
    handlePointerUp: handlePointerFinish,
    handlePointerCancel: handlePointerFinish,
    shouldSuppressClick,
    getItemShiftY,
  };
}
