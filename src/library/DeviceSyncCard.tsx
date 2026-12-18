import { isAndroidBridgeAvailable } from "../utils/androidBridge";
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { QRCodeSVG } from "qrcode.react";
import {
  CheckCircle2,
  ChevronDown,
  Copy,
  Link2,
  LogOut,
  Monitor,
  MonitorSmartphone,
  QrCode,
  RefreshCw,
  ShieldCheck,
  Smartphone,
} from "lucide-react";
import type {
  EmbeddedTailscaleStatusDto,
  SyncImportReport,
} from "../types/cloud";
import {
  copyTextSafe,
  openExternalBrowser,
  readTextSafe,
} from "../utils/external";
import { CgCollapse } from "../components/ui/Primitives";
import { deviceCode } from "./deviceSync";
import {
  discoverUnifiedSync,
  pair,
  pullAllUnifiedSync,
  refreshTogether,
  useLink,
  useUnifiedSync,
} from "./sync";

export function useEmbeddedNetwork(active = true) {
  const [network, setNetwork] = useState<EmbeddedTailscaleStatusDto>();
  useEffect(() => {
    if (!active) return;
    let live = true;
    const refresh = () => {
      void invoke<EmbeddedTailscaleStatusDto>("embedded_tailscale_status", {
        wakeIfSaved: true,
      })
        .then((value) => {
          if (live) setNetwork(value);
        })
        .catch(() => {
          if (live) setNetwork(undefined);
        });
    };
    refresh();
    const timer = window.setInterval(refresh, 15000);
    window.addEventListener("focus", refresh);
    return () => {
      live = false;
      clearInterval(timer);
      window.removeEventListener("focus", refresh);
    };
  }, [active]);
  return network?.running && network.logged_in ? network.self_ip : undefined;
}

export function summarizeUnifiedPullReport(report: SyncImportReport): string {
  const parts: string[] = [];
  if (report.imported_count > 0) {
    parts.push(`${report.imported_count} 个网盘`);
  }
  if (report.synced_cookie_count > 0) {
    parts.push(
      report.synced_cookie_sites.length > 0
        ? `登录记录 (${report.synced_cookie_sites.join("/")})`
        : `${report.synced_cookie_count} 条登录记录`,
    );
  }
  if (report.computer_connected) {
    parts.push("电脑文件");
  }
  if (report.preferences_synced) {
    parts.push("外观与设置");
  }
  parts.push("View / Read");
  return `同步完成：${parts.join(" · ")}`;
}

const secondary =
  "cg-btn-secondary inline-flex items-center justify-center gap-1.5 rounded-full px-3.5 py-2 text-xs font-medium";
const primary =
  "cg-btn-primary inline-flex items-center justify-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold";

export function DeviceSyncCard({
  onScan,
  onOpenLanSync,
  online,
  onRefresh,
  onUnifiedSynced,
  onToast,
}: {
  onScan: () => void;
  onOpenLanSync?: () => void;
  online?: string;
  onRefresh?: () => Promise<void>;
  onUnifiedSynced?: (report: SyncImportReport) => Promise<void>;
  onToast?: (msg: string) => void;
}) {
  const link = useLink();
  const unified = useUnifiedSync();
  const [busy, setBusy] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const [tsPolling, setTsPolling] = useState(false);
  const [showManual, setShowManual] = useState(false);
  const [showQr, setShowQr] = useState(false);
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [copied, setCopied] = useState(false);
  const openedAuthUrlRef = useRef("");
  const [request, setRequest] = useState<{ ip: string; allow: boolean } | null>(null);
  const [grant, setGrant] = useState<string | null>(null);
  useEffect(() => {
    if (!grant) return;
    const timer = window.setTimeout(() => setGrant(null), 60_000);
    return () => window.clearTimeout(timer);
  }, [grant]);
  const mobile = isAndroidBridgeAvailable();
  const defaultHost = mobile ? "purecloud-mobile" : "purecloud-desktop";

  const refreshUnified = useCallback(async () => {
    setDiscovering(true);
    try {
      return await discoverUnifiedSync();
    } finally {
      setDiscovering(false);
    }
  }, []);

  useEffect(() => {
    void refreshUnified();
  }, [refreshUnified]);

  useEffect(() => {
    if (!tsPolling) return;
    let cancelled = false;
    let ticks = 0;
    const poll = async () => {
      const dto = await discoverUnifiedSync();
      if (cancelled || !dto) return;
      if (dto.tailscale_logged_in && dto.tailscale_running) {
        setTsPolling(false);
        openedAuthUrlRef.current = "";
        const msg = dto.connected_peer
          ? `Tailscale 已上线，并已自动连接 ${dto.connected_peer.hostname}`
          : `Tailscale 已上线 (${dto.self_hostname} · ${dto.self_ip})`;
        setNotice(msg);
        onToast?.(msg);
        return;
      }
      if (dto.auth_url && dto.auth_url !== openedAuthUrlRef.current) {
        openedAuthUrlRef.current = dto.auth_url;
        const opened = await openExternalBrowser(dto.auth_url);
        if (!opened) {
          await copyTextSafe(dto.auth_url);
          setNotice("已复制 Tailscale 登录链接，请在浏览器中完成授权后返回");
        }
      }
    };
    const timer = window.setInterval(() => {
      ticks += 1;
      if (ticks > 60) {
        setTsPolling(false);
        return;
      }
      void poll();
    }, 2000);
    const onVisible = () => {
      if (document.visibilityState === "visible") void poll();
    };
    window.addEventListener("focus", onVisible);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", onVisible);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [tsPolling, onToast]);

  const tsLoggedIn = Boolean(
    unified?.tailscale_logged_in && unified?.tailscale_running,
  );
  const connectedPeer = unified?.connected_peer ?? null;
  const sameAccountPeers = unified?.same_account_peers ?? [];
  const host = link.mode === "host";
  const manualPaired = link.mode === "peer" || link.mode === "host";

  const runUnifiedPullAll = useCallback(
    async (peerIp?: string, silentToast = false) => {
      setError("");
      setNotice("");
      setBusy(true);
      try {
        const report = await pullAllUnifiedSync(
          peerIp ?? connectedPeer?.ip,
          true,
        );
        await onUnifiedSynced?.(report);
        const summary = summarizeUnifiedPullReport(report);
        setNotice(summary);
        if (!silentToast) {
          onToast?.(summary);
        }
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setBusy(false);
      }
    },
    [connectedPeer?.ip, onToast, onUnifiedSynced],
  );

  const approveSync = async () => {
    if (!request || busy) return;
    const { ip, allow } = request;
    setRequest(null);
    if (!allow) {
      await runUnifiedPullAll(ip);
      return;
    }
    setError("");
    setNotice("");
    setBusy(true);
    setGrant(null);
    try {
      await invoke("authorize_vault_once", { peerIp: ip });
      setGrant(ip);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const revoke = async () => {
    try {
      await invoke("authorize_vault_once", { peerIp: null });
      await discoverUnifiedSync();
      setGrant(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleTailscaleLogin = async () => {
    if (busy) return;
    setError("");
    setNotice("");
    setBusy(true);
    try {
      const st = await invoke<EmbeddedTailscaleStatusDto>(
        "embedded_tailscale_login_interactive",
        { hostname: defaultHost },
      );
      if (st.logged_in && st.running) {
        const dto = await refreshUnified();
        const msg = dto?.connected_peer
          ? `已登录并自动连接 ${dto.connected_peer.hostname}`
          : `Tailscale 已上线 (${st.self_ip})`;
        setNotice(msg);
        onToast?.(msg);
      } else if (st.auth_url) {
        openedAuthUrlRef.current = st.auth_url;
        setTsPolling(true);
        const opened = await openExternalBrowser(st.auth_url);
        const msg = opened
          ? "已打开浏览器，登录同一个 Tailscale 账号并点击 Connect 后返回后选择要同步的设备"
          : "已复制 Tailscale 登录链接，请在浏览器中打开并登录后返回";
        if (!opened) await copyTextSafe(st.auth_url);
        setNotice(msg);
        onToast?.(msg);
      } else {
        setTsPolling(true);
        setNotice("正在向 Tailscale 请求登录链接，请稍候…");
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleTailscaleLogout = async () => {
    if (busy) return;
    setError("");
    setNotice("");
    setBusy(true);
    try {
      await invoke<EmbeddedTailscaleStatusDto>("embedded_tailscale_logout");
      setRequest(null);
      setGrant(null);
      setTsPolling(false);
      await refreshUnified();
      const msg = "已退出 Tailscale 账号，可重新绑定其他账号";
      setNotice(msg);
      onToast?.(msg);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleSyncAll = async (peerIp?: string) => {
    if (busy) return;
    if (tsLoggedIn && (connectedPeer || peerIp)) {
      setRequest({ ip: peerIp ?? connectedPeer!.ip, allow: false });
      return;
    }
    setError("");
    setNotice("");
    setBusy(true);
    try {
      if (onRefresh) {
        await onRefresh();
      } else {
        await refreshTogether();
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const runManual = async (action: "host" | "off" | "connect" | "refresh") => {
    if (busy) return;
    setError("");
    setNotice("");
    setBusy(true);
    setCopied(false);
    try {
      if (action === "refresh") {
        if (onRefresh) await onRefresh();
        else await refreshTogether();
      } else {
        const input = deviceCode(action === "connect" ? code : "");
        if (action === "connect" && input.kind !== "library")
          throw new Error("请输入设备码。网盘配置码请使用「扫码与导入」");
        await pair(action, input.value);
        setShowQr(action === "host");
        setCode("");
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const title = connectedPeer
    ? `已自动连接 · ${connectedPeer.hostname}`
    : tsLoggedIn
      ? "Tailscale 已在线 · 等待另一台设备"
      : manualPaired
        ? host && !link.last
          ? "等待另一台设备配对"
          : link.error
            ? "已配对 · 连接中断"
            : "已通过设备码连接"
        : "统一设备同步";

  const subtitle = connectedPeer
    ? `本机 ${unified?.self_hostname || defaultHost} (${unified?.self_ip || online || ""})${
        link.last
          ? " · 上次同步 " + new Date(link.last).toLocaleTimeString()
          : ""
      }`
    : tsLoggedIn
      ? `本机 ${unified?.self_hostname || defaultHost} (${unified?.self_ip || online || ""})${
          unified?.tailnet_name ? " · " + unified.tailnet_name : ""
        }`
      : manualPaired
        ? `${link.last ? "上次完成 " + new Date(link.last).toLocaleTimeString() + " · " : ""}${
            link.network === "LAN" ? "局域网" : "Tailscale"
          }`
        : "手机和电脑登录同一 Tailscale 账号后，可选择设备并授权同步";

  return (
    <section className="cg-card-white space-y-3 rounded-3xl p-4 sm:p-5">
      <div className="flex items-center gap-3">
        <span className="cg-icon-lens relative grid h-10 w-10 shrink-0 place-items-center rounded-2xl">
          {connectedPeer ? (
            <ShieldCheck size={20} className="text-emerald-600 dark:text-emerald-400" />
          ) : (
            <MonitorSmartphone size={20} />
          )}
          {(connectedPeer || tsLoggedIn) && (
            <span
              className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-white dark:ring-slate-900 ${
                connectedPeer ? "bg-emerald-500" : "bg-sky-500"
              }`}
            />
          )}
        </span>
        <div className="min-w-0 flex-1">
          <h3 className="cg-text truncate text-sm font-semibold">{title}</h3>
          <p className="cg-text-muted mt-0.5 truncate text-[11px]">{subtitle}</p>
        </div>
        {connectedPeer ? (
          <button
            type="button"
            className={primary}
            disabled={busy}
            onClick={() => void handleSyncAll()}
          >
            <RefreshCw size={14} className={busy ? "animate-spin" : ""} />
            {busy ? "同步中" : "选择同步"}
          </button>
        ) : manualPaired && (!host || link.last) ? (
          <button
            type="button"
            className={primary}
            disabled={busy}
            onClick={() => void runManual("refresh")}
          >
            <RefreshCw size={14} />
            {busy ? "同步中" : "立即同步"}
          </button>
        ) : tsLoggedIn ? (
          <button
            type="button"
            className={secondary}
            disabled={discovering || busy}
            onClick={() => void refreshUnified()}
          >
            <RefreshCw size={13} className={discovering ? "animate-spin" : ""} />
            {discovering ? "检测中" : "刷新设备"}
          </button>
        ) : null}
      </div>

      {/* 能力覆盖范围一览：让用户明确知道一个同步涵盖全部 */}
      <div className="flex flex-wrap gap-1.5 text-[10.5px]">
        {[
          "网盘账号与登录记录",
          "View / Read 进度与批注",
          "电脑文件直连",
          "外观与偏好",
        ].map((tag) => (
          <span
            key={tag}
            className={`inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 ${
              connectedPeer
                ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                : "cg-well cg-text-muted"
            }`}
          >
            {connectedPeer && <CheckCircle2 size={10} />}
            {tag}
          </span>
        ))}
      </div>

      {/* 状态 A：未登录 Tailscale -> 最简二选一入口 */}
      {!tsLoggedIn && !manualPaired && (
        <div className="space-y-2.5">
          <p className="cg-text-muted text-xs leading-5">
            两端登录同一个 Tailscale 账号后，无论 Wi-Fi 还是 5G 都自动加密直连，无需扫码或手动填 IP。
          </p>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              className={primary}
              disabled={busy}
              onClick={() => void handleTailscaleLogin()}
            >
              <ShieldCheck size={14} />
              {tsPolling ? "等待浏览器登录完成…" : "登录 Tailscale（推荐）"}
            </button>
            <button
              type="button"
              className={secondary}
              disabled={busy}
              onClick={onOpenLanSync ?? onScan}
            >
              <QrCode size={14} />
              局域网 6 位码 / 扫码
            </button>
          </div>
        </div>
      )}

      {tsLoggedIn && (
        <p className="text-xs leading-5">
          两端确认后才会交换网盘账号和登录信息。先在接收端找到发起设备，点「允许一次」，再于 60 秒内从另一端发起同步。
        </p>
      )}
      {tsLoggedIn && unified?.library_authorized && (
        <div className="text-xs">
          本次运行已允许与 {connectedPeer?.hostname} 同步 View 和 Read。
          <button type="button" className="cg-btn-secondary ml-2" onClick={() => void revoke()}>停止同步</button>
        </div>
      )}
      {tsLoggedIn && grant && !unified?.library_authorized && (
        <div role="status" className="text-xs">
          已为 {grant} 授权一次，60 秒内有效，使用后即失效。
          <button type="button" className="cg-btn-secondary ml-2" onClick={() => void revoke()}>撤销</button>
        </div>
      )}
      {tsLoggedIn && request && (
        <div role="alert" className="space-y-2 rounded-xl border border-amber-500/40 p-3 text-sm">
          <p>确认与 {sameAccountPeers.find(p => p.ip === request.ip)?.hostname} ({request.ip}) 双向交换数据？</p>
          <p>将包含网盘授权、视频和百度登录 Cookie、偏好设置及电脑访问凭据。本次运行期间还会同步 View 和 Read，可随时停止。请只授权你信任的设备。</p>
          <div className="flex gap-2">
            <button type="button" className="cg-btn-secondary" onClick={() => setRequest(null)}>取消</button>
            <button type="button" className="cg-btn-primary" disabled={busy} onClick={() => void approveSync()}>
              {request.allow ? "允许一次，60 秒有效" : "确认双向同步"}
            </button>
          </div>
        </div>
      )}
      {/* 状态 B：已登录 Tailscale -> 展示同账号设备列表与快捷切换 */}
      {tsLoggedIn && (
        <div className="space-y-2">
          {sameAccountPeers.length > 0 ? (
            <div className="space-y-1.5">
              {sameAccountPeers.map((peer) => {
                const isCurrent = connectedPeer?.ip === peer.ip;
                return (
                  <div
                    key={peer.ip}
                    className="cg-well flex items-center justify-between gap-2 rounded-2xl px-3 py-2 text-xs"
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      {peer.is_desktop ? (
                        <Monitor size={15} className="cg-accent-text shrink-0" />
                      ) : (
                        <Smartphone size={15} className="cg-accent-text shrink-0" />
                      )}
                      <div className="min-w-0">
                        <div className="cg-text flex items-center gap-1.5 truncate font-medium">
                          <span className="truncate">{peer.hostname || peer.ip}</span>
                          <span
                            className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                              peer.online ? "bg-emerald-500" : "bg-slate-400"
                            }`}
                          />
                        </div>
                        <div className="cg-text-muted truncate text-[10.5px]">
                          {peer.ip} · {peer.online ? (isCurrent ? "PureCloud 已就绪" : "Tailscale 在线") : "离线"}
                        </div>
                      </div>
                    </div>
                    {peer.online && (
                      <button type="button" disabled={busy}
                        onClick={() => setRequest({ ip: peer.ip, allow: true })}
                        className="cg-btn-secondary shrink-0 rounded-full px-3 py-1 text-[11px] font-medium">
                        允许一次
                      </button>
                    )}
                    {peer.online && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleSyncAll(peer.ip)}
                        className="cg-btn-secondary shrink-0 rounded-full px-3 py-1 text-[11px] font-medium"
                      >
                        {isCurrent ? "同步" : "连接并同步"}
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <p className="cg-text-muted text-xs leading-5">
              请在另一台设备打开 PureCloud，在「设置 → 同步」中登录同一个 Tailscale 账号，两台设备会自动发现并直连。
            </p>
          )}
          <div className="flex flex-wrap items-center gap-3 pt-0.5 text-[11px]">
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleTailscaleLogout()}
              className="cg-text-muted hover:cg-text inline-flex items-center gap-1"
            >
              <LogOut size={12} />
              切换 Tailscale 账号
            </button>
            <button
              type="button"
              data-testid="sync-manual-fallback-toggle"
              aria-expanded={showManual}
              onClick={() => setShowManual((v) => !v)}
              className="cg-text-muted hover:cg-text inline-flex items-center gap-1"
            >
              <span>{showManual ? "收起局域网备选" : "手动设备码 / 局域网备选"}</span>
              <ChevronDown
                size={12}
                className={`transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                  showManual ? "rotate-180" : ""
                }`}
              />
            </button>
          </div>
        </div>
      )}

      {/* 手动设备码 / 局域网备选区域（已修复 Tailscale 已连接状态下因 link.mode==="tailscale" 导致展开空白的缺陷） */}
      <CgCollapse open={showManual || manualPaired}>
        <div
          data-testid="sync-manual-fallback-panel"
          className="cg-divider space-y-2.5 border-t pt-3"
        >
          {!manualPaired && (
            <>
              {tsLoggedIn && (
                <p className="cg-text-muted text-[11px] leading-5">
                  已启用 Tailscale 设备发现；如需与未登录同一账号的局域网设备配对，可使用设备码或局域网 6 位码：
                </p>
              )}
              <div className="flex flex-wrap gap-2">
                <button
                  type="button"
                  className={secondary}
                  disabled={busy}
                  onClick={() => void runManual("host")}
                >
                  {mobile ? "本机设备码" : "生成设备码"}
                </button>
                <button type="button" className={secondary} onClick={onScan}>
                  扫码与导入
                </button>
                {onOpenLanSync && (
                  <button
                    type="button"
                    className={secondary}
                    onClick={onOpenLanSync}
                  >
                    <QrCode size={14} />
                    局域网 6 位码
                  </button>
                )}
              </div>
              <form
                className="flex gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  void runManual("connect");
                }}
              >
                <input
                  type="password"
                  autoComplete="off"
                  autoCapitalize="none"
                  spellCheck={false}
                  aria-label="设备码"
                  placeholder="粘贴另一台设备的设备码"
                  className="cg-input min-w-0 flex-1 rounded-2xl px-3 text-xs"
                  value={code}
                  onChange={(e) => setCode(e.currentTarget.value)}
                />
                {!code && (
                  <button
                    type="button"
                    className={secondary}
                    disabled={busy}
                    onClick={async () => {
                      const result = await readTextSafe();
                      if (result.ok && result.text.trim()) {
                        setCode(result.text.trim());
                        setError("");
                      } else setError("请长按输入框粘贴设备码");
                    }}
                  >
                    粘贴
                  </button>
                )}
                <button
                  type="submit"
                  disabled={busy || !code.trim()}
                  className={secondary}
                >
                  <Link2 size={14} />
                  连接
                </button>
              </form>
            </>
          )}
          {manualPaired && (
            <div className="flex flex-wrap items-center gap-2">
              {host && (
                <button
                  type="button"
                  className={secondary}
                  disabled={busy}
                  onClick={() =>
                    link.code ? setShowQr((v) => !v) : void runManual("host")
                  }
                >
                  {showQr ? "收起设备码" : "显示设备码"}
                  <ChevronDown size={12} />
                </button>
              )}
              <button
                type="button"
                className="cg-text-muted px-2 py-2 text-xs"
                disabled={busy}
                onClick={() => void runManual("off")}
              >
                解除手动配对
              </button>
            </div>
          )}
          {showQr && host && link.code && (
            <div className="flex flex-wrap items-center justify-center gap-4">
              <div className="rounded-2xl bg-white p-2">
                <QRCodeSVG value={link.code} size={154} marginSize={3} />
              </div>
              <div className="max-w-52 space-y-2 text-xs">
                <p className="cg-text-muted leading-5">
                  在另一台设备打开「同步」，扫码或粘贴设备码。
                </p>
                <button
                  type="button"
                  className={secondary}
                  onClick={async () => {
                    try {
                      if (await copyTextSafe(link.code!)) setCopied(true);
                      else setError("复制失败，请扫描设备码");
                    } catch {
                      setError("复制失败，请扫描设备码");
                    }
                  }}
                >
                  <Copy size={13} />
                  {copied ? "已复制" : "复制设备码"}
                </button>
              </div>
            </div>
          )}
        </div>
      </CgCollapse>

      {notice && !error && (
        <p className="text-xs leading-5 text-emerald-700 dark:text-emerald-300" role="status">
          {notice}
        </p>
      )}
      {(error || link.error) && (
        <p
          className="text-xs leading-5 text-amber-700 dark:text-amber-300"
          role="alert"
        >
          {error || link.error}
        </p>
      )}
    </section>
  );
}
