import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Check,
  ClipboardPaste,
  ExternalLink,
  KeyRound,
  Trash2,
  Upload,
} from "lucide-react";
import type { BaiduAuthStatus } from "../../types/cloud";
import type { VideoAuthStatus } from "../../types/ingest";
import { readTextSafe } from "../../utils/external";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";
import { CgCollapse } from "../ui/Primitives";

export type AuthSiteKey =
  | "youtube"
  | "douyin"
  | "xiaohongshu"
  | "bilibili"
  | "x"
  | "telegram"
  | "tiktok"
  | "pornhub";

export const AUTH_SITE_OPTIONS: { key: AuthSiteKey; label: string }[] = [
  { key: "youtube", label: "YouTube" },
  { key: "douyin", label: "抖音" },
  { key: "xiaohongshu", label: "小红书" },
  { key: "bilibili", label: "B站" },
  { key: "x", label: "X" },
  { key: "telegram", label: "Telegram" },
  { key: "tiktok", label: "TikTok" },
  { key: "pornhub", label: "Pornhub" },
];

export function inferSiteKeyFromInput(text: string): AuthSiteKey | null {
  const lower = text.toLowerCase();
  if (lower.includes("douyin.com") || lower.includes("iesdouyin.com") || text.includes("抖音")) {
    return "douyin";
  }
  if (
    lower.includes("xiaohongshu.com") ||
    lower.includes("xhslink.com") ||
    lower.includes("xhslink.cn") ||
    text.includes("小红书")
  ) {
    return "xiaohongshu";
  }
  if (
    lower.includes("t.me/") ||
    lower.includes("telegram.org") ||
    lower.includes("telegram.me") ||
    lower.includes("telegram")
  ) {
    return "telegram";
  }
  if (
    lower.includes("twitter.com") ||
    lower.includes("://x.com/") ||
    lower.includes(".x.com/") ||
    lower.includes("://t.co/")
  ) {
    return "x";
  }
  if (lower.includes("tiktok.com")) return "tiktok";
  if (lower.includes("bilibili.com") || lower.includes("b23.tv")) return "bilibili";
  if (lower.includes("pornhub.com")) return "pornhub";
  if (lower.includes("youtube.com") || lower.includes("youtu.be")) return "youtube";
  return null;
}

export type ActiveAuthPanel = "none" | "video" | "baidu";

interface IngestAuthControlsProps {
  /** 是否挂载并监听登录回传事件 */
  active?: boolean;
  /** 紧凑模式（用于链接解析弹窗倒三角折叠区内） */
  compact?: boolean;
  /** 默认或受控展开的面板 */
  activePanel?: ActiveAuthPanel;
  onActivePanelChange?: (panel: ActiveAuthPanel) => void;
  /** 站点提示（例如根据输入链接自动推断） */
  siteHint?: AuthSiteKey;
  onSiteHintChange?: (site: AuthSiteKey) => void;
  /** 外部共享状态（若不传则组件内部自行加载维护） */
  videoAuth?: VideoAuthStatus | null;
  baiduAuth?: BaiduAuthStatus | null;
  onVideoAuthChange?: (status: VideoAuthStatus) => void;
  onBaiduAuthChange?: (status: BaiduAuthStatus) => void;
  /** 授权完成回调（如触发重新解析） */
  onAuthCompleted?: (kind: "video" | "baidu") => void;
  onToast: (msg: string) => void;
}

export function IngestAuthControls({
  active = true,
  compact = false,
  activePanel: controlledPanel,
  onActivePanelChange,
  siteHint: controlledSite,
  onSiteHintChange,
  videoAuth: externalVideoAuth,
  baiduAuth: externalBaiduAuth,
  onVideoAuthChange,
  onBaiduAuthChange,
  onAuthCompleted,
  onToast,
}: IngestAuthControlsProps) {
  const [internalPanel, setInternalPanel] = useState<ActiveAuthPanel>("none");
  const [internalSite, setInternalSite] = useState<AuthSiteKey>("youtube");
  const [internalVideoAuth, setInternalVideoAuth] = useState<VideoAuthStatus | null>(null);
  const [internalBaiduAuth, setInternalBaiduAuth] = useState<BaiduAuthStatus | null>(null);

  const [openingLoginWin, setOpeningLoginWin] = useState(false);
  const [loginWindowActive, setLoginWindowActive] = useState(false);
  const [savingAuth, setSavingAuth] = useState(false);
  const [manualCookieOpen, setManualCookieOpen] = useState(false);
  const [cookieDraft, setCookieDraft] = useState("");

  const [baiduBusy, setBaiduBusy] = useState(false);
  const [baiduLoginWinOpen, setBaiduLoginWinOpen] = useState(false);
  const [baiduCookieDraft, setBaiduCookieDraft] = useState("");

  const cookieFileInputRef = useRef<HTMLInputElement | null>(null);

  const panel = controlledPanel ?? internalPanel;
  const setPanel = (next: ActiveAuthPanel) => {
    if (onActivePanelChange) {
      onActivePanelChange(next);
    } else {
      setInternalPanel(next);
    }
  };

  const siteHint = controlledSite ?? internalSite;
  const setSiteHint = (next: AuthSiteKey) => {
    if (onSiteHintChange) {
      onSiteHintChange(next);
    } else {
      setInternalSite(next);
    }
  };

  const videoAuth = externalVideoAuth !== undefined ? externalVideoAuth : internalVideoAuth;
  const baiduAuth = externalBaiduAuth !== undefined ? externalBaiduAuth : internalBaiduAuth;

  const updateVideoAuth = (st: VideoAuthStatus) => {
    if (onVideoAuthChange) {
      onVideoAuthChange(st);
    } else {
      setInternalVideoAuth(st);
    }
  };

  const updateBaiduAuth = (st: BaiduAuthStatus) => {
    if (onBaiduAuthChange) {
      onBaiduAuthChange(st);
    } else {
      setInternalBaiduAuth(st);
    }
  };

  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;
  const onAuthCompletedRef = useRef(onAuthCompleted);
  onAuthCompletedRef.current = onAuthCompleted;
  const onVideoAuthChangeRef = useRef(onVideoAuthChange);
  onVideoAuthChangeRef.current = onVideoAuthChange;
  const onBaiduAuthChangeRef = useRef(onBaiduAuthChange);
  onBaiduAuthChangeRef.current = onBaiduAuthChange;
  const onActivePanelChangeRef = useRef(onActivePanelChange);
  onActivePanelChangeRef.current = onActivePanelChange;
  const siteHintRef = useRef(siteHint);
  siteHintRef.current = siteHint;

  // 若未由外部传入状态，挂载后主动拉取
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    if (externalVideoAuth === undefined) {
      invoke<VideoAuthStatus>("video_get_auth_status")
        .then((res) => {
          if (!cancelled) setInternalVideoAuth(res);
        })
        .catch(() => {});
    }
    if (externalBaiduAuth === undefined) {
      invoke<BaiduAuthStatus>("baidu_get_auth_status")
        .then((res) => {
          if (!cancelled) setInternalBaiduAuth(res);
        })
        .catch(() => {});
    }
    return () => {
      cancelled = true;
    };
  }, [active, externalVideoAuth, externalBaiduAuth]);

  // 监听内置登录窗口 / Android 登录回调
  useEffect(() => {
    if (!active) return;
    let unlistenVideo: (() => void) | undefined;
    let unlistenBaidu: (() => void) | undefined;

    listen<VideoAuthStatus>("video-auth-synced", (evt) => {
      const updated = evt.payload;
      if (onVideoAuthChangeRef.current) {
        onVideoAuthChangeRef.current(updated);
      } else {
        setInternalVideoAuth(updated);
      }
      setLoginWindowActive(false);
      if (updated.configured) {
        onToastRef.current(
          `账号已登录（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
        );
        if (onActivePanelChangeRef.current) {
          onActivePanelChangeRef.current("none");
        } else {
          setInternalPanel("none");
        }
        onAuthCompletedRef.current?.("video");
      }
    })
      .then((fn) => {
        unlistenVideo = fn;
      })
      .catch(() => {});

    listen<BaiduAuthStatus>("baidu-auth-synced", (evt) => {
      const st = evt.payload;
      if (onBaiduAuthChangeRef.current) {
        onBaiduAuthChangeRef.current(st);
      } else {
        setInternalBaiduAuth(st);
      }
      setBaiduLoginWinOpen(false);
      if (st.configured) {
        if (onActivePanelChangeRef.current) {
          onActivePanelChangeRef.current("none");
        } else {
          setInternalPanel("none");
        }
        onToastRef.current(`百度网盘已授权${st.nickname ? ` (${st.nickname})` : ""}`);
        onAuthCompletedRef.current?.("baidu");
      }
    })
      .then((fn) => {
        unlistenBaidu = fn;
      })
      .catch(() => {});

    window.__onAndroidVideoCookiesCaptured = (cookiesJson: string, siteKey: string) => {
      setLoginWindowActive(false);
      if (!cookiesJson || !cookiesJson.trim()) return;
      void (async () => {
        setSavingAuth(true);
        try {
          const updated = await invoke<VideoAuthStatus>("video_save_auth_cookies", {
            rawContent: cookiesJson,
            siteHint: siteKey || siteHintRef.current,
            mergeExisting: true,
          });
          if (onVideoAuthChangeRef.current) {
            onVideoAuthChangeRef.current(updated);
          } else {
            setInternalVideoAuth(updated);
          }
          if (onActivePanelChangeRef.current) {
            onActivePanelChangeRef.current("none");
          } else {
            setInternalPanel("none");
          }
          onToastRef.current(
            `账号已同步（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
          );
          onAuthCompletedRef.current?.("video");
        } catch (err) {
          onToastRef.current(`保存登录凭证失败：${String(err)}`);
        } finally {
          setSavingAuth(false);
        }
      })();
    };

    return () => {
      if (unlistenVideo) unlistenVideo();
      if (unlistenBaidu) unlistenBaidu();
      delete window.__onAndroidVideoCookiesCaptured;
    };
  }, [active]);

  const handleOpenBuiltinLoginWindow = async (siteOverride?: AuthSiteKey) => {
    const site = siteOverride ?? siteHint;
    if (typeof window !== "undefined" && window.CloudGlassAndroid?.openVideoAuthLogin) {
      const loginUrlMap: Record<AuthSiteKey, string> = {
        youtube:
          "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fm.youtube.com%2F",
        douyin: "https://www.douyin.com/",
        xiaohongshu: "https://www.xiaohongshu.com/explore",
        bilibili: "https://passport.bilibili.com/h5-app/passport/login",
        x: "https://x.com/i/flow/login",
        telegram: "https://web.telegram.org/a/",
        tiktok: "https://www.tiktok.com/login",
        pornhub: "https://cn.pornhub.com/login",
      };
      const titleLabel = AUTH_SITE_OPTIONS.find((o) => o.key === site)?.label ?? site;
      const launched = window.CloudGlassAndroid.openVideoAuthLogin(
        loginUrlMap[site] || "https://m.youtube.com/",
        site,
        titleLabel
      );
      if (launched) {
        setLoginWindowActive(true);
        onToast("已打开登录页，完成后点击右上角同步即可");
        return;
      }
    }

    setOpeningLoginWin(true);
    try {
      await invoke<string>("video_open_login_window", { site });
      setLoginWindowActive(true);
      onToast("已打开登录窗口，登录完成后关闭窗口即可自动同步");
    } catch (err) {
      onToast(String(err));
    } finally {
      setOpeningLoginWin(false);
    }
  };

  const handleSyncBuiltinLoginNow = async () => {
    setSavingAuth(true);
    try {
      const updated = await invoke<VideoAuthStatus>("video_sync_login_window_cookies", {
        closeWindow: true,
      });
      updateVideoAuth(updated);
      setLoginWindowActive(false);
      setPanel("none");
      onToast(
        `已同步登录状态（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
      );
      onAuthCompleted?.("video");
    } catch (err) {
      onToast(String(err));
    } finally {
      setSavingAuth(false);
    }
  };

  const handleSaveAuthRaw = async (content: string) => {
    const trimmed = content.trim();
    if (!trimmed) {
      onToast("请先粘贴 Cookie 内容");
      return;
    }
    setSavingAuth(true);
    try {
      const updated = await invoke<VideoAuthStatus>("video_save_auth_cookies", {
        rawContent: trimmed,
        siteHint,
        mergeExisting: true,
      });
      updateVideoAuth(updated);
      setCookieDraft("");
      setPanel("none");
      onToast(
        `已保存账号凭证（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条`}）`
      );
      onAuthCompleted?.("video");
    } catch (err) {
      onToast(String(err));
    } finally {
      setSavingAuth(false);
    }
  };

  const handlePasteClipboardCookies = async () => {
    const res = await readTextSafe();
    if (!res.ok) {
      onToast("无法读取剪贴板，请点「手动粘贴」后按 Ctrl+V");
      return;
    }
    if (!res.text.trim()) {
      onToast("剪贴板为空");
      return;
    }
    await handleSaveAuthRaw(res.text);
  };

  const handleCookieFilePicked = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    try {
      const text = await file.text();
      await handleSaveAuthRaw(text);
    } catch (err) {
      onToast(`读取文件失败：${String(err)}`);
    }
  };

  const handleClearVideoAuth = async () => {
    try {
      const cleared = await invoke<VideoAuthStatus>("video_clear_auth_cookies");
      updateVideoAuth(cleared);
      onToast("已清除视频账号登录凭证");
    } catch (err) {
      onToast(String(err));
    }
  };

  const handleOpenBaiduLogin = async () => {
    if (typeof window !== "undefined" && window.CloudGlassAndroid?.openVideoAuthLogin) {
      const ok = window.CloudGlassAndroid.openVideoAuthLogin(
        "https://pan.baidu.com/",
        "baidu",
        "百度网盘"
      );
      if (ok) {
        setBaiduLoginWinOpen(true);
        onToast("已打开百度网盘登录页，完成后点击右上角同步即可");
        return;
      }
    }
    setBaiduBusy(true);
    try {
      await invoke<string>("baidu_open_login_window");
      setBaiduLoginWinOpen(true);
      onToast("已打开百度网盘登录窗口，登录完成后关闭窗口即自动授权");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleSyncBaiduLoginNow = async () => {
    setBaiduBusy(true);
    try {
      const st = await invoke<BaiduAuthStatus>("baidu_sync_login_window", {
        closeWindow: true,
      });
      updateBaiduAuth(st);
      setBaiduLoginWinOpen(false);
      setPanel("none");
      onToast(`已同步百度网盘授权${st.nickname ? ` (${st.nickname})` : ""}`);
      onAuthCompleted?.("baidu");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleSaveBaiduCookieManual = async (cookieText: string) => {
    const trimmed = cookieText.trim();
    if (!trimmed) {
      onToast("请粘贴包含 BDUSS 的百度 Cookie");
      return;
    }
    setBaiduBusy(true);
    try {
      const st = await invoke<BaiduAuthStatus>("baidu_save_auth_cookie", {
        rawCookie: trimmed,
      });
      updateBaiduAuth(st);
      setBaiduCookieDraft("");
      setPanel("none");
      onToast(`百度网盘授权成功${st.nickname ? ` (${st.nickname})` : ""}`);
      onAuthCompleted?.("baidu");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleClearBaiduAuth = async () => {
    setBaiduBusy(true);
    try {
      const cleared = await invoke<BaiduAuthStatus>("baidu_clear_auth");
      updateBaiduAuth(cleared);
      onToast("已清除百度网盘授权");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const rowPad = compact ? "px-3 py-2.5" : "p-4";
  const videoStatusText = videoAuth?.configured
    ? videoAuth.authorized_sites.length > 0
      ? `已登录：${videoAuth.authorized_sites.join(" · ")}`
      : `已保存 ${videoAuth.cookie_count} 条凭证`
    : "未登录";
  const baiduStatusText = baiduAuth?.configured
    ? `已授权${baiduAuth.nickname ? ` (${baiduAuth.nickname})` : ""}`
    : "未授权";

  return (
    <div
      data-testid="ingest-auth-controls"
      className={
        compact
          ? "cg-well divide-y divide-[var(--cg-border)] rounded-xl"
          : "cg-card divide-y divide-[var(--cg-border)] rounded-[22px]"
      }
    >
      {/* 行 1：视频网站账号 */}
      <div className={`${rowPad} space-y-2.5`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <div className="cg-text flex items-center gap-1.5 text-xs font-semibold">
              <KeyRound className="h-3.5 w-3.5 shrink-0" />
              <span>视频站点账号</span>
            </div>
            <div className="cg-text-muted mt-0.5 text-[11px]">{videoStatusText}</div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {videoAuth?.configured && (
              <button
                type="button"
                onClick={handleClearVideoAuth}
                className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px]"
                title="清除视频账号凭证"
              >
                <Trash2 className="h-3 w-3" />
                <span>清除</span>
              </button>
            )}
            <button
              type="button"
              data-testid="toggle-video-auth-panel"
              onClick={() => setPanel(panel === "video" ? "none" : "video")}
              className="cg-btn-secondary rounded-lg px-2.5 py-1 text-[11px] font-medium"
            >
              {panel === "video" ? "收起" : videoAuth?.configured ? "管理" : "登录"}
            </button>
          </div>
        </div>

        <CgCollapse open={panel === "video"}>
          <div className="cg-card space-y-2.5 rounded-xl p-3">
            <input
              ref={cookieFileInputRef}
              type="file"
              accept=".txt,.json,text/plain,application/json"
              className="hidden"
              onChange={handleCookieFilePicked}
            />

            <div className="flex flex-wrap items-center gap-1.5">
              {AUTH_SITE_OPTIONS.map((item) => {
                const isSelected = siteHint === item.key;
                return (
                  <button
                    key={item.key}
                    type="button"
                    onClick={() => setSiteHint(item.key)}
                    className={`cg-tap rounded-full border px-2.5 py-1 text-[11px] ${
                      isSelected
                        ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                        : "cg-divider cg-text-muted cg-surface-subtle"
                    }`}
                  >
                    {item.label}
                  </button>
                );
              })}
            </div>

            <div className="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                disabled={openingLoginWin || savingAuth}
                onClick={() => void handleOpenBuiltinLoginWindow()}
                className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-[11px] font-semibold disabled:opacity-50"
              >
                {openingLoginWin ? (
                  <DirectoryReadLoader variant="ring" size={13} color="#FFFFFF" />
                ) : (
                  <ExternalLink className="h-3.5 w-3.5" />
                )}
                <span>打开登录窗口</span>
              </button>

              {loginWindowActive && (
                <button
                  type="button"
                  disabled={savingAuth}
                  onClick={() => void handleSyncBuiltinLoginNow()}
                  className="liquid-glass cg-tap cg-text inline-flex items-center gap-1 rounded-xl border border-[var(--cg-ink)] px-3 py-1.5 text-[11px] font-semibold"
                >
                  {savingAuth ? (
                    <DirectoryReadLoader variant="ring" size={13} />
                  ) : (
                    <Check className="h-3.5 w-3.5" />
                  )}
                  <span>同步登录状态</span>
                </button>
              )}

              <button
                type="button"
                disabled={savingAuth}
                onClick={handlePasteClipboardCookies}
                className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
              >
                <ClipboardPaste className="h-3 w-3" />
                <span>粘贴 Cookie</span>
              </button>

              <button
                type="button"
                disabled={savingAuth}
                onClick={() => cookieFileInputRef.current?.click()}
                className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
              >
                <Upload className="h-3 w-3" />
                <span>导入文件</span>
              </button>

              <button
                type="button"
                onClick={() => setManualCookieOpen((v) => !v)}
                className="cg-btn-secondary rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
              >
                {manualCookieOpen ? "收起输入框" : "手动粘贴"}
              </button>
            </div>

            <CgCollapse open={manualCookieOpen}>
              <div className="space-y-2">
                <textarea
                  rows={3}
                  value={cookieDraft}
                  onChange={(e) => setCookieDraft(e.target.value)}
                  placeholder="粘贴 cookies.txt、JSON 或 Cookie 请求头..."
                  className="cg-well w-full resize-none rounded-xl px-3 py-2 font-mono text-[11px] leading-relaxed"
                />
                {cookieDraft.trim() && (
                  <div className="flex justify-end">
                    <button
                      type="button"
                      disabled={savingAuth}
                      onClick={() => void handleSaveAuthRaw(cookieDraft)}
                      className="cg-btn-primary rounded-xl px-3.5 py-1.5 text-[11px] font-semibold"
                    >
                      保存凭证
                    </button>
                  </div>
                )}
              </div>
            </CgCollapse>
          </div>
        </CgCollapse>
      </div>

      {/* 行 2：网盘分享解析授权（夸克/阿里/Google Drive 自动复用已挂载账号；仅百度分享需单独 Cookie 授权） */}
      <div className={`${rowPad} space-y-2.5`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <div className="cg-text flex items-center gap-1.5 text-xs font-semibold">
              <KeyRound className="h-3.5 w-3.5 shrink-0" />
              <span>百度网盘授权</span>
            </div>
            <div className="cg-text-muted mt-0.5 text-[11px]">{baiduStatusText}</div>
            <div className="cg-text-subtle mt-0.5 text-[10.5px]">
              夸克、阿里云盘、Google Drive 直接复用已挂载账号，无需重复授权；仅百度分享需单独授权
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {baiduAuth?.configured && (
              <button
                type="button"
                disabled={baiduBusy}
                onClick={() => void handleClearBaiduAuth()}
                className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px]"
                title="清除百度网盘授权"
              >
                <Trash2 className="h-3 w-3" />
                <span>清除</span>
              </button>
            )}
            <button
              type="button"
              data-testid="toggle-baidu-auth-panel"
              onClick={() => setPanel(panel === "baidu" ? "none" : "baidu")}
              className="cg-btn-secondary rounded-lg px-2.5 py-1 text-[11px] font-medium"
            >
              {panel === "baidu" ? "收起" : baiduAuth?.configured ? "管理" : "授权"}
            </button>
          </div>
        </div>

        <CgCollapse open={panel === "baidu"}>
          <div className="cg-card space-y-2.5 rounded-xl p-3">
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                disabled={baiduBusy}
                onClick={() => void handleOpenBaiduLogin()}
                className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-[11px] font-semibold disabled:opacity-50"
              >
                {baiduBusy ? (
                  <DirectoryReadLoader variant="ring" size={13} color="#FFFFFF" />
                ) : (
                  <ExternalLink className="h-3.5 w-3.5" />
                )}
                <span>登录百度网盘</span>
              </button>

              {baiduLoginWinOpen && (
                <button
                  type="button"
                  disabled={baiduBusy}
                  onClick={() => void handleSyncBaiduLoginNow()}
                  className="liquid-glass cg-tap cg-text inline-flex items-center gap-1 rounded-xl border border-[var(--cg-ink)] px-3 py-1.5 text-[11px] font-semibold"
                >
                  <Check className="h-3.5 w-3.5" />
                  <span>同步授权</span>
                </button>
              )}
            </div>

            <div className="flex gap-2">
              <input
                value={baiduCookieDraft}
                onChange={(e) => setBaiduCookieDraft(e.target.value)}
                placeholder="或手动粘贴包含 BDUSS 的 Cookie"
                className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-[11px]"
              />
              {baiduCookieDraft.trim() && (
                <button
                  type="button"
                  disabled={baiduBusy}
                  onClick={() => void handleSaveBaiduCookieManual(baiduCookieDraft)}
                  className="cg-btn-secondary shrink-0 rounded-xl px-3 py-1.5 text-[11px] font-semibold"
                >
                  保存
                </button>
              )}
            </div>
          </div>
        </CgCollapse>
      </div>
    </div>
  );
}
