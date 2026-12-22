import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { openExternalBrowser } from "../utils/external";

type Available = {
  state: "available";
  version: string;
  url: string;
  release_url?: string;
  notes?: string[];
};
type Result = Available | { state: "current" | "unconfigured" };
const day = 86_400_000;
const lastKey = "purecloud.release.last";
const offKey = "purecloud.release.off";
const skipKey = "purecloud.release.skip";
let inFlight: Promise<Result> | undefined;

function check() {
  if (!inFlight) {
    inFlight = invoke<Result>("check_public_update").finally(() => {
      inFlight = undefined;
    });
  }
  return inFlight;
}

export function UpdateSettings() {
  const [source, setSource] = useState<string | null>(null);
  const [showLink, setShowLink] = useState(false);
  useEffect(() => {
    let active = true;
    void invoke<string | null>("public_release_page").then(url => {
      if (active && typeof url === "string") setSource(url);
    }).catch(() => {});
    return () => { active = false; };
  }, []);
  const [enabled, setEnabled] = useState(() => localStorage.getItem(offKey) !== "1");
  return (
    <div className="cg-divider space-y-2 border-t pt-2.5 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={enabled} onChange={e => {
            localStorage.setItem(offKey, e.target.checked ? "0" : "1");
            setEnabled(e.target.checked);
          }} />
          每天自动检查更新
        </label>
        <button type="button" className="cg-btn-secondary px-3 py-1.5"
          onClick={() => window.dispatchEvent(new Event("purecloud-check-update"))}>
          检查更新
        </button>
      </div>
      <p className="cg-text-muted">
        {source ? "更新检查会向 GitHub 查询正式版本。" : "此构建未配置更新仓库。"}
        不会上传网盘账号、文件或设备编号。
      </p>
      {source && (
        <div>
          <button type="button" className="cg-btn-secondary px-3 py-1.5"
            onClick={async () => {
              try { setShowLink(!await openExternalBrowser(source)); }
              catch { setShowLink(true); }
            }}>
            获取本版本源码和第三方源码
          </button>
          {showLink && <p className="mt-1 select-text break-all">请复制到浏览器打开 {source}</p>}
        </div>
      )}
    </div>
  );
}

export function PublicUpdates({ notify }: { notify: (s: string) => void }) {
  const [release, setRelease] = useState<Available | null>(null);
  useEffect(() => {
    let active = true;
    const run = async (manual: boolean) => {
      const now = Date.now();
      const elapsed = now - Number(localStorage.getItem(lastKey));
      if (!manual && (localStorage.getItem(offKey) === "1" || document.hidden ||
          (elapsed >= 0 && elapsed < day))) return;
      localStorage.setItem(lastKey, String(now));
      try {
        const result = await check();
        if (!active) return;
        if (result.state === "available") {
          if (manual || result.version !== localStorage.getItem(skipKey)) setRelease(result);
        } else if (manual) {
          notify(result.state === "current" ? "已是最新正式版" : "此版本暂未配置更新仓库");
        }
      } catch (e) {
        if (manual && active) notify(String(e));
      }
    };
    const auto = () => void run(false);
    const manual = () => void run(true);
    const timer = window.setTimeout(auto, 5000);
    const interval = window.setInterval(auto, day);
    document.addEventListener("visibilitychange", auto);
    window.addEventListener("purecloud-check-update", manual);
    return () => {
      active = false;
      window.clearTimeout(timer);
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", auto);
      window.removeEventListener("purecloud-check-update", manual);
    };
  }, [notify]);

  if (!release) return null;
  const notes = Array.isArray(release.notes) ? release.notes.filter((s) => typeof s === "string" && s.trim().length > 0) : [];
  return (
    <aside
      role="status"
      data-testid="public-update-banner"
      className="cg-card-white fixed inset-x-4 bottom-[max(1rem,env(safe-area-inset-bottom))] z-[250] mx-auto max-w-md rounded-2xl p-4 shadow-xl"
    >
      <p className="font-semibold">PureCloud {release.version} 已发布</p>
      {notes.length > 0 ? (
        <div data-testid="public-update-notes" className="cg-well mt-2 max-h-36 space-y-1 overflow-y-auto rounded-xl px-3 py-2 text-xs">
          <div className="cg-text-muted text-[11px] font-medium">本次更新内容</div>
          <ul className="cg-text list-disc space-y-0.5 pl-4 leading-relaxed">
            {notes.map((line, idx) => (
              <li key={idx}>{line}</li>
            ))}
          </ul>
        </div>
      ) : (
        <p className="cg-text-muted mt-1 text-xs">从 GitHub 下载适用于此设备的新版本，确认后自行安装。</p>
      )}
      <div className="mt-3 flex flex-wrap items-center gap-3 text-xs">
        <button type="button" className="cg-btn-primary px-4 py-2" onClick={async () => {
          if (await openExternalBrowser(release.url)) setRelease(null);
          else notify("无法打开浏览器");
        }}>下载新版</button>
        {release.release_url && (
          <button type="button" className="cg-btn-secondary px-3 py-1.5" onClick={async () => {
            if (!await openExternalBrowser(release.release_url!)) notify("无法打开浏览器");
          }}>更新说明</button>
        )}
        <button type="button" onClick={() => setRelease(null)}>稍后提醒</button>
        <button type="button" onClick={() => {
          localStorage.setItem(skipKey, release.version);
          setRelease(null);
        }}>跳过此版本</button>
      </div>
    </aside>
  );
}
