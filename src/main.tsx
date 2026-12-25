import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { AppErrorBoundary } from "./components/ui/AppErrorBoundary";
import {
  notifyAndroidFirstPaintReady,
  syncAndroidSafeAreaInsetsFromBridge,
} from "./utils/androidBridge";
import {
  applyInkColor,
  applyThemeMode,
  getCachedInkColor,
  getCachedThemeMode,
} from "./utils/theme";
import "./styles/index.css";

// 首帧挂载前即刻注入持久化主题模式、强调色与 Android Edge-to-Edge 安全区
syncAndroidSafeAreaInsetsFromBridge();
applyThemeMode(getCachedThemeMode());
applyInkColor(getCachedInkColor());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>
);

// React 首帧绘制提交后通知 Android 释放启动同色遮罩，杜绝 WebView 首帧黑闪
if (typeof window !== "undefined") {
  window.requestAnimationFrame(() => {
    window.requestAnimationFrame(() => {
      notifyAndroidFirstPaintReady();
    });
  });
}
