import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

interface SyncTelemetry {
  status: string;
  alpha: number;
  theta: number;
  latency: number;
  buffer_ms: number;
  drops_recovered: number;
  rms: number;
}

const INITIAL_TELEMETRY: SyncTelemetry = {
  status: "Ready to Connect",
  alpha: 1.0,
  theta: 0.0,
  latency: 0.0,
  buffer_ms: 100.0,
  drops_recovered: 0,
  rms: 0.0,
};

function App() {
  const [isConnected, setIsConnected] = useState(false);
  const [isConnecting, setIsConnecting] = useState(false);
  const [showDiagnostics, setShowDiagnostics] = useState(false);
  const [showChecklist, setShowChecklist] = useState(true);
  const [telemetry, setTelemetry] = useState<SyncTelemetry>(INITIAL_TELEMETRY);

  const rmsRef = useRef(0);
  const activeRef = useRef(false);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    rmsRef.current = isConnected ? telemetry.rms : 0;
    activeRef.current = isConnected;
  }, [isConnected, telemetry.rms]);

  useEffect(() => {
    let cancelled = false;
    let unlistenSync: (() => void) | undefined;
    let unlistenConn: (() => void) | undefined;

    listen<SyncTelemetry>("sync-update", (event) => {
      if (!cancelled) {
        setTelemetry(event.payload);
      }
    }).then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlistenSync = fn;
      }
    });

    listen<boolean>("connection-state", (event) => {
      if (!cancelled) {
        setIsConnected(event.payload);
        setIsConnecting(false);
      }
    }).then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlistenConn = fn;
      }
    });

    return () => {
      cancelled = true;
      if (unlistenSync) unlistenSync();
      if (unlistenConn) unlistenConn();
    };
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const barCount = 28;
    const levels = new Float32Array(barCount);
    let smoothRms = 0;
    let phase = 0;
    let rafId = 0;

    const draw = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const cssW = canvas.clientWidth || 300;
      const cssH = canvas.clientHeight || 44;
      const targetW = Math.floor(cssW * dpr);
      const targetH = Math.floor(cssH * dpr);
      if (canvas.width !== targetW || canvas.height !== targetH) {
        canvas.width = targetW;
        canvas.height = targetH;
      }

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, cssW, cssH);

      const targetRms = activeRef.current ? rmsRef.current : 0;
      smoothRms = smoothRms * 0.8 + targetRms * 0.2;
      phase += reducedMotion ? 0 : 0.14;

      const gap = 4;
      const barW = Math.max(2, (cssW - gap * (barCount - 1)) / barCount);
      const midY = cssH / 2;

      for (let i = 0; i < barCount; i++) {
        const centerWeight = 1 - Math.abs(i - (barCount - 1) / 2) / (barCount / 2);
        const wave = reducedMotion
          ? 0.75
          : 0.55 + 0.45 * Math.sin(phase + i * 0.55);
        const targetBar = activeRef.current
          ? Math.min(1, Math.max(0.06, smoothRms * 3.1 * (0.45 + 0.55 * centerWeight) * wave))
          : 0.05;

        levels[i] = levels[i] * 0.75 + targetBar * 0.25;
        const barH = Math.max(3, levels[i] * (cssH - 8));
        const x = i * (barW + gap);
        const y = midY - barH / 2;

        ctx.fillStyle = activeRef.current
          ? smoothRms > 0.015
            ? "#22D3EE"
            : "#10B981"
          : "rgba(148, 163, 184, 0.22)";
        ctx.beginPath();
        ctx.roundRect(x, y, barW, barH, 2);
        ctx.fill();
      }

      ctx.restore();
      rafId = window.requestAnimationFrame(draw);
    };

    rafId = window.requestAnimationFrame(draw);
    return () => window.cancelAnimationFrame(rafId);
  }, []);

  async function handleToggle() {
    if (isConnecting) return;

    if (isConnected) {
      try {
        await invoke("disconnect");
      } finally {
        setIsConnected(false);
        setTelemetry((prev) => ({
          ...prev,
          status: "Disconnected.",
          rms: 0.0,
        }));
      }
      return;
    }

    setIsConnecting(true);
    setTelemetry((prev) => ({
      ...prev,
      status: "Auto-Discovering Hub...",
      rms: 0.0,
    }));

    try {
      await invoke("connect_to_hub");
      setIsConnected(true);
      setShowChecklist(false);
    } catch (e) {
      setIsConnected(false);
      setTelemetry((prev) => ({
        ...prev,
        status: `Error: ${String(e)}`,
        rms: 0.0,
      }));
    } finally {
      setIsConnecting(false);
    }
  }

  const lowerStatus = telemetry.status.toLowerCase();
  const isError = lowerStatus.startsWith("error:") || lowerStatus.includes("failed");
  const isWarning =
    lowerStatus.includes("re-acquiring") ||
    lowerStatus.includes("paused:") ||
    lowerStatus.includes("socket :8081");

  const ringClass = isConnecting
    ? "discovering"
    : isError
      ? "error"
      : isWarning
        ? "warning"
        : isConnected
          ? "active"
          : "";

  const pillLabel = isConnecting
    ? "Discovering"
    : isError
      ? "Blocked"
      : isWarning
        ? "Recovering"
        : isConnected
          ? "Synced"
          : "Standby";

  const ringHeadline = isConnecting
    ? "SCANNING"
    : isError
      ? "FAILED"
      : isWarning
        ? "RE-LOCKING"
        : isConnected
          ? "LOCKED"
          : "READY";

  return (
    <main className="node-shell">
      <header className="node-header">
        <div>
          <h1 className="brand-title">AudioSync Node</h1>
          <p className="brand-subtitle">Sub-Millisecond Receiver</p>
        </div>
        <span className={`state-pill ${ringClass}`}>{pillLabel}</span>
      </header>

      <section className="hero-card" aria-label="Sync Status">
        <div className="sync-ring-wrap">
          <div className={`sync-ring ${ringClass}`} />
          <div className="sync-ring-inner">
            <span className="ring-headline">{ringHeadline}</span>
            <span className="ring-sub">
              {isConnected
                ? `${telemetry.latency.toFixed(1)} ms RTT`
                : isConnecting
                  ? "Wi-Fi & Hotspot"
                  : "Tap Connect"}
            </span>
          </div>
        </div>

        <div className="waveform-box" aria-label="Audio Output RMS Waveform">
          <canvas ref={canvasRef} className="waveform-canvas" />
        </div>

        <div className={`status-banner ${isError ? "error" : ""}`}>
          {telemetry.status}
        </div>
      </section>

      <section className="metrics-grid" aria-label="Primary Telemetry">
        <div className="metric-chip">
          <span className="metric-label">Latency</span>
          <span className="metric-value">
            {telemetry.latency.toFixed(1)} ms
          </span>
        </div>
        <div className="metric-chip">
          <span className="metric-label">Buffer</span>
          <span className="metric-value">
            {telemetry.buffer_ms.toFixed(0)} ms
          </span>
        </div>
        <div className="metric-chip">
          <span className="metric-label">FEC Healed</span>
          <span className="metric-value good">{telemetry.drops_recovered}</span>
        </div>
      </section>

      <section className="panel-card">
        <button
          type="button"
          className="panel-toggle"
          onClick={() => setShowDiagnostics((v) => !v)}
          aria-expanded={showDiagnostics}
        >
          <span>Clock Diagnostics</span>
          <span className="panel-toggle-meta">
            {showDiagnostics ? "Hide ▲" : "α / θ ▼"}
          </span>
        </button>
        {showDiagnostics && (
          <div className="panel-body">
            <div className="diag-row">
              <span className="diag-key">Clock Skew (α)</span>
              <span className="diag-val">{telemetry.alpha.toFixed(7)}</span>
            </div>
            <div className="diag-row">
              <span className="diag-key">Base Offset (θ)</span>
              <span className="diag-val">{telemetry.theta.toFixed(2)} µs</span>
            </div>
          </div>
        )}
      </section>

      <section className="panel-card">
        <button
          type="button"
          className="panel-toggle"
          onClick={() => setShowChecklist((v) => !v)}
          aria-expanded={showChecklist}
        >
          <span>Wi-Fi &amp; Device Readiness</span>
          <span className="panel-toggle-meta">
            {showChecklist ? "Hide ▲" : "Checklist ▼"}
          </span>
        </button>
        {showChecklist && (
          <div className="panel-body">
            <ul className="checklist-list">
              <li className="checklist-item">
                <span className="check-dot" />
                <span>
                  Join the same Wi-Fi (5 GHz preferred) or turn on Mobile Hotspot
                  and connect the Hub PC.
                </span>
              </li>
              <li className="checklist-item">
                <span className="check-dot" />
                <span>
                  Start Broadcast in AudioSync Hub on PC (UDP ports 8080 &amp;
                  8081 allowed on Private network).
                </span>
              </li>
              <li className="checklist-item">
                <span className="check-dot" />
                <span>
                  Allow Notifications &amp; set Battery usage to Unrestricted so
                  screen-off sync never throttles.
                </span>
              </li>
            </ul>
          </div>
        )}
      </section>

      <footer className="action-footer">
        <button
          type="button"
          onClick={handleToggle}
          disabled={isConnecting}
          className={`connect-btn ${isConnected ? "disconnect" : "connect"}`}
        >
          {isConnecting && <span className="btn-spinner" aria-hidden="true" />}
          <span>
            {isConnecting
              ? "DISCOVERING HUB..."
              : isConnected
                ? "DISCONNECT"
                : "CONNECT & SYNC"}
          </span>
        </button>
      </footer>
    </main>
  );
}

export default App;
