import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { AppErrorBoundary } from "./components/ui/AppErrorBoundary";
import { applyInkColor, getCachedInkColor } from "./utils/theme";
import "./styles/index.css";

// 首帧挂载前即刻注入持久化全局主色/文字图标色（默认纯正曜石黑 #09090B，纯白亮色基底零闪烁）
applyInkColor(getCachedInkColor());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>
);
