import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import { QRCodeSVG } from "qrcode.react";
import {
  Camera,
  CheckCircle2,
  ChevronDown,
  CloudUpload,
  Copy,
  Download,
  KeyRound,
  QrCode,
  RefreshCw,
  ScanLine,
  ShieldCheck,
  Smartphone,
  Upload,
  X,
} from "lucide-react";
import {
  SPRING_SHEET_ELASTIC,
  type LanSyncSessionInfo,
  type MountedDriveSummary,
  type SyncImportReport,
  type VaultExportResult,
} from "../../types/cloud";
import { copyTextSafe, readTextSafe } from "../../utils/external";
import {
  DirectoryReadLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";
import {
  DesktopWindowControls,
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
  useRegisterModalWindowOverlay,
} from "../Layout/DesktopWindowControls";

import { DeviceSyncCard, useEmbeddedNetwork } from "../../library/DeviceSyncCard";
import { deviceCode } from "../../library/deviceSync";
import { pair } from "../../library/sync";

interface SyncModalProps {
  initialTab?: "scan" | "generate";
  open: boolean;
  drives?: MountedDriveSummary[];
  hasDrives: boolean;
  hasGdrive: boolean;
  onClose: () => void;
  onImported: (report: SyncImportReport) => Promise<void>;
  onToast: (msg: string) => void;
}

type SyncTab = "device" | "generate" | "scan" | "backup";

declare global {
  interface Window {
    BarcodeDetector?: new (options?: { formats: string[] }) => {
      detect: (source: ImageBitmapSource) => Promise<{ rawValue: string }[]>;
    };
  }
}

const SYNC_TAB_ITEMS = [
  { key: "device" as const, label: "统一同步", icon: RefreshCw },
  { key: "generate" as const, label: "局域网码", icon: QrCode },
  { key: "scan" as const, label: "扫码", icon: Smartphone },
  { key: "backup" as const, label: "备份", icon: CloudUpload },
];

function formatShortCodeDisplay(code?: string): string {
  const digits = (code ?? "").replace(/\D/g, "");
  if (digits.length === 6) {
    return `${digits.slice(0, 3)} - ${digits.slice(3)}`;
  }
  return code ?? "------";
}

function summarizeSyncReport(report: SyncImportReport): string {
  const parts: string[] = [];
  if (report.imported_count > 0) {
    parts.push(`${report.imported_count} 个网盘 (${report.drive_paths.join(", ")})`);
  }
  if (report.synced_cookie_count > 0) {
    const sites =
      report.synced_cookie_sites.length > 0
        ? report.synced_cookie_sites.join(" / ")
        : `${report.synced_cookie_count} 条凭证`;
    parts.push(`视频账号 (${sites})`);
  }
  if (report.preferences_synced) {
    parts.push("跨端偏好设置");
  }
  return parts.length > 0
    ? `全量同步成功！已导入 ${parts.join(" · ")}`
    : "同步完成（配置已是最新）";
}

export const SyncModal = memo(function SyncModal({
  open,
  drives = [],
  hasDrives,
  initialTab,
  hasGdrive,
  onClose,
  onImported,
  onToast,
}: SyncModalProps) {
  useRegisterModalWindowOverlay(open);
  const [tab, setTab] = useState<SyncTab>("device");
  const embeddedIp = useEmbeddedNetwork(open);

  // 页签 1：6 位局域网短码 + 二维码 + 压缩短离线码
  const [session, setSession] = useState<LanSyncSessionInfo | null>(null);
  const [startingQr, setStartingQr] = useState(false);
  const [qrError, setQrError] = useState<string | null>(null);
  const [includeVideoCookiesOffline, setIncludeVideoCookiesOffline] = useState(false);

  // 页签 2：6 位短码 / 扫码 / 离线码导入
  const [syncCodeInput, setSyncCodeInput] = useState("");
  const [hostHintInput, setHostHintInput] = useState("");
  const [importError, setImportError] = useState<string | null>(null);
  const [showHostHint, setShowHostHint] = useState(false);
  const [importingCode, setImportingCode] = useState(false);
  const [cameraActive, setCameraActive] = useState(false);
  const [cameraError, setCameraError] = useState<string | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const scanLoopRef = useRef<number | null>(null);

  // 页签 3：任意云盘加密备份 & 本地保险箱
  const cloudBackupTargets = useMemo(() => {
    const enabledCloud = drives.filter(
      (d) =>
        !d.disabled &&
        d.kind !== "local" &&
        d.kind !== "computer" &&
        !d.mount_path.toLowerCase().startsWith("/local") &&
        d.mount_path.toLowerCase() !== "/computer"
    );
    if (enabledCloud.length > 0) {
      return enabledCloud.map((d) => ({
        mountPath: d.mount_path,
        label: d.remark?.trim() || d.mount_path,
      }));
    }
    if (hasGdrive) {
      return [{ mountPath: "/gdrive", label: "Google Drive (/gdrive)" }];
    }
    return [];
  }, [drives, hasGdrive]);

  const [selectedBackupMount, setSelectedBackupMount] = useState<string>("/gdrive");
  const [passphrase, setPassphrase] = useState("");
  const [vaultBlobInput, setVaultBlobInput] = useState("");
  const [busyBackup, setBusyBackup] = useState(false);
  const [lastSavedPath, setLastSavedPath] = useState<string | null>(null);

  useEffect(() => {
    if (cloudBackupTargets.length === 0) return;
    if (!cloudBackupTargets.some((t) => t.mountPath === selectedBackupMount)) {
      setSelectedBackupMount(cloudBackupTargets[0].mountPath);
    }
  }, [cloudBackupTargets, selectedBackupMount]);

  const stopCamera = useCallback(() => {
    if (scanLoopRef.current !== null) {
      cancelAnimationFrame(scanLoopRef.current);
      scanLoopRef.current = null;
    }
    if (streamRef.current) {
      streamRef.current.getTracks().forEach((t) => t.stop());
      streamRef.current = null;
    }
    setCameraActive(false);
  }, []);

  const ensureOrStartLanSession = useCallback(async (forceRefresh = false) => {
    setStartingQr(true);
    setQrError(null);
    try {
      if (!forceRefresh) {
        const existing = await invoke<LanSyncSessionInfo | null>("sync_get_lan_status");
        if (existing && existing.active && existing.expires_in_secs > 15 && existing.short_code) {
          setSession(existing);
          return;
        }
      }
      const info = await invoke<LanSyncSessionInfo>("sync_start_lan_qr");
      setSession(info);
    } catch (err) {
      setSession(null);
      setQrError(String(err));
    } finally {
      setStartingQr(false);
    }
  }, []);

  useEffect(() => {
    if (!open) {
      stopCamera();
      return;
    }
    setImportError(null);
    setTab(initialTab ?? "device");
    if (initialTab === "generate") void ensureOrStartLanSession(false);
  }, [open, initialTab, ensureOrStartLanSession, stopCamera]);

  const sessionActive = Boolean(session?.active);
  useEffect(() => {
    if (!open || tab !== "generate" || !sessionActive) return;
    const timer = setInterval(async () => {
      try {
        const latest = await invoke<LanSyncSessionInfo | null>("sync_get_lan_status");
        setSession(latest);
      } catch {
        // 忽略瞬时错误
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [open, tab, sessionActive]);

  const handleImportByCode = useCallback(
    async (codeToUse?: string) => {
      const raw = (codeToUse ?? syncCodeInput).trim();
      if (!raw) {
        onToast("请输入 6 位同步码、扫描二维码或粘贴离线码");
        return;
      }
      setImportingCode(true);
      setImportError(null);
      try {
        const parsed = deviceCode(raw);
        if (parsed.kind === "library") {
          await pair("connect", parsed.value);
          stopCamera();
          setSyncCodeInput("");
          setTab("device");
          return;
        }
        const hint = showHostHint ? hostHintInput.trim() : "";
        const report = await invoke<SyncImportReport>("sync_import_code", {
          syncCode: parsed.value,
          hostHint: hint.length > 0 ? hint : null,
        });
        stopCamera();
        setSyncCodeInput("");
        setHostHintInput("");
        await onImported(report);
        onToast(summarizeSyncReport(report));
        onClose();
      } catch (err) {
        setImportError(String(err));
      } finally {
        setImportingCode(false);
      }
    },
    [syncCodeInput, hostHintInput, showHostHint, onImported, onToast, onClose, stopCamera]
  );

  const handleStartCameraScan = async () => {
    setCameraError(null);
    if (!navigator.mediaDevices?.getUserMedia) {
      setCameraError("当前设备不支持开启摄像头，请直接输入 6 位同步码或粘贴离线码");
      return;
    }
    try {
      const stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: { ideal: "environment" } },
        audio: false,
      });
      streamRef.current = stream;
      setCameraActive(true);

      setTimeout(() => {
        if (videoRef.current) {
          videoRef.current.srcObject = stream;
          videoRef.current.play().catch(() => {});
        }
      }, 80);

      if (window.BarcodeDetector) {
        const detector = new window.BarcodeDetector({ formats: ["qr_code"] });
        const tick = async () => {
          if (!streamRef.current || !videoRef.current) return;
          if (videoRef.current.readyState >= 2) {
            try {
              const codes = await detector.detect(videoRef.current);
              if (codes.length > 0 && codes[0].rawValue) {
                const val = codes[0].rawValue;
                stopCamera();
                setSyncCodeInput(val);
                await handleImportByCode(val);
                return;
              }
            } catch {
              // 继续下一帧检测
            }
          }
          scanLoopRef.current = requestAnimationFrame(tick);
        };
        scanLoopRef.current = requestAnimationFrame(tick);
      } else {
        setCameraError(
          "当前 WebView 不支持实时扫码，可直接输入发送端屏幕上的 6 位数字同步码"
        );
      }
    } catch (err) {
      setCameraError(`无法打开摄像头权限: ${String(err)}`);
    }
  };

  const handleImageQrDecode = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    if (!window.BarcodeDetector) {
      onToast("当前系统不支持离线图片条码解析，请直接输入 6 位同步码或粘贴离线码");
      return;
    }
    try {
      const bitmap = await createImageBitmap(file);
      const detector = new window.BarcodeDetector({ formats: ["qr_code"] });
      const codes = await detector.detect(bitmap);
      if (codes.length > 0 && codes[0].rawValue) {
        setSyncCodeInput(codes[0].rawValue);
        await handleImportByCode(codes[0].rawValue);
      } else {
        onToast("未在所选图片中检测到有效二维码");
      }
    } catch (err) {
      onToast(`解析二维码图片失败: ${String(err)}`);
    }
  };

  const handleBackupToCloud = async () => {
    setBusyBackup(true);
    try {
      const targetDir = `${selectedBackupMount.replace(/\/+$/, "")}/PureCloudBackup`;
      const cloudFile = await invoke<string>("sync_backup_to_gdrive", {
        passphrase,
        targetDir,
      });
      onToast(`已加密备份至云端: ${cloudFile}`);
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusyBackup(false);
    }
  };

  const handleRestoreFromCloud = async () => {
    setBusyBackup(true);
    try {
      const sourceDir = `${selectedBackupMount.replace(/\/+$/, "")}/PureCloudBackup`;
      const report = await invoke<SyncImportReport>("sync_restore_from_gdrive", {
        passphrase,
        sourceDir,
      });
      await onImported(report);
      onToast(summarizeSyncReport(report));
      onClose();
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusyBackup(false);
    }
  };

  const handleExportLocalVault = async () => {
    setBusyBackup(true);
    try {
      const res = await invoke<VaultExportResult>("sync_export_vault", {
        passphrase,
      });
      setVaultBlobInput(res.encrypted_blob);
      setLastSavedPath(res.saved_path);
      const extraCookie =
        res.video_cookie_count > 0
          ? ` + 视频凭证 (${res.video_cookie_sites.join("/") || res.video_cookie_count})`
          : "";
      onToast(`已导出全量加密保险箱 (${res.drives_count} 个网盘${extraCookie})`);
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusyBackup(false);
    }
  };

  const handleImportLocalVault = async () => {
    setBusyBackup(true);
    try {
      const report = await invoke<SyncImportReport>("sync_import_vault", {
        encryptedBlob: vaultBlobInput,
        passphrase,
      });
      await onImported(report);
      onToast(summarizeSyncReport(report));
      onClose();
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusyBackup(false);
    }
  };

  const activeOfflineCode = useMemo(() => {
    if (!session) return "";
    if (includeVideoCookiesOffline && session.offline_code_full) {
      return session.offline_code_full;
    }
    return session.offline_code;
  }, [session, includeVideoCookiesOffline]);

  const tabIdx = Math.max(
    0,
    SYNC_TAB_ITEMS.findIndex((it) => it.key === tab)
  );

  return (
    <AnimatePresence>
      {open && (
        <div
          key="sync-modal"
          className="cg-safe-modal-frame pointer-events-none fixed inset-0 z-50 flex items-end justify-center sm:items-center"
        >
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1, pointerEvents: "auto" }}
            exit={{ opacity: 0, pointerEvents: "none" }}
            transition={{ duration: 0.18 }}
            onClick={onClose}
            className="cg-overlay fixed inset-0"
          />

          <DesktopWindowControls floating />

          <motion.div
            initial={{ opacity: 0, y: 24 }}
            animate={{ opacity: 1, y: 0, pointerEvents: "auto" }}
            exit={{ opacity: 0, y: 16, pointerEvents: "none" }}
            transition={SPRING_SHEET_ELASTIC}
            className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex max-h-[94%] w-full max-w-[720px] flex-col overflow-hidden rounded-t-[28px] pb-[var(--cg-safe-bottom,0px)] sm:max-h-[88vh] sm:rounded-[26px] sm:pb-0"
          >
            <div
              aria-hidden="true"
              className="liquid-refract-rim absolute inset-x-8 top-0 z-20 h-[1px]"
            />

            {/* 顶部标题 */}
            <div
              onMouseDown={startDesktopWindowDragIfBlank}
              onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
              className="cg-divider cg-panel-header shrink-0 border-b px-5 pt-3.5 pb-4 sm:px-6 sm:pt-4"
            >
              <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-400/30 sm:hidden" />
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-3">
                  <div className="cg-icon-lens flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl">
                    <QrCode className="cg-text h-4.5 w-4.5" />
                  </div>
                  <div>
                    <h2 className="cg-text text-[15.5px] font-bold tracking-tight">
                      设备间同步
                    </h2>
                    <p className="cg-text-muted text-[11px]">
                      {hasDrives ? "同步书影音与最近记录，或单独传输网盘配置" : "可先导入网盘配置，再同步书影音与最近记录"}
                    </p>
                  </div>
                </div>

                <button
                  type="button"
                  onClick={onClose}
                  className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>

              {/* 三页签 CNC 分段滑块 */}
              <div className="liquid-pill-track relative mt-3.5 grid grid-cols-4 rounded-full p-0.5 text-xs">
                <div
                  style={{
                    width: "calc((100% - 4px) / 4)",
                    transform: `translate3d(${tabIdx * 100}%, 0, 0)`,
                    transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
                  }}
                  className="cg-slot-thumb pointer-events-none absolute top-0.5 bottom-0.5 left-0.5 rounded-full"
                />
                {SYNC_TAB_ITEMS.map((item) => {
                  const Icon = item.icon;
                  const active = tab === item.key;
                  return (
                    <button
                      key={item.key}
                      type="button"
                      onClick={() => {
                        stopCamera();
                        setTab(item.key);
                        if (item.key === "generate" && !session) {
                          ensureOrStartLanSession(false);
                        }
                      }}
                      className={`cg-tap relative z-10 flex items-center justify-center gap-1.5 rounded-full py-2 whitespace-nowrap ${
                        active ? "cg-text font-semibold" : "cg-text-muted"
                      }`}
                    >
                      <Icon className="h-3.5 w-3.5" />
                      <span>{item.label}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="flex-1 overflow-y-auto p-5 sm:p-6">
              {tab === "device" && (
                <DeviceSyncCard
                  onScan={() => setTab("scan")}
                  onOpenLanSync={() => setTab("generate")}
                  online={embeddedIp}
                  onUnifiedSynced={onImported}
                  onToast={onToast}
                />
              )}
              {/* ==================== 页签 1：生成 6 位短码与二维码 ==================== */}
              {tab === "generate" && (
                <div className="space-y-4">
                  {startingQr ? (
                    <div className="cg-text-muted flex h-56 flex-col items-center justify-center gap-2.5 text-xs">
                      <DirectoryReadLoader
                        variant="waveform"
                        size={28}
                        className="cg-text"
                      />
                      <span>正在生成 6 位同步码...</span>
                    </div>
                  ) : qrError ? (
                    <div className="cg-card space-y-3 rounded-2xl p-5 text-center">
                      <div className="cg-text text-xs font-medium">{qrError}</div>
                      <button
                        type="button"
                        onClick={() => ensureOrStartLanSession(true)}
                        className="cg-btn-secondary rounded-xl px-4 py-1.5 text-xs font-semibold"
                      >
                        重试
                      </button>
                    </div>
                  ) : session ? (
                    <div className="space-y-4">
                      {/* 6 位极短同步码主卡片 */}
                      <div className="cg-card flex flex-col items-center justify-between gap-3 rounded-2xl px-4 py-4 sm:flex-row sm:px-5">
                        <div className="space-y-1 text-center sm:text-left">
                          <div className="cg-text-muted text-[11px] font-medium">
                            局域网 6 位同步码（仅同一 Wi-Fi；5G / 跨网请在「统一同步」登录 Tailscale）
                          </div>
                          <div className="cg-num cg-text font-mono text-[28px] font-extrabold tracking-[0.18em]">
                            {formatShortCodeDisplay(session.short_code)}
                          </div>
                          {session.lan_ip === "127.0.0.1" ? (
                            <div className="cg-text-muted text-[11px]">未检测到局域网地址</div>
                          ) : (
                            <button
                              type="button"
                              onClick={async () => {
                                await copyTextSafe(`${session.short_code}@${session.lan_ip}:${session.port}`);
                                onToast("已复制短码和地址，可在接收端直接粘贴");
                              }}
                              className="cg-text-muted inline-flex items-center gap-1 rounded-lg text-[11px] hover:cg-text"
                            >
                              <Copy size={12} />
                              <span>复制短码和地址</span>
                              <span className="font-mono">{session.lan_ip}:{session.port}</span>
                            </button>
                          )}
                          {session.lan_candidates && session.lan_candidates.length > 1 && (
                            <p className="cg-text-muted break-all font-mono text-[11px]">
                              备选地址 {session.lan_candidates.slice(1).join(" / ")}
                            </p>
                          )}
                          {session.discovery_available === false && session.lan_ip !== "127.0.0.1" && (
                            <p className="cg-text-muted text-[11px]">自动发现端口未就绪，可在接收端填写上方地址。</p>
                          )}
                        </div>

                        <div className="flex shrink-0 items-center gap-2">
                          <button
                            type="button"
                            onClick={async () => {
                              await copyTextSafe(session.short_code);
                              onToast("已复制 6 位同步码");
                            }}
                            className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold"
                          >
                            <Copy className="h-3.5 w-3.5" />
                            <span>复制短码</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => ensureOrStartLanSession(true)}
                            title="刷新同步码"
                            className="cg-btn-secondary inline-flex h-8.5 w-8.5 items-center justify-center rounded-xl"
                          >
                            <RefreshCw className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      </div>

                      <div className="grid grid-cols-1 items-center gap-4 sm:grid-cols-12">
                        {/* 左侧二维码 */}
                        <div className="flex flex-col items-center sm:col-span-5">
                          <div className="cg-card-white rounded-[22px] p-3.5 shadow-sm">
                            <QRCodeSVG
                              value={session.qr_text}
                              size={156}
                              level="M"
                              includeMargin={false}
                            />
                          </div>
                          <div className="cg-num cg-ink-tint cg-text mt-2 rounded-full px-2.5 py-0.5 font-mono text-[11px] font-semibold">
                            有效期 {session.expires_in_secs}s
                          </div>
                        </div>

                        <div className="space-y-3 text-xs sm:col-span-7">
                          <div className="cg-card space-y-2.5 rounded-2xl p-4">
                            <div className="flex items-center justify-between">
                              <span className="cg-text font-bold">
                                已打包 {session.drives_count} 个网盘
                              </span>
                              <span className="cg-text-muted text-[11px]">
                                端到端 AES-256 加密
                              </span>
                            </div>

                            <div className="flex flex-wrap gap-1.5">
                              {session.drive_names.map((name) => (
                                <span
                                  key={name}
                                  className="cg-card-white cg-text rounded-lg px-2 py-0.5 text-[11px] font-semibold"
                                >
                                  {name}
                                </span>
                              ))}
                              {session.video_cookie_count > 0 && (
                                <span className="cg-ink-tint-strong cg-text rounded-lg px-2 py-0.5 text-[11px] font-semibold">
                                  视频账号 (
                                  {session.video_cookie_sites.join(" / ") ||
                                    `${session.video_cookie_count} 个`}
                                  )
                                </span>
                              )}
                              {session.includes_preferences && (
                                <span className="cg-ink-tint cg-text-muted rounded-lg px-2 py-0.5 text-[11px]">
                                  外观与偏好
                                </span>
                              )}
                            </div>

                            {session.pulled_count > 0 && (
                              <div className="flex items-center gap-1.5 rounded-xl bg-emerald-50 px-3 py-1.5 text-[11px] font-semibold text-emerald-700 ring-1 ring-emerald-500/20">
                                <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                                <span>已发送配置 {session.pulled_count} 次</span>
                              </div>
                            )}
                          </div>

                          <div className="cg-card space-y-2 rounded-2xl p-3.5">
                            <div className="flex items-center justify-between gap-2 text-[11px]">
                              <span className="cg-text-muted">
                                不在同一 Wi-Fi？使用压缩离线码（约 {activeOfflineCode.length} 字符）
                              </span>
                            </div>
                            {session.video_cookie_count > 0 && session.offline_code_full && (
                              <label className="cg-text-muted flex cursor-pointer items-center gap-2 text-[11px]">
                                <input
                                  type="checkbox"
                                  checked={includeVideoCookiesOffline}
                                  onChange={(e) =>
                                    setIncludeVideoCookiesOffline(e.target.checked)
                                  }
                                  className="h-3.5 w-3.5 accent-[var(--cg-ink)]"
                                />
                                <span>离线码同时包含视频站点登录 Cookie（会更长）</span>
                              </label>
                            )}
                            <button
                              type="button"
                              onClick={async () => {
                                await copyTextSafe(activeOfflineCode);
                                onToast(
                                  includeVideoCookiesOffline
                                    ? "已复制完整离线同步码（含视频账号）"
                                    : "已复制精简离线同步码"
                                );
                              }}
                              className="cg-btn-secondary flex w-full items-center justify-center gap-1.5 rounded-xl py-2 text-xs font-semibold"
                            >
                              <Copy className="cg-text h-3.5 w-3.5" />
                              <span>复制压缩离线同步码</span>
                            </button>
                          </div>

                          <div className="cg-text-muted flex items-start gap-2 px-0.5 text-[11px] leading-relaxed">
                            <ShieldCheck className="mt-0.5 h-4 w-4 shrink-0 text-emerald-600" />
                            <span>
                              保持本弹窗开启，另一端输入上方 6 位短码即可自动发现并完成加密同步。
                            </span>
                          </div>
                        </div>
                      </div>
                    </div>
                  ) : null}
                </div>
              )}

              {/* ==================== 页签 2：输入 6 位短码 / 扫码 / 离线码导入 ==================== */}
              {tab === "scan" && (
                <div className="space-y-4 text-xs">
                  <div className="cg-card space-y-3 rounded-2xl p-4">
                    <div className="flex items-center justify-between gap-2">
                      <label htmlFor="device-code" className="cg-text text-xs font-bold">粘贴设备码、配置码或输入 6 位短码</label>
                      <button type="button" className="cg-btn-secondary shrink-0 rounded-full px-3 py-1.5"
                        onClick={async () => {
                          try {
                            const { text:value } = await readTextSafe();
                            if (value.trim()) { setSyncCodeInput(value); setImportError(null); }
                            else setImportError("剪贴板为空");
                          } catch { setImportError("请长按输入框粘贴完整的码"); }
                        }}>粘贴</button>
                    </div>
                    <input
                      id="device-code" type="password" autoComplete="off" autoCapitalize="none" spellCheck={false}
                      value={syncCodeInput}
                      onChange={(e) => {
                        setSyncCodeInput(e.target.value);
                        setImportError(null);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && syncCodeInput.trim() && !importingCode) {
                          handleImportByCode();
                        }
                      }}
                      placeholder="设备码、局域网短码或完整离线配置码"
                      className="cg-well w-full rounded-xl px-3.5 py-2.5 font-mono text-xs"
                    />

                    <div>
                      <button
                        type="button"
                        onClick={() => setShowHostHint((v) => !v)}
                        className="cg-text-muted hover:cg-text inline-flex items-center gap-1 text-[11px]"
                      >
                        <ChevronDown
                          className={`h-3.5 w-3.5 transition-transform ${
                            showHostHint ? "rotate-180" : ""
                          }`}
                        />
                        <span>跨子网 / 热点连不上？手动填写发送端地址（可选）</span>
                      </button>
                      {showHostHint && (
                        <input
                          type="text"
                          value={hostHintInput}
                          onChange={(e) => setHostHintInput(e.target.value)}
                          placeholder="填写发送端显示的 局域网地址:端口，如 192.168.1.5:51234"
                          className="cg-well mt-2 w-full rounded-xl px-3.5 py-2 font-mono text-[11px]"
                        />
                      )}
                    </div>

                    <button
                      type="button"
                      disabled={importingCode || !syncCodeInput.trim()}
                      onClick={() => handleImportByCode()}
                      className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-2.5 font-semibold disabled:opacity-40"
                    >
                      {importingCode ? (
                        <StreamFlowLoader variant="dotStream" size={22} color="#FFFFFF" />
                      ) : (
                        <Download className="h-4 w-4" />
                      )}
                      <span>连接或导入</span>
                    </button>
                    {importError && (
                      <p role="alert" className="cg-text text-xs leading-relaxed">{importError}</p>
                    )}
                  </div>

                  <div className="flex flex-wrap gap-2.5">
                    {!cameraActive ? (
                      <button
                        type="button"
                        onClick={handleStartCameraScan}
                        className="cg-btn-secondary flex flex-1 items-center justify-center gap-2 rounded-2xl py-2.5 font-semibold"
                      >
                        <Camera className="h-4 w-4" />
                        <span>扫描二维码</span>
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={stopCamera}
                        className="cg-btn-secondary flex flex-1 items-center justify-center gap-2 rounded-2xl py-2.5 font-semibold"
                      >
                        <X className="h-4 w-4" />
                        <span>关闭摄像头</span>
                      </button>
                    )}

                    <label className="cg-btn-secondary flex cursor-pointer items-center justify-center gap-1.5 rounded-2xl px-4 py-2.5 font-semibold">
                      <ScanLine className="cg-text h-4 w-4" />
                      <span>从相册选择</span>
                      <input
                        type="file"
                        accept="image/*"
                        capture="environment"
                        onChange={handleImageQrDecode}
                        className="hidden"
                      />
                    </label>
                  </div>

                  {cameraActive && (
                    <div className="cg-divider relative overflow-hidden rounded-2xl border bg-black shadow-md">
                      <video
                        ref={videoRef}
                        playsInline
                        muted
                        className="h-52 w-full object-cover"
                      />
                      <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
                        <div className="h-36 w-36 rounded-2xl border-2 border-white/90 shadow-[0_0_0_999px_rgba(0,0,0,0.32)]" />
                      </div>
                    </div>
                  )}

                  {cameraError && (
                    <div className="cg-card cg-text rounded-xl px-3.5 py-2.5 text-[11px]">
                      {cameraError}
                    </div>
                  )}
                </div>
              )}

              {/* ==================== 页签 3：任意网盘云备份与本地保险箱 ==================== */}
              {tab === "backup" && (
                <div className="space-y-4 text-xs">
                  <div className="space-y-1.5">
                    <label className="cg-text flex items-center gap-1.5 font-semibold">
                      <KeyRound className="cg-text h-3.5 w-3.5" />
                      <span>加密口令</span>
                    </label>
                    <input
                      type="password"
                      value={passphrase}
                      onChange={(e) => setPassphrase(e.target.value)}
                      placeholder="至少 4 位口令（用于加密保护备份）"
                      className="cg-well w-full rounded-xl px-3.5 py-2.5 text-xs"
                    />
                  </div>

                  <div className="cg-card space-y-3 rounded-2xl p-4">
                    <div className="flex items-center justify-between gap-2">
                      <span className="cg-text font-bold">云端加密备份</span>
                      <span
                        className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                          cloudBackupTargets.length > 0
                            ? "bg-emerald-50 text-emerald-700 ring-1 ring-emerald-500/20"
                            : "cg-ink-tint cg-text-muted"
                        }`}
                      >
                        {cloudBackupTargets.length > 0
                          ? `可选 ${cloudBackupTargets.length} 个网盘`
                          : "请先挂载任意网盘"}
                      </span>
                    </div>

                    {cloudBackupTargets.length > 0 && (
                      <div className="flex flex-wrap gap-1.5">
                        {cloudBackupTargets.map((item) => {
                          const active = selectedBackupMount === item.mountPath;
                          return (
                            <button
                              key={item.mountPath}
                              type="button"
                              onClick={() => setSelectedBackupMount(item.mountPath)}
                              className={`cg-tap rounded-xl px-3 py-1.5 text-[11px] font-semibold ${
                                active ? "cg-btn-primary" : "cg-btn-secondary"
                              }`}
                            >
                              {item.label}
                            </button>
                          );
                        })}
                      </div>
                    )}

                    <div className="grid grid-cols-2 gap-2.5">
                      <button
                        type="button"
                        disabled={
                          busyBackup ||
                          cloudBackupTargets.length === 0 ||
                          passphrase.trim().length < 4
                        }
                        onClick={handleBackupToCloud}
                        className="cg-btn-primary flex items-center justify-center gap-1.5 rounded-xl py-2.5 font-semibold disabled:opacity-40"
                      >
                        <CloudUpload className="h-3.5 w-3.5" />
                        <span>备份到云端</span>
                      </button>

                      <button
                        type="button"
                        disabled={
                          busyBackup ||
                          cloudBackupTargets.length === 0 ||
                          !passphrase.trim()
                        }
                        onClick={handleRestoreFromCloud}
                        className="cg-btn-secondary flex items-center justify-center gap-1.5 rounded-xl py-2.5 font-semibold disabled:opacity-40"
                      >
                        <Download className="h-3.5 w-3.5" />
                        <span>从云端恢复</span>
                      </button>
                    </div>
                  </div>

                  <div className="cg-card space-y-3 rounded-2xl p-4">
                    <div className="cg-text font-bold">本地加密备份</div>
                    <textarea
                      rows={2}
                      value={vaultBlobInput}
                      onChange={(e) => setVaultBlobInput(e.target.value)}
                      placeholder="留空读取默认备份文件，或粘贴备份密文"
                      className="cg-well w-full rounded-xl p-2.5 font-mono text-[11px]"
                    />
                    {lastSavedPath && (
                      <div className="cg-text-muted text-[10.5px] break-all">
                        已保存至：{lastSavedPath}
                      </div>
                    )}
                    <div className="grid grid-cols-2 gap-2.5">
                      <button
                        type="button"
                        disabled={busyBackup || passphrase.trim().length < 4}
                        onClick={handleExportLocalVault}
                        className="cg-btn-secondary flex items-center justify-center gap-1.5 rounded-xl py-2.5 font-semibold disabled:opacity-40"
                      >
                        <Upload className="cg-text h-3.5 w-3.5" />
                        <span>导出备份</span>
                      </button>

                      <button
                        type="button"
                        disabled={busyBackup || !passphrase.trim()}
                        onClick={handleImportLocalVault}
                        className="cg-btn-primary flex items-center justify-center gap-1.5 rounded-xl py-2.5 font-semibold disabled:opacity-40"
                      >
                        <Download className="h-3.5 w-3.5" />
                        <span>导入恢复</span>
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </motion.div>
        </div>
      )}
    </AnimatePresence>
  );
});
