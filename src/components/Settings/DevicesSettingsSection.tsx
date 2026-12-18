import { memo, useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  CheckCircle2,
  ChevronDown,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  FolderOpen,
  HardDrive,
  KeyRound,
  Laptop,
  LogOut,
  Monitor,
  Network,
  Plus,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  Terminal,
  Wifi,
} from "lucide-react";
import type {
  ComputerConnectionTestResultDto,
  ComputerRemoteConfigDto,
  DesktopSharedFolderDto,
  DesktopTailscaleShareConfigDto,
  DeviceBridgeConfigDto,
  EmbeddedTailscaleStatusDto,
  LocalMountEntryDto,
  MountedDriveSummary,
  TailscaleInterfaceDto,
  WindowsDriveDto,
} from "../../types/cloud";
import type { EngineStatusSnapshot } from "../../types/engine";
import {
  checkAndroidStoragePermission,
  isAndroidBridgeAvailable,
  requestAndroidStoragePermission,
} from "../../utils/androidBridge";
import { copyTextSafe, openExternalBrowser } from "../../utils/external";
import { triggerHaptic } from "../../utils/haptics";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";
import { CgSwitch } from "../ui/Primitives";

interface DevicesSettingsSectionProps {
  onStatusUpdated: (snap: EngineStatusSnapshot) => void;
  onDevicesChanged?: () => void;
  onToast: (msg: string) => void;
}

const DEFAULT_COMPUTER_REMOTE: ComputerRemoteConfigDto = {
  host: "",
  port: 5244,
  protocol: "openlist",
  username: "admin",
  password: "",
  token: "",
  root_folder_path: "/local",
  use_embedded_tailscale: true,
  embedded_ts_hostname: "purecloud-mobile",
};

/** 判断某条本地挂载项是否已对应上方「本机磁盘」盘符胶囊，避免下方「已添加的目录」重复展示同一批本机盘符 */
export function isLocalMountForWindowsDrive(
  mount: Pick<LocalMountEntryDto, "mount_path" | "local_path">,
  windowsDrives: readonly Pick<WindowsDriveDto, "letter" | "root_path">[]
): boolean {
  if (!windowsDrives || windowsDrives.length === 0) return false;
  const normLocal = (mount.local_path || "").trim().replace(/[\\/]+$/, "").toLowerCase();
  const normMount = (mount.mount_path || "").trim().toLowerCase();
  return windowsDrives.some((drv) => {
    const drvRoot = (drv.root_path || "").trim().replace(/[\\/]+$/, "").toLowerCase();
    const expectedMp = `/local/${drv.letter}盘`.toLowerCase();
    return normMount === expectedMp || (Boolean(normLocal) && normLocal === drvRoot);
  });
}

export const DevicesSettingsSection = memo(function DevicesSettingsSection({
  onStatusUpdated,
  onDevicesChanged,
  onToast,
}: DevicesSettingsSectionProps) {
  const [loading, setLoading] = useState(true);
  const [deviceCfg, setDeviceCfg] = useState<DeviceBridgeConfigDto | null>(null);

  // 1. Local 状态
  const [localRootPath, setLocalRootPath] = useState("");
  const [localMounts, setLocalMounts] = useState<LocalMountEntryDto[]>([]);
  const [androidStorageGranted, setAndroidStorageGranted] = useState(false);
  const [mountingLocal, setMountingLocal] = useState(false);

  // 2. Computer (Tailscale + Android 内嵌 tsnet 引擎) 状态
  const [remoteForm, setRemoteForm] = useState<ComputerRemoteConfigDto>(
    DEFAULT_COMPUTER_REMOTE
  );
  const [showRemotePwd, setShowRemotePwd] = useState(false);
  const [testingConn, setTestingConn] = useState(false);
  const [testResult, setTestResult] =
    useState<ComputerConnectionTestResultDto | null>(null);
  const [savingComputer, setSavingComputer] = useState(false);

  // Android APK 内嵌用户态 Tailscale 引擎状态（零系统 VPN 冲突）
  const [tsStatus, setTsStatus] = useState<EmbeddedTailscaleStatusDto | null>(null);
  const [tsBusy, setTsBusy] = useState(false);
  const [tsAuthKeyInput, setTsAuthKeyInput] = useState("");
  const [showAuthKeyBox, setShowAuthKeyBox] = useState(false);
  const [tsPollingAuth, setTsPollingAuth] = useState(false);
  const openedTsAuthUrlRef = useRef("");

  // 3. Windows 桌面端共享给手机设置
  const [shareCfg, setShareCfg] = useState<DesktopTailscaleShareConfigDto>({
    allow_remote_access: false,
    preferred_listen_ip: "",
    shared_folders: [],
  });
  const [tailscaleIps, setTailscaleIps] = useState<TailscaleInterfaceDto[]>([]);
  const [windowsDrives, setWindowsDrives] = useState<WindowsDriveDto[]>([]);
  const [showHostPwd, setShowHostPwd] = useState(false);
  const [savingShare, setSavingShare] = useState(false);
  const [showManualConnFields, setShowManualConnFields] = useState(false);
  const [showFirewallHelp, setShowFirewallHelp] = useState(false);

  const isAndroid = deviceCfg?.is_android ?? isAndroidBridgeAvailable();

  const refreshPermission = useCallback(() => {
    if (isAndroidBridgeAvailable()) {
      setAndroidStorageGranted(checkAndroidStoragePermission());
    }
  }, []);

  const loadDeviceConfig = useCallback(async () => {
    setLoading(true);
    try {
      const cfg = await invoke<DeviceBridgeConfigDto>("device_get_config");
      setDeviceCfg(cfg);
      setLocalRootPath(
        cfg.is_android
          ? cfg.default_android_local_path || "/storage/emulated/0"
          : cfg.local_root_path || ""
      );
      setLocalMounts(cfg.local_mounts || []);
      setRemoteForm({
        ...DEFAULT_COMPUTER_REMOTE,
        ...cfg.computer_remote,
        port: cfg.computer_remote.port || 5244,
        protocol: cfg.computer_remote.protocol || "openlist",
        root_folder_path:
          !cfg.computer_remote.root_folder_path ||
          cfg.computer_remote.root_folder_path.trim() === "/"
            ? "/local"
            : cfg.computer_remote.root_folder_path,
        use_embedded_tailscale:
          cfg.computer_remote.use_embedded_tailscale ?? cfg.is_android,
        embedded_ts_hostname:
          cfg.is_android
            ? (!cfg.computer_remote.embedded_ts_hostname ||
              /^cloudglass-/i.test(cfg.computer_remote.embedded_ts_hostname)
                ? "purecloud-mobile"
                : cfg.computer_remote.embedded_ts_hostname)
            : (!cfg.computer_remote.embedded_ts_hostname ||
              /^cloudglass-/i.test(cfg.computer_remote.embedded_ts_hostname)
                ? "purecloud-desktop"
                : cfg.computer_remote.embedded_ts_hostname),
      });
      setShareCfg({
        allow_remote_access: Boolean(cfg.desktop_tailscale_share?.allow_remote_access),
        preferred_listen_ip: cfg.desktop_tailscale_share?.preferred_listen_ip || "",
        shared_folders: cfg.desktop_tailscale_share?.shared_folders || [],
      });

      if (!cfg.is_android) {
        const [ips, drvList] = await Promise.all([
          invoke<TailscaleInterfaceDto[]>("device_detect_tailscale_ips").catch(
            () => [] as TailscaleInterfaceDto[]
          ),
          invoke<WindowsDriveDto[]>("device_list_windows_drives").catch(
            () => [] as WindowsDriveDto[]
          ),
        ]);
        setTailscaleIps(ips);
        setWindowsDrives(drvList);
      } else {
        refreshPermission();
      }
      const tsSnap = await invoke<EmbeddedTailscaleStatusDto>(
        "embedded_tailscale_status", { wakeIfSaved: true }
      ).catch(() => null);
      if (tsSnap) setTsStatus(tsSnap);
    } catch (err) {
      onToast(`加载设备配置失败：${String(err)}`);
    } finally {
      setLoading(false);
    }
  }, [onToast, refreshPermission]);

  // 180ms 延迟加载，保障切换到该设置分组时的零掉帧流畅度
  useEffect(() => {
    const timer = window.setTimeout(() => {
      void loadDeviceConfig();
    }, 180);
    return () => window.clearTimeout(timer);
  }, [loadDeviceConfig]);

  // Android 返回页面自动重检存储权限
  useEffect(() => {
    if (!isAndroid) return;
    const onFocusOrVis = () => {
      if (document.visibilityState === "visible") {
        refreshPermission();
      }
    };
    window.addEventListener("focus", onFocusOrVis);
    document.addEventListener("visibilitychange", onFocusOrVis);
    return () => {
      window.removeEventListener("focus", onFocusOrVis);
      document.removeEventListener("visibilitychange", onFocusOrVis);
    };
  }, [isAndroid, refreshPermission]);

  // 浏览器登录 Tailscale 期间：每 2 秒自动轮询并监听切回前台立刻检测授权结果
  const refreshEmbeddedTs = useCallback(async (wake = true) => {
    try {
      const st = await invoke<EmbeddedTailscaleStatusDto>(
        "embedded_tailscale_status",
        { wakeIfSaved: wake }
      );
      setTsStatus(st);
      return st;
    } catch {
      return null;
    }
  }, []);

  useEffect(() => {
    if (!tsPollingAuth) return;
    let cancelled = false;
    let ticks = 0;

    const pollOnce = async () => {
      const st = await refreshEmbeddedTs(true);
      if (cancelled || !st) return;
      if (st.logged_in && st.running) {
        setTsPollingAuth(false);
        openedTsAuthUrlRef.current = "";
        onToast(
          `内置 Tailscale 已上线 (${st.self_ip || "已接入"})，可在「同步」中配对`
        );
        return;
      }
      if (st.auth_url && st.auth_url !== openedTsAuthUrlRef.current) {
        openedTsAuthUrlRef.current = st.auth_url;
        const opened = await openExternalBrowser(st.auth_url);
        if (opened) {
          onToast("已获取授权链接并拉起浏览器，请登录 Tailscale 并点击 Connect 后返回");
        } else {
          await copyTextSafe(st.auth_url);
          onToast("已复制 Tailscale 授权链接，请粘贴到浏览器完成登录后返回");
        }
      }
    };

    const timer = window.setInterval(() => {
      ticks += 1;
      if (ticks > 60) {
        setTsPollingAuth(false);
        return;
      }
      void pollOnce();
    }, 2000);

    const onReturn = () => {
      if (document.visibilityState === "visible") {
        void pollOnce();
      }
    };
    window.addEventListener("focus", onReturn);
    document.addEventListener("visibilitychange", onReturn);

    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", onReturn);
      document.removeEventListener("visibilitychange", onReturn);
    };
  }, [tsPollingAuth, refreshEmbeddedTs, onToast]);

  const handleStartEmbeddedTsLogin = async () => {
    triggerHaptic("medium");
    setTsBusy(true);
    try {
      const st = await invoke<EmbeddedTailscaleStatusDto>(
        "embedded_tailscale_login_interactive",
        { hostname: remoteForm.embedded_ts_hostname || (isAndroid ? "purecloud-mobile" : "purecloud-desktop") }
      );
      setTsStatus(st);
      setRemoteForm((p) => ({ ...p, use_embedded_tailscale: true }));
      if (st.logged_in && st.running) {
        onToast(`内置 Tailscale 已上线 (${st.self_ip})`);
        return;
      }
      if (st.auth_url) {
        openedTsAuthUrlRef.current = st.auth_url;
        setTsPollingAuth(true);
        const opened = await openExternalBrowser(st.auth_url);
        if (opened) {
          onToast("已打开浏览器，登录 Tailscale 账号并点击 Connect 后返回应用即可自动上线");
        } else {
          await copyTextSafe(st.auth_url);
          onToast("已复制授权链接，请粘贴到浏览器完成登录授权后返回");
        }
      } else {
        setTsPollingAuth(true);
        onToast("正在向 Tailscale 请求授权链接，请稍候...");
      }
    } catch (err) {
      onToast(`启动内置 Tailscale 登录失败：${String(err)}`);
    } finally {
      setTsBusy(false);
    }
  };

  const handleEmbeddedTsAuthKeyLogin = async () => {
    const key = tsAuthKeyInput.trim();
    if (!key) {
      onToast("请先粘贴 Tailscale Auth Key（格式如 tskey-auth-...）");
      return;
    }
    triggerHaptic("medium");
    setTsBusy(true);
    try {
      const st = await invoke<EmbeddedTailscaleStatusDto>(
        "embedded_tailscale_login_auth_key",
        {
          authKey: key,
          hostname: remoteForm.embedded_ts_hostname || (isAndroid ? "purecloud-mobile" : "purecloud-desktop"),
        }
      );
      setTsStatus(st);
      setRemoteForm((p) => ({ ...p, use_embedded_tailscale: true }));
      setTsAuthKeyInput("");
      setShowAuthKeyBox(false);
      if (st.logged_in && st.running) {
        onToast(`内置 Tailscale 密钥登录成功 (${st.self_ip})`);
      } else {
        setTsPollingAuth(true);
        onToast("密钥已提交，正在完成 Tailscale 节点握手...");
      }
    } catch (err) {
      onToast(`Auth Key 接入失败：${String(err)}`);
    } finally {
      setTsBusy(false);
    }
  };

  const handleEmbeddedTsLogout = async () => {
    triggerHaptic("light");
    setTsBusy(true);
    try {
      const st = await invoke<EmbeddedTailscaleStatusDto>("embedded_tailscale_logout");
      setTsStatus(st);
      setTsPollingAuth(false);
      onToast("已退出内置 Tailscale 账号，可重新绑定");
    } catch (err) {
      onToast(`退出内置 Tailscale 失败：${String(err)}`);
    } finally {
      setTsBusy(false);
    }
  };

  const handleRequestAndroidStoragePerm = () => {
    triggerHaptic("medium");
    if (requestAndroidStoragePermission()) {
      onToast("请在系统设置中开启“允许管理所有文件”开关，返回后自动生效");
    } else {
      onToast("当前运行环境无需额外 Android 权限");
    }
  };

  const handleMountAllWindowsDrives = async () => {
    triggerHaptic("medium");
    setMountingLocal(true);
    try {
      const entries = await invoke<LocalMountEntryDto[]>("mount_all_local_drives");
      setLocalMounts(entries);
      setLocalRootPath("");
      onToast(`已挂载本机全部 ${entries.length} 个磁盘与目录到 /local`);
      onDevicesChanged?.();
    } catch (err) {
      onToast(`挂载全部本地磁盘失败：${String(err)}`);
    } finally {
      setMountingLocal(false);
    }
  };

  const handleAddLocalFolders = async () => {
    triggerHaptic("light");
    try {
      const picked = await invoke<string[]>("pick_local_folders");
      if (!picked || picked.length === 0) return;
      setMountingLocal(true);
      const entries = await invoke<LocalMountEntryDto[]>("add_local_folders", {
        paths: picked,
        replaceExisting: false,
      });
      setLocalMounts(entries);
      setLocalRootPath("");
      onToast(`已添加 ${picked.length} 个本机目录到 /local`);
      onDevicesChanged?.();
    } catch (err) {
      onToast(String(err));
    } finally {
      setMountingLocal(false);
    }
  };

  const handleToggleLocalDriveChip = async (drv: WindowsDriveDto) => {
    triggerHaptic("light");
    const targetMountPath = `/local/${drv.letter}盘`;
    const exists = localMounts.some(
      (m) =>
        m.mount_path.toLowerCase() === targetMountPath.toLowerCase() ||
        m.local_path.replace(/[\\/]+$/, "").toLowerCase() ===
          drv.root_path.replace(/[\\/]+$/, "").toLowerCase()
    );
    setMountingLocal(true);
    try {
      if (exists) {
        const next = await invoke<LocalMountEntryDto[]>("remove_local_mount", {
          mountPath: targetMountPath,
        });
        setLocalMounts(next);
        onToast(`已从 /local 移出 ${drv.root_path}（不删本地文件）`);
      } else {
        const next = await invoke<LocalMountEntryDto[]>("add_local_folders", {
          paths: [drv.root_path],
          replaceExisting: false,
        });
        setLocalMounts(next);
        setLocalRootPath("");
        onToast(`已将 ${drv.root_path} 挂载到 ${targetMountPath}`);
      }
      onDevicesChanged?.();
    } catch (err) {
      onToast(`更新本机盘符失败：${String(err)}`);
    } finally {
      setMountingLocal(false);
    }
  };

  const handleRemoveLocalMountEntry = async (mountPath: string, name: string) => {
    triggerHaptic("light");
    setMountingLocal(true);
    try {
      const next = await invoke<LocalMountEntryDto[]>("remove_local_mount", {
        mountPath,
      });
      setLocalMounts(next);
      onToast(`已移出「${name}」（仅取消映射，不删本地文件）`);
      onDevicesChanged?.();
    } catch (err) {
      onToast(`移出失败：${String(err)}`);
    } finally {
      setMountingLocal(false);
    }
  };

  const handleMountLocalNow = async () => {
    triggerHaptic("medium");
    if (isAndroid && !androidStorageGranted) {
      handleRequestAndroidStoragePerm();
      return;
    }
    if (!isAndroid && !localRootPath.trim()) {
      await handleMountAllWindowsDrives();
      return;
    }
    setMountingLocal(true);
    try {
      await invoke<MountedDriveSummary>("mount_local_storage", {
        rootPath: isAndroid ? null : localRootPath.trim(),
        showOnHome: true,
      });
      onToast("Local 本机存储已挂载至 /local");
      onDevicesChanged?.();
    } catch (err) {
      onToast(`挂载 Local 失败：${String(err)}`);
    } finally {
      setMountingLocal(false);
    }
  };

  const handleTestComputerConnection = async () => {
    triggerHaptic("medium");
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await invoke<ComputerConnectionTestResultDto>(
        "test_computer_connection",
        { config: remoteForm }
      );
      setTestResult(res);
      if (res.ok) {
        onToast(res.message);
      }
    } catch (err) {
      setTestResult({
        ok: false,
        latency_ms: 0,
        resolved_url: remoteForm.host,
        driver_hint: remoteForm.protocol,
        message: "连接探测异常",
        detail: String(err),
      });
    } finally {
      setTestingConn(false);
    }
  };

  const handleSaveComputer = async (mountNow: boolean) => {
    triggerHaptic("medium");
    if (!remoteForm.host.trim()) {
      onToast("请先输入电脑的 Tailscale IP（例如 100.x.x.x）");
      return;
    }
    setSavingComputer(true);
    try {
      await invoke<MountedDriveSummary | null>("save_computer_config", {
        config: remoteForm,
        mountNow,
      });
      onToast(
        mountNow
          ? "电脑配置已保存并挂载到 /computer"
          : "电脑配置已保存（将在点击 Computer 时按需连接）"
      );
      onDevicesChanged?.();
    } catch (err) {
      onToast(`保存或挂载失败：${String(err)}`);
    } finally {
      setSavingComputer(false);
    }
  };

  const toggleDriveShare = (drv: WindowsDriveDto) => {
    triggerHaptic("light");
    setShareCfg((prev) => {
      const existing = prev.shared_folders.find(
        (f) => f.mount_path.toLowerCase() === drv.mount_path.toLowerCase()
      );
      let nextList: DesktopSharedFolderDto[];
      if (existing) {
        nextList = prev.shared_folders.map((f) =>
          f.mount_path.toLowerCase() === drv.mount_path.toLowerCase()
            ? { ...f, enabled: !f.enabled }
            : f
        );
      } else {
        nextList = [
          ...prev.shared_folders,
          {
            name: drv.label,
            mount_path: drv.mount_path,
            local_path: drv.root_path,
            enabled: true,
          },
        ];
      }
      return { ...prev, shared_folders: nextList };
    });
  };

  const handleAddCustomSharedFolder = async () => {
    triggerHaptic("light");
    try {
      const picked = await invoke<string | null>("pick_local_root_folder");
      if (!picked) return;
      const folderName =
        picked.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || "SharedFolder";
      const safeSlug = folderName.replace(/[^a-zA-Z0-9_\u4e00-\u9fa5-]/g, "_");
      const mp = `/pc_${safeSlug.slice(0, 20) || Date.now().toString(36)}`;
      setShareCfg((prev) => {
        if (prev.shared_folders.some((f) => f.local_path === picked)) {
          return prev;
        }
        return {
          ...prev,
          shared_folders: [
            ...prev.shared_folders,
            {
              name: `共享 · ${folderName}`,
              mount_path: mp,
              local_path: picked,
              enabled: true,
            },
          ],
        };
      });
    } catch (err) {
      onToast(String(err));
    }
  };

  const handleSaveDesktopShare = async (nextShare?: DesktopTailscaleShareConfigDto) => {
    const payload = nextShare ?? shareCfg;
    triggerHaptic("medium");
    setSavingShare(true);
    try {
      const snap = await invoke<EngineStatusSnapshot>(
        "save_desktop_tailscale_share",
        { share: payload }
      );
      onStatusUpdated(snap);
      onDevicesChanged?.();
      onToast(
        payload.allow_remote_access
          ? "已开启 Tailscale 远程访问并同步本机共享目录"
          : "已切换为仅本机回环监听并同步共享配置"
      );
    } catch (err) {
      onToast(`应用电脑共享设置失败：${String(err)}`);
    } finally {
      setSavingShare(false);
    }
  };

  const primaryTailscaleIp =
    tailscaleIps.find((x) => x.is_tailscale_cgnat)?.ip ||
    tailscaleIps[0]?.ip ||
    "未检测到 100.x Tailscale 网卡";
  const activePort = deviceCfg?.active_port || 5244;
  const adminPassword = deviceCfg?.openlist_admin_password || "";
  const firewallCmd = `New-NetFirewallRule -DisplayName "PureCloud Tailscale" -Direction Inbound -Protocol TCP -LocalPort ${activePort} -Action Allow`;

  const copyField = async (label: string, val: string) => {
    if (!val) return;
    const ok = await copyTextSafe(val);
    onToast(ok ? `已复制${label}` : "复制失败，请手动长按复制");
  };

  if (loading) {
    return (
      <div className="space-y-4">
        <div className="cg-ink-tint-subtle h-5 w-48 rounded-lg" />
        <div className="cg-ink-tint-subtle h-36 rounded-2xl" />
        <div className="cg-ink-tint-subtle h-36 rounded-2xl" />
      </div>
    );
  }

  return (
    <div className="space-y-6">
      {/* The user-space network is shared by device sync and the mobile file browser. */}
      {(isAndroid || tsStatus?.available) && (
        <>
          <section className="space-y-3">
        <div className="flex items-center gap-2">
          <Monitor className="h-4 w-4 text-sky-600" />
          <div>
              <div className="cg-text text-[13.5px] font-bold">{isAndroid ? "连接电脑" : "跨设备同步"}</div>
              <p className="cg-text-muted text-[11px]">
                {isAndroid ? "远程浏览电脑文件 · 多端同步请在「同步」中操作" : "手机与电脑登录同一网络后，在「同步」中自动直连"}
            </p>
          </div>
        </div>

        <div className="cg-card-white space-y-3 rounded-2xl p-4">
          {/* 内置 Tailscale */}
            <div className="space-y-3">
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <ShieldCheck className="h-4 w-4 shrink-0 text-sky-600" />
                    <span className="cg-text text-xs font-bold">
                      内置 Tailscale
                    </span>
                    <span
                      className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold ${
                        tsStatus?.running && tsStatus?.logged_in
                          ? "bg-emerald-100 text-emerald-700"
                          : tsPollingAuth || tsStatus?.state === "needs_login"
                            ? "bg-amber-100 text-amber-800"
                            : "cg-pill-white cg-text-muted"
                      }`}
                    >
                      {tsStatus?.running && tsStatus?.logged_in
                        ? `已在线 · ${tsStatus.self_ip || "就绪"}`
                        : tsPollingAuth
                          ? "等待授权..."
                          : tsStatus?.state === "standby"
                            ? "已绑定"
                            : tsStatus?.available === false
                              ? "未内嵌"
                              : "未登录"}
                    </span>
                  </div>
                  <p className="cg-text-muted mt-1 text-[10.5px] leading-relaxed">
                    {isAndroid ? "无需另装 App，开启 VPN 时也可连接电脑。" : "可使用内置网络。系统 Tailscale 已连接时也可直接配对。"}
                  </p>
                </div>
                {isAndroid && <CgSwitch
                  checked={Boolean(remoteForm.use_embedded_tailscale)}
                  onChange={(checked) =>
                    setRemoteForm((p) => ({ ...p, use_embedded_tailscale: checked }))
                  }
                />}
              </div>

              {(!isAndroid || remoteForm.use_embedded_tailscale) && tsStatus?.available !== false && (
                <div className="space-y-2.5 pt-0.5">
                  {tsStatus?.logged_in && tsStatus?.running ? (
                    <>
                      <div className="cg-card flex flex-wrap items-center justify-between gap-2 rounded-xl px-3 py-2 text-[11px]">
                        <div className="min-w-0">
                          <span className="font-semibold text-emerald-700">
                            网络已连接
                          </span>
                          <span className="cg-text-muted ml-2 font-mono text-[10.5px]">
                            {tsStatus.self_ip}
                            {tsStatus.tailnet_name ? ` · ${tsStatus.tailnet_name}` : ""}
                          </span>
                        </div>
                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            disabled={tsBusy}
                            onClick={() => void refreshEmbeddedTs(true)}
                            className="cg-btn-ghost inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[10.5px] font-medium"
                          >
                            <RefreshCw
                              className={`h-3 w-3 ${tsBusy ? "animate-spin" : ""}`}
                            />
                            <span>刷新</span>
                          </button>
                          <button
                            type="button"
                            disabled={tsBusy}
                            onClick={() => void handleEmbeddedTsLogout()}
                            className="cg-btn-ghost inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[10.5px] font-medium text-rose-600 hover:bg-rose-50"
                          >
                            <LogOut className="h-3 w-3" />
                            <span>切换账号</span>
                          </button>
                        </div>
                      </div>

                      {tsStatus.peers.length > 0 && (
                        <details className="group space-y-2">
                          <summary className="cg-text-muted flex cursor-pointer list-none items-center justify-between py-1.5 text-xs font-medium">
                            <span>发现的设备 · {tsStatus.peers.filter(peer=>peer.online).length} 在线 / {tsStatus.peers.length} 台</span>
                            <ChevronDown className="h-4 w-4 transition-transform group-open:rotate-180"/>
                          </summary>
                          <div className="flex flex-wrap gap-1.5">
                            {[...tsStatus.peers].sort((a,b)=>Number(b.online)-Number(a.online)).map((peer) => {
                              const picked =
                                remoteForm.host.trim().toLowerCase() ===
                                peer.ip.toLowerCase();
                              return (
                                <button
                                  key={`${peer.id}-${peer.ip}`}
                                  type="button"
                                  onClick={() => {
                                    if (!isAndroid) {
                                      void copyTextSafe(peer.ip).then(ok => onToast(ok ? "已复制设备地址" : "复制失败"));
                                      return;
                                    }
                                    triggerHaptic("light");
                                    setRemoteForm((p) => ({ ...p, host: peer.ip }));
                                    onToast(
                                      `已填入 ${peer.hostname || "设备"} (${peer.ip})`
                                    );
                                  }}
                                  className={`cg-tap inline-flex items-center gap-1.5 rounded-xl border px-2.5 py-1.5 text-[11px] ${
                                    picked
                                      ? "cg-ink-badge font-semibold"
                                      : "cg-pill-white cg-text-strong"
                                  }`}
                                >
                                  <span
                                    className={`h-1.5 w-1.5 rounded-full ${
                                      peer.online ? "bg-emerald-500" : "bg-slate-300"
                                    }`}
                                  />
                                  <span className="max-w-[120px] truncate font-semibold">
                                    {peer.hostname || peer.dns_name || "未命名设备"}
                                  </span>
                                  <span className="font-mono text-[10px] opacity-80">
                                    {peer.ip}
                                  </span>
                                </button>
                              );
                            })}
                          </div>
                        </details>
                      )}
                    </>
                  ) : (
                    <div className="space-y-2.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <button
                          type="button"
                          disabled={tsBusy}
                          onClick={() => void handleStartEmbeddedTsLogin()}
                          className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-[11.5px] font-semibold disabled:opacity-50"
                        >
                          {tsBusy ? (
                            <DirectoryReadLoader variant="ring" size={13} color="#FFFFFF" />
                          ) : (
                            <ExternalLink className="h-3.5 w-3.5" />
                          )}
                          <span>
                            {tsStatus?.state === "standby"
                              ? "连接 Tailscale"
                              : "登录 Tailscale"}
                          </span>
                        </button>

                        <button
                          type="button"
                          onClick={() => setShowAuthKeyBox((v) => !v)}
                          className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-3 py-2 text-[11px] font-semibold"
                        >
                          <KeyRound className="h-3.5 w-3.5" />
                          <span>{showAuthKeyBox ? "收起" : "密钥登录"}</span>
                        </button>

                        {tsPollingAuth && (
                          <button
                            type="button"
                            onClick={() => void refreshEmbeddedTs(true)}
                            className="cg-btn-ghost inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
                          >
                            <RefreshCw className="h-3 w-3 animate-spin" />
                            <span>我已登录</span>
                          </button>
                        )}
                      </div>

                      {tsStatus?.auth_url && !tsStatus.logged_in && (
                        <div className="cg-card flex flex-wrap items-center justify-between gap-2 rounded-xl px-3 py-2 text-[10.5px]">
                          <span className="cg-text-muted min-w-0 flex-1 truncate font-mono">
                            {tsStatus.auth_url}
                          </span>
                          <div className="flex shrink-0 items-center gap-1.5">
                            <button
                              type="button"
                              onClick={() => void openExternalBrowser(tsStatus.auth_url)}
                              className="cg-text font-semibold hover:underline"
                            >
                              打开
                            </button>
                            <button
                              type="button"
                              onClick={() =>
                                void copyField("授权链接", tsStatus.auth_url)
                              }
                              className="cg-text-muted hover:cg-text font-medium"
                            >
                              复制
                            </button>
                          </div>
                        </div>
                      )}

                      {showAuthKeyBox && (
                        <div className="cg-card flex flex-wrap items-center gap-2 rounded-xl p-2.5">
                          <input
                            type="password"
                            value={tsAuthKeyInput}
                            onChange={(e) => setTsAuthKeyInput(e.target.value)}
                            placeholder="粘贴 tskey-auth-..."
                            className="cg-well min-w-0 flex-1 rounded-lg px-2.5 py-1.5 font-mono text-[11px] focus:outline-none"
                          />
                          <button
                            type="button"
                            disabled={tsBusy}
                            onClick={() => void handleEmbeddedTsAuthKeyLogin()}
                            className="cg-btn-primary shrink-0 rounded-lg px-3 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                          >
                            登录
                          </button>
                        </div>
                      )}
                    </div>
                  )}

                  {tsStatus?.last_error && (
                    <div className="rounded-xl border border-rose-200 bg-rose-50/80 px-3 py-2 text-[10.5px] text-rose-700">
                      {tsStatus.last_error}
                    </div>
                  )}
                </div>
              )}
            </div>
          {isAndroid && <>
          {/* 手动连接与技术参数默认折叠收纳，让内置 Tailscale 成为绝对主角 */}
          <div className="cg-divider border-t pt-2">
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                setShowManualConnFields((v) => !v);
              }}
              className="cg-text-muted hover:cg-text flex w-full items-center justify-between py-1 text-[11.5px] font-medium transition-colors"
            >
              <span>
                连接地址与参数
                {remoteForm.host ? `（${remoteForm.host}）` : ""}
              </span>
              <ChevronDown
                className={`h-3.5 w-3.5 transition-transform duration-150 ${
                  showManualConnFields ? "rotate-180" : ""
                }`}
              />
            </button>

            {showManualConnFields && (
              <div className="mt-3 space-y-3">
                {/* 协议切换 */}
                <div className="flex items-center justify-between gap-3">
                  <span className="cg-text-strong text-[11.5px] font-semibold">
                    协议
                  </span>
                  <div className="liquid-pill-track inline-flex rounded-xl p-0.5">
                    {(
                      [
                        ["openlist", "默认（推荐）"],
                        ["webdav", "WebDAV"],
                      ] as const
                    ).map(([key, label]) => {
                      const active = (remoteForm.protocol || "openlist") === key;
                      return (
                        <button
                          key={key}
                          type="button"
                          onClick={() =>
                            setRemoteForm((p) => ({ ...p, protocol: key }))
                          }
                          className={`cg-tap rounded-full px-3 py-1.5 text-[11px] ${
                            active
                              ? "cg-slot-thumb font-semibold"
                              : "cg-text-muted font-medium"
                          }`}
                        >
                          {label}
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
                  <div className="sm:col-span-2">
                    <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                      电脑 IP 或主机名
                    </label>
                    <input
                      type="text"
                      value={remoteForm.host}
                      onChange={(e) =>
                        setRemoteForm((p) => ({ ...p, host: e.target.value }))
                      }
                      placeholder="例如 100.88.12.34"
                      className="cg-well w-full rounded-xl px-3 py-2 font-mono text-xs focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                      端口
                    </label>
                    <input
                      type="number"
                      value={remoteForm.port || 5244}
                      onChange={(e) =>
                        setRemoteForm((p) => ({
                          ...p,
                          port: Number(e.target.value) || 5244,
                        }))
                      }
                      placeholder="5244"
                      className="cg-num cg-well w-full rounded-xl px-3 py-2 font-mono text-xs focus:outline-none"
                    />
                  </div>
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <div>
                    <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                      用户名
                    </label>
                    <input
                      type="text"
                      value={remoteForm.username}
                      onChange={(e) =>
                        setRemoteForm((p) => ({ ...p, username: e.target.value }))
                      }
                      placeholder="admin"
                      className="cg-well w-full rounded-xl px-3 py-2 font-mono text-xs focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                      密码
                    </label>
                    <div className="relative">
                      <input
                        type={showRemotePwd ? "text" : "password"}
                        value={remoteForm.password}
                        onChange={(e) =>
                          setRemoteForm((p) => ({ ...p, password: e.target.value }))
                        }
                        placeholder="电脑端连接密码"
                        className="cg-well w-full rounded-xl py-2 pr-9 pl-3 font-mono text-xs focus:outline-none"
                      />
                      <button
                        type="button"
                        onClick={() => setShowRemotePwd((v) => !v)}
                        className="cg-text-subtle hover:cg-text absolute top-1/2 right-2 -translate-y-1/2 p-1"
                        aria-label="切换密码显示"
                      >
                        {showRemotePwd ? (
                          <EyeOff className="h-3.5 w-3.5" />
                        ) : (
                          <Eye className="h-3.5 w-3.5" />
                        )}
                      </button>
                    </div>
                  </div>
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  {remoteForm.protocol !== "webdav" && (
                    <div>
                      <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                        令牌（可选）
                      </label>
                      <input
                        type="password"
                        value={remoteForm.token}
                        onChange={(e) =>
                          setRemoteForm((p) => ({ ...p, token: e.target.value }))
                        }
                        placeholder="可选"
                        className="cg-well w-full rounded-xl px-3 py-2 font-mono text-xs focus:outline-none"
                      />
                    </div>
                  )}
                  <div className={remoteForm.protocol === "webdav" ? "sm:col-span-2" : ""}>
                    <label className="cg-text-muted mb-1 block text-[11px] font-medium">
                      起始路径（默认 /local）
                    </label>
                    <input
                      type="text"
                      value={remoteForm.root_folder_path}
                      onChange={(e) =>
                        setRemoteForm((p) => ({
                          ...p,
                          root_folder_path: e.target.value,
                        }))
                      }
                      placeholder="/local"
                      className="cg-well w-full rounded-xl px-3 py-2 font-mono text-xs focus:outline-none"
                    />
                  </div>
                </div>
              </div>
            )}
          </div>

          {testResult && (
            <div
              className={`rounded-xl border px-3.5 py-2.5 text-[11px] ${
                testResult.ok
                  ? "border-emerald-200 bg-emerald-50/75 text-emerald-800"
                  : "border-rose-200 bg-rose-50/75 text-rose-800"
              }`}
            >
              <div className="flex items-center justify-between gap-2 font-semibold">
                <span>{testResult.message}</span>
                {testResult.latency_ms > 0 && (
                  <span className="cg-num cg-pill-white rounded-full px-2 py-0.5 font-mono text-[10px]">
                    {testResult.latency_ms} ms
                  </span>
                )}
              </div>
              <div className="mt-1 opacity-85">{testResult.detail}</div>
            </div>
          )}

          <div className="flex flex-wrap items-center gap-2 pt-1">
            <button
              type="button"
              disabled={testingConn}
              onClick={() => void handleTestComputerConnection()}
              className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold disabled:opacity-50"
            >
              {testingConn ? (
                <DirectoryReadLoader variant="ring" size={13} />
              ) : (
                <Wifi className="h-3.5 w-3.5" />
              )}
              <span>{testingConn ? "测试中..." : "测试连接"}</span>
            </button>

            <button
              type="button"
              disabled={savingComputer}
              onClick={() => void handleSaveComputer(true)}
              className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-50"
            >
              {savingComputer ? (
                <DirectoryReadLoader variant="ring" size={13} />
              ) : (
                <CheckCircle2 className="h-3.5 w-3.5" />
              )}
              <span>保存并连接</span>
            </button>

            <button
              type="button"
              disabled={savingComputer}
              onClick={() => void handleSaveComputer(false)}
              className="cg-btn-ghost rounded-xl px-3 py-2 text-[11px] font-medium"
            >
              仅保存
            </button>
          </div>
          </>}
        </div>
      </section>

          <div className="cg-divider border-t" />
        </>
      )}

      {/* ==================== 2. 本地文件 ==================== */}
      <section className="space-y-3">
        <div className="flex items-center gap-2">
          {isAndroid ? (
            <Smartphone className="h-4 w-4 text-emerald-600" />
          ) : (
            <HardDrive className="h-4 w-4 text-emerald-600" />
          )}
          <div>
            <div className="cg-text text-[13.5px] font-bold">本地文件</div>
            <p className="cg-text-muted text-[11px]">
              {isAndroid
                ? "授权后可直接浏览手机本地文件并与网盘互传"
                : "选择本机磁盘或文件夹与网盘统一管理"}
            </p>
          </div>
        </div>

        <div className="cg-card-white space-y-3 rounded-2xl p-4">
          {isAndroid ? (
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2">
                <span
                  className={`h-2 w-2 rounded-full ${
                    androidStorageGranted ? "bg-emerald-500" : "bg-amber-400"
                  }`}
                />
                <span className="cg-text font-semibold">
                  {androidStorageGranted ? "已开启访问权限" : "需要文件访问权限"}
                </span>
              </div>
              <div className="flex items-center gap-2">
                {!androidStorageGranted && (
                  <button
                    type="button"
                    onClick={handleRequestAndroidStoragePerm}
                    className="cg-btn-primary rounded-xl px-3.5 py-2 text-xs font-semibold"
                  >
                    去开启
                  </button>
                )}
                <button
                  type="button"
                  disabled={mountingLocal}
                  onClick={() => void handleMountLocalNow()}
                  className={
                    androidStorageGranted
                      ? "cg-btn-primary rounded-xl px-3.5 py-2 text-xs font-semibold"
                      : "cg-btn-secondary rounded-xl px-3 py-2 text-xs font-semibold"
                  }
                >
                  {mountingLocal ? "连接中..." : "刷新本机"}
                </button>
              </div>
            </div>
          ) : (
            <div className="space-y-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="cg-text-muted text-[11px]">
                  勾选磁盘或添加常用文件夹
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    disabled={mountingLocal}
                    onClick={() => void handleMountAllWindowsDrives()}
                    className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                  >
                    <HardDrive className="h-3.5 w-3.5" />
                    <span>{mountingLocal ? "处理中..." : "添加全部磁盘"}</span>
                  </button>
                  <button
                    type="button"
                    disabled={mountingLocal}
                    onClick={() => void handleAddLocalFolders()}
                    className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                  >
                    <FolderOpen className="h-3.5 w-3.5" />
                    <span>+ 添加文件夹</span>
                  </button>
                </div>
              </div>

              {windowsDrives.length > 0 && (
                <details className="space-y-1.5">
                  <summary className="cg-text-muted cursor-pointer py-1 text-[11px] font-semibold">
                    本机磁盘（{windowsDrives.length}）
                  </summary>
                  <div className="flex flex-wrap gap-1.5">
                    {windowsDrives.map((drv) => {
                      const expectedMp = `/local/${drv.letter}盘`;
                      const active = localMounts.some(
                        (m) =>
                          m.enabled &&
                          (m.mount_path.toLowerCase() === expectedMp.toLowerCase() ||
                            m.local_path.replace(/[\\/]+$/, "").toLowerCase() ===
                              drv.root_path.replace(/[\\/]+$/, "").toLowerCase())
                      );
                      return (
                        <button
                          key={drv.letter}
                          type="button"
                          disabled={mountingLocal}
                          title={
                            active
                              ? `点击取消挂载 ${drv.root_path}（不删本地文件）`
                              : `点击添加 ${drv.root_path} 到本地`
                          }
                          onClick={() => void handleToggleLocalDriveChip(drv)}
                          className={`cg-tap inline-flex items-center gap-1.5 rounded-xl px-2.5 py-1.5 text-[11px] font-medium disabled:opacity-50 ${
                            active
                              ? "cg-ink-badge font-semibold"
                              : "cg-pill-white cg-text-muted hover:text-[var(--cg-text-primary)]"
                          }`}
                        >
                          <HardDrive className="h-3 w-3" />
                          <span>{drv.root_path}</span>
                          {active && <CheckCircle2 className="h-3 w-3" />}
                        </button>
                      );
                    })}
                  </div>
                </details>
              )}

              {(() => {
                const customLocalFolders = localMounts.filter(
                  (item) => !isLocalMountForWindowsDrive(item, windowsDrives)
                );
                if (customLocalFolders.length > 0) {
                  return (
                    <details className="space-y-1.5">
                      <summary className="cg-text-muted cursor-pointer py-1 text-[11px] font-semibold">
                        已添加的文件夹（{customLocalFolders.length}）
                      </summary>
                      <div className="space-y-1">
                        {customLocalFolders.map((item) => (
                          <div
                            key={item.mount_path}
                            className="cg-surface-subtle flex items-center justify-between gap-2 rounded-xl px-3 py-2 text-[11px]"
                          >
                            <div className="min-w-0 flex-1">
                              <span className="cg-text font-semibold">{item.name}</span>
                              <span className="cg-text-muted ml-2 font-mono text-[10px]">
                                {item.local_path}
                              </span>
                            </div>
                            <button
                              type="button"
                              disabled={mountingLocal}
                              onClick={() =>
                                void handleRemoveLocalMountEntry(item.mount_path, item.name)
                              }
                              className="cg-btn-ghost shrink-0 rounded-lg px-2 py-1 text-[10.5px] font-semibold text-amber-700 hover:bg-amber-50 disabled:opacity-50"
                            >
                              移出
                            </button>
                          </div>
                        ))}
                      </div>
                    </details>
                  );
                }
                if (localMounts.length === 0 && localRootPath) {
                  return (
                    <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-amber-200/80 bg-amber-50/70 px-3 py-2.5 text-[11px] text-amber-900">
                      <span className="min-w-0 truncate">
                        当前目录：<code className="font-mono font-semibold">{localRootPath}</code>
                      </span>
                    </div>
                  );
                }
                return null;
              })()}
            </div>
          )}
        </div>
      </section>

      {/* ==================== 3. Windows 电脑端共享给手机 ==================== */}
      {!isAndroid && (
        <>
          <div className="cg-divider border-t" />

          <section className="space-y-3">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Laptop className="h-4 w-4 text-indigo-600" />
                <div>
                  <div className="cg-text text-[13.5px] font-bold">
                    共享此电脑给手机
                  </div>
                  <p className="cg-text-muted text-[11px]">
                    允许手机通过 Tailscale 远程访问所选磁盘与文件夹
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={() => void loadDeviceConfig()}
                className="cg-btn-ghost flex h-7 w-7 items-center justify-center rounded-lg"
                title="刷新"
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="cg-card-white space-y-4 rounded-2xl p-4">
              {/* 远程监听开关 */}
              <div
                onClick={() => {
                  const next = {
                    ...shareCfg,
                    allow_remote_access: !shareCfg.allow_remote_access,
                  };
                  setShareCfg(next);
                  void handleSaveDesktopShare(next);
                }}
                className="cg-surface-subtle flex cursor-pointer items-center justify-between gap-4 rounded-xl px-3.5 py-3"
              >
                <div>
                  <div className="cg-text font-semibold">允许远程连接</div>
                  <p className="cg-text-muted mt-0.5 text-[11px]">
                    {shareCfg.allow_remote_access
                      ? `已开启（端口 ${activePort}）`
                      : "仅限本机访问"}
                  </p>
                </div>
                <CgSwitch checked={shareCfg.allow_remote_access} />
              </div>

              {/* 本机 Tailscale 信息卡片与一键复制 */}
              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div className="cg-surface-subtle rounded-xl p-3">
                  <div className="cg-text-muted flex items-center justify-between text-[10.5px]">
                    <span className="flex items-center gap-1">
                      <Network className="h-3 w-3 text-sky-600" />
                      本机 Tailscale IP / 端口
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        void copyField("Tailscale IP", primaryTailscaleIp)
                      }
                      className="cg-text inline-flex items-center gap-1 font-semibold hover:underline"
                    >
                      <Copy className="h-3 w-3" />
                      <span>复制 IP</span>
                    </button>
                  </div>
                  <div className="cg-num cg-text mt-1 font-mono text-xs font-bold">
                    {primaryTailscaleIp}:{activePort}
                  </div>
                  {tailscaleIps.length > 1 && (
                    <div className="cg-text-subtle mt-1 truncate text-[10px]">
                      其余检测网卡：
                      {tailscaleIps
                        .slice(1, 3)
                        .map((i) => i.ip)
                        .join(" · ")}
                    </div>
                  )}
                </div>

                <div className="cg-surface-subtle rounded-xl p-3">
                  <div className="cg-text-muted flex items-center justify-between text-[10.5px]">
                    <span>手机端登录凭证（admin）</span>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() => setShowHostPwd((v) => !v)}
                        className="cg-text-muted hover:cg-text inline-flex items-center gap-0.5"
                      >
                        {showHostPwd ? (
                          <EyeOff className="h-3 w-3" />
                        ) : (
                          <Eye className="h-3 w-3" />
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => void copyField("登录密码", adminPassword)}
                        className="cg-text inline-flex items-center gap-1 font-semibold hover:underline"
                      >
                        <Copy className="h-3 w-3" />
                        <span>复制密码</span>
                      </button>
                    </div>
                  </div>
                  <div className="cg-text mt-1 truncate font-mono text-xs font-bold">
                    admin /{" "}
                    {adminPassword
                      ? showHostPwd
                        ? adminPassword
                        : "••••••••••••"
                      : "未生成"}
                  </div>
                  <div className="cg-text-subtle mt-1 text-[10px]">
                    在手机端「连接我的电脑」填入以上信息即可
                  </div>
                </div>
              </div>

              {/* 快捷盘符与文件夹共享选择 */}
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="cg-text-strong flex items-center gap-1.5 text-[11.5px] font-semibold">
                    <HardDrive className="h-3.5 w-3.5 text-slate-500" />
                    <span>快捷共享本机盘符 / 目录给手机</span>
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleAddCustomSharedFolder()}
                    className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
                  >
                    <Plus className="h-3 w-3" />
                    <span>添加任意文件夹</span>
                  </button>
                </div>

                <details className="space-y-2">
                  <summary className="cg-text-muted cursor-pointer py-1 text-[11px] font-semibold">磁盘与共享目录</summary>
                {windowsDrives.length > 0 && (
                  <div className="flex flex-wrap gap-1.5">
                    {windowsDrives.map((drv) => {
                      const active = shareCfg.shared_folders.some(
                        (f) =>
                          f.mount_path.toLowerCase() ===
                            drv.mount_path.toLowerCase() && f.enabled
                      );
                      return (
                        <button
                          key={drv.letter}
                          type="button"
                          onClick={() => toggleDriveShare(drv)}
                          className={`cg-tap inline-flex items-center gap-1.5 rounded-xl px-2.5 py-1.5 text-[11px] font-medium ${
                            active
                              ? "cg-ink-badge font-semibold"
                              : "cg-pill-white cg-text-muted hover:text-[var(--cg-text-primary)]"
                          }`}
                        >
                          <HardDrive className="h-3 w-3" />
                          <span>{drv.root_path}</span>
                          {active && <CheckCircle2 className="h-3 w-3" />}
                        </button>
                      );
                    })}
                  </div>
                )}

                {shareCfg.shared_folders.filter(
                  (f) =>
                    !windowsDrives.some(
                      (d) =>
                        d.mount_path.toLowerCase() === f.mount_path.toLowerCase()
                    )
                ).length > 0 && (
                  <div className="space-y-1">
                    {shareCfg.shared_folders
                      .filter(
                        (f) =>
                          !windowsDrives.some(
                            (d) =>
                              d.mount_path.toLowerCase() ===
                              f.mount_path.toLowerCase()
                          )
                      )
                      .map((folder) => (
                        <div
                          key={folder.mount_path}
                          className="cg-surface-subtle flex items-center justify-between rounded-xl px-3 py-2 text-[11px]"
                        >
                          <div className="min-w-0">
                            <span className="cg-text font-semibold">
                              {folder.name}
                            </span>
                            <span className="cg-text-muted ml-2 font-mono text-[10px]">
                              {folder.local_path} → {folder.mount_path}
                            </span>
                          </div>
                          <CgSwitch
                            checked={folder.enabled}
                            onChange={(next) =>
                              setShareCfg((prev) => ({
                                ...prev,
                                shared_folders: prev.shared_folders.map((x) =>
                                  x.mount_path === folder.mount_path
                                    ? { ...x, enabled: next }
                                    : x
                                ),
                              }))
                            }
                          />
                        </div>
                      ))}
                  </div>
                )}
                </details>
                <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                  <button
                    type="button"
                    disabled={savingShare}
                    onClick={() => void handleSaveDesktopShare()}
                    className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-50"
                  >
                    {savingShare ? (
                      <DirectoryReadLoader variant="ring" size={13} />
                    ) : (
                      <CheckCircle2 className="h-3.5 w-3.5" />
                    )}
                    <span>应用并同步本机共享目录</span>
                  </button>
                </div>
              </div>

              {/* 防火墙放行命令默认收纳到低调排错区 */}
              <div className="cg-divider border-t pt-2">
                <button
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    setShowFirewallHelp((v) => !v);
                  }}
                  className="cg-text-muted hover:cg-text flex w-full items-center justify-between py-1 text-[11px] font-medium transition-colors"
                >
                  <span>连不上？查看防火墙放行设置</span>
                  <ChevronDown
                    className={`h-3.5 w-3.5 transition-transform duration-150 ${
                      showFirewallHelp ? "rotate-180" : ""
                    }`}
                  />
                </button>
                {showFirewallHelp && (
                  <div className="mt-2 rounded-xl border border-amber-200/80 bg-amber-50/75 p-3 text-[11px] text-amber-900">
                    <div className="flex items-center justify-between gap-2 font-semibold">
                      <span className="flex items-center gap-1.5">
                        <ShieldAlert className="h-3.5 w-3.5 text-amber-600" />
                        <span>Windows 防火墙放行提示</span>
                      </span>
                      <button
                        type="button"
                        onClick={() => void copyField("防火墙放行命令", firewallCmd)}
                        className="cg-pill-white inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[10.5px] font-semibold"
                      >
                        <Terminal className="h-3 w-3" />
                        <span>复制 PowerShell 命令</span>
                      </button>
                    </div>
                    <p className="mt-1 opacity-90">
                      若手机显示“连接超时”，请确认 Windows Defender 防火墙已放行入站 TCP{" "}
                      <code className="font-mono font-bold">{activePort}</code> 端口，或将 Tailscale 网络设为专用网络。
                    </p>
                  </div>
                )}
              </div>
            </div>
          </section>
        </>
      )}
    </div>
  );
});
