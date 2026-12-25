import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion } from "framer-motion";
import { QRCodeSVG } from "qrcode.react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ClipboardPaste,
  Cloud,
  Copy,
  Eye,
  EyeOff,
  ExternalLink,
  GripVertical,
  HardDrive,
  KeyRound,
  Layers,
  Pencil,
  Plus,
  Power,
  QrCode,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Trash2,
  Wifi,
  WifiOff,
  X,
} from "lucide-react";
import {
  DRIVE_META,
  findPrimaryCoreDrive,
  SPRING_DRAWER,
  SPRING_LIQUID,
  type BaiduAuthStatus,
  type CoreDriveBrand,
  type GoogleDriveReauthStartResult,
  type GoogleLoopbackPollResult,
  type GoogleLoopbackStartResult,
  type MountedDriveSummary,
  type OpenListDriverTemplate,
  type QuarkQrPollResult,
  type QuarkQrStartResult,
} from "../../types/cloud";
import type { EngineStatusSnapshot } from "../../types/engine";
import { copyTextSafe, openExternalBrowser, readTextSafe } from "../../utils/external";
import { triggerHaptic } from "../../utils/haptics";
import {
  allocateBatchMountPlan,
  allocateUniqueMountPath,
  isCloudMountDrive,
  suggestNextDriveRemark,
} from "../../utils/multiMount";
import { useLongPressReorder } from "../../utils/useLongPressReorder";
import { openSettingsModal } from "../../utils/uiOverlayStore";
import {
  DirectoryReadLoader,
  GdriveAuthLoader,
} from "../Loaders/LdrsIndicators";
import { DriveBrandIcon, DriveBrandTile } from "../ui/FileTypeIcon";
import { CgSelect } from "../ui/Primitives";

export type DrawerBrandTab = CoreDriveBrand | "more";

const MOUNTED_COLLAPSED_STORAGE_KEY = "cg_settings_mounted_drives_collapsed";
const GOOGLE_CLOUD_AUDIENCE_URL = "https://console.cloud.google.com/auth/audience";
const GOOGLE_CLOUD_CLIENTS_URL = "https://console.cloud.google.com/auth/clients";

let cachedDriverTemplates: OpenListDriverTemplate[] | null = null;

function isGdriveAuthExpiredDrive(drive: MountedDriveSummary): boolean {
  if (drive.kind !== "gdrive" || drive.disabled) return false;
  if (typeof drive.auth_expired === "boolean") {
    return drive.auth_expired;
  }
  const st = drive.status || "";
  if (
    /dial tcp|i\/o timeout|deadline exceeded|tls handshake|unexpected eof|:\s*eof|connection refused|connection reset|proxyconnect|no such host|unreachable/i.test(
      st
    ) &&
    !/invalid_grant|revoked|unauthorized|unauthenticated|401|403/i.test(st)
  ) {
    return false;
  }
  return /invalid_grant|expired|revoked|401|unauthenticated|unauthorized/i.test(st);
}

interface BatchMountDraftRow {
  id: string;
  remark: string;
  mountPath: string;
  credential: string; // refresh_token / cookie / username
  secret: string; // 123Pan password
  rootFolder: string;
  aliDriveType: "resource" | "backup";
  overrideClientId: string;
  overrideClientSecret: string;
  showOverride: boolean;
  status: "idle" | "mounting" | "done" | "error";
  errorMsg?: string;
  mountedPath?: string;
}

function createBatchDraftRows(brand: CoreDriveBrand, count: number): BatchMountDraftRow[] {
  const defaultRoot =
    brand === "quark" || brand === "pan123"
      ? "0"
      : brand === "baidu"
        ? "/"
        : "root";
  const stamp = Date.now().toString(36);
  return Array.from({ length: count }, (_, idx) => ({
    id: `${brand}-${stamp}-${idx}-${Math.random().toString(36).slice(2, 6)}`,
    remark: "",
    mountPath: "",
    credential: "",
    secret: "",
    rootFolder: defaultRoot,
    aliDriveType: "resource",
    overrideClientId: "",
    overrideClientSecret: "",
    showOverride: false,
    status: "idle",
  }));
}

interface DriveMountDrawerProps {
  open: boolean;
  embedded?: boolean;
  initialBrand: DrawerBrandTab;
  drives: MountedDriveSummary[];
  engineStatus: EngineStatusSnapshot | null;
  onClose: () => void;
  onMounted: (mounted: MountedDriveSummary) => void;
  onDrivesChanged: (list: MountedDriveSummary[]) => void;
  onDriveRenamed?: (oldMountPath: string, newMountPath: string) => void;
  onReorderDrives?: (orderedMountPaths: string[]) => void;
  onRefreshProbe: () => Promise<void>;
  onToast: (msg: string) => void;
}

interface DrawerFeedback {
  kind: "error" | "info" | "success";
  text: string;
}

const BRAND_SELECT_OPTIONS: readonly {
  value: DrawerBrandTab;
  label: string;
}[] = [
  { value: "aliyun", label: "阿里云盘" },
  { value: "quark", label: "夸克网盘" },
  { value: "gdrive", label: "Google Drive" },
  { value: "baidu", label: "百度网盘" },
  { value: "pan123", label: "123云盘" },
];

/** OpenList 驱动模板加载失败时的安全兜底默认参数（与 OpenList v4 驱动 meta.go 默认值一致） */
const BAIDU_FALLBACK_ADDITION: Record<string, unknown> = {
  root_folder_path: "/",
  order_by: "name",
  order_direction: "asc",
  download_api: "official",
  use_online_api: true,
  api_url_address: "https://api.oplist.org/baiduyun/renewapi",
  client_id: "",
  client_secret: "",
  custom_crack_ua: "netdisk",
  upload_thread: "3",
  upload_timeout: 60,
  upload_api: "https://d.pcs.baidu.com",
  use_dynamic_upload_api: true,
  custom_upload_part_size: 0,
  low_bandwith_upload_mode: false,
  only_list_video_file: false,
};
const PAN123_FALLBACK_ADDITION: Record<string, unknown> = {
  root_folder_id: "0",
  UploadThread: 3,
  platform: "web",
};

export const DriveMountDrawer = memo(function DriveMountDrawer({
  open,
  embedded = false,
  initialBrand,
  drives,
  engineStatus,
  onClose,
  onMounted,
  onDrivesChanged,
  onDriveRenamed,
  onReorderDrives,
  onRefreshProbe,
  onToast,
}: DriveMountDrawerProps) {
  const [brand, setBrand] = useState<DrawerBrandTab>(initialBrand);
  const [submitting, setSubmitting] = useState(false);
  const [feedback, setFeedback] = useState<DrawerFeedback | null>(null);
  const [editingDriveId, setEditingDriveId] = useState<number | null>(null);
  const [editRemark, setEditRemark] = useState<string>("");
  const [editMountPath, setEditMountPath] = useState<string>("");
  const [renamingDrive, setRenamingDrive] = useState<boolean>(false);

  // 已挂载网盘区域：可优雅折叠 + 长按/手柄拖拽调序
  const [mountedCollapsed, setMountedCollapsed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(MOUNTED_COLLAPSED_STORAGE_KEY) === "1";
    } catch {
      return false;
    }
  });

  // 多实例挂载模式：新增单个 / 一次挂载多个 / 原地更新已有实例
  const [mountActionMode, setMountActionMode] = useState<"new" | "update">("new");
  const [updateTargetPath, setUpdateTargetPath] = useState<string>("");
  const [batchMode, setBatchMode] = useState<boolean>(false);
  const [customRemark, setCustomRemark] = useState<string>("");
  const [customMountPath, setCustomMountPath] = useState<string>("");
  const [batchRowsByBrand, setBatchRowsByBrand] = useState<
    Record<CoreDriveBrand, BatchMountDraftRow[]>
  >(() => ({
    aliyun: createBatchDraftRows("aliyun", 2),
    quark: createBatchDraftRows("quark", 2),
    gdrive: createBatchDraftRows("gdrive", 3),
    baidu: createBatchDraftRows("baidu", 2),
    pan123: createBatchDraftRows("pan123", 2),
  }));
  // 当在「一次挂多个」中触发某张 Google Drive 卡片的浏览器授权时，记录回填目标卡片 ID
  const [gdLoopbackTargetRowId, setGdLoopbackTargetRowId] = useState<string | null>(
    null
  );
  const [batchSubmitting, setBatchSubmitting] = useState<boolean>(false);

  // 百度网盘后台保活授权与通用驱动中心状态
  const [baiduAuth, setBaiduAuth] = useState<BaiduAuthStatus | null>(null);
  const [baiduCookieInput, setBaiduCookieInput] = useState("");
  const [baiduBusy, setBaiduBusy] = useState(false);
  const [driverTemplates, setDriverTemplates] = useState<OpenListDriverTemplate[]>(
    () => cachedDriverTemplates ?? []
  );
  const [selectedDriverName, setSelectedDriverName] = useState<string>("123Pan");
  const [genericMountPath, setGenericMountPath] = useState<string>("/123");
  const [genericRemark, setGenericRemark] = useState<string>("123云盘");
  const [genericShowOnHome, setGenericShowOnHome] = useState<boolean>(true);
  const [genericFields, setGenericFields] = useState<Record<string, string | boolean>>({});

  // 阿里云盘表单态
  const [aliRefreshToken, setAliRefreshToken] = useState("");
  const [aliDriveType, setAliDriveType] = useState<"resource" | "backup">("resource");
  const [aliRootFolder, setAliRootFolder] = useState("root");
  const [aliShowAdv, setAliShowAdv] = useState(false);
  const [aliClientId, setAliClientId] = useState("");
  const [aliClientSecret, setAliClientSecret] = useState("");

  // 夸克网盘表单态
  const [quarkMode, setQuarkMode] = useState<"qr" | "cookie">("qr");
  const [quarkCookie, setQuarkCookie] = useState("");
  const [quarkRootFolder, setQuarkRootFolder] = useState("0");
  const [qrData, setQrData] = useState<QuarkQrStartResult | null>(null);
  const [qrLoading, setQrLoading] = useState(false);
  const [qrHint, setQrHint] = useState("点击生成二维码，使用手机夸克 App 扫一扫秒速接入");

  // Google Drive 挂载与一键原地续签表单态
  const [gdAuthMode, setGdAuthMode] = useState<"own_client" | "online_api">("own_client");
  const [gdClientId, setGdClientId] = useState("");
  const [gdClientSecret, setGdClientSecret] = useState("");
  const [gdRefreshToken, setGdRefreshToken] = useState("");
  const [gdRootFolder, setGdRootFolder] = useState("root");
  const [gdStartingLoopback, setGdStartingLoopback] = useState(false);
  const [gdLoopbackSession, setGdLoopbackSession] =
    useState<GoogleLoopbackStartResult | null>(null);
  const [gdLoopbackMsg, setGdLoopbackMsg] = useState("");
  const [gdReauthTarget, setGdReauthTarget] = useState<{
    driveId: number;
    mountPath: string;
    remark: string;
  } | null>(null);
  const [gdReauthStartingId, setGdReauthStartingId] = useState<number | null>(null);
  const gdHandlingCompleteRef = useRef(false);

  // 百度网盘挂载表单态（OpenList BaiduNetdisk 驱动 · 刷新令牌）
  const [bdRefreshToken, setBdRefreshToken] = useState("");
  const [bdRootPath, setBdRootPath] = useState("/");
  const [bdShowAdv, setBdShowAdv] = useState(false);
  const [bdClientId, setBdClientId] = useState("");
  const [bdClientSecret, setBdClientSecret] = useState("");

  // 123云盘挂载表单态（OpenList 123Pan 驱动 · 账号密码）
  const [p123Username, setP123Username] = useState("");
  const [p123Password, setP123Password] = useState("");
  const [p123ShowPwd, setP123ShowPwd] = useState(false);
  const [p123RootFolder, setP123RootFolder] = useState("0");
  const [p123ShowAdv, setP123ShowAdv] = useState(false);

  const notify = useCallback(
    (kind: DrawerFeedback["kind"], text: string) => {
      setFeedback({ kind, text });
      onToast(text);
    },
    [onToast]
  );

  useEffect(() => {
    if (!open) return;
    setBrand(initialBrand);
    setFeedback(null);
  }, [open, initialBrand]);

  // 按需懒加载：仅当切到百度/123/更多网盘时才请求对应后端接口，避免打开设置默认页时在 180~400ms 触发无意义大 JSON 重渲染
  useEffect(() => {
    if (!open || brand !== "baidu") return;
    let cancelled = false;
    invoke<BaiduAuthStatus>("baidu_get_auth_status")
      .then((res) => {
        if (!cancelled) setBaiduAuth(res);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [open, brand]);

  useEffect(() => {
    if (!open) return;
    const needsTemplates =
      brand === "more" || brand === "baidu" || brand === "pan123";
    if (!needsTemplates) return;
    const applyTemplates = (tpls: OpenListDriverTemplate[]) => {
      setDriverTemplates(tpls);
      if (tpls.length > 0 && brand === "more") {
        const def = tpls.find((t) => t.driver_name === "123Pan") || tpls[0];
        setSelectedDriverName(def.driver_name);
        setGenericMountPath(def.default_mount_path);
        setGenericRemark(def.label);
        const initMap: Record<string, string | boolean> = {};
        for (const f of def.fields) {
          initMap[f.name] =
            f.field_type === "bool"
              ? f.default_value === "true"
              : f.default_value || "";
        }
        setGenericFields(initMap);
      }
    };
    if (cachedDriverTemplates && cachedDriverTemplates.length > 0) {
      applyTemplates(cachedDriverTemplates);
      return;
    }
    let cancelled = false;
    invoke<OpenListDriverTemplate[]>("list_driver_templates")
      .then((tpls) => {
        if (cancelled) return;
        cachedDriverTemplates = tpls;
        applyTemplates(tpls);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [open, brand]);

  useEffect(() => {
    if (!open) return;
    let unlisten: (() => void) | undefined;
    listen<BaiduAuthStatus>("baidu-auth-synced", (ev) => {
      setBaiduAuth(ev.payload);
      if (ev.payload.configured) {
        onToast(
          `百度网盘授权已同步${ev.payload.nickname ? ` (${ev.payload.nickname})` : ""} · 可直接解析转存百度分享链接`
        );
      }
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, [open, onToast]);

  const cloudDrives = useMemo(
    () => drives.filter((d) => isCloudMountDrive(d)),
    [drives]
  );

  const sameBrandDrives = useMemo(
    () => (brand === "more" ? [] : cloudDrives.filter((d) => d.kind === brand)),
    [brand, cloudDrives]
  );

  const selectedUpdateDrive = useMemo(() => {
    if (brand === "more" || mountActionMode !== "update") return undefined;
    return (
      sameBrandDrives.find((d) => d.mount_path === updateTargetPath) ??
      sameBrandDrives[0]
    );
  }, [brand, mountActionMode, sameBrandDrives, updateTargetPath]);

  const effectiveMountActionMode: "new" | "update" =
    sameBrandDrives.length > 0 && mountActionMode === "update" ? "update" : "new";

  const toggleMountedCollapsed = useCallback(() => {
    triggerHaptic("light");
    setMountedCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem(MOUNTED_COLLAPSED_STORAGE_KEY, next ? "1" : "0");
      } catch {
        // ignore storage quota error
      }
      return next;
    });
  }, []);

  const mountedReorder = useLongPressReorder<MountedDriveSummary>({
    items: cloudDrives,
    getKey: (d) => d.mount_path,
    disabled: !onReorderDrives || cloudDrives.length < 2 || mountedCollapsed,
    onCommitReorder: (reordered) => {
      onReorderDrives?.(reordered.map((d) => d.mount_path));
    },
  });

  const existingMountPaths = useMemo(
    () => drives.map((d) => d.mount_path),
    [drives]
  );

  const resolveSingleTarget = useCallback(
    (targetBrand: CoreDriveBrand, defaultRemarkSuffix?: string) => {
      if (effectiveMountActionMode === "update" && selectedUpdateDrive) {
        return {
          mountPath: selectedUpdateDrive.mount_path,
          remark:
            customRemark.trim() ||
            selectedUpdateDrive.remark?.trim() ||
            (defaultRemarkSuffix
              ? `${DRIVE_META[targetBrand].label} · ${defaultRemarkSuffix}`
              : DRIVE_META[targetBrand].label),
          showOnHome: selectedUpdateDrive.show_on_home !== false,
          isUpdating: true,
        };
      }
      const mountPath = allocateUniqueMountPath(
        targetBrand,
        existingMountPaths,
        customMountPath
      );
      const remark =
        customRemark.trim() ||
        suggestNextDriveRemark(
          targetBrand,
          drives,
          undefined,
          defaultRemarkSuffix
        );
      return {
        mountPath,
        remark,
        showOnHome: true,
        isUpdating: false,
      };
    },
    [
      effectiveMountActionMode,
      selectedUpdateDrive,
      customRemark,
      customMountPath,
      existingMountPaths,
      drives,
    ]
  );

  const singleTargetPreview = useMemo(() => {
    if (brand === "more") return null;
    return resolveSingleTarget(
      brand,
      brand === "aliyun"
        ? aliDriveType === "resource"
          ? "资源库"
          : "备份盘"
        : undefined
    );
  }, [brand, resolveSingleTarget, aliDriveType]);

  const activeBatchRows = useMemo<BatchMountDraftRow[]>(() => {
    if (brand === "more") return [];
    return batchRowsByBrand[brand] ?? [];
  }, [brand, batchRowsByBrand]);

  const activeBatchPlan = useMemo(() => {
    if (brand === "more") return [];
    return allocateBatchMountPlan(
      brand,
      drives,
      activeBatchRows.map((r) => ({
        remark: r.remark,
        mountPath: r.mountPath,
      }))
    );
  }, [brand, drives, activeBatchRows]);

  const updateBatchRow = useCallback(
    (
      targetBrand: CoreDriveBrand,
      rowId: string,
      patch: Partial<BatchMountDraftRow>
    ) => {
      setBatchRowsByBrand((prev) => ({
        ...prev,
        [targetBrand]: (prev[targetBrand] ?? []).map((row) =>
          row.id === rowId ? { ...row, ...patch } : row
        ),
      }));
    },
    []
  );

  const addBatchRow = useCallback((targetBrand: CoreDriveBrand) => {
    setBatchRowsByBrand((prev) => ({
      ...prev,
      [targetBrand]: [
        ...(prev[targetBrand] ?? []),
        ...createBatchDraftRows(targetBrand, 1),
      ],
    }));
  }, []);

  const removeBatchRow = useCallback(
    (targetBrand: CoreDriveBrand, rowId: string) => {
      setBatchRowsByBrand((prev) => {
        const list = prev[targetBrand] ?? [];
        if (list.length <= 1) return prev;
        return {
          ...prev,
          [targetBrand]: list.filter((r) => r.id !== rowId),
        };
      });
    },
    []
  );

  const handleSelectBrand = (next: DrawerBrandTab) => {
    setBrand(next);
    setFeedback(null);
    setMountActionMode("new");
    setCustomRemark("");
    setCustomMountPath("");
    setGdLoopbackTargetRowId(null);
    if (next !== "more") {
      const existing = cloudDrives.filter((d) => d.kind === next);
      setUpdateTargetPath(existing[0]?.mount_path ?? "");
    } else {
      setBatchMode(false);
    }
  };

  const handleChangeDriverTemplate = (driverName: string) => {
    setSelectedDriverName(driverName);
    const tpl = driverTemplates.find((t) => t.driver_name === driverName);
    if (!tpl) return;
    setGenericMountPath(tpl.default_mount_path);
    setGenericRemark(tpl.label);
    setGenericShowOnHome(true);
    const initMap: Record<string, string | boolean> = {};
    for (const f of tpl.fields) {
      initMap[f.name] =
        f.field_type === "bool"
          ? f.default_value === "true"
          : f.default_value || "";
    }
    setGenericFields(initMap);
  };

  // ==================== 夸克扫码生成与轮询 ====================
  const startQuarkQr = useCallback(async () => {
    setQrLoading(true);
    setQrHint("正在连接夸克安全扫码网关...");
    try {
      const res = await invoke<QuarkQrStartResult>("quark_qr_start");
      setQrData(res);
      setQrHint("请打开手机【夸克 App】扫一扫并点击确认登录");
    } catch (err) {
      const msg = `二维码获取失败: ${String(err)}`;
      setQrHint(msg);
      notify("error", msg);
    } finally {
      setQrLoading(false);
    }
  }, [notify]);

  useEffect(() => {
    if (
      open &&
      brand === "quark" &&
      quarkMode === "qr" &&
      !batchMode &&
      !qrData &&
      !qrLoading
    ) {
      startQuarkQr();
    }
  }, [open, brand, quarkMode, batchMode, qrData, qrLoading, startQuarkQr]);

  useEffect(() => {
    if (!open || brand !== "quark" || quarkMode !== "qr" || !qrData || batchMode) return;

    let cancelled = false;
    const timer = setInterval(async () => {
      try {
        const poll = await invoke<QuarkQrPollResult>("quark_qr_poll", {
          qrToken: qrData.qr_token,
        });
        if (cancelled) return;

        if (poll.state === "confirmed" && poll.cookie) {
          clearInterval(timer);
          setQuarkCookie(poll.cookie);
          const welcome = poll.nickname ? ` (${poll.nickname})` : "";
          const target = resolveSingleTarget("quark", poll.nickname || undefined);
          setQrHint(`扫码成功${welcome}！正在自动挂载夸克网盘 (${target.mountPath})...`);
          setSubmitting(true);
          try {
            const mounted = await invoke<MountedDriveSummary>("mount_quark", {
              input: {
                mount_path: target.mountPath,
                remark: target.remark,
                cookie: poll.cookie,
                root_folder_id: quarkRootFolder || "0",
              },
            });
            onToast(`夸克网盘${welcome}已自动挂载至 ${mounted.mount_path}！`);
            setQrData(null);
            setCustomRemark("");
            setCustomMountPath("");
            onMounted(mounted);
          } catch (mErr) {
            notify("error", `夸克自动挂载失败: ${String(mErr)}`);
          } finally {
            setSubmitting(false);
          }
        } else if (poll.state === "expired") {
          clearInterval(timer);
          setQrData(null);
          setQrHint("二维码已过期，请点击刷新重新生成");
        }
      } catch {
        // 忽略单次网络抖动
      }
    }, 2200);

    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [
    open,
    brand,
    quarkMode,
    qrData,
    batchMode,
    quarkRootFolder,
    resolveSingleTarget,
    onMounted,
    onToast,
    notify,
  ]);

  // ==================== Google Drive 非阻塞 127.0.0.1 闭环回调监听与自动挂载 / 一键原地续签 ====================
  const executeMountGoogleWithToken = useCallback(
    async (
      tokenToUse: string,
      cidToUse: string,
      csecToUse: string,
      useOnlineApi = false
    ) => {
      const target = resolveSingleTarget("gdrive");
      setSubmitting(true);
      setFeedback({
        kind: "info",
        text: `正在验证令牌并挂载 ${target.remark} (${target.mountPath})...`,
      });
      try {
        const mounted = await invoke<MountedDriveSummary>("mount_gdrive", {
          input: {
            mount_path: target.mountPath,
            remark: target.remark,
            refresh_token: tokenToUse.trim(),
            root_folder_id: gdRootFolder.trim() || "root",
            use_online_api: useOnlineApi,
            client_id: useOnlineApi ? "" : cidToUse.trim(),
            client_secret: useOnlineApi ? "" : csecToUse.trim(),
          },
        });
        setGdRefreshToken("");
        setCustomRemark("");
        setCustomMountPath("");
        setFeedback({
          kind: "success",
          text: `${mounted.remark || "Google Drive"} (${mounted.mount_path}) 挂载成功！`,
        });
        onToast(`${mounted.remark || "Google Drive"} 已成功挂载！`);
        onMounted(mounted);
      } catch (err) {
        notify("error", `Google Drive 挂载失败：${String(err)}`);
      } finally {
        setSubmitting(false);
      }
    },
    [gdRootFolder, resolveSingleTarget, notify, onMounted, onToast]
  );

  useEffect(() => {
    if (!gdLoopbackSession) return;

    let stopped = false;
    gdHandlingCompleteRef.current = false;

    const checkOnce = async () => {
      if (stopped || gdHandlingCompleteRef.current) return;
      try {
        const poll = await invoke<GoogleLoopbackPollResult>("google_loopback_poll", {
          sessionId: gdLoopbackSession.session_id,
        });
        if (stopped || gdHandlingCompleteRef.current) return;

        setGdLoopbackMsg(poll.message);

        if (poll.state === "completed" && poll.refresh_token) {
          gdHandlingCompleteRef.current = true;
          const rt = poll.refresh_token;
          const completedSessionId = gdLoopbackSession.session_id;
          const targetRowId = gdLoopbackTargetRowId;
          const activeReauth = gdReauthTarget;
          setGdLoopbackSession(null);
          setGdLoopbackTargetRowId(null);
          setGdReauthTarget(null);
          if (activeReauth) {
            setSubmitting(true);
            setFeedback({
              kind: "info",
              text: `已捕获新授权，正在原地续签 ${activeReauth.remark || activeReauth.mountPath}...`,
            });
            try {
              const updated = await invoke<MountedDriveSummary>(
                "google_drive_reauth_complete",
                {
                  driveId: activeReauth.driveId,
                  sessionId: completedSessionId,
                  refreshToken: null,
                }
              );
              const refreshed = await invoke<MountedDriveSummary[]>("list_drives").catch(
                () =>
                  drives.map((item) =>
                    item.id === updated.id ? updated : item
                  )
              );
              onDrivesChanged(refreshed);
              setFeedback({
                kind: "success",
                text: `${updated.remark || updated.mount_path} 续签成功并已恢复在线！`,
              });
              onToast(`${updated.remark || updated.mount_path} 已续签恢复在线！`);
            } catch (reauthErr) {
              notify("error", `一键续签写盘失败：${String(reauthErr)}`);
            } finally {
              setSubmitting(false);
            }
          } else if (targetRowId) {
            updateBatchRow("gdrive", targetRowId, {
              credential: rt,
              status: "idle",
              errorMsg: undefined,
            });
            setFeedback({
              kind: "success",
              text: "已捕获 Google 刷新令牌并回填至对应账号卡片，可继续授权下一个账号或一次挂载全部。",
            });
            onToast("已捕获 Google 令牌并回填到卡片！");
          } else {
            setGdRefreshToken(rt);
            onToast("已捕获 Google OAuth 刷新令牌，正在自动挂载...");
            await executeMountGoogleWithToken(rt, gdClientId, gdClientSecret, false);
          }
        } else if (poll.state === "failed") {
          gdHandlingCompleteRef.current = true;
          setGdLoopbackSession(null);
          setGdLoopbackTargetRowId(null);
          setGdReauthTarget(null);
          notify("error", poll.error || poll.message || "Google 闭环授权失败");
        } else if (poll.state === "cancelled") {
          gdHandlingCompleteRef.current = true;
          setGdLoopbackSession(null);
          setGdLoopbackTargetRowId(null);
          setGdReauthTarget(null);
        }
      } catch (err) {
        if (!stopped) {
          setGdLoopbackSession(null);
          setGdLoopbackTargetRowId(null);
          setGdReauthTarget(null);
          notify("error", String(err));
        }
      }
    };

    const timer = setInterval(checkOnce, 900);
    const onResume = () => {
      if (document.visibilityState === "visible") {
        checkOnce();
      }
    };
    document.addEventListener("visibilitychange", onResume);
    window.addEventListener("focus", checkOnce);

    return () => {
      stopped = true;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onResume);
      window.removeEventListener("focus", checkOnce);
    };
  }, [
    gdLoopbackSession,
    gdLoopbackTargetRowId,
    gdReauthTarget,
    gdClientId,
    gdClientSecret,
    drives,
    onDrivesChanged,
    updateBatchRow,
    executeMountGoogleWithToken,
    notify,
    onToast,
  ]);

  const handleStartGoogleReauth = async (drive: MountedDriveSummary) => {
    triggerHaptic("light");
    setGdReauthStartingId(drive.id);
    setGdLoopbackTargetRowId(null);
    setFeedback({
      kind: "info",
      text: `正在为「${drive.remark || drive.mount_path}」启动一键原地续签...`,
    });
    try {
      const res = await invoke<GoogleDriveReauthStartResult>(
        "google_drive_reauth_start",
        { driveId: drive.id }
      );
      if (res.mode === "loopback" && res.session) {
        setGdReauthTarget({
          driveId: res.drive_id,
          mountPath: res.mount_path,
          remark: res.remark,
        });
        setGdLoopbackSession(res.session);
        setGdLoopbackMsg(res.message);
        const launched = await openExternalBrowser(res.session.auth_url);
        if (launched) {
          setFeedback({
            kind: "info",
            text: `已拉起浏览器为「${res.remark || res.mount_path}」续签（复用已存凭据，无需重填 ID/Secret），完成后将自动恢复在线`,
          });
          onToast("已拉起浏览器续签，确认授权后自动恢复在线");
        } else {
          await copyTextSafe(res.session.auth_url);
          notify(
            "info",
            "系统拦截了自动跳转，已复制续签授权链接，请打开浏览器粘贴完成授权"
          );
        }
      } else {
        setBrand("gdrive");
        setMountActionMode("update");
        setUpdateTargetPath(drive.mount_path);
        setBatchMode(false);
        setGdAuthMode("online_api");
        if (res.online_token_url) {
          void openExternalBrowser(res.online_token_url);
        }
        notify("info", res.message);
      }
    } catch (err) {
      notify("error", `启动一键续签失败：${String(err)}`);
    } finally {
      setGdReauthStartingId(null);
    }
  };

  const handleStartGoogleLoopback = async (targetRow?: BatchMountDraftRow) => {
    const cid = (targetRow?.overrideClientId.trim() || gdClientId.trim());
    const csec = (targetRow?.overrideClientSecret.trim() || gdClientSecret.trim());
    if (!cid || !csec) {
      notify("error", "请先填写您的 Google OAuth Client ID 与 Client Secret");
      return;
    }

    setGdStartingLoopback(true);
    setGdReauthTarget(null);
    setGdLoopbackTargetRowId(targetRow?.id ?? null);
    setFeedback({
      kind: "info",
      text: targetRow
        ? "正在唤起浏览器为该账号卡片获取 Google 令牌（授权完成后自动回填）..."
        : "正在启动本地 127.0.0.1 回调监听并唤起系统浏览器...",
    });

    try {
      const session = await invoke<GoogleLoopbackStartResult>(
        "google_loopback_start",
        {
          clientId: cid,
          clientSecret: csec,
        }
      );
      setGdLoopbackSession(session);
      setGdLoopbackMsg(
        `正在监听 127.0.0.1:${session.port} 等待外部浏览器完成 Google 授权...`
      );

      const launched = await openExternalBrowser(session.auth_url);
      if (launched) {
        setFeedback({
          kind: "info",
          text: targetRow
            ? "已拉起系统浏览器，请登录对应的 Google 账号完成授权，令牌将自动回填到此卡片"
            : "已拉起系统浏览器，请在浏览器中完成 Google 登录授权后返回应用",
        });
        onToast(
          targetRow
            ? "已拉起外部浏览器，授权完成后自动回填到账号卡片"
            : "已拉起外部浏览器，完成登录授权后将自动挂载"
        );
      } else {
        await copyTextSafe(session.auth_url);
        notify(
          "info",
          "系统拦截了自动跳转，已为您复制授权链接，请打开手机浏览器粘贴访问"
        );
      }
    } catch (err) {
      setGdLoopbackTargetRowId(null);
      notify("error", `启动闭环授权失败：${String(err)}`);
    } finally {
      setGdStartingLoopback(false);
    }
  };

  const handleCancelGoogleLoopback = async () => {
    if (!gdLoopbackSession) return;
    const sid = gdLoopbackSession.session_id;
    setGdLoopbackSession(null);
    setGdLoopbackTargetRowId(null);
    setGdReauthTarget(null);
    try {
      await invoke("google_loopback_cancel", { sessionId: sid });
    } catch {
      // ignore
    }
    notify("info", "已取消等待浏览器授权回调");
  };

  const handleMountGdriveManual = async () => {
    if (!gdRefreshToken.trim()) {
      notify("error", "请先完成浏览器授权获取令牌，或手动粘贴 Refresh Token");
      return;
    }
    if (gdAuthMode === "online_api") {
      await executeMountGoogleWithToken(gdRefreshToken, "", "", true);
      return;
    }
    if (!gdClientId.trim() || !gdClientSecret.trim()) {
      notify(
        "error",
        "请先填写与该令牌匹配的 Google OAuth Client ID 与 Client Secret"
      );
      return;
    }
    await executeMountGoogleWithToken(gdRefreshToken, gdClientId, gdClientSecret, false);
  };

  const openExternal = async (url: string) => {
    const ok = await openExternalBrowser(url);
    if (ok) {
      onToast("已在系统外部浏览器中打开页面");
    } else {
      const copied = await copyTextSafe(url);
      notify(
        "info",
        copied
          ? `未能自动唤起浏览器，已复制链接至剪贴板：${url}`
          : `请在系统浏览器打开：${url}`
      );
    }
  };

  const pasteFromClipboard = async (setter: (v: string) => void) => {
    const res = await readTextSafe();
    if (!res.ok) {
      notify("info", "当前系统限制自动读取剪贴板，请长按输入框选择「粘贴」");
      return;
    }
    if (res.text.trim()) {
      setter(res.text.trim());
      setFeedback(null);
      onToast("已从剪贴板粘贴凭证");
    } else {
      notify("error", "剪贴板当前为空，请先复制令牌内容");
    }
  };

  const handleMountAliyun = async () => {
    if (!aliRefreshToken.trim()) {
      notify("error", "请先获取并粘贴阿里云盘 Refresh Token");
      return;
    }
    const target = resolveSingleTarget(
      "aliyun",
      aliDriveType === "resource" ? "资源库" : "备份盘"
    );
    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在连接并挂载 ${target.remark} (${target.mountPath})...`,
    });
    try {
      const mounted = await invoke<MountedDriveSummary>("mount_aliyun", {
        input: {
          mount_path: target.mountPath,
          remark: target.remark,
          refresh_token: aliRefreshToken.trim(),
          drive_type: aliDriveType,
          root_folder_id: aliRootFolder.trim() || "root",
          client_id: aliClientId.trim() || null,
          client_secret: aliClientSecret.trim() || null,
        },
      });
      setAliRefreshToken("");
      setCustomRemark("");
      setCustomMountPath("");
      onToast(`${mounted.remark || "阿里云盘"} 已成功接入！`);
      onMounted(mounted);
    } catch (err) {
      notify("error", `阿里云盘挂载失败：${String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  const handleMountQuarkCookie = async () => {
    if (!quarkCookie.trim()) {
      notify("error", "请粘贴夸克网盘 Cookie，或切换到上方手机扫码模式");
      return;
    }
    const target = resolveSingleTarget("quark");
    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在验证并挂载 ${target.remark} (${target.mountPath})...`,
    });
    try {
      const mounted = await invoke<MountedDriveSummary>("mount_quark", {
        input: {
          mount_path: target.mountPath,
          remark: target.remark,
          cookie: quarkCookie.trim(),
          root_folder_id: quarkRootFolder.trim() || "0",
        },
      });
      setQuarkCookie("");
      setCustomRemark("");
      setCustomMountPath("");
      onToast(`${mounted.remark || "夸克网盘"} 已成功接入！`);
      onMounted(mounted);
    } catch (err) {
      notify("error", `夸克网盘挂载失败：${String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  const handleToggleDrive = async (d: MountedDriveSummary) => {
    try {
      const next = await invoke<MountedDriveSummary[]>("set_drive_enabled", {
        id: d.id,
        enable: d.disabled,
      });
      onDrivesChanged(next);
      onToast(
        d.disabled
          ? `已启用 ${d.remark || d.mount_path}`
          : `已暂停 ${d.remark || d.mount_path}`
      );
    } catch (err) {
      notify("error", String(err));
    }
  };

  const handleUnmountDrive = async (d: MountedDriveSummary) => {
    try {
      const next = await invoke<MountedDriveSummary[]>("unmount_drive", {
        id: d.id,
      });
      onDrivesChanged(next);
      onToast(`已移除网盘挂载 ${d.mount_path}`);
    } catch (err) {
      notify("error", String(err));
    }
  };

  const handleToggleHomeVisibility = async (d: MountedDriveSummary) => {
    const curVisible = d.show_on_home !== false;
    const nextVisible = !curVisible;
    try {
      await invoke("set_drive_home_visibility", {
        mountPath: d.mount_path,
        showOnHome: nextVisible,
      });
      const refreshed = await invoke<MountedDriveSummary[]>("list_drives");
      onDrivesChanged(refreshed);
      onToast(
        nextVisible
          ? `已允许「${d.remark || d.mount_path}」在主页显示`
          : `已隐藏「${d.remark || d.mount_path}」· 保持后台登录态可供下载与转存`
      );
    } catch (err) {
      notify("error", String(err));
    }
  };

  const handleOpenBaiduAuthLogin = async () => {
    if (typeof window !== "undefined" && window.CloudGlassAndroid?.openVideoAuthLogin) {
      const ok = window.CloudGlassAndroid.openVideoAuthLogin(
        "https://pan.baidu.com/",
        "baidu",
        "百度网盘"
      );
      if (ok) {
        onToast("请在弹出的百度网盘页面登录，完成后点击右上角「完成登录并同步」");
        return;
      }
    }
    setBaiduBusy(true);
    try {
      await invoke("baidu_open_login_window");
      onToast("已打开百度网盘登录窗口：登录后关闭窗口即自动提取转存权限（不在主页占位）");
    } catch (err) {
      notify("error", String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleSaveBaiduManualCookie = async () => {
    if (!baiduCookieInput.trim()) {
      notify("error", "请先粘贴包含 BDUSS 的百度网盘 Cookie");
      return;
    }
    setBaiduBusy(true);
    try {
      const st = await invoke<BaiduAuthStatus>("baidu_save_auth_cookie", {
        rawCookie: baiduCookieInput.trim(),
      });
      setBaiduAuth(st);
      setBaiduCookieInput("");
      notify(
        "success",
        `百度网盘授权成功${st.nickname ? ` (${st.nickname})` : ""}！现在可直接解析转存百度分享链接。`
      );
    } catch (err) {
      notify("error", String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleMountGenericSubmit = async () => {
    const cleanPath = genericMountPath.trim();
    if (!cleanPath || cleanPath === "/") {
      notify("error", "请填写有效的挂载路径（例如 /123 或 /onedrive）");
      return;
    }
    const tpl = driverTemplates.find((t) => t.driver_name === selectedDriverName);
    const addition: Record<string, unknown> = {};
    if (tpl) {
      for (const f of tpl.fields) {
        const rawVal = genericFields[f.name];
        if (f.required && (rawVal === undefined || String(rawVal).trim() === "")) {
          notify("error", `请填写必填参数：${f.name}`);
          return;
        }
        if (f.field_type === "bool") {
          addition[f.name] = Boolean(rawVal);
        } else if (f.field_type === "number") {
          const n = Number(rawVal);
          addition[f.name] = Number.isFinite(n) ? n : 0;
        } else {
          addition[f.name] = rawVal === undefined ? "" : String(rawVal);
        }
      }
    }

    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在验证并挂载 ${genericRemark || selectedDriverName} (${cleanPath})...`,
    });
    try {
      const mounted = await invoke<MountedDriveSummary>("mount_generic_drive", {
        input: {
          mount_path: cleanPath,
          driver: selectedDriverName,
          remark: genericRemark.trim() || selectedDriverName,
          addition,
          show_on_home: genericShowOnHome,
        },
      });
      onToast(
        genericShowOnHome
          ? `${mounted.remark || mounted.mount_path} 已挂载并显示在主页！`
          : `${mounted.remark || mounted.mount_path} 已静默挂载（仅后台保活，不占主页）！`
      );
      if (genericShowOnHome) {
        onMounted(mounted);
      } else {
        const refreshed = await invoke<MountedDriveSummary[]>("list_drives");
        onDrivesChanged(refreshed);
        setFeedback({
          kind: "success",
          text: `${mounted.remark} 已挂载并在后台保活！您随时可在上方切换「在主页显示」。`,
        });
      }
    } catch (err) {
      notify("error", `挂载失败：${String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  // ==================== 百度网盘 / 123云盘专属挂载（复用 OpenList 通用驱动安全通道） ====================
  /**
   * 以 OpenList 驱动模板默认值为基础，叠加专属表单参数后走 `mount_generic_drive` 幂等挂载：
   * - 已有同驱动主挂载时原地更新（保留用户既有挂载路径与主页显示偏好）；
   * - 预设路径已被其他驱动占用时拒绝覆盖，绝不静默破坏既有存储。
   */
  const mountCoreViaGeneric = async (
    brandKey: "baidu" | "pan123",
    driverName: string,
    fallbackAddition: Record<string, unknown>,
    overrides: Record<string, unknown>,
    explicitTarget?: { mountPath: string; remark: string; showOnHome?: boolean }
  ): Promise<MountedDriveSummary> => {
    const wanted = driverName.toLowerCase();
    const tpl = driverTemplates.find((t) => t.driver_name.toLowerCase() === wanted);
    const realDriver = tpl?.driver_name ?? driverName;
    const tplDefaults: Record<string, unknown> = {};
    if (tpl) {
      for (const f of tpl.fields) {
        if (f.field_type === "bool") {
          tplDefaults[f.name] = f.default_value === "true";
        } else if (f.field_type === "number") {
          const n = Number(f.default_value);
          tplDefaults[f.name] = Number.isFinite(n) ? n : 0;
        } else {
          tplDefaults[f.name] = f.default_value || "";
        }
      }
    }

    const resolved = explicitTarget ?? resolveSingleTarget(brandKey);
    const targetPath = resolved.mountPath;
    const sameDriver = (d?: MountedDriveSummary) =>
      Boolean(d && d.driver.toLowerCase() === realDriver.toLowerCase());
    const occupant = drives.find(
      (d) => d.mount_path.toLowerCase() === targetPath.toLowerCase()
    );
    if (occupant && !sameDriver(occupant)) {
      throw new Error(
        `挂载路径 ${targetPath} 已被「${occupant.remark || occupant.driver}」占用，请更换挂载路径或在上方卸载后再试`
      );
    }
    const keepVisible =
      resolved.showOnHome ?? (occupant ? occupant.show_on_home !== false : true);

    return invoke<MountedDriveSummary>("mount_generic_drive", {
      input: {
        mount_path: targetPath,
        driver: realDriver,
        remark: resolved.remark || occupant?.remark?.trim() || DRIVE_META[brandKey].label,
        // 百度 / 123 下载直链均强制校验 UA / Referer，走本机 OpenList 代理确保预览、播放与中转稳定
        web_proxy: true,
        addition: { ...fallbackAddition, ...tplDefaults, ...overrides },
        show_on_home: keepVisible,
      },
    });
  };

  const handleMountBaidu = async () => {
    const rt = bdRefreshToken.trim();
    if (!rt) {
      notify("error", "请先获取并粘贴百度网盘 Refresh Token");
      return;
    }
    const cid = bdClientId.trim();
    const csec = bdClientSecret.trim();
    if (Boolean(cid) !== Boolean(csec)) {
      notify("error", "自定义 Client ID 与 Client Secret 需同时填写，或同时留空");
      return;
    }
    const useOwnClient = Boolean(cid && csec);
    const target = resolveSingleTarget("baidu");
    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在验证令牌并挂载 ${target.remark} (${target.mountPath})...`,
    });
    try {
      const mounted = await mountCoreViaGeneric(
        "baidu",
        "BaiduNetdisk",
        BAIDU_FALLBACK_ADDITION,
        {
          refresh_token: rt,
          root_folder_path: bdRootPath.trim() || "/",
          download_api: "official",
          use_online_api: !useOwnClient,
          ...(useOwnClient ? { client_id: cid, client_secret: csec } : {}),
        },
        target
      );
      setBdRefreshToken("");
      setCustomRemark("");
      setCustomMountPath("");
      setFeedback({
        kind: "success",
        text: `${mounted.remark || "百度网盘"} (${mounted.mount_path}) 挂载成功！`,
      });
      onToast(`${mounted.remark || "百度网盘"} 已成功接入！`);
      onMounted(mounted);
    } catch (err) {
      notify("error", `百度网盘挂载失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  const handleMountPan123 = async () => {
    const user = p123Username.trim();
    const pwd = p123Password;
    if (!user || !pwd) {
      notify("error", "请填写 123云盘登录账号（手机号 / 邮箱）与密码");
      return;
    }
    const target = resolveSingleTarget("pan123");
    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在登录并挂载 ${target.remark} (${target.mountPath})...`,
    });
    try {
      const mounted = await mountCoreViaGeneric(
        "pan123",
        "123Pan",
        PAN123_FALLBACK_ADDITION,
        {
          username: user,
          password: pwd,
          root_folder_id: p123RootFolder.trim() || "0",
        },
        target
      );
      setP123Password("");
      setP123ShowPwd(false);
      setCustomRemark("");
      setCustomMountPath("");
      setFeedback({
        kind: "success",
        text: `${mounted.remark || "123云盘"} (${mounted.mount_path}) 挂载成功！`,
      });
      onToast(`${mounted.remark || "123云盘"} 已成功接入！`);
      onMounted(mounted);
    } catch (err) {
      notify("error", `123云盘挂载失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  /** 一次性批量挂载多个同类型网盘（例如一次挂载 3 个 Google Drive） */
  const handleBatchMountSubmit = async (targetBrand: CoreDriveBrand) => {
    const rows = batchRowsByBrand[targetBrand] ?? [];
    const plan = allocateBatchMountPlan(
      targetBrand,
      drives,
      rows.map((r) => ({ remark: r.remark, mountPath: r.mountPath }))
    );

    const readyIndices: number[] = [];
    for (let i = 0; i < rows.length; i += 1) {
      const r = rows[i];
      if (targetBrand === "pan123") {
        if (r.credential.trim() && r.secret) readyIndices.push(i);
      } else if (r.credential.trim()) {
        readyIndices.push(i);
      }
    }

    if (readyIndices.length === 0) {
      notify(
        "error",
        targetBrand === "pan123"
          ? "请至少为 1 张账号卡片填写 123云盘账号与密码"
          : `请至少为 1 张卡片填写 ${DRIVE_META[targetBrand].label} 授权凭证`
      );
      return;
    }

    if (targetBrand === "gdrive") {
      for (const idx of readyIndices) {
        const r = rows[idx];
        const cid = r.overrideClientId.trim() || gdClientId.trim();
        const csec = r.overrideClientSecret.trim() || gdClientSecret.trim();
        if (!cid || !csec) {
          notify(
            "error",
            `第 ${idx + 1} 张卡片缺少 Google OAuth Client ID 或 Client Secret，请先在上方统一填写或展开卡片单独填写`
          );
          return;
        }
      }
    }

    setBatchSubmitting(true);
    setSubmitting(true);
    setFeedback({
      kind: "info",
      text: `正在依次挂载 ${readyIndices.length} 个 ${DRIVE_META[targetBrand].label}...`,
    });

    let successCount = 0;
    const failedMessages: string[] = [];

    try {
      for (const idx of readyIndices) {
        const row = rows[idx];
        const slot = plan[idx];
        updateBatchRow(targetBrand, row.id, {
          status: "mounting",
          errorMsg: undefined,
        });

        try {
          let mounted: MountedDriveSummary;
          if (targetBrand === "gdrive") {
            const cid = row.overrideClientId.trim() || gdClientId.trim();
            const csec = row.overrideClientSecret.trim() || gdClientSecret.trim();
            mounted = await invoke<MountedDriveSummary>("mount_gdrive", {
              input: {
                mount_path: slot.mountPath,
                remark: slot.remark,
                refresh_token: row.credential.trim(),
                root_folder_id: row.rootFolder.trim() || "root",
                use_online_api: false,
                client_id: cid,
                client_secret: csec,
              },
            });
          } else if (targetBrand === "aliyun") {
            mounted = await invoke<MountedDriveSummary>("mount_aliyun", {
              input: {
                mount_path: slot.mountPath,
                remark: slot.remark,
                refresh_token: row.credential.trim(),
                drive_type: row.aliDriveType,
                root_folder_id: row.rootFolder.trim() || "root",
                client_id: aliClientId.trim() || null,
                client_secret: aliClientSecret.trim() || null,
              },
            });
          } else if (targetBrand === "quark") {
            mounted = await invoke<MountedDriveSummary>("mount_quark", {
              input: {
                mount_path: slot.mountPath,
                remark: slot.remark,
                cookie: row.credential.trim(),
                root_folder_id: row.rootFolder.trim() || "0",
              },
            });
          } else if (targetBrand === "baidu") {
            const cid = bdClientId.trim();
            const csec = bdClientSecret.trim();
            const useOwnClient = Boolean(cid && csec);
            mounted = await mountCoreViaGeneric(
              "baidu",
              "BaiduNetdisk",
              BAIDU_FALLBACK_ADDITION,
              {
                refresh_token: row.credential.trim(),
                root_folder_path: row.rootFolder.trim() || "/",
                download_api: "official",
                use_online_api: !useOwnClient,
                ...(useOwnClient ? { client_id: cid, client_secret: csec } : {}),
              },
              { mountPath: slot.mountPath, remark: slot.remark, showOnHome: true }
            );
          } else {
            mounted = await mountCoreViaGeneric(
              "pan123",
              "123Pan",
              PAN123_FALLBACK_ADDITION,
              {
                username: row.credential.trim(),
                password: row.secret,
                root_folder_id: row.rootFolder.trim() || "0",
              },
              { mountPath: slot.mountPath, remark: slot.remark, showOnHome: true }
            );
          }
          successCount += 1;
          updateBatchRow(targetBrand, row.id, {
            status: "done",
            mountedPath: mounted.mount_path,
            credential: "",
            secret: "",
          });
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          failedMessages.push(`${slot.remark}: ${msg}`);
          updateBatchRow(targetBrand, row.id, {
            status: "error",
            errorMsg: msg,
          });
        }
      }

      try {
        const refreshed = await invoke<MountedDriveSummary[]>("list_drives");
        onDrivesChanged(refreshed);
      } catch {
        // 忽略偶发列表刷新抖动
      }

      if (failedMessages.length === 0) {
        const msg = `已一次成功挂载 ${successCount} 个 ${DRIVE_META[targetBrand].label}！`;
        setFeedback({ kind: "success", text: msg });
        onToast(msg);
      } else if (successCount > 0) {
        const msg = `成功挂载 ${successCount} 个，${failedMessages.length} 个失败（${failedMessages[0]}）`;
        setFeedback({ kind: "info", text: msg });
        onToast(msg);
      } else {
        notify("error", `批量挂载失败：${failedMessages[0]}`);
      }
    } finally {
      setBatchSubmitting(false);
      setSubmitting(false);
    }
  };

  const activeMounted =
    brand !== "more" ? findPrimaryCoreDrive(brand, drives) : undefined;
  const currentGenericTpl = driverTemplates.find(
    (t) => t.driver_name === selectedDriverName
  );
  const gdriveReachable = engineStatus?.google_drive.reachable ?? false;
  const isWaitingLoopback = Boolean(gdLoopbackSession);

  const onlineCloudCount = useMemo(
    () => cloudDrives.filter((d) => !d.disabled && d.status === "work").length,
    [cloudDrives]
  );
  const pausedCloudCount = useMemo(
    () => cloudDrives.filter((d) => d.disabled).length,
    [cloudDrives]
  );
  const issueCloudCount = cloudDrives.length - onlineCloudCount - pausedCloudCount;

  const mountedStatusSummary = useMemo(() => {
    if (cloudDrives.length === 0) return "尚未挂载网盘";
    const parts: string[] = [];
    if (onlineCloudCount > 0) parts.push(`${onlineCloudCount} 个在线`);
    if (pausedCloudCount > 0) parts.push(`${pausedCloudCount} 个暂停`);
    if (issueCloudCount > 0) parts.push(`${issueCloudCount} 个需检查`);
    return parts.join(" · ");
  }, [cloudDrives.length, onlineCloudCount, pausedCloudCount, issueCloudCount]);

  const startInlineRenameDrive = (drive: MountedDriveSummary) => {
    triggerHaptic("light");
    setEditingDriveId(drive.id);
    setEditRemark((drive.remark || "").trim() || drive.mount_path.replace(/^\//, ""));
    setEditMountPath(drive.mount_path);
  };

  const cancelInlineRenameDrive = () => {
    setEditingDriveId(null);
    setEditRemark("");
    setEditMountPath("");
  };

  const handleSaveInlineRename = async (drive: MountedDriveSummary) => {
    const cleanRemark = editRemark.trim();
    if (!cleanRemark) {
      onToast("网盘名称不能为空");
      return;
    }
    const rawId = editMountPath.trim();
    const normalizedId = rawId
      ? rawId.startsWith("/")
        ? rawId
        : `/${rawId}`
      : drive.mount_path;
    setRenamingDrive(true);
    try {
      const res = await invoke<{
        drive: MountedDriveSummary;
        old_mount_path: string;
        new_mount_path: string;
      }>("rename_drive", {
        input: {
          id: drive.id,
          remark: cleanRemark,
          mount_path:
            normalizedId.toLowerCase() !== drive.mount_path.toLowerCase()
              ? normalizedId
              : null,
        },
      });
      const refreshed = await invoke<MountedDriveSummary[]>("list_drives").catch(
        () =>
          drives.map((item) =>
            item.id === drive.id
              ? {
                  ...item,
                  remark: res.drive.remark,
                  mount_path: res.drive.mount_path,
                }
              : item
          )
      );
      onDrivesChanged(refreshed);
      if (
        res.old_mount_path &&
        res.new_mount_path &&
        res.old_mount_path.toLowerCase() !== res.new_mount_path.toLowerCase()
      ) {
        onDriveRenamed?.(res.old_mount_path, res.new_mount_path);
        onToast(`已修改为「${res.drive.remark}」(${res.new_mount_path})`);
      } else {
        onToast(`已改名为「${res.drive.remark}」`);
      }
      cancelInlineRenameDrive();
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err));
    } finally {
      setRenamingDrive(false);
    }
  };

  const expiredGdrives = useMemo(
    () => cloudDrives.filter((d) => isGdriveAuthExpiredDrive(d)),
    [cloudDrives]
  );

  const googleConsoleLink = (
    <div className="flex flex-wrap items-center gap-1.5">
      <button
        type="button"
        onClick={() => void openExternal(GOOGLE_CLOUD_CLIENTS_URL)}
        className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-3 py-1.5 text-[11.5px] font-medium"
      >
        <ExternalLink size={13} /> 打开 OAuth 客户端控制台
      </button>
      <button
        type="button"
        data-testid="gdrive-open-audience-btn"
        onClick={() => void openExternal(GOOGLE_CLOUD_AUDIENCE_URL)}
        className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-3 py-1.5 text-[11.5px] font-medium"
      >
        <ShieldCheck size={13} /> 发布为生产环境（防 7 天过期）
      </button>
    </div>
  );

  const brandSelectorBlock = (
    <div className="space-y-3">
      <div className="flex items-center gap-2.5">
        {brand === "more" ? (
          <span className="cg-icon-lens flex h-9 w-9 shrink-0 items-center justify-center rounded-[11px]">
            <Sparkles className="cg-text h-4 w-4" />
          </span>
        ) : (
          <DriveBrandTile kind={brand} size={36} />
        )}
        <div className="min-w-0">
          <div className="cg-text text-xs font-bold">
            {embedded ? "挂载或新增网盘" : "选择网盘类型"}
          </div>
          <div className="cg-text-muted text-[10.5px]">
            支持同类型挂载多个账号，挂载后自动出现在导航菜单
          </div>
        </div>
      </div>
      <div
        role="group"
        aria-label="选择要挂载的网盘类型"
        data-testid="drive-brand-grid"
        className="grid w-full grid-cols-3 gap-2"
      >
        {[...BRAND_SELECT_OPTIONS, { value: "more" as const, label: "更多网盘" }].map(
          ({ value, label }) => {
            const matchedDrives = cloudDrives.filter((d) => d.kind === value);
            const active = brand === value;
            const detail =
              value === "more"
                ? "115 · WebDAV"
                : matchedDrives.length > 1
                  ? `已挂 ${matchedDrives.length} 个`
                  : !matchedDrives.length
                    ? "添加账号"
                    : matchedDrives[0].disabled
                      ? "已暂停"
                      : matchedDrives[0].status === "work"
                        ? "已挂载"
                        : "需检查";
            return (
              <button
                type="button"
                key={value}
                data-testid={`drive-brand-card-${value}`}
                aria-pressed={active}
                onClick={() => handleSelectBrand(value)}
                style={
                  active
                    ? { boxShadow: "inset 0 0 0 1.5px var(--cg-accent)" }
                    : undefined
                }
                className={`cg-tap flex min-w-0 flex-col items-center justify-center gap-1.5 rounded-2xl px-2 py-2.5 text-center transition-colors sm:flex-row sm:justify-start sm:gap-2.5 sm:px-3 sm:py-2.5 sm:text-left ${
                  active ? "cg-well" : "cg-btn-secondary"
                }`}
              >
                {value === "more" ? (
                  <span className="cg-icon-lens flex h-9 w-9 shrink-0 items-center justify-center rounded-[10px]">
                    <Sparkles className="cg-text h-4 w-4" />
                  </span>
                ) : (
                  <DriveBrandTile kind={value} size={36} />
                )}
                <span className="min-w-0 w-full sm:flex-1">
                  <span className="cg-text block truncate text-[11.5px] font-semibold leading-tight">
                    {label}
                  </span>
                  <span className="cg-text-muted mt-0.5 block truncate text-[10px] leading-tight">
                    {detail}
                  </span>
                </span>
              </button>
            );
          }
        )}
      </div>
    </div>
  );

  const mountedOverviewSection = embedded ? (
    <section className="space-y-2">
      {cloudDrives.length === 0 ? (
        <div className="cg-card-white rounded-[22px] px-4 py-3.5 text-xs">
          <div className="cg-text text-[13.5px] font-bold">已挂载网盘</div>
          <div className="cg-text-muted mt-1">
            尚未挂载网盘，可在下方下拉框选择任意网盘接入，支持一次挂载多个账号。
          </div>
        </div>
      ) : (
        <div className="cg-card-white overflow-hidden rounded-[22px]">
          {/* 一体化折叠顶栏：展开看列表，收起优雅缩为品牌微标队列 + 在线摘要 */}
          <button
            type="button"
            data-testid="mounted-drives-collapse-toggle"
            aria-expanded={!mountedCollapsed}
            onClick={toggleMountedCollapsed}
            className="cg-tap group flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors duration-200 hover:bg-black/[0.02] dark:hover:bg-white/[0.04]"
          >
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2">
                <span className="cg-text text-[13.5px] font-bold tracking-tight">
                  已挂载网盘
                </span>
                <span className="cg-num cg-ink-tint cg-text rounded-full px-2 py-0.5 text-[10.5px] font-semibold">
                  {cloudDrives.length} 个
                </span>
              </div>

              {mountedCollapsed ? (
                <div
                  data-testid="mounted-drives-collapsed-summary"
                  className="mt-2 flex flex-wrap items-center gap-2"
                >
                  <div className="flex items-center -space-x-1.5">
                    {cloudDrives.slice(0, 6).map((d) => {
                      const online = !d.disabled && d.status === "work";
                      return (
                        <span
                          key={d.id}
                          title={`${d.remark || d.mount_path} (${d.mount_path})`}
                          className="cg-pill-white relative flex h-6.5 w-6.5 items-center justify-center rounded-full"
                        >
                          <DriveBrandIcon kind={d.kind} size={14} />
                          <span
                            className={`absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full border-[1.5px] border-white ${
                              online
                                ? "bg-emerald-500"
                                : d.disabled
                                  ? "bg-slate-300"
                                  : "bg-amber-500"
                            }`}
                          />
                        </span>
                      );
                    })}
                    {cloudDrives.length > 6 && (
                      <span className="cg-num cg-pill-white cg-text-muted flex h-6.5 min-w-6.5 items-center justify-center rounded-full px-1.5 text-[10px] font-semibold">
                        +{cloudDrives.length - 6}
                      </span>
                    )}
                  </div>
                  <span className="cg-text-muted text-[11px] font-medium">
                    {mountedStatusSummary}
                  </span>
                </div>
              ) : (
                <p className="cg-text-muted mt-0.5 text-[11px]">
                  {cloudDrives.length >= 2 && onReorderDrives
                    ? "长按或拖动左侧手柄调整菜单顺序 · 隐藏后仍可用于后台转存"
                    : "已启用的网盘会自动出现在导航菜单，隐藏后仍可用于后台转存"}
                </p>
              )}
            </div>

            <span
              className="cg-btn-secondary flex h-7.5 shrink-0 items-center gap-1 rounded-full px-2.5 text-[11px] font-medium"
              aria-hidden="true"
            >
              <span>{mountedCollapsed ? "展开" : "收起"}</span>
              <ChevronDown
                className={`h-3.5 w-3.5 transition-transform duration-300 ease-[cubic-bezier(0.22,1,0.36,1)] ${
                  mountedCollapsed ? "rotate-0" : "rotate-180"
                }`}
              />
            </span>
          </button>

          {/* 双层 Grid 平滑展开容器（零跳变、克制丝滑、零 backdrop-filter） */}
          <div
            data-testid="mounted-drives-collapse-body"
            data-collapsed={mountedCollapsed ? "true" : "false"}
            style={{
              display: "grid",
              gridTemplateRows: mountedCollapsed ? "0fr" : "1fr",
              transition:
                "grid-template-rows 280ms cubic-bezier(0.22, 1, 0.36, 1)",
            }}
          >
            <div className="overflow-hidden">
              <div
                style={{
                  opacity: mountedCollapsed ? 0 : 1,
                  transform: mountedCollapsed
                    ? "translate3d(0, -4px, 0)"
                    : "translate3d(0, 0, 0)",
                  transition:
                    "opacity 210ms ease, transform 280ms cubic-bezier(0.22, 1, 0.36, 1)",
                }}
                className="cg-divider divide-y divide-slate-900/[0.055] border-t"
              >
                {cloudDrives.map((d, idx) => {
                  const visible = d.show_on_home !== false;
                  const online = !d.disabled && d.status === "work";
                  const canReorder = Boolean(onReorderDrives && cloudDrives.length >= 2);
                  const isBeingDragged =
                    mountedReorder.dragState.draggingKey === d.mount_path;
                  const isEditingThis = editingDriveId === d.id;
                  const shiftY = mountedReorder.getItemShiftY(idx);
                  const dragStyle: React.CSSProperties = isBeingDragged
                    ? {
                        transform: `translate3d(0, ${mountedReorder.dragState.dragDeltaY}px, 0) scale(1.012)`,
                        zIndex: 30,
                        position: "relative",
                        backgroundColor: "var(--cg-surface-card-solid)",
                        boxShadow: "0 10px 26px rgba(15, 23, 42, 0.16)",
                        borderRadius: "14px",
                      }
                    : mountedReorder.isDragging
                      ? {
                          transform: `translate3d(0, ${shiftY}px, 0)`,
                          transition:
                            "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                        }
                      : {};

                  return (
                    <div
                      key={d.id}
                      ref={mountedReorder.registerItemRef(d.mount_path)}
                      data-testid={`mounted-drive-item-${d.mount_path}`}
                      style={dragStyle}
                      onPointerDown={(e) => {
                        if (canReorder && !isEditingThis) {
                          mountedReorder.startLongPress(e, d.mount_path, idx);
                        }
                      }}
                      onPointerMove={mountedReorder.handlePointerMove}
                      onPointerUp={mountedReorder.handlePointerUp}
                      onPointerCancel={mountedReorder.handlePointerCancel}
                      className={`px-3.5 py-2.5 select-none ${
                        isBeingDragged ? "cursor-grabbing" : ""
                      }`}
                    >
                      <div
                        data-testid={`mounted-drive-row-${d.mount_path}`}
                        className="flex flex-col gap-2 md:flex-row md:items-center md:justify-between md:gap-3"
                      >
                        <div className="flex min-w-0 flex-1 items-center gap-2.5">
                          {canReorder && (
                            <span
                              role="button"
                              tabIndex={-1}
                              aria-label={`拖动调整 ${d.remark || d.mount_path} 顺序`}
                              title="按住拖动调整网盘顺序"
                              onPointerDown={(e) =>
                                mountedReorder.startImmediateDrag(e, d.mount_path, idx)
                              }
                              onPointerMove={mountedReorder.handlePointerMove}
                              onPointerUp={mountedReorder.handlePointerUp}
                              onPointerCancel={mountedReorder.handlePointerCancel}
                              className="cg-text-subtle flex h-6 w-5 shrink-0 cursor-grab touch-none items-center justify-center rounded-md opacity-55 transition-opacity hover:bg-black/[0.04] hover:opacity-100 active:cursor-grabbing dark:hover:bg-white/[0.06]"
                            >
                              <GripVertical className="h-3.5 w-3.5" />
                            </span>
                          )}
                          <DriveBrandTile kind={d.kind} size={34} />
                          <div className="min-w-0 flex-1">
                            <div className="flex min-w-0 items-center gap-1.5">
                              <span className="cg-text min-w-0 truncate text-[12.5px] font-semibold">
                                {d.remark || d.mount_path}
                              </span>
                              <span
                                className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                                  online
                                    ? "bg-emerald-500"
                                    : d.disabled
                                      ? "bg-slate-300"
                                      : "bg-amber-500"
                                }`}
                              />
                            </div>
                            <div className="mt-0.5 flex min-w-0 items-center gap-1.5">
                              <span className="cg-well cg-text-muted shrink-0 rounded-md px-1.5 py-0.25 font-mono text-[10px]">
                                {d.mount_path}
                              </span>
                              <span
                                className={`min-w-0 truncate text-[10.5px] ${
                                  !d.disabled && d.status !== "work"
                                    ? "text-rose-600"
                                    : "cg-text-muted"
                                }`}
                              >
                                {d.disabled
                                  ? "已暂停"
                                  : d.status === "work"
                                    ? visible
                                      ? "在线 · 菜单可见"
                                      : "在线 · 后台保活"
                                    : d.status_message || d.status}
                              </span>
                            </div>
                          </div>
                        </div>

                        <div
                          data-reorder-ignore="true"
                          className={`flex shrink-0 flex-wrap items-center gap-1.5 md:flex-nowrap md:justify-end ${
                            canReorder ? "pl-7 md:pl-0" : ""
                          }`}
                        >
                          {isGdriveAuthExpiredDrive(d) && (
                            <button
                              type="button"
                              data-testid={`reauth-gdrive-btn-${d.mount_path}`}
                              disabled={gdReauthStartingId === d.id || submitting}
                              onClick={() => void handleStartGoogleReauth(d)}
                              title="复用已保存的 Client ID/Secret 拉起浏览器原地续签"
                              className="cg-btn-primary inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2.5 text-[10.5px] font-semibold whitespace-nowrap disabled:opacity-55"
                            >
                              {gdReauthStartingId === d.id ? (
                                <DirectoryReadLoader
                                  variant="ring"
                                  size={11}
                                  color="#FFFFFF"
                                />
                              ) : (
                                <RefreshCw className="h-3 w-3 shrink-0" />
                              )}
                              <span>一键续签</span>
                            </button>
                          )}
                          {d.kind === "gdrive" &&
                            !d.disabled &&
                            d.status !== "work" &&
                            !isGdriveAuthExpiredDrive(d) && (
                              <button
                                type="button"
                                data-testid={`reconnect-gdrive-btn-${d.mount_path}`}
                                onClick={() => {
                                  triggerHaptic("light");
                                  void onRefreshProbe();
                                }}
                                title="重新检测代理并热重连 Google Drive"
                                className="cg-btn-primary inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2.5 text-[10.5px] font-semibold whitespace-nowrap"
                              >
                                <RefreshCw className="h-3 w-3 shrink-0" />
                                <span>重连</span>
                              </button>
                            )}
                          <button
                            type="button"
                            data-testid={`rename-drive-btn-${d.mount_path}`}
                            onClick={() =>
                              isEditingThis
                                ? cancelInlineRenameDrive()
                                : startInlineRenameDrive(d)
                            }
                            title="直接修改网盘名称与 ID"
                            className={`inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2 text-[10.5px] font-medium whitespace-nowrap ${
                              isEditingThis
                                ? "cg-btn-primary"
                                : "cg-btn-secondary"
                            }`}
                          >
                            <Pencil className="h-3 w-3 shrink-0" />
                            <span>改名</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => handleToggleHomeVisibility(d)}
                            title={visible ? "从菜单隐藏（保留后台转存）" : "恢复在菜单显示"}
                            className="cg-btn-secondary inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2 text-[10.5px] font-medium whitespace-nowrap"
                          >
                            {visible ? (
                              <>
                                <Eye className="h-3 w-3 shrink-0" />
                                <span>菜单显示</span>
                              </>
                            ) : (
                              <>
                                <EyeOff className="h-3 w-3 shrink-0" />
                                <span>已隐藏</span>
                              </>
                            )}
                          </button>
                          <button
                            type="button"
                            onClick={() => handleToggleDrive(d)}
                            className="cg-btn-secondary inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2 text-[10.5px] font-medium whitespace-nowrap"
                          >
                            <Power className="h-3 w-3 shrink-0" />
                            <span>{d.disabled ? "启用" : "暂停"}</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => handleUnmountDrive(d)}
                            title="卸载网盘"
                            className="cg-btn-secondary inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-rose-600 hover:border-rose-200 hover:bg-rose-50"
                          >
                            <Trash2 className="h-3 w-3 shrink-0" />
                          </button>
                        </div>
                      </div>

                      {/* 直接原地改名与修改网盘 ID，无需重填令牌 */}
                      {isEditingThis && (
                        <div
                          data-reorder-ignore="true"
                          data-testid={`rename-drive-editor-${d.mount_path}`}
                          className="cg-well mt-2.5 space-y-2 rounded-2xl p-3"
                        >
                          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                            <label className="block">
                              <span className="cg-text-muted block text-[10.5px] font-medium">
                                网盘名称
                              </span>
                              <input
                                type="text"
                                data-testid="rename-drive-remark-input"
                                value={editRemark}
                                disabled={renamingDrive}
                                onChange={(e) => setEditRemark(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") {
                                    e.preventDefault();
                                    void handleSaveInlineRename(d);
                                  } else if (e.key === "Escape") {
                                    cancelInlineRenameDrive();
                                  }
                                }}
                                placeholder="例如：私人片库 / XXX"
                                className="cg-card-white cg-text mt-1 w-full rounded-xl px-2.5 py-1.5 text-xs outline-none focus:ring-1 focus:ring-[var(--cg-accent)]"
                              />
                            </label>
                            <label className="block">
                              <span className="cg-text-muted block text-[10.5px] font-medium">
                                网盘 ID（挂载路径）
                              </span>
                              <input
                                type="text"
                                data-testid="rename-drive-path-input"
                                value={editMountPath}
                                disabled={renamingDrive}
                                onChange={(e) => setEditMountPath(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") {
                                    e.preventDefault();
                                    void handleSaveInlineRename(d);
                                  } else if (e.key === "Escape") {
                                    cancelInlineRenameDrive();
                                  }
                                }}
                                placeholder="/aliyun"
                                className="cg-card-white cg-text mt-1 w-full rounded-xl px-2.5 py-1.5 font-mono text-xs outline-none focus:ring-1 focus:ring-[var(--cg-accent)]"
                              />
                            </label>
                          </div>
                          <div className="flex items-center justify-between gap-2 pt-0.5">
                            <span className="cg-text-subtle text-[10px]">
                              直接保存生效，无需重新扫码或填写令牌
                            </span>
                            <div className="flex items-center gap-1.5">
                              <button
                                type="button"
                                disabled={renamingDrive}
                                onClick={cancelInlineRenameDrive}
                                className="cg-btn-secondary rounded-xl px-3 py-1 text-[11px] font-medium"
                              >
                                取消
                              </button>
                              <button
                                type="button"
                                data-testid="rename-drive-save-btn"
                                disabled={renamingDrive || !editRemark.trim()}
                                onClick={() => void handleSaveInlineRename(d)}
                                className="cg-btn-primary inline-flex items-center gap-1 rounded-xl px-3.5 py-1 text-[11px] font-semibold disabled:opacity-50"
                              >
                                {renamingDrive && (
                                  <DirectoryReadLoader
                                    variant="ring"
                                    size={11}
                                    color="#FFFFFF"
                                  />
                                )}
                                <span>保存</span>
                              </button>
                            </div>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          </div>

          {/* 检测到 Google Drive 令牌过期（常见 7 天 Testing 吊销）时展示紧凑长期解决卡 */}
          {expiredGdrives.length > 0 && (
            <div
              data-testid="gdrive-7day-fix-banner"
              className="cg-divider space-y-2 border-t px-4 py-3 text-[11px] leading-relaxed"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="cg-text flex items-center gap-1.5 font-semibold">
                  <AlertCircle className="h-3.5 w-3.5 shrink-0 text-amber-600" />
                  <span>
                    {expiredGdrives.length} 个 Google Drive 授权已过期（防 7 天断开指引）
                  </span>
                </div>
                <button
                  type="button"
                  data-testid="gdrive-banner-publish-btn"
                  onClick={() => void openExternal(GOOGLE_CLOUD_AUDIENCE_URL)}
                  className="cg-btn-secondary inline-flex shrink-0 items-center gap-1 rounded-lg px-2.5 py-1 text-[10.5px] font-semibold"
                >
                  <ExternalLink className="h-3 w-3" />
                  <span>前往发布为生产环境</span>
                </button>
              </div>
              <p className="cg-text-muted text-[10.5px]">
                Google Cloud 新建项目默认处于 <b className="cg-text">测试 (Testing)</b>{" "}
                状态，Google 会强制每 <b className="cg-text">7 天</b> 吊销令牌（
                <code className="font-mono">invalid_grant</code>）。打开上方发布页点击{" "}
                <b className="cg-text">发布应用 (Publish App)</b> 切换为生产环境（个人使用无需审核），再点列表里的{" "}
                <b className="cg-text">一键续签</b>（自动复用已存凭据）即可永久稳定挂载。
              </p>
              {gdLoopbackSession && gdReauthTarget && (
                <div className="cg-well flex flex-wrap items-center justify-between gap-2 rounded-xl px-3 py-2 text-[11px]">
                  <span className="cg-text flex items-center gap-1.5">
                    <GdriveAuthLoader variant="orbit" size={14} className="cg-text" />
                    <span>
                      正在等待「{gdReauthTarget.remark || gdReauthTarget.mountPath}」浏览器续签回调...
                    </span>
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => void openExternal(gdLoopbackSession.auth_url)}
                      className="cg-btn-secondary rounded-lg px-2 py-1 text-[10.5px]"
                    >
                      重开浏览器
                    </button>
                    <button
                      type="button"
                      onClick={handleCancelGoogleLoopback}
                      className="cg-btn-secondary rounded-lg px-2 py-1 text-[10.5px]"
                    >
                      取消
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </section>
  ) : null;

  /** 核心网盘多实例控制条：新增 vs 更新已有 + 单个添加 vs 一次挂多个 + 别名/自动路径 */
  const coreInstanceModeBar =
    brand !== "more" ? (
      <div className="cg-card space-y-2.5 rounded-2xl p-3 text-xs">
        <div className="flex flex-wrap items-center justify-between gap-2">
          {/* 新增 vs 更新已有（有同品牌实例时展示） */}
          {sameBrandDrives.length > 0 ? (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => setMountActionMode("new")}
                className={`cg-tap rounded-xl px-2.5 py-1 text-[11px] font-semibold transition-colors ${
                  effectiveMountActionMode === "new"
                    ? "cg-ink-tint cg-text"
                    : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.06]"
                }`}
              >
                + 新增一个
              </button>
              <button
                type="button"
                onClick={() => {
                  setMountActionMode("update");
                  setBatchMode(false);
                  if (!updateTargetPath && sameBrandDrives[0]) {
                    setUpdateTargetPath(sameBrandDrives[0].mount_path);
                  }
                }}
                className={`cg-tap rounded-xl px-2.5 py-1 text-[11px] font-semibold transition-colors ${
                  effectiveMountActionMode === "update"
                    ? "cg-ink-tint cg-text"
                    : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.06]"
                }`}
              >
                更新令牌 ({sameBrandDrives.length})
              </button>
            </div>
          ) : (
            <span className="cg-text text-[11.5px] font-semibold">
              挂载方式
            </span>
          )}

          {/* 单个添加 / 一次挂多个（新增模式可用） */}
          {effectiveMountActionMode === "new" && (
            <div
              role="tablist"
              aria-label="单盘或批量挂载模式"
              className="liquid-pill-track relative grid grid-cols-2 rounded-xl p-0.5 text-[11px]"
            >
              <div
                style={{
                  width: "calc((100% - 4px) / 2)",
                  transform: `translate3d(${batchMode ? 100 : 0}%, 0, 0)`,
                  transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
                }}
                className="liquid-glass pointer-events-none absolute top-0.5 bottom-0.5 left-0.5 rounded-[10px]"
              />
              <button
                type="button"
                role="tab"
                aria-selected={!batchMode}
                data-testid="mount-mode-single"
                onClick={() => setBatchMode(false)}
                className={`cg-tap relative z-10 rounded-[10px] px-2.5 py-1 ${
                  !batchMode ? "cg-text font-semibold" : "cg-text-muted"
                }`}
              >
                单个添加
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={batchMode}
                data-testid="mount-mode-batch"
                onClick={() => setBatchMode(true)}
                className={`cg-tap relative z-10 rounded-[10px] px-2.5 py-1 ${
                  batchMode ? "cg-text font-semibold" : "cg-text-muted"
                }`}
              >
                一次挂多个
              </button>
            </div>
          )}
        </div>

        {/* 原地更新已有实例选择器 */}
        {effectiveMountActionMode === "update" && sameBrandDrives.length > 0 && (
          <div className="flex flex-wrap items-center gap-2 pt-0.5">
            <span className="cg-text-muted shrink-0 text-[11px]">更新目标</span>
            <CgSelect
              aria-label="选择要更新凭证的已有网盘"
              value={selectedUpdateDrive?.mount_path ?? ""}
              onChange={(e) => setUpdateTargetPath(e.target.value)}
              wrapperClassName="min-w-0 flex-1"
            >
              {sameBrandDrives.map((d) => (
                <option key={d.mount_path} value={d.mount_path}>
                  {d.remark || d.mount_path} ({d.mount_path})
                </option>
              ))}
            </CgSelect>
          </div>
        )}

        {/* 单盘新增/更新的自定义名称与自动唯一挂载路径 */}
        {!batchMode && singleTargetPreview && (
          <div className="grid grid-cols-1 gap-2 pt-0.5 sm:grid-cols-2">
            <div>
              <label className="cg-text-muted text-[10.5px]">
                显示名称（可选，方便区分多账号）
              </label>
              <input
                value={customRemark}
                onChange={(e) => setCustomRemark(e.target.value)}
                placeholder={singleTargetPreview.remark}
                className="cg-well mt-1 w-full rounded-xl px-2.5 py-1.5 text-xs"
              />
            </div>
            <div>
              <label className="cg-text-muted flex items-center justify-between text-[10.5px]">
                <span>挂载路径</span>
                <span className="font-mono text-[10px] opacity-80">
                  自动：{singleTargetPreview.mountPath}
                </span>
              </label>
              <input
                value={
                  effectiveMountActionMode === "update"
                    ? singleTargetPreview.mountPath
                    : customMountPath
                }
                disabled={effectiveMountActionMode === "update"}
                onChange={(e) => setCustomMountPath(e.target.value)}
                placeholder={singleTargetPreview.mountPath}
                className="cg-well mt-1 w-full rounded-xl px-2.5 py-1.5 font-mono text-xs disabled:opacity-65"
              />
            </div>
          </div>
        )}
      </div>
    ) : null;

  /** 一次挂载多个同类型网盘工作区（支持 3+ 个 Google Drive / 阿里 / 夸克 / 百度 / 123云盘） */
  const readyBatchCount =
    brand === "more"
      ? 0
      : activeBatchRows.filter((r) =>
          brand === "pan123"
            ? Boolean(r.credential.trim() && r.secret)
            : Boolean(r.credential.trim())
        ).length;

  const batchMountWorkspace =
    brand !== "more" && effectiveMountActionMode === "new" && batchMode ? (
      <div className="space-y-3.5" data-testid="batch-mount-workspace">
        {brand === "gdrive" && (
          <>
            <div className="cg-card flex items-center justify-between gap-2 rounded-2xl p-3.5 text-xs">
              <div className="flex min-w-0 items-center gap-2.5">
                {gdriveReachable ? (
                  <Wifi className="cg-text h-4 w-4 shrink-0" />
                ) : (
                  <WifiOff className="cg-text-muted h-4 w-4 shrink-0" />
                )}
                <div className="min-w-0">
                  <div className="cg-text truncate font-semibold">
                    一次挂载多个 Google Drive · 共用或独立 OAuth 凭据
                  </div>
                  <div className="cg-text-muted truncate text-[11px]">
                    填好下方共用 Client ID / Secret，再给每个账号分别授权或粘贴 Refresh Token
                  </div>
                </div>
              </div>
              <button
                type="button"
                onClick={onRefreshProbe}
                className="cg-btn-secondary shrink-0 rounded-xl px-2.5 py-1 text-[11px] font-medium"
              >
                重测
              </button>
            </div>

            <div className="cg-card space-y-2 rounded-2xl p-3.5 text-xs">
              <div className="cg-text-strong text-xs font-semibold">
                1. 共用 Google OAuth 客户端凭据（所有账号默认共用）
              </div>
              {googleConsoleLink}
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <input
                  data-testid="batch-gdrive-client-id"
                  value={gdClientId}
                  onChange={(e) => setGdClientId(e.target.value)}
                  placeholder="Google OAuth Client ID (xxx.apps.googleusercontent.com)"
                  className="cg-well w-full rounded-xl px-3 py-2 text-xs"
                />
                <input
                  data-testid="batch-gdrive-client-secret"
                  type="password"
                  value={gdClientSecret}
                  onChange={(e) => setGdClientSecret(e.target.value)}
                  placeholder="Google OAuth Client Secret (GOCSPX-...)"
                  className="cg-well w-full rounded-xl px-3 py-2 text-xs"
                />
              </div>
              {gdLoopbackSession && gdLoopbackTargetRowId && (
                <div className="cg-well mt-2 flex flex-wrap items-center justify-between gap-2 rounded-xl px-3 py-2 text-[11px]">
                  <span className="cg-text flex items-center gap-1.5">
                    <GdriveAuthLoader variant="orbit" size={14} className="cg-text" />
                    <span>{gdLoopbackMsg || "等待浏览器授权回填到当前账号卡片..."}</span>
                  </span>
                  <button
                    type="button"
                    onClick={handleCancelGoogleLoopback}
                    className="cg-btn-secondary rounded-lg px-2 py-1 text-[10.5px]"
                  >
                    取消等待
                  </button>
                </div>
              )}
            </div>
          </>
        )}

        <div className="space-y-2.5">
          <div className="flex items-center justify-between">
            <span className="cg-text-strong text-xs font-semibold">
              {brand === "gdrive" ? "2. " : ""}
              待挂载的 {DRIVE_META[brand].label} 账号列表（{activeBatchRows.length} 个）
            </span>
            <button
              type="button"
              data-testid="batch-add-row-btn"
              onClick={() => addBatchRow(brand)}
              className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px] font-semibold"
            >
              <Plus className="h-3.5 w-3.5" />
              <span>再加一个账号</span>
            </button>
          </div>

          {activeBatchRows.map((row, idx) => {
            const slot = activeBatchPlan[idx];
            const isTargetLoopback =
              brand === "gdrive" &&
              isWaitingLoopback &&
              gdLoopbackTargetRowId === row.id;
            return (
              <div
                key={row.id}
                data-testid={`batch-row-${idx}`}
                className="cg-card-white space-y-2.5 rounded-2xl p-3.5 text-xs"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <span className="cg-ink-tint cg-text cg-num flex h-5.5 min-w-5.5 items-center justify-center rounded-full px-1.5 text-[10.5px] font-bold">
                      #{idx + 1}
                    </span>
                    <span className="cg-text-muted font-mono text-[11px]">
                      {row.mountedPath || slot?.mountPath}
                    </span>
                    {row.status === "done" && (
                      <span className="inline-flex items-center gap-1 rounded-full bg-emerald-50 px-2 py-0.5 text-[10px] font-semibold text-emerald-700">
                        <Check className="h-3 w-3" />
                        <span>已挂载</span>
                      </span>
                    )}
                    {row.status === "mounting" && (
                      <span className="cg-ink-tint cg-text inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold">
                        <DirectoryReadLoader variant="ring" size={11} />
                        <span>挂载中</span>
                      </span>
                    )}
                    {row.status === "error" && (
                      <span className="inline-flex items-center gap-1 rounded-full bg-rose-50 px-2 py-0.5 text-[10px] font-semibold text-rose-600">
                        <AlertCircle className="h-3 w-3" />
                        <span>失败</span>
                      </span>
                    )}
                  </div>
                  {activeBatchRows.length > 1 && (
                    <button
                      type="button"
                      disabled={batchSubmitting}
                      onClick={() => removeBatchRow(brand, row.id)}
                      title="移除此账号卡片"
                      className="cg-text-muted rounded-lg p-1 hover:bg-black/[0.05] hover:text-rose-600 disabled:opacity-40 dark:hover:bg-white/[0.08]"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  )}
                </div>

                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <input
                    data-testid={`batch-row-remark-${idx}`}
                    value={row.remark}
                    onChange={(e) =>
                      updateBatchRow(brand, row.id, { remark: e.target.value })
                    }
                    placeholder={`显示名称（默认：${slot?.remark ?? ""}）`}
                    className="cg-well w-full rounded-xl px-2.5 py-1.5 text-xs"
                  />
                  <input
                    data-testid={`batch-row-path-${idx}`}
                    value={row.mountPath}
                    onChange={(e) =>
                      updateBatchRow(brand, row.id, { mountPath: e.target.value })
                    }
                    placeholder={`自定义路径（默认：${slot?.mountPath ?? ""}）`}
                    className="cg-well w-full rounded-xl px-2.5 py-1.5 font-mono text-xs"
                  />
                </div>

                {brand === "aliyun" && (
                  <div className="flex items-center gap-2">
                    {(
                      [
                        ["resource", "资源库"],
                        ["backup", "备份盘"],
                      ] as const
                    ).map(([val, label]) => (
                      <button
                        key={val}
                        type="button"
                        onClick={() =>
                          updateBatchRow("aliyun", row.id, { aliDriveType: val })
                        }
                        className={`cg-tap rounded-xl border px-2.5 py-1 text-[11px] font-medium ${
                          row.aliDriveType === val
                            ? "cg-ink-tint cg-text border-[var(--cg-ink)]/30"
                            : "cg-divider cg-text-muted cg-surface-subtle"
                        }`}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                )}

                {brand === "pan123" ? (
                  <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <input
                      data-testid={`batch-row-cred-${idx}`}
                      value={row.credential}
                      onChange={(e) =>
                        updateBatchRow("pan123", row.id, {
                          credential: e.target.value,
                          status: "idle",
                          errorMsg: undefined,
                        })
                      }
                      placeholder="123云盘账号（手机号 / 邮箱）"
                      className="cg-well w-full rounded-xl px-2.5 py-1.5 text-xs"
                    />
                    <input
                      data-testid={`batch-row-secret-${idx}`}
                      type="password"
                      value={row.secret}
                      onChange={(e) =>
                        updateBatchRow("pan123", row.id, {
                          secret: e.target.value,
                          status: "idle",
                          errorMsg: undefined,
                        })
                      }
                      placeholder="登录密码"
                      className="cg-well w-full rounded-xl px-2.5 py-1.5 text-xs"
                    />
                  </div>
                ) : (
                  <div className="flex flex-wrap items-center gap-1.5">
                    <input
                      data-testid={`batch-row-cred-${idx}`}
                      value={row.credential}
                      onChange={(e) =>
                        updateBatchRow(brand, row.id, {
                          credential: e.target.value,
                          status: "idle",
                          errorMsg: undefined,
                        })
                      }
                      placeholder={
                        brand === "gdrive"
                          ? "Refresh Token (1//0...) · 可点击右侧浏览器授权自动回填"
                          : brand === "quark"
                            ? "粘贴包含 __puus=... 的完整夸克 Cookie"
                            : `粘贴 ${DRIVE_META[brand].label} Refresh Token`
                      }
                      className="cg-well min-w-[180px] flex-1 rounded-xl px-2.5 py-1.5 font-mono text-xs"
                    />
                    <button
                      type="button"
                      onClick={() =>
                        pasteFromClipboard((val) =>
                          updateBatchRow(brand, row.id, {
                            credential: val,
                            status: "idle",
                            errorMsg: undefined,
                          })
                        )
                      }
                      className="cg-btn-secondary rounded-xl px-2.5 py-1.5 text-[11px]"
                    >
                      粘贴
                    </button>
                    {brand === "gdrive" && (
                      <button
                        type="button"
                        disabled={gdStartingLoopback || batchSubmitting}
                        onClick={() => void handleStartGoogleLoopback(row)}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-semibold"
                      >
                        <ExternalLink className="h-3 w-3" />
                        <span>{isTargetLoopback ? "等待授权..." : "浏览器授权"}</span>
                      </button>
                    )}
                  </div>
                )}

                {brand === "gdrive" && (
                  <div>
                    <button
                      type="button"
                      onClick={() =>
                        updateBatchRow("gdrive", row.id, {
                          showOverride: !row.showOverride,
                        })
                      }
                      className="cg-text-muted text-[10.5px] underline hover:opacity-100"
                    >
                      {row.showOverride
                        ? "收起独立 OAuth 凭据"
                        : "该账号使用独立 Client ID / Secret（可选）"}
                    </button>
                    {row.showOverride && (
                      <div className="mt-1.5 grid grid-cols-1 gap-2 sm:grid-cols-2">
                        <input
                          value={row.overrideClientId}
                          onChange={(e) =>
                            updateBatchRow("gdrive", row.id, {
                              overrideClientId: e.target.value,
                            })
                          }
                          placeholder="独立 Client ID（留空则共用上方）"
                          className="cg-well w-full rounded-xl px-2.5 py-1.5 text-xs"
                        />
                        <input
                          type="password"
                          value={row.overrideClientSecret}
                          onChange={(e) =>
                            updateBatchRow("gdrive", row.id, {
                              overrideClientSecret: e.target.value,
                            })
                          }
                          placeholder="独立 Client Secret（留空则共用上方）"
                          className="cg-well w-full rounded-xl px-2.5 py-1.5 text-xs"
                        />
                      </div>
                    )}
                  </div>
                )}

                {row.errorMsg && (
                  <div className="rounded-xl bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-600">
                    {row.errorMsg}
                  </div>
                )}
              </div>
            );
          })}
        </div>

        <button
          type="button"
          data-testid="batch-mount-submit-btn"
          disabled={batchSubmitting || submitting}
          onClick={() => void handleBatchMountSubmit(brand)}
          className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
        >
          {batchSubmitting ? (
            <>
              <DirectoryReadLoader variant="ring" size={16} />
              <span>正在批量挂载中...</span>
            </>
          ) : (
            <>
              <Layers className="h-4 w-4" />
              <span>
                一次挂载全部 {readyBatchCount > 0 ? readyBatchCount : activeBatchRows.length} 个{" "}
                {DRIVE_META[brand].label}
              </span>
            </>
          )}
        </button>
      </div>
    ) : null;

  const showSingleBrandWizard =
    brand !== "more" && (effectiveMountActionMode === "update" || !batchMode);

  const bodyContent = (
    <div className={embedded ? "space-y-4" : "cg-panel-body flex-1 space-y-4 overflow-y-auto p-5"}>
      {mountedOverviewSection}

      {embedded && <div className="cg-divider border-t" />}

      {embedded && <div className="cg-card rounded-2xl p-3.5">{brandSelectorBlock}</div>}

      {coreInstanceModeBar}

      {/* 就地即时反馈横幅 */}
      <AnimatePresence initial={false}>
        {feedback && (
          <motion.div
            initial={{ opacity: 0, y: -6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -6 }}
            transition={SPRING_LIQUID}
            className={`flex items-start justify-between gap-2.5 rounded-2xl border px-3.5 py-2.5 text-xs leading-relaxed ${
              feedback.kind === "error"
                ? "border-rose-200 bg-rose-50/90 font-medium text-rose-700"
                : feedback.kind === "success"
                ? "border-emerald-200 bg-emerald-50/90 font-medium text-emerald-800"
                : "cg-divider cg-ink-tint cg-text"
            }`}
          >
            <div className="flex items-start gap-2">
              {feedback.kind === "error" ? (
                <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-600" />
              ) : feedback.kind === "success" ? (
                <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0 text-emerald-600" />
              ) : brand === "gdrive" ? (
                <GdriveAuthLoader
                  variant="orbit"
                  size={16}
                  className="cg-text mt-0.5"
                />
              ) : (
                <DirectoryReadLoader
                  variant="ring"
                  size={15}
                  className="cg-text mt-0.5"
                />
              )}
              <span className="break-words">{feedback.text}</span>
            </div>
            <button
              type="button"
              onClick={() => setFeedback(null)}
              className="cg-tap shrink-0 rounded-full p-0.5 opacity-70 hover:opacity-100"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </motion.div>
        )}
      </AnimatePresence>

      {/* 当前网盘已挂载实时状态卡片（非 embedded 抽屉模式才单独展示，embedded 模式顶部已有统一总览） */}
      {!embedded && activeMounted && (
                <div className="cg-card-white rounded-2xl p-4 text-xs">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      {activeMounted.status === "work" && !activeMounted.disabled ? (
                        <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-600" />
                      ) : (
                        <AlertCircle className="h-4 w-4 shrink-0 text-amber-500" />
                      )}
                      <span className="cg-text truncate font-bold">
                        {activeMounted.remark || activeMounted.mount_path}{" "}
                        <span className="cg-text-muted font-mono font-normal">
                          ({activeMounted.mount_path})
                        </span>
                      </span>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <button
                        type="button"
                        onClick={() => handleToggleHomeVisibility(activeMounted)}
                        title="切换是否在主页与导航显示（隐藏后仍保持后台登录态可用于转存）"
                        className="cg-btn-secondary flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px] font-medium"
                      >
                        {activeMounted.show_on_home !== false ? (
                          <>
                            <Eye className="h-3 w-3" />
                            <span>主页显示</span>
                          </>
                        ) : (
                          <>
                            <EyeOff className="h-3 w-3" />
                            <span>已隐藏</span>
                          </>
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => handleToggleDrive(activeMounted)}
                        className="cg-btn-secondary flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px] font-medium"
                      >
                        <Power className="h-3 w-3" />
                        <span>{activeMounted.disabled ? "启用" : "暂停"}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => handleUnmountDrive(activeMounted)}
                        className="cg-btn-secondary flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px] font-medium text-rose-600 hover:border-rose-200 hover:bg-rose-50"
                      >
                        <Trash2 className="h-3 w-3" />
                        <span>卸载</span>
                      </button>
                    </div>
                  </div>
                  <p
                    className={`mt-1.5 text-[11px] leading-relaxed ${
                      !activeMounted.disabled && activeMounted.status !== "work"
                        ? "font-medium text-rose-600"
                        : "cg-text-muted"
                    }`}
                  >
                    状态：
                    {activeMounted.disabled
                      ? "已暂停"
                      : activeMounted.status === "work"
                        ? "已连接"
                        : activeMounted.status_message ||
                          `登录凭证失效或连接异常（${activeMounted.status}），请在下方重新扫码或更新授权令牌`}
                    {activeMounted.show_on_home === false ? " · 已隐藏" : ""}
                  </p>
                </div>
              )}

      {batchMountWorkspace}

      {/* ==================== 1. 阿里云盘向导 ==================== */}
      {showSingleBrandWizard && brand === "aliyun" && (
                <div className="space-y-4">
                  <div className="cg-card rounded-2xl p-3.5 text-xs leading-relaxed">
                    <div className="cg-text flex items-center gap-2 font-semibold">
                      <ShieldCheck className="cg-text h-4 w-4 shrink-0" />
                      <span>阿里云盘 · 国内高速直连</span>
                    </div>
                    <p className="cg-text-muted mt-1">
                      开启 VPN 时也会保持国内宽带直连速度。
                    </p>
                  </div>

                  <div>
                    <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                      1. 选择空间
                    </label>
                    <div className="grid grid-cols-2 gap-2.5">
                      {(
                        [
                          ["resource", "资源库 (推荐)", "支持分享与播放"],
                          ["backup", "备份盘", "个人备份空间"],
                        ] as const
                      ).map(([val, title, desc]) => (
                        <button
                          key={val}
                          type="button"
                          onClick={() => setAliDriveType(val)}
                          className={`cg-tap rounded-2xl border p-3 text-left ${
                            aliDriveType === val
                              ? "liquid-glass border-[var(--cg-ink)]"
                              : "cg-divider cg-surface-subtle"
                          }`}
                        >
                          <div className="cg-text text-xs font-semibold">{title}</div>
                          <div className="cg-text-muted mt-0.5 text-[11px]">
                            {desc}
                          </div>
                        </button>
                      ))}
                    </div>
                  </div>

                  <div>
                    <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                      2. 填入授权令牌
                    </label>
                    <button
                      type="button"
                      onClick={() => openExternal("https://api.oplist.org/")}
                      className="cg-btn-secondary mb-2.5 flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-medium"
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                      <span>前往获取阿里云盘令牌</span>
                    </button>

                    <div className="relative">
                      <textarea
                        rows={3}
                        value={aliRefreshToken}
                        onChange={(e) => setAliRefreshToken(e.target.value)}
                        placeholder="粘贴获取到的令牌"
                        className="cg-well w-full rounded-2xl p-3 pr-20 font-mono text-xs"
                      />
                      <button
                        type="button"
                        onClick={() => pasteFromClipboard(setAliRefreshToken)}
                        className="cg-btn-secondary absolute right-2.5 bottom-2.5 flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px]"
                      >
                        <ClipboardPaste className="h-3 w-3" />
                        <span>粘贴</span>
                      </button>
                    </div>
                  </div>

                  <div className="cg-card rounded-2xl">
                    <button
                      type="button"
                      onClick={() => setAliShowAdv(!aliShowAdv)}
                      className="cg-tap cg-text-muted flex w-full items-center justify-between px-4 py-2.5 text-xs hover:opacity-100"
                    >
                      <span>高级选项</span>
                      <ChevronDown
                        className={`h-4 w-4 transition-transform ${
                          aliShowAdv ? "rotate-180" : ""
                        }`}
                      />
                    </button>
                    {aliShowAdv && (
                      <div className="cg-divider space-y-2.5 border-t px-4 py-3 text-xs">
                        <div>
                          <label className="cg-text-muted">
                            根目录 ID（默认 root）
                          </label>
                          <input
                            value={aliRootFolder}
                            onChange={(e) => setAliRootFolder(e.target.value)}
                            className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 text-xs"
                          />
                        </div>
                        <div className="grid grid-cols-2 gap-2">
                          <input
                            value={aliClientId}
                            onChange={(e) => setAliClientId(e.target.value)}
                            placeholder="Client ID (可选)"
                            className="cg-well rounded-xl px-3 py-1.5 text-xs"
                          />
                          <input
                            type="password"
                            value={aliClientSecret}
                            onChange={(e) => setAliClientSecret(e.target.value)}
                            placeholder="Client Secret"
                            className="cg-well rounded-xl px-3 py-1.5 text-xs"
                          />
                        </div>
                      </div>
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={submitting}
                    onClick={handleMountAliyun}
                    className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
                  >
                    {submitting ? (
                      <>
                        <DirectoryReadLoader variant="ring" size={16} />
                        <span>连接中...</span>
                      </>
                    ) : (
                      <>
                        <Cloud className="h-4 w-4" />
                        <span>
                          {singleTargetPreview?.isUpdating
                            ? `更新阿里云盘 (${singleTargetPreview.mountPath})`
                            : `连接阿里云盘 (${singleTargetPreview?.mountPath ?? "/aliyun"})`}
                        </span>
                      </>
                    )}
                  </button>
                </div>
              )}

              {/* ==================== 2. 夸克网盘向导 ==================== */}
              {showSingleBrandWizard && brand === "quark" && (
                <div className="space-y-4">
                  <div className="liquid-pill-track relative grid grid-cols-2 rounded-2xl p-1">
                    <div
                      style={{
                        width: "calc((100% - 8px) / 2)",
                        transform: `translate3d(${quarkMode === "qr" ? 0 : 100}%, 0, 0)`,
                        transition: "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                      }}
                      className="liquid-glass pointer-events-none absolute top-1 bottom-1 left-1 rounded-xl"
                    />
                    <button
                      type="button"
                      onClick={() => setQuarkMode("qr")}
                      className={`cg-tap relative z-10 flex items-center justify-center gap-1.5 rounded-xl py-2 text-xs ${
                        quarkMode === "qr" ? "cg-text font-semibold" : "cg-text-muted"
                      }`}
                    >
                      <QrCode className="h-3.5 w-3.5" />
                      <span>扫码登录</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => setQuarkMode("cookie")}
                      className={`cg-tap relative z-10 flex items-center justify-center gap-1.5 rounded-xl py-2 text-xs ${
                        quarkMode === "cookie"
                          ? "cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      <KeyRound className="h-3.5 w-3.5" />
                      <span>Cookie 登录</span>
                    </button>
                  </div>

                  {quarkMode === "qr" ? (
                    <div className="cg-card flex flex-col items-center rounded-3xl p-5 text-center">
                      <div className="cg-card relative flex h-48 w-48 items-center justify-center rounded-3xl bg-white p-3.5">
                        {qrLoading ? (
                          <DirectoryReadLoader
                            variant="waveform"
                            size={28}
                            className="cg-text"
                          />
                        ) : qrData ? (
                          <QRCodeSVG value={qrData.qr_url} size={164} level="M" />
                        ) : (
                          <button
                            type="button"
                            onClick={startQuarkQr}
                            className="cg-tap cg-text flex flex-col items-center gap-2 text-xs font-semibold"
                          >
                            <RefreshCw className="h-7 w-7" />
                            <span>点击生成二维码</span>
                          </button>
                        )}
                      </div>

                      <p className="cg-text mt-3.5 text-xs font-medium">{qrHint}</p>
                      <p className="cg-text-muted mt-1 text-[11px]">
                        扫码确认后将自动提取全套 Cookie 并挂载至{" "}
                        {singleTargetPreview?.mountPath ?? "/quark"}
                      </p>

                      <button
                        type="button"
                        onClick={startQuarkQr}
                        disabled={qrLoading}
                        className="cg-btn-secondary mt-3 flex items-center gap-1.5 rounded-full px-4 py-1.5 text-xs font-medium"
                      >
                        <RefreshCw
                          className={`h-3.5 w-3.5 ${qrLoading ? "animate-spin" : ""}`}
                        />
                        <span>刷新二维码</span>
                      </button>
                    </div>
                  ) : (
                    <div className="space-y-3.5">
                      <div className="cg-card cg-text-muted space-y-1.5 rounded-2xl p-3.5 text-xs">
                        <div className="cg-text flex items-center justify-between font-semibold">
                          <span>浏览器提取 Cookie 指引</span>
                          <button
                            type="button"
                            onClick={() => openExternal("https://pan.quark.cn/")}
                            className="cg-tap cg-text flex items-center gap-1 text-[11px] underline"
                          >
                            <span>打开网页版夸克</span>
                            <ExternalLink className="h-3 w-3" />
                          </button>
                        </div>
                        <p>
                          1. 电脑浏览器登录{" "}
                          <code className="cg-text font-semibold">pan.quark.cn</code> 按{" "}
                          <kbd className="cg-ink-tint cg-text rounded px-1.5">F12</kbd>{" "}
                          打开网络面板。
                        </p>
                        <p>
                          2. 刷新页面并点击{" "}
                          <code className="cg-text font-semibold">sort?pr=ucpro</code>{" "}
                          请求，复制请求标头中的完整{" "}
                          <code className="cg-text font-semibold">Cookie</code>。
                        </p>
                      </div>

                      <div className="relative">
                        <textarea
                          rows={4}
                          value={quarkCookie}
                          onChange={(e) => setQuarkCookie(e.target.value)}
                          placeholder="在此粘贴包含 __puus=... 的完整夸克网盘 Cookie"
                          className="cg-well w-full rounded-2xl p-3 pr-20 font-mono text-xs"
                        />
                        <button
                          type="button"
                          onClick={() => pasteFromClipboard(setQuarkCookie)}
                          className="cg-btn-secondary absolute right-2.5 bottom-2.5 flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px]"
                        >
                          <ClipboardPaste className="h-3 w-3" />
                          <span>粘贴</span>
                        </button>
                      </div>

                      <div>
                        <label className="cg-text-muted text-xs">
                          根目录 ID（默认 0 代表全部文件）
                        </label>
                        <input
                          value={quarkRootFolder}
                          onChange={(e) => setQuarkRootFolder(e.target.value)}
                          className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 text-xs"
                        />
                      </div>

                      <button
                        type="button"
                        disabled={submitting}
                        onClick={handleMountQuarkCookie}
                        className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
                      >
                        {submitting ? (
                          <>
                            <DirectoryReadLoader variant="ring" size={16} />
                            <span>正在挂载夸克网盘...</span>
                          </>
                        ) : (
                          <>
                            <HardDrive className="h-4 w-4" />
                            <span>
                              {singleTargetPreview?.isUpdating
                                ? `更新夸克网盘 (${singleTargetPreview.mountPath})`
                                : `立即挂载夸克网盘 (${singleTargetPreview?.mountPath ?? "/quark"})`}
                            </span>
                          </>
                        )}
                      </button>
                    </div>
                  )}
                </div>
              )}

              {/* ==================== 3. Google Drive 自有客户端一键闭环授权向导 ==================== */}
              {showSingleBrandWizard && brand === "gdrive" && (
                <div className="space-y-3.5">
                  <div className="cg-card flex items-center justify-between gap-2 rounded-2xl p-3.5 text-xs">
                    <div className="flex min-w-0 items-center gap-2.5">
                      {gdriveReachable ? (
                        <Wifi className="cg-text h-4 w-4 shrink-0" />
                      ) : (
                        <WifiOff className="cg-text-muted h-4 w-4 shrink-0" />
                      )}
                      <div className="min-w-0">
                        <div className="cg-text truncate font-semibold">
                          {engineStatus?.google_drive.pill_text ??
                            "未检测到 VPN · 谷歌网盘待连接"}
                        </div>
                        <div className="cg-text-muted truncate text-[11px]">
                          {gdriveReachable
                            ? "Google API 连通正常，可发起浏览器授权"
                            : "授权与访问前请先开启系统 VPN"}
                        </div>
                      </div>
                    </div>
                    <button
                      type="button"
                      onClick={onRefreshProbe}
                      className="cg-btn-secondary shrink-0 rounded-xl px-2.5 py-1 text-[11px] font-medium"
                    >
                      重测
                    </button>
                  </div>

                  {/* 连接模式切换：自有 OAuth 客户端（生产环境永久有效） vs 免自建项目在线令牌（不 7 天过期） */}
                  <div className="liquid-pill-track relative grid grid-cols-2 rounded-2xl p-1">
                    <div
                      style={{
                        width: "calc((100% - 8px) / 2)",
                        transform: `translate3d(${gdAuthMode === "own_client" ? 0 : 100}%, 0, 0)`,
                        transition: "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                      }}
                      className="liquid-glass pointer-events-none absolute top-1 bottom-1 left-1 rounded-xl"
                    />
                    <button
                      type="button"
                      data-testid="gdrive-mode-own-client"
                      onClick={() => setGdAuthMode("own_client")}
                      className={`cg-tap relative z-10 rounded-xl py-2 text-xs ${
                        gdAuthMode === "own_client"
                          ? "cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      自有客户端（推荐）
                    </button>
                    <button
                      type="button"
                      data-testid="gdrive-mode-online-api"
                      onClick={() => setGdAuthMode("online_api")}
                      className={`cg-tap relative z-10 rounded-xl py-2 text-xs ${
                        gdAuthMode === "online_api"
                          ? "cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      免建项目 · 在线令牌
                    </button>
                  </div>

                  {gdAuthMode === "online_api" ? (
                    <div className="space-y-3">
                      <div className="cg-card rounded-2xl p-3.5 text-xs leading-relaxed">
                        <div className="flex items-center justify-between gap-2">
                          <span className="cg-text font-semibold">
                            OpenList 官方在线刷新 · 免自建 Google Cloud 项目
                          </span>
                          <span className="cg-ink-tint cg-text rounded-full px-2 py-0.5 text-[10px] font-medium">
                            不 7 天过期
                          </span>
                        </div>
                        <p className="cg-text-muted mt-1 text-[11px]">
                          使用 OpenList 已发布生产环境的 OAuth 客户端自动续期，无需创建 Client ID / Secret，也不会触发个人项目 7 天 Testing 过期。
                        </p>
                      </div>

                      <div className="space-y-2">
                        <label className="cg-text-strong block text-xs font-medium">
                          1. 获取 Google Drive 在线刷新令牌
                        </label>
                        <button
                          type="button"
                          onClick={() => openExternal("https://api.oplist.org/")}
                          className="cg-btn-secondary flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-medium"
                        >
                          <ExternalLink className="h-3.5 w-3.5" />
                          <span>前往 OpenList 令牌页获取 Google Drive 令牌</span>
                        </button>
                        <div className="relative">
                          <input
                            data-testid="gdrive-online-token-input"
                            value={gdRefreshToken}
                            onChange={(e) => setGdRefreshToken(e.target.value)}
                            placeholder="粘贴获取到的 Google Drive Refresh Token"
                            className="cg-well w-full rounded-xl py-2.5 pr-16 pl-3 font-mono text-xs"
                          />
                          <button
                            type="button"
                            onClick={() => pasteFromClipboard(setGdRefreshToken)}
                            className="cg-btn-secondary absolute top-1/2 right-2 -translate-y-1/2 rounded-lg px-2 py-1 text-[11px]"
                          >
                            粘贴
                          </button>
                        </div>
                      </div>
                    </div>
                  ) : (
                    <>
                  <div className="cg-card rounded-2xl p-3.5 text-xs leading-relaxed">
                    <div className="flex items-center justify-between gap-2">
                      <span className="cg-text font-semibold">
                        自有 Google OAuth 客户端 · 发布生产后永久有效
                      </span>
                      <span className="cg-ink-tint cg-text rounded-full px-2 py-0.5 text-[10px] font-medium">
                        稳定免限流
                      </span>
                    </div>
                    <p className="cg-text-muted mt-1 text-[11px]">
                      1. 在 Google Cloud Console 创建{" "}
                      <b className="cg-text">桌面应用 (Desktop app)</b> OAuth 客户端；
                      2. <b className="cg-text">长期防断开关键一步</b>：前往{" "}
                      <b className="cg-text">Audience（OAuth 同意屏幕）</b>点击{" "}
                      <b className="cg-text">发布应用 (Publish App)</b>{" "}
                      转为生产环境（个人使用无需提交审核），避免默认的 7 天测试期自动吊销令牌。
                    </p>
                  </div>

                  <div className="space-y-2">
                    <label className="cg-text-strong block text-xs font-medium">
                      1. 填写 OAuth 客户端凭据
                    </label>
                    {googleConsoleLink}
                    <div className="relative">
                      <input
                        value={gdClientId}
                        onChange={(e) => setGdClientId(e.target.value)}
                        placeholder="Google OAuth Client ID (xxx.apps.googleusercontent.com)"
                        className="cg-well w-full rounded-xl py-2.5 pr-16 pl-3 text-xs"
                      />
                      <button
                        type="button"
                        onClick={() => pasteFromClipboard(setGdClientId)}
                        className="cg-btn-secondary absolute top-1/2 right-2 -translate-y-1/2 rounded-lg px-2 py-1 text-[11px]"
                      >
                        粘贴
                      </button>
                    </div>

                    <div className="relative">
                      <input
                        type="password"
                        value={gdClientSecret}
                        onChange={(e) => setGdClientSecret(e.target.value)}
                        placeholder="Google OAuth Client Secret (如 GOCSPX-...)"
                        className="cg-well w-full rounded-xl py-2.5 pr-16 pl-3 text-xs"
                      />
                      <button
                        type="button"
                        onClick={() => pasteFromClipboard(setGdClientSecret)}
                        className="cg-btn-secondary absolute top-1/2 right-2 -translate-y-1/2 rounded-lg px-2 py-1 text-[11px]"
                      >
                        粘贴
                      </button>
                    </div>
                  </div>

                  <div className="space-y-2">
                    <label className="cg-text-strong block text-xs font-medium">
                      2. 浏览器闭环授权或手动粘贴 Refresh Token
                    </label>

                    <button
                      type="button"
                      disabled={gdStartingLoopback || submitting}
                      onClick={() => void handleStartGoogleLoopback()}
                      className="cg-btn-secondary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-xs font-semibold disabled:opacity-55"
                    >
                      {gdStartingLoopback ? (
                        <>
                          <GdriveAuthLoader variant="orbit" size={17} />
                          <span>正在启动回调监听并唤起浏览器...</span>
                        </>
                      ) : isWaitingLoopback ? (
                        <>
                          <GdriveAuthLoader variant="quantum" size={17} />
                          <span>等待外部浏览器授权回调中（点击可重开）</span>
                        </>
                      ) : (
                        <>
                          <ExternalLink className="h-3.5 w-3.5" />
                          <span>拉起浏览器一键闭环授权并自动挂载</span>
                        </>
                      )}
                    </button>

                    {gdLoopbackSession && (
                      <div className="cg-card space-y-2.5 rounded-2xl p-3 text-xs">
                        <div className="cg-text flex items-center gap-2">
                          <GdriveAuthLoader
                            variant="orbit"
                            size={15}
                            className="cg-text"
                          />
                          <span className="text-[11px] leading-relaxed">
                            {gdLoopbackMsg ||
                              `本地回调 127.0.0.1:${gdLoopbackSession.port} 后台保活监听中...`}
                          </span>
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            onClick={() => openExternal(gdLoopbackSession.auth_url)}
                            className="cg-btn-secondary flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
                          >
                            <ExternalLink className="h-3 w-3" />
                            <span>重新打开浏览器</span>
                          </button>
                          <button
                            type="button"
                            onClick={async () => {
                              const ok = await copyTextSafe(
                                gdLoopbackSession.auth_url
                              );
                              onToast(
                                ok
                                  ? "已复制授权链接，可粘贴至手机浏览器打开"
                                  : "复制失败，请点击重新打开浏览器"
                              );
                            }}
                            className="cg-btn-secondary flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
                          >
                            <Copy className="h-3 w-3" />
                            <span>复制授权链接</span>
                          </button>
                          <button
                            type="button"
                            onClick={handleCancelGoogleLoopback}
                            className="cg-btn-secondary ml-auto rounded-xl px-2.5 py-1.5 text-[11px]"
                          >
                            取消等待
                          </button>
                        </div>
                      </div>
                    )}

                    <div className="relative">
                      <input
                        value={gdRefreshToken}
                        onChange={(e) => setGdRefreshToken(e.target.value)}
                        placeholder="授权成功后自动填入，或手动粘贴 Refresh Token (1//0...)"
                        className="cg-well w-full rounded-xl py-2.5 pr-16 pl-3 font-mono text-xs"
                      />
                      <button
                        type="button"
                        onClick={() => pasteFromClipboard(setGdRefreshToken)}
                        className="cg-btn-secondary absolute top-1/2 right-2 -translate-y-1/2 rounded-lg px-2 py-1 text-[11px]"
                      >
                        粘贴
                      </button>
                    </div>
                  </div>
                    </>
                  )}

                  <div>
                    <label className="cg-text-muted text-xs">
                      根目录 ID（默认 root 代表整个云端硬盘）
                    </label>
                    <input
                      value={gdRootFolder}
                      onChange={(e) => setGdRootFolder(e.target.value)}
                      className="cg-well mt-1 w-full rounded-xl px-3 py-2 text-xs"
                    />
                  </div>

                  <button
                    type="button"
                    disabled={submitting}
                    onClick={handleMountGdriveManual}
                    className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
                  >
                    {submitting ? (
                      <>
                        <GdriveAuthLoader variant="quantum" size={17} />
                        <span>正在验证并挂载 Google Drive...</span>
                      </>
                    ) : (
                      <>
                        <Cloud className="h-4 w-4" />
                        <span>
                          {singleTargetPreview?.isUpdating
                            ? `更新 Google Drive (${singleTargetPreview.mountPath})`
                            : `立即挂载 Google Drive (${singleTargetPreview?.mountPath ?? "/gdrive"})`}
                        </span>
                      </>
                    )}
                  </button>
                </div>
              )}

              {/* ==================== 4. 百度网盘向导（挂载 + 分享转存授权） ==================== */}
              {showSingleBrandWizard && brand === "baidu" && (
                <div className="space-y-4">
                  <div className="cg-card rounded-2xl p-3.5 text-xs leading-relaxed">
                    <div className="cg-text flex items-center gap-2 font-semibold">
                      <ShieldCheck className="cg-text h-4 w-4 shrink-0" />
                      <span>百度网盘 · 国内高速直连</span>
                    </div>
                    <p className="cg-text-muted mt-1">
                      挂载后与阿里云盘、夸克网盘一样出现在导航菜单，可直接浏览、预览，并加入中转栏跨盘复制 / 移动。开启 VPN 时也保持国内直连。
                    </p>
                  </div>

                  <div>
                    <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                      1. 获取授权令牌
                    </label>
                    <button
                      type="button"
                      onClick={() => openExternal("https://api.oplist.org/")}
                      className="cg-btn-secondary mb-2.5 flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-medium"
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                      <span>前往获取百度网盘令牌（选择「百度网盘」）</span>
                    </button>
                    <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                      2. 填入 Refresh Token
                    </label>
                    <div className="relative">
                      <textarea
                        rows={3}
                        value={bdRefreshToken}
                        onChange={(e) => setBdRefreshToken(e.target.value)}
                        placeholder={
                          activeMounted
                            ? "已挂载；如令牌失效，粘贴新令牌后重新连接即可原地更新"
                            : "粘贴获取到的百度网盘 Refresh Token"
                        }
                        spellCheck={false}
                        autoComplete="off"
                        className="cg-well w-full rounded-2xl p-3 pr-20 font-mono text-xs"
                      />
                      <button
                        type="button"
                        onClick={() => pasteFromClipboard(setBdRefreshToken)}
                        className="cg-btn-secondary absolute right-2.5 bottom-2.5 flex items-center gap-1 rounded-xl px-2.5 py-1 text-[11px]"
                      >
                        <ClipboardPaste className="h-3 w-3" />
                        <span>粘贴</span>
                      </button>
                    </div>
                  </div>

                  <div className="cg-card rounded-2xl">
                    <button
                      type="button"
                      onClick={() => setBdShowAdv(!bdShowAdv)}
                      className="cg-tap cg-text-muted flex w-full items-center justify-between px-4 py-2.5 text-xs hover:opacity-100"
                    >
                      <span>高级选项</span>
                      <ChevronDown
                        className={`h-4 w-4 transition-transform ${
                          bdShowAdv ? "rotate-180" : ""
                        }`}
                      />
                    </button>
                    {bdShowAdv && (
                      <div className="cg-divider space-y-2.5 border-t px-4 py-3 text-xs">
                        <div>
                          <label className="cg-text-muted">
                            根目录路径（默认 / 代表整个百度网盘）
                          </label>
                          <input
                            value={bdRootPath}
                            onChange={(e) => setBdRootPath(e.target.value)}
                            className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 font-mono text-xs"
                          />
                        </div>
                        <div className="grid grid-cols-2 gap-2">
                          <input
                            value={bdClientId}
                            onChange={(e) => setBdClientId(e.target.value)}
                            placeholder="Client ID (可选)"
                            autoComplete="off"
                            className="cg-well rounded-xl px-3 py-1.5 text-xs"
                          />
                          <input
                            type="password"
                            value={bdClientSecret}
                            onChange={(e) => setBdClientSecret(e.target.value)}
                            placeholder="Client Secret"
                            autoComplete="off"
                            className="cg-well rounded-xl px-3 py-1.5 text-xs"
                          />
                        </div>
                        <p className="cg-text-muted text-[10.5px] leading-relaxed">
                          留空则使用在线续期接口；填写自有百度开放平台应用凭证后将直接向百度官方续期令牌。
                        </p>
                      </div>
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={submitting}
                    onClick={() => void handleMountBaidu()}
                    className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
                  >
                    {submitting ? (
                      <>
                        <DirectoryReadLoader variant="ring" size={16} />
                        <span>连接中...</span>
                      </>
                    ) : (
                      <>
                        <Cloud className="h-4 w-4" />
                        <span>
                          {singleTargetPreview?.isUpdating
                            ? `更新百度网盘 (${singleTargetPreview.mountPath})`
                            : `连接百度网盘 (${singleTargetPreview?.mountPath ?? "/baidu"})`}
                        </span>
                      </>
                    )}
                  </button>

                  {/* 百度网盘分享链接转存授权（BDUSS，独立于上方挂载，供顶栏「入盘」解析百度分享） */}
                  <div className="cg-card space-y-3 rounded-2xl p-3.5 text-xs">
                    <div className="flex items-start justify-between gap-2">
                      <div>
                        <div className="cg-text flex items-center gap-1.5 font-semibold">
                          <KeyRound className="h-4 w-4 shrink-0" />
                          <span>分享链接转存权限（可选）</span>
                        </div>
                        <p className="cg-text-muted mt-1 text-[11px] leading-relaxed">
                          登录保存权限后，可在顶栏「入盘」中解析任意百度网盘分享链接并高速转存至已挂载的网盘。
                        </p>
                      </div>
                      {baiduAuth?.configured && (
                        <span className="cg-ink-badge shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold">
                          已授权
                        </span>
                      )}
                    </div>

                    {baiduAuth?.configured && (
                      <div className="cg-well flex items-center justify-between rounded-xl px-3 py-2 text-[11px]">
                        <span className="cg-text font-medium">
                          当前账号：{baiduAuth.nickname || "百度网盘用户"}{" "}
                          {baiduAuth.vip_label ? `· ${baiduAuth.vip_label}` : ""}
                        </span>
                        <button
                          type="button"
                          onClick={async () => {
                            try {
                              const st = await invoke<BaiduAuthStatus>("baidu_clear_auth");
                              setBaiduAuth(st);
                              onToast("已退出百度网盘分享转存授权");
                            } catch (err) {
                              notify("error", String(err));
                            }
                          }}
                          className="cg-text-muted underline"
                        >
                          退出
                        </button>
                      </div>
                    )}

                    <button
                      type="button"
                      disabled={baiduBusy}
                      onClick={() => void handleOpenBaiduAuthLogin()}
                      className="cg-btn-secondary flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-semibold disabled:opacity-50"
                    >
                      {baiduBusy ? (
                        <DirectoryReadLoader variant="ring" size={15} />
                      ) : (
                        <KeyRound className="h-4 w-4" />
                      )}
                      <span>
                        {baiduAuth?.configured
                          ? "重新登录更新转存权限"
                          : "一键内嵌登录百度网盘给权限"}
                      </span>
                    </button>

                    <div className="flex gap-2">
                      <input
                        value={baiduCookieInput}
                        onChange={(e) => setBaiduCookieInput(e.target.value)}
                        placeholder="或手动粘贴包含 BDUSS=... 的百度 Cookie"
                        autoComplete="off"
                        className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-[11px]"
                      />
                      {baiduCookieInput.trim() && (
                        <button
                          type="button"
                          disabled={baiduBusy}
                          onClick={() => void handleSaveBaiduManualCookie()}
                          className="cg-btn-secondary shrink-0 rounded-xl px-3 py-1.5 font-semibold"
                        >
                          保存
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              )}

              {/* ==================== 5. 123云盘向导 ==================== */}
              {showSingleBrandWizard && brand === "pan123" && (
                <div className="space-y-4">
                  <div className="cg-card rounded-2xl p-3.5 text-xs leading-relaxed">
                    <div className="cg-text flex items-center gap-2 font-semibold">
                      <ShieldCheck className="cg-text h-4 w-4 shrink-0" />
                      <span>123云盘 · 国内高速直连</span>
                    </div>
                    <p className="cg-text-muted mt-1">
                      使用 123云盘账号登录后，与阿里云盘、夸克网盘一样出现在导航菜单，可直接浏览、预览，并加入中转栏跨盘复制 / 移动。密码仅保存在本机 OpenList 引擎中。
                    </p>
                  </div>

                  <div className="space-y-2.5">
                    <div>
                      <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                        登录账号（手机号 / 邮箱）
                      </label>
                      <input
                        value={p123Username}
                        onChange={(e) => setP123Username(e.target.value)}
                        placeholder={activeMounted ? "已挂载；重新输入账号密码可原地更新登录" : "输入 123云盘账号"}
                        autoComplete="username"
                        spellCheck={false}
                        className="cg-well w-full rounded-xl px-3 py-2 text-xs"
                      />
                    </div>
                    <div>
                      <label className="cg-text-strong mb-1.5 block text-xs font-medium">
                        登录密码
                      </label>
                      <div className="relative">
                        <input
                          type={p123ShowPwd ? "text" : "password"}
                          value={p123Password}
                          onChange={(e) => setP123Password(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !submitting) void handleMountPan123();
                          }}
                          placeholder="输入 123云盘密码"
                          autoComplete="current-password"
                          className="cg-well w-full rounded-xl py-2 pr-10 pl-3 text-xs"
                        />
                        <button
                          type="button"
                          onClick={() => setP123ShowPwd((v) => !v)}
                          aria-label={p123ShowPwd ? "隐藏密码" : "显示密码"}
                          className="cg-text-muted absolute top-1/2 right-2 -translate-y-1/2 rounded-lg p-1 hover:opacity-100"
                        >
                          {p123ShowPwd ? (
                            <EyeOff className="h-3.5 w-3.5" />
                          ) : (
                            <Eye className="h-3.5 w-3.5" />
                          )}
                        </button>
                      </div>
                    </div>
                  </div>

                  <div className="cg-card rounded-2xl">
                    <button
                      type="button"
                      onClick={() => setP123ShowAdv(!p123ShowAdv)}
                      className="cg-tap cg-text-muted flex w-full items-center justify-between px-4 py-2.5 text-xs hover:opacity-100"
                    >
                      <span>高级选项</span>
                      <ChevronDown
                        className={`h-4 w-4 transition-transform ${
                          p123ShowAdv ? "rotate-180" : ""
                        }`}
                      />
                    </button>
                    {p123ShowAdv && (
                      <div className="cg-divider space-y-2.5 border-t px-4 py-3 text-xs">
                        <div>
                          <label className="cg-text-muted">
                            根目录 ID（默认 0 代表整个 123云盘）
                          </label>
                          <input
                            value={p123RootFolder}
                            onChange={(e) => setP123RootFolder(e.target.value)}
                            className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 font-mono text-xs"
                          />
                        </div>
                      </div>
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={submitting}
                    onClick={() => void handleMountPan123()}
                    className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 text-sm font-semibold disabled:opacity-55"
                  >
                    {submitting ? (
                      <>
                        <DirectoryReadLoader variant="ring" size={16} />
                        <span>登录中...</span>
                      </>
                    ) : (
                      <>
                        <Cloud className="h-4 w-4" />
                        <span>
                          {singleTargetPreview?.isUpdating
                            ? `更新 123云盘 (${singleTargetPreview.mountPath})`
                            : `连接 123云盘 (${singleTargetPreview?.mountPath ?? "/123pan"})`}
                        </span>
                      </>
                    )}
                  </button>
                </div>
              )}

              {/* ==================== 6. 通用多网盘中心 ==================== */}
              {brand === "more" && (
                <div className="space-y-4 text-xs">
                  {/* A. 已挂载全网盘主页显示控制总表（仅非 embedded 抽屉模式显示，embedded 模式顶部已统一总览） */}
                  {!embedded && drives.length > 0 && (
                    <div className="cg-card space-y-2.5 rounded-2xl p-3.5">
                      <div className="flex items-center justify-between">
                        <span className="cg-text font-semibold">
                          已接入网盘 · 主页显示权限总控
                        </span>
                        <span className="cg-text-muted text-[10px]">
                          隐藏后仅后台保活可转存
                        </span>
                      </div>
                      <div className="space-y-1.5">
                        {drives.map((d) => {
                          const visible = d.show_on_home !== false;
                          return (
                            <div
                              key={d.id}
                              className="cg-well flex items-center justify-between gap-2 rounded-xl px-3 py-2"
                            >
                              <div className="flex min-w-0 items-center gap-2.5">
                                <DriveBrandIcon kind={d.kind} size={20} />
                                <div className="min-w-0">
                                  <div className="cg-text truncate font-semibold">
                                    {d.remark || d.mount_path}{" "}
                                    <span className="cg-text-muted font-mono text-[10px]">
                                      ({d.mount_path})
                                    </span>
                                  </div>
                                  <div className="cg-text-muted text-[10px]">
                                    {d.driver} ·{" "}
                                    {visible ? "在主页显示" : "隐藏 (仅后台保活)"}
                                  </div>
                                </div>
                              </div>
                              <div className="flex shrink-0 items-center gap-1">
                                <button
                                  type="button"
                                  onClick={() => handleToggleHomeVisibility(d)}
                                  className={`cg-tap inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[10px] font-semibold ${
                                    visible ? "cg-btn-primary" : "cg-btn-secondary"
                                  }`}
                                >
                                  {visible ? (
                                    <>
                                      <Eye className="h-3 w-3" />
                                      <span>主页显示</span>
                                    </>
                                  ) : (
                                    <>
                                      <EyeOff className="h-3 w-3" />
                                      <span>后台保活</span>
                                    </>
                                  )}
                                </button>
                                <button
                                  type="button"
                                  onClick={() => handleUnmountDrive(d)}
                                  className="cg-btn-secondary rounded-lg p-1.5"
                                  title="卸载"
                                >
                                  <Trash2 className="h-3 w-3" />
                                </button>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  {/* B. 通用多网盘挂载中心（115 / OneDrive / 天翼 / PikPak / WebDAV 等；百度与 123 已有专属标签页） */}
                  <div className="cg-card space-y-3 rounded-2xl p-3.5">
                    <div className="flex items-center gap-2">
                      <Layers className="cg-text h-4 w-4 shrink-0" />
                      <div>
                        <div className="cg-text font-semibold">
                          添加任意通用网盘驱动
                        </div>
                        <div className="cg-text-muted text-[11px]">
                          支持 115 / OneDrive / 天翼 / PikPak / WebDAV 等全部驱动（百度网盘、123云盘请用上方专属标签页）
                        </div>
                      </div>
                    </div>

                    <div className="space-y-2">
                      <div>
                        <label className="cg-text-muted text-[11px]">
                          选择驱动类型
                        </label>
                        <CgSelect
                          value={selectedDriverName}
                          onChange={(e) => handleChangeDriverTemplate(e.target.value)}
                          wrapperClassName="mt-1"
                        >
                          {driverTemplates.map((tpl) => (
                            <option key={tpl.driver_name} value={tpl.driver_name}>
                              {tpl.label} ({tpl.driver_name})
                            </option>
                          ))}
                        </CgSelect>
                      </div>

                      <div className="grid grid-cols-2 gap-2">
                        <div>
                          <label className="cg-text-muted text-[11px]">
                            挂载路径
                          </label>
                          <input
                            value={genericMountPath}
                            onChange={(e) => setGenericMountPath(e.target.value)}
                            placeholder="/123"
                            className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 font-mono text-xs"
                          />
                        </div>
                        <div>
                          <label className="cg-text-muted text-[11px]">
                            显示名称
                          </label>
                          <input
                            value={genericRemark}
                            onChange={(e) => setGenericRemark(e.target.value)}
                            placeholder="网盘备注名"
                            className="cg-well mt-1 w-full rounded-xl px-3 py-1.5 text-xs"
                          />
                        </div>
                      </div>

                      {/* 是否允许显示在主页开关 */}
                      <button
                        type="button"
                        onClick={() => setGenericShowOnHome((v) => !v)}
                        className="cg-well cg-tap flex w-full items-center justify-between rounded-xl px-3 py-2 text-left"
                      >
                        <div>
                          <div className="cg-text font-semibold">
                            允许该网盘出现在主页与顶栏
                          </div>
                          <div className="cg-text-muted text-[10px]">
                            {genericShowOnHome
                              ? "当前：挂载后直接显示在主页胶囊与根目录"
                              : "当前：隐藏仅后台保活（不占主页，仍可作为转存目标）"}
                          </div>
                        </div>
                        <span
                          className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                            genericShowOnHome ? "cg-ink-badge" : "cg-btn-secondary"
                          }`}
                        >
                          {genericShowOnHome ? "显示" : "隐藏"}
                        </span>
                      </button>

                      {/* 动态驱动参数 */}
                      {currentGenericTpl && currentGenericTpl.fields.length > 0 && (
                        <div className="cg-well max-h-56 space-y-2 overflow-y-auto rounded-xl p-2.5">
                          {currentGenericTpl.fields
                            .filter(
                              (f) =>
                                f.required ||
                                [
                                  "cookie",
                                  "refresh_token",
                                  "username",
                                  "password",
                                  "address",
                                  "root_folder_id",
                                  "root_folder_path",
                                  "client_id",
                                  "client_secret",
                                ].includes(f.name)
                            )
                            .map((f) => {
                              const val = genericFields[f.name];
                              if (f.field_type === "bool") {
                                return (
                                  <label
                                    key={f.name}
                                    className="cg-surface-subtle flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5"
                                  >
                                    <span className="cg-text font-mono text-[11px]">
                                      {f.name}
                                    </span>
                                    <input
                                      type="checkbox"
                                      checked={Boolean(val)}
                                      onChange={(e) =>
                                        setGenericFields((prev) => ({
                                          ...prev,
                                          [f.name]: e.target.checked,
                                        }))
                                      }
                                    />
                                  </label>
                                );
                              }
                              if (f.field_type === "select" && f.options) {
                                const opts = f.options
                                  .split(",")
                                  .map((s) => s.trim())
                                  .filter(Boolean);
                                return (
                                  <div key={f.name}>
                                    <label className="cg-text-muted font-mono text-[10px]">
                                      {f.name} {f.required ? "*" : ""}
                                    </label>
                                    <CgSelect
                                      aria-label={f.name}
                                      value={String(val ?? "")}
                                      onChange={(e) =>
                                        setGenericFields((prev) => ({
                                          ...prev,
                                          [f.name]: e.target.value,
                                        }))
                                      }
                                      wrapperClassName="mt-0.5"
                                      className="rounded-lg py-1.5 text-xs"
                                    >
                                      {opts.map((o) => (
                                        <option key={o} value={o}>
                                          {o}
                                        </option>
                                      ))}
                                    </CgSelect>
                                  </div>
                                );
                              }
                              return (
                                <div key={f.name}>
                                  <label className="cg-text-muted flex items-center justify-between text-[10px]">
                                    <span className="font-mono">
                                      {f.name} {f.required ? "*" : ""}
                                    </span>
                                    {f.help && (
                                      <span className="max-w-[200px] truncate opacity-75">
                                        {f.help}
                                      </span>
                                    )}
                                  </label>
                                  <input
                                    type={
                                      f.name.includes("password") ||
                                      f.name.includes("secret")
                                        ? "password"
                                        : "text"
                                    }
                                    value={String(val ?? "")}
                                    onChange={(e) =>
                                      setGenericFields((prev) => ({
                                        ...prev,
                                        [f.name]: e.target.value,
                                      }))
                                    }
                                    placeholder={f.help || `输入 ${f.name}`}
                                    className="cg-well mt-0.5 w-full rounded-lg px-2.5 py-1.5 font-mono text-xs focus:outline-none"
                                  />
                                </div>
                              );
                            })}
                        </div>
                      )}

                      <button
                        type="button"
                        disabled={submitting}
                        onClick={handleMountGenericSubmit}
                        className="cg-btn-primary mt-1 flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-semibold disabled:opacity-50"
                      >
                        {submitting ? (
                          <DirectoryReadLoader variant="ring" size={15} />
                        ) : (
                          <Cloud className="h-4 w-4" />
                        )}
                        <span>立即挂载 {genericRemark || selectedDriverName}</span>
                      </button>
                    </div>
                  </div>
                </div>
              )}
    </div>
  );

  if (embedded) {
    return open ? bodyContent : null;
  }

  return (
    <AnimatePresence>
      {open && (
        <>
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.16 }}
            onClick={onClose}
            className="cg-overlay fixed inset-0 z-40"
          />

          <motion.aside
            initial={{ x: "100%" }}
            animate={{ x: 0 }}
            exit={{ x: "100%" }}
            transition={SPRING_DRAWER}
            className="liquid-glass-elevated cg-gpu-layer cg-text fixed inset-x-2.5 top-[calc(0.625rem+var(--cg-safe-top,0px))] bottom-[calc(0.625rem+var(--cg-safe-bottom,0px))] z-50 flex flex-col overflow-hidden rounded-[26px] sm:inset-x-auto sm:top-3 sm:right-3 sm:bottom-3 sm:w-[460px]"
          >
            <div
              aria-hidden="true"
              className="liquid-refract-rim absolute inset-x-8 top-0 z-20 h-[1px]"
            />

            <div className="cg-divider cg-panel-header shrink-0 border-b px-5 pt-4 pb-3.5">
              <div className="mb-3 flex items-center justify-between">
                <h2 className="cg-text text-[15.5px] font-bold tracking-tight">
                  网盘管理
                </h2>
                <button
                  type="button"
                  onClick={onClose}
                  className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
              {brandSelectorBlock}
              <button
                type="button"
                onClick={() => {
                  onClose();
                  window.requestAnimationFrame(() => {
                    openSettingsModal("devices");
                  });
                }}
                className="cg-tap cg-pill-white cg-text-muted mt-2.5 flex w-full items-center justify-between rounded-xl px-3 py-1.5 text-[11px] hover:text-[var(--cg-text-primary)]"
              >
                <span>
                  {typeof window !== "undefined" && window.CloudGlassAndroid
                    ? "管理本地文件或连接电脑？"
                    : "管理本地磁盘或共享给手机？"}
                </span>
                <span className="cg-text font-semibold">设备设置 →</span>
              </button>
            </div>

            {bodyContent}
          </motion.aside>
        </>
      )}
    </AnimatePresence>
  );
});
