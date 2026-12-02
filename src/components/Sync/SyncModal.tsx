import { memo, useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import { QRCodeSVG } from "qrcode.react";
import {
  Camera,
  CheckCircle2,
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
  type SyncImportReport,
  type VaultExportResult,
} from "../../types/cloud";
import { copyTextSafe } from "../../utils/external";
import {
  DirectoryReadLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";

interface SyncModalProps {
  open: boolean;
  hasDrives: boolean;
  hasGdrive: boolean;
  onClose: () => void;
  onImported: (report: SyncImportReport) => Promise<void>;
  onToast: (msg: string) => void;
}

type SyncTab = "generate" | "scan" | "backup";

declare global {
  interface Window {
    BarcodeDetector?: new (options?: { formats: string[] }) => {
      detect: (source: ImageBitmapSource) => Promise<{ rawValue: string }[]>;
    };
  }
}

const SYNC_TAB_ITEMS = [
  { key: "generate" as const, label: "生成同步码", icon: QrCode },
  { key: "scan" as const, label: "扫码导入", icon: Smartphone },
  { key: "backup" as const, label: "云端备份", icon: CloudUpload },
];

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
  hasDrives,
  hasGdrive,
  onClose,
  onImported,
  onToast,
}: SyncModalProps) {
  const [tab, setTab] = useState<SyncTab>("generate");

  // 页签 1：局域网二维码生成
  const [session, setSession] = useState<LanSyncSessionInfo | null>(null);
  const [startingQr, setStartingQr] = useState(false);
  const [qrError, setQrError] = useState<string | null>(null);

  // 页签 2：扫码 / 同步码导入
  const [syncCodeInput, setSyncCodeInput] = useState("");
  const [importingCode, setImportingCode] = useState(false);
  const [cameraActive, setCameraActive] = useState(false);
  const [cameraError, setCameraError] = useState<string | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const scanLoopRef = useRef<number | null>(null);

  // 页签 3：Google Drive 云端加密备份 & 本地保险箱
  const [passphrase, setPassphrase] = useState("");
  const [vaultBlobInput, setVaultBlobInput] = useState("");
  const [busyBackup, setBusyBackup] = useState(false);
  const [lastSavedPath, setLastSavedPath] = useState<string | null>(null);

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

  const startLanQr = useCallback(async () => {
    setStartingQr(true);
    setQrError(null);
    try {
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
    if (!hasDrives) {
      setTab("scan");
    } else {
      setTab("generate");
      startLanQr();
    }
  }, [open, hasDrives, startLanQr, stopCamera]);

  useEffect(() => {
    if (!open || tab !== "generate" || !session) return;
    const timer = setInterval(async () => {
      try {
        const latest = await invoke<LanSyncSessionInfo | null>("sync_get_lan_status");
        setSession(latest);
      } catch {
        // 忽略瞬时错误
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [open, tab, session]);

  const handleImportByCode = useCallback(
    async (codeToUse?: string) => {
      const raw = (codeToUse ?? syncCodeInput).trim();
      if (!raw) {
        onToast("请先扫描二维码或粘贴同步码");
        return;
      }
      setImportingCode(true);
      try {
        const report = await invoke<SyncImportReport>("sync_import_code", {
          syncCode: raw,
        });
        stopCamera();
        setSyncCodeInput("");
        await onImported(report);
        onToast(summarizeSyncReport(report));
        onClose();
      } catch (err) {
        onToast(String(err));
      } finally {
        setImportingCode(false);
      }
    },
    [syncCodeInput, onImported, onToast, onClose, stopCamera]
  );

  const handleStartCameraScan = async () => {
    setCameraError(null);
    if (!navigator.mediaDevices?.getUserMedia) {
      setCameraError("当前环境不支持直接开启摄像头，请点击下方拍照识别或直接粘贴同步码");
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
          "当前系统 WebView 未内置实时 BarcodeDetector，可复制电脑端下方的离线同步串直接粘贴导入"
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
      onToast("当前系统不支持离线图片条码解析，请直接粘贴同步串导入");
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

  const handleBackupToGdrive = async () => {
    setBusyBackup(true);
    try {
      const cloudFile = await invoke<string>("sync_backup_to_gdrive", {
        passphrase,
      });
      onToast(`已加密备份至 Google Drive: ${cloudFile}`);
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusyBackup(false);
    }
  };

  const handleRestoreFromGdrive = async () => {
    setBusyBackup(true);
    try {
      const report = await invoke<SyncImportReport>("sync_restore_from_gdrive", {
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

  const tabIdx = Math.max(
    0,
    SYNC_TAB_ITEMS.findIndex((it) => it.key === tab)
  );

  return (
    <AnimatePresence>
      {open && (
        <div
          key="sync-modal"
          className="fixed inset-0 z-50 flex items-end justify-center p-0 sm:items-center sm:p-4"
        >
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.18 }}
            onClick={onClose}
            className="cg-overlay fixed inset-0"
          />

          <motion.div
            initial={{ opacity: 0, y: 24 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 16 }}
            transition={SPRING_SHEET_ELASTIC}
            className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex max-h-[88vh] w-full max-w-xl flex-col overflow-hidden rounded-t-[28px] sm:rounded-[26px]"
          >
          <div
            aria-hidden="true"
            className="liquid-refract-rim absolute inset-x-8 top-0 z-20 h-[1px]"
          />

          {/* 顶部标题 */}
          <div className="cg-divider shrink-0 border-b bg-[#FAFBFD] px-5 pt-3.5 pb-4 sm:px-6 sm:pt-4">
            <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-900/14 sm:hidden" />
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
                    在电脑与手机间同步网盘与设置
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
            <div className="liquid-pill-track relative mt-3.5 grid grid-cols-3 rounded-xl p-0.5 text-xs">
              <div
                style={{
                  width: "calc((100% - 4px) / 3)",
                  transform: `translate3d(${tabIdx * 100}%, 0, 0)`,
                  transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
                }}
                className="pointer-events-none absolute top-0.5 bottom-0.5 left-0.5 rounded-[9px] bg-white shadow-2xs ring-1 ring-slate-900/[0.06]"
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
                        startLanQr();
                      }
                    }}
                    className={`cg-tap relative z-10 flex items-center justify-center gap-1.5 rounded-[9px] py-2 whitespace-nowrap ${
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
            {/* ==================== 页签 1：生成局域网同步通行证 ==================== */}
            {tab === "generate" && (
              <div className="space-y-4">
                {startingQr ? (
                  <div className="cg-text-muted flex h-56 flex-col items-center justify-center gap-2.5 text-xs">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={28}
                      className="cg-text"
                    />
                    <span>正在生成同步二维码...</span>
                  </div>
                ) : qrError ? (
                  <div className="cg-card space-y-3 rounded-2xl p-5 text-center">
                    <div className="cg-text text-xs font-medium">{qrError}</div>
                    <button
                      type="button"
                      onClick={startLanQr}
                      className="cg-btn-secondary rounded-xl px-4 py-1.5 text-xs font-semibold"
                    >
                      重试
                    </button>
                  </div>
                ) : session ? (
                  <div className="grid grid-cols-1 items-center gap-4 sm:grid-cols-12">
                    {/* 左侧加密二维码 */}
                    <div className="flex flex-col items-center sm:col-span-5">
                      <div className="cg-card-white rounded-[24px] p-4 shadow-sm">
                        <QRCodeSVG
                          value={session.qr_text}
                          size={172}
                          level="M"
                          includeMargin={false}
                        />
                      </div>
                      <div className="cg-num cg-ink-tint cg-text mt-2.5 rounded-full px-2.5 py-0.5 font-mono text-[11px] font-semibold">
                        有效期 {session.expires_in_secs}s
                      </div>
                    </div>

                    <div className="space-y-3 text-xs sm:col-span-7">
                      <div className="cg-card space-y-2.5 rounded-2xl p-4">
                        <div className="flex items-center justify-between">
                          <span className="cg-text font-bold">
                            已打包 {session.drives_count} 个网盘
                          </span>
                          <button
                            type="button"
                            onClick={startLanQr}
                            title="刷新二维码"
                            className="cg-tap cg-text-muted hover:cg-text flex items-center gap-1 text-[11px] font-medium"
                          >
                            <RefreshCw className="h-3 w-3" />
                            <span>刷新</span>
                          </button>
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

                        <div className="cg-text-muted pt-0.5 font-mono text-[11px] break-all">
                          局域网地址：{session.lan_ip}:{session.port}
                        </div>

                        {session.pulled_count > 0 && (
                          <div className="flex items-center gap-1.5 rounded-xl bg-emerald-50 px-3 py-1.5 text-[11px] font-semibold text-emerald-700 ring-1 ring-emerald-500/20">
                            <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                            <span>已同步 {session.pulled_count} 次</span>
                          </div>
                        )}
                      </div>

                      <div className="cg-text-muted flex items-start gap-2 px-0.5 text-[11px] leading-relaxed">
                        <ShieldCheck className="mt-0.5 h-4 w-4 shrink-0 text-emerald-600" />
                        <span>
                          传输全程加密，密钥仅包含在当前二维码中。
                        </span>
                      </div>

                      <button
                        type="button"
                        onClick={async () => {
                          await copyTextSafe(session.offline_code);
                          onToast("已复制离线同步码");
                        }}
                        className="cg-btn-secondary flex w-full items-center justify-center gap-1.5 rounded-2xl py-2.5 text-xs font-semibold"
                      >
                        <Copy className="cg-text h-3.5 w-3.5" />
                        <span>不在同一 Wi-Fi？复制离线同步码</span>
                      </button>
                    </div>
                  </div>
                ) : null}
              </div>
            )}

            {/* ==================== 页签 2：扫码 / 同步码导入 ==================== */}
            {tab === "scan" && (
              <div className="space-y-4 text-xs">
                <div className="flex flex-wrap gap-2.5">
                  {!cameraActive ? (
                    <button
                      type="button"
                      onClick={handleStartCameraScan}
                      className="cg-btn-primary flex flex-1 items-center justify-center gap-2 rounded-2xl py-2.5 font-semibold"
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

                <div className="space-y-2 pt-1">
                  <label className="cg-text-muted block text-[11px] font-medium">
                    或粘贴同步码
                  </label>
                  <textarea
                    rows={3}
                    value={syncCodeInput}
                    onChange={(e) => setSyncCodeInput(e.target.value)}
                    placeholder="粘贴同步码导入网盘与设置"
                    className="cg-well w-full rounded-2xl p-3 font-mono text-[11px]"
                  />
                  <button
                    type="button"
                    disabled={importingCode || !syncCodeInput.trim()}
                    onClick={() => handleImportByCode()}
                    className="cg-btn-primary flex w-full items-center justify-center gap-2 rounded-2xl py-3 font-semibold disabled:opacity-40"
                  >
                    {importingCode ? (
                      <StreamFlowLoader variant="dotStream" size={22} color="#FFFFFF" />
                    ) : (
                      <Download className="h-4 w-4" />
                    )}
                    <span>导入配置</span>
                  </button>
                </div>
              </div>
            )}

            {/* ==================== 页签 3：备份与恢复 ==================== */}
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
                  <div className="flex items-center justify-between">
                    <span className="cg-text font-bold">Google Drive 云备份</span>
                    <span
                      className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                        hasGdrive
                          ? "bg-emerald-50 text-emerald-700 ring-1 ring-emerald-500/20"
                          : "cg-ink-tint cg-text-muted"
                      }`}
                    >
                      {hasGdrive ? "已就绪" : "请先连接 Google Drive"}
                    </span>
                  </div>

                  <div className="grid grid-cols-2 gap-2.5">
                    <button
                      type="button"
                      disabled={
                        busyBackup || !hasGdrive || passphrase.trim().length < 4
                      }
                      onClick={handleBackupToGdrive}
                      className="cg-btn-primary flex items-center justify-center gap-1.5 rounded-xl py-2.5 font-semibold disabled:opacity-40"
                    >
                      <CloudUpload className="h-3.5 w-3.5" />
                      <span>备份到云端</span>
                    </button>

                    <button
                      type="button"
                      disabled={busyBackup || !hasGdrive || !passphrase.trim()}
                      onClick={handleRestoreFromGdrive}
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
                    className="cg-well w-full rounded-xl bg-white p-2.5 font-mono text-[11px]"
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
