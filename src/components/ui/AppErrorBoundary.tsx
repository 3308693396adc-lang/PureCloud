import { Component, type ErrorInfo, type ReactNode } from "react";

interface AppErrorBoundaryProps {
  children: ReactNode;
}

interface AppErrorBoundaryState {
  error: Error | null;
  componentStack: string;
}

/**
 * 顶层渲染异常保护壳（零重型依赖、纯白清透光学样式）：
 * 确保即使出现未知前端异常也绝不静默白屏，支持一键恢复或重载。
 */
export class AppErrorBoundary extends Component<
  AppErrorBoundaryProps,
  AppErrorBoundaryState
> {
  state: AppErrorBoundaryState = {
    error: null,
    componentStack: "",
  };

  static getDerivedStateFromError(error: Error): Partial<AppErrorBoundaryState> {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("[CloudGlass AppErrorBoundary]", error, info.componentStack);
    this.setState({ componentStack: info.componentStack || "" });
  }

  private handleRetry = () => {
    this.setState({ error: null, componentStack: "" });
  };

  private handleReload = () => {
    try {
      window.location.reload();
    } catch {
      this.handleRetry();
    }
  };

  render(): ReactNode {
    const { error, componentStack } = this.state;
    if (!error) {
      return this.props.children;
    }

    const summary = `${error.name || "Error"}: ${error.message || "未知界面渲染异常"}`;

    return (
      <div className="cg-canvas-bg cg-text flex h-full w-full items-center justify-center overflow-y-auto p-5">
        <div className="liquid-surface w-full max-w-md rounded-[26px] p-6 text-center">
          <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl bg-rose-50 text-lg font-bold text-rose-600 ring-1 ring-rose-500/20">
            !
          </div>
          <h1 className="cg-text mt-4 text-base font-bold">
            界面加载遇到意外中断
          </h1>
          <p className="cg-text-muted mt-1.5 text-xs leading-relaxed">
            本地网盘引擎与数据完好无损，您可以点击下方按钮立即恢复界面。
          </p>
          <div className="mt-4 max-h-40 overflow-auto rounded-2xl border border-slate-900/[0.08] bg-slate-50 p-3 text-left font-mono text-[11px] leading-relaxed text-slate-700 select-text break-all">
            <div className="font-semibold text-rose-700">{summary}</div>
            {componentStack ? (
              <pre className="mt-1.5 whitespace-pre-wrap text-[10px] text-slate-500">
                {componentStack.trim().slice(0, 600)}
              </pre>
            ) : null}
          </div>
          <div className="mt-5 flex items-center justify-center gap-2.5">
            <button
              type="button"
              onClick={this.handleRetry}
              className="cg-btn-secondary rounded-xl px-4 py-2 text-xs font-semibold"
            >
              尝试恢复
            </button>
            <button
              type="button"
              onClick={this.handleReload}
              className="cg-btn-primary rounded-xl px-4 py-2 text-xs font-semibold"
            >
              重新加载页面
            </button>
          </div>
        </div>
      </div>
    );
  }
}
