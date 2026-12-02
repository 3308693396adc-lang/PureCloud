import {
  DotStream,
  Infinity as LdrsInfinity,
  NewtonsCradle,
  Orbit,
  Quantum,
  Ring,
  Waveform,
} from "ldrs/react";
import "ldrs/react/DotStream.css";
import "ldrs/react/Infinity.css";
import "ldrs/react/NewtonsCradle.css";
import "ldrs/react/Orbit.css";
import "ldrs/react/Quantum.css";
import "ldrs/react/Ring.css";
import "ldrs/react/Waveform.css";

/**
 * 1. 跨盘流式传输进行中（表达跨盘数据流向）
 * Props 严格对齐 node_modules/ldrs/dist/react/DotStream.d.ts & Infinity.d.ts
 */
export function StreamFlowLoader({
  variant = "dotStream",
  size,
  speed,
  stroke = 2.6,
  color = "currentColor",
  className = "",
}: {
  variant?: "dotStream" | "infinity";
  size?: number | string;
  speed?: number | string;
  stroke?: number | string;
  color?: string;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex shrink-0 items-center justify-center leading-none ${className}`}
      aria-hidden="true"
    >
      {variant === "infinity" ? (
        <LdrsInfinity
          size={size ?? 26}
          stroke={stroke}
          strokeLength={0.18}
          bgOpacity={0.14}
          speed={speed ?? 1.3}
          color={color}
        />
      ) : (
        <DotStream
          size={size ?? 28}
          speed={speed ?? 2.5}
          color={color}
        />
      )}
    </span>
  );
}

/**
 * 2. 中转栏队列排队等待中（表达物理动量传递与等待调度）
 * Props 严格对齐 node_modules/ldrs/dist/react/NewtonsCradle.d.ts
 */
export function QueueWaitingLoader({
  size = 24,
  speed = 1.4,
  color = "currentColor",
  className = "",
}: {
  size?: number | string;
  speed?: number | string;
  color?: string;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex shrink-0 items-center justify-center leading-none ${className}`}
      aria-hidden="true"
    >
      <NewtonsCradle size={size} speed={speed} color={color} />
    </span>
  );
}

/**
 * 3. 网盘目录切换与列表读取
 * Props 严格对齐 node_modules/ldrs/dist/react/Waveform.d.ts & Ring.d.ts
 */
export function DirectoryReadLoader({
  variant = "waveform",
  size,
  stroke,
  speed,
  color = "currentColor",
  className = "",
}: {
  variant?: "waveform" | "ring";
  size?: number | string;
  stroke?: number | string;
  speed?: number | string;
  color?: string;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex shrink-0 items-center justify-center leading-none ${className}`}
      aria-hidden="true"
    >
      {variant === "ring" ? (
        <Ring
          size={size ?? 18}
          stroke={stroke ?? 2}
          bgOpacity={0.14}
          speed={speed ?? 2}
          color={color}
        />
      ) : (
        <Waveform
          size={size ?? 32}
          stroke={stroke ?? 2.5}
          speed={speed ?? 1}
          color={color}
        />
      )}
    </span>
  );
}

/**
 * 4. Google Drive 代理握手与鉴权检测
 * Props 严格对齐 node_modules/ldrs/dist/react/Orbit.d.ts & Quantum.d.ts
 */
export function GdriveAuthLoader({
  variant = "orbit",
  size,
  speed,
  color = "currentColor",
  className = "",
}: {
  variant?: "orbit" | "quantum";
  size?: number | string;
  speed?: number | string;
  color?: string;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex shrink-0 items-center justify-center leading-none ${className}`}
      aria-hidden="true"
    >
      {variant === "quantum" ? (
        <Quantum
          size={size ?? 24}
          speed={speed ?? 1.65}
          color={color}
        />
      ) : (
        <Orbit
          size={size ?? 20}
          speed={speed ?? 1.5}
          color={color}
        />
      )}
    </span>
  );
}
