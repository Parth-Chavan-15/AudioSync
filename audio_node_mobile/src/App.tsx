import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

type HubRole = "DesktopHub" | "MobilePlaybackHub" | "MobileMicHub";
type AppMode = "node" | "hub";
type CaptureSource = "playback" | "mic";

interface SyncTelemetry {
  status: string;
  alpha: number;
  theta: number;
  latency: number;
  buffer_ms: number;
  drops_recovered: number;
  rms: number;
  hub_id: number;
  hub_name: string;
  hub_role: HubRole | null;
  trim_us: number;
  active_clients: number;
}

interface HubSummaryUi {
  hub_id: number;
  hub_name: string;
  hub_role: HubRole;
  ip: string;
  stream_epoch: number;
  active_clients: number;
  buffer_ms: number;
  trim_us: number;
}

interface HubClientView {
  id: number;
  ip: string;
  drops_recovered: number;
  drops_unrecovered: number;
  underruns: number;
  headroom_ms: number;
  late: boolean;
}

interface HubTelemetry {
  is_broadcasting: boolean;
  mode: string;
  hub_id: number;
  hub_name: string;
  active_clients: number;
  buffer_ms: number;
  trim_us: number;
  rms: number;
  drm_silence_detected: boolean;
  clients: HubClientView[];
  status: string;
}

interface DeviceCapabilities {
  is_android: boolean;
  android_sdk: number;
  supports_playback_capture: boolean;
  supports_mic_capture: boolean;
  default_hub_name: string;
}

const INITIAL_TELEMETRY: SyncTelemetry = {
  status: "Ready to Connect",
  alpha: 1.0,
  theta: 0.0,
  latency: 0.0,
  buffer_ms: 100.0,
  drops_recovered: 0,
  rms: 0.0,
  hub_id: 0,
  hub_name: "",
  hub_role: null,
  trim_us: 0,
  active_clients: 0,
};

const INITIAL_HUB_TELEMETRY: HubTelemetry = {
  is_broadcasting: false,
  mode: "playback",
  hub_id: 0,
  hub_name: "",
  active_clients: 0,
  buffer_ms: 100.0,
  trim_us: 0,
  rms: 0.0,
  drm_silence_detected: false,
  clients: [],
  status: "Ready to Share Audio",
};

function formatHubRole(role: HubRole): string {
  switch (role) {
    case "DesktopHub":
      return "PC Hub";
    case "MobilePlaybackHub":
      return "Phone Audio";
    case "MobileMicHub":
      return "Mic Hub";
  }
}

function App() {
  const [appMode, setAppMode] = useState<AppMode>("node");
  const [isConnected, setIsConnected] = useState(false);
  const [isConnecting, setIsConnecting] = useState(false);
  const [isScanning, setIsScanning] = useState(false);
  const [discoveredHubs, setDiscoveredHubs] = useState<HubSummaryUi[]>([]);
  const [selectedHubId, setSelectedHubId] = useState<number | null>(null);

  const [caps, setCaps] = useState<DeviceCapabilities>({
    is_android: true,
    android_sdk: 34,
    supports_playback_capture: true,
    supports_mic_capture: true,
    default_hub_name: "Android Hub",
  });
  const [captureSource, setCaptureSource] = useState<CaptureSource>("playback");
  const [hubNameInput, setHubNameInput] = useState("");
  const [trimMs, setTrimMs] = useState(0);
  const [hubError, setHubError] = useState<string | null>(null);
  const [drmWarning, setDrmWarning] = useState(false);

  const [showDiagnostics, setShowDiagnostics] = useState(false);
  const [showChecklist, setShowChecklist] = useState(true);
  const [telemetry, setTelemetry] = useState<SyncTelemetry>(INITIAL_TELEMETRY);
  const [hubTelemetry, setHubTelemetry] = useState<HubTelemetry>(INITIAL_HUB_TELEMETRY);

  const rmsRef = useRef(0);
  const activeRef = useRef(false);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    let cancelled = false;
    invoke<DeviceCapabilities>("get_device_capabilities")
      .then((res) => {
        if (cancelled) return;
        setCaps(res);
        setHubNameInput(res.default_hub_name);
        if (!res.supports_playback_capture) {
          setCaptureSource("mic");
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    const active = appMode === "node" ? isConnected : hubTelemetry.is_broadcasting;
    const rms = appMode === "node" ? telemetry.rms : hubTelemetry.rms;
    rmsRef.current = active ? rms : 0;
    activeRef.current = active;
  }, [appMode, isConnected, telemetry.rms, hubTelemetry.is_broadcasting, hubTelemetry.rms]);

  useEffect(() => {
    let cancelled = false;
    let unlistenSync: (() => void) | undefined;
    let unlistenConn: (() => void) | undefined;
    let unlistenHub: (() => void) | undefined;
    let unlistenDrm: (() => void) | undefined;
    let unlistenHubErr: (() => void) | undefined;

    listen<SyncTelemetry>("sync-update", (event) => {
      if (!cancelled) {
        setTelemetry(event.payload);
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlistenSync = fn;
    });

    listen<boolean>("connection-state", (event) => {
      if (!cancelled) {
        setIsConnected(event.payload);
        setIsConnecting(false);
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlistenConn = fn;
    });

    listen<HubTelemetry>("hub-update", (event) => {
      if (!cancelled) {
        setHubTelemetry(event.payload);
        setDrmWarning(event.payload.drm_silence_detected);
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlistenHub = fn;
    });

    listen<boolean>("drm-warning", (event) => {
      if (!cancelled) {
        setDrmWarning(event.payload);
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlistenDrm = fn;
    });

    listen<string>("hub-error", (event) => {
      if (!cancelled) {
        setHubError(event.payload);
        setHubTelemetry((prev) => ({
          ...prev,
          is_broadcasting: false,
          status: `Error: ${event.payload}`,
        }));
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlistenHubErr = fn;
    });

    return () => {
      cancelled = true;
      if (unlistenSync) unlistenSync();
      if (unlistenConn) unlistenConn();
      if (unlistenHub) unlistenHub();
      if (unlistenDrm) unlistenDrm();
      if (unlistenHubErr) unlistenHubErr();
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
      const cssH = canvas.clientHeight || 42;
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
        const wave = reducedMotion ? 0.75 : 0.55 + 0.45 * Math.sin(phase + i * 0.55);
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

  async function handleScanHubs() {
    if (isScanning || isConnecting) return;
    setIsScanning(true);
    try {
      const list = await invoke<HubSummaryUi[]>("scan_hubs");
      setDiscoveredHubs(list);
      if (selectedHubId !== null && !list.some((h) => h.hub_id === selectedHubId)) {
        setSelectedHubId(null);
      }
    } catch (e) {
      setTelemetry((prev) => ({ ...prev, status: `Scan failed: ${String(e)}` }));
    } finally {
      setIsScanning(false);
    }
  }

  async function handleNodeToggle() {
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
      await invoke("connect_to_hub", { targetHubId: selectedHubId });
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

  async function handleHubToggle() {
    if (isConnecting) return;

    if (hubTelemetry.is_broadcasting) {
      try {
        await invoke("disconnect");
      } finally {
        setDrmWarning(false);
        setHubTelemetry((prev) => ({
          ...prev,
          is_broadcasting: false,
          rms: 0,
          clients: [],
          active_clients: 0,
          status: "Broadcast Stopped",
        }));
      }
      return;
    }

    setIsConnecting(true);
    setHubError(null);
    setDrmWarning(false);
    setHubTelemetry((prev) => ({
      ...prev,
      status:
        captureSource === "playback"
          ? "Awaiting audio share permission..."
          : "Awaiting microphone permission...",
    }));

    try {
      await invoke("start_hub_broadcast", {
        mode: captureSource,
        hubName: hubNameInput.trim() || caps.default_hub_name,
      });
      setTrimMs(0);
    } catch (e) {
      const msg = String(e);
      setHubError(msg);
      setHubTelemetry((prev) => ({
        ...prev,
        is_broadcasting: false,
        status: `Error: ${msg}`,
      }));
    } finally {
      setIsConnecting(false);
    }
  }

  async function handleTrimChange(nextMs: number) {
    setTrimMs(nextMs);
    if (hubTelemetry.is_broadcasting) {
      try {
        await invoke("set_hub_trim", { trimUs: Math.round(nextMs * 1000) });
      } catch {
        // Ignore transient disconnect
      }
    }
  }

  const sessionLocked = isConnected || hubTelemetry.is_broadcasting || isConnecting;

  const activeStatusText =
    appMode === "node" ? telemetry.status : hubError ? `Error: ${hubError}` : hubTelemetry.status;
  const lowerStatus = activeStatusText.toLowerCase();
  const isError = lowerStatus.startsWith("error:") || lowerStatus.includes("failed");
  const isWarning =
    drmWarning ||
    lowerStatus.includes("re-acquiring") ||
    lowerStatus.includes("paused:") ||
    lowerStatus.includes("socket :8081");

  const isActiveLive = appMode === "node" ? isConnected : hubTelemetry.is_broadcasting;

  const ringClass = isConnecting
    ? "discovering"
    : isError
      ? "error"
      : isWarning
        ? "warning"
        : isActiveLive
          ? "active"
          : "";

  const pillLabel = isConnecting
    ? "Starting"
    : isError
      ? "Blocked"
      : drmWarning
        ? "DRM Silence"
        : isWarning
          ? "Recovering"
          : isActiveLive
            ? appMode === "node"
              ? "Synced"
              : "Live Hub"
            : "Standby";

  const ringHeadline = isConnecting
    ? appMode === "node"
      ? "SCANNING"
      : "AUTH..."
    : isError
      ? "FAILED"
      : isWarning && !isActiveLive
        ? "PAUSED"
        : isActiveLive
          ? appMode === "node"
            ? "LOCKED"
            : "ON AIR"
          : "READY";

  return (
    <main className="node-shell">
      <header className="node-header">
        <div>
          <h1 className="brand-title">AudioSync Node</h1>
          <p className="brand-subtitle">
            {appMode === "node" ? "Sub-Millisecond Receiver" : "Mobile Master Hub"}
          </p>
        </div>
        <span className={`state-pill ${ringClass}`}>{pillLabel}</span>
      </header>

      <nav className="role-tabs" aria-label="Operating Role">
        <button
          type="button"
          className={`role-tab ${appMode === "node" ? "selected" : ""}`}
          disabled={sessionLocked && appMode !== "node"}
          onClick={() => setAppMode("node")}
        >
          Listen (Node)
        </button>
        <button
          type="button"
          className={`role-tab ${appMode === "hub" ? "selected" : ""}`}
          disabled={sessionLocked && appMode !== "hub"}
          onClick={() => setAppMode("hub")}
        >
          Share Audio (Hub)
        </button>
      </nav>

      {appMode === "hub" && drmWarning && (
        <aside className="drm-banner" role="alert">
          <div className="drm-title">DRM / App Capture Block Detected</div>
          <div className="drm-body">
            Android is playing media, but the source app (such as Spotify or Netflix) blocks
            internal AudioPlaybackCapture and outputs silence. Play audio from an allowed app
            (browser YouTube, local player) or switch source to Microphone.
          </div>
        </aside>
      )}

      <section className="hero-card" aria-label="Sync Status">
        <div className="sync-ring-wrap">
          <div className={`sync-ring ${ringClass}`} />
          <div className="sync-ring-inner">
            <span className="ring-headline">{ringHeadline}</span>
            <span className="ring-sub">
              {appMode === "node"
                ? isConnected
                  ? `${telemetry.latency.toFixed(1)} ms RTT`
                  : isConnecting
                    ? "Wi-Fi & Hotspot"
                    : "Tap Connect"
                : hubTelemetry.is_broadcasting
                  ? `${hubTelemetry.active_clients} Node${hubTelemetry.active_clients === 1 ? "" : "s"}`
                  : "150 pps Compact"}
            </span>
          </div>
        </div>

        <div className="waveform-box" aria-label="Audio RMS Waveform">
          <canvas ref={canvasRef} className="waveform-canvas" />
        </div>

        <div className={`status-banner ${isError ? "error" : ""}`}>{activeStatusText}</div>
      </section>

      {appMode === "node" ? (
        <>
          <section className="metrics-grid" aria-label="Primary Telemetry">
            <div className="metric-chip">
              <span className="metric-label">Latency</span>
              <span className="metric-value">{telemetry.latency.toFixed(1)} ms</span>
            </div>
            <div className="metric-chip">
              <span className="metric-label">Buffer</span>
              <span className="metric-value">{telemetry.buffer_ms.toFixed(0)} ms</span>
            </div>
            <div className="metric-chip">
              <span className="metric-label">FEC Healed</span>
              <span className="metric-value good">{telemetry.drops_recovered}</span>
            </div>
          </section>

          <section className="panel-card" aria-label="Hub Picker">
            <div className="panel-header-row">
              <span className="panel-title">Available Hubs</span>
              <button
                type="button"
                className="scan-btn"
                disabled={isScanning || isConnecting}
                onClick={handleScanHubs}
              >
                {isScanning ? "Scanning..." : "Scan LAN"}
              </button>
            </div>
            <div className="hub-list">
              <button
                type="button"
                className={`hub-item ${selectedHubId === null ? "selected" : ""}`}
                disabled={isConnected || isConnecting}
                onClick={() => setSelectedHubId(null)}
              >
                <div>
                  <div className="hub-item-name">Auto-Select Nearest Hub</div>
                  <div className="hub-item-meta">Locks onto the first responding Hub</div>
                </div>
                <span className="hub-role-tag">Auto</span>
              </button>

              {discoveredHubs.map((hub) => (
                <button
                  key={hub.hub_id}
                  type="button"
                  className={`hub-item ${selectedHubId === hub.hub_id ? "selected" : ""}`}
                  disabled={isConnected || isConnecting}
                  onClick={() => setSelectedHubId(hub.hub_id)}
                >
                  <div>
                    <div className="hub-item-name">{hub.hub_name}</div>
                    <div className="hub-item-meta">
                      {hub.ip} · {hub.active_clients} listening · {hub.buffer_ms.toFixed(0)} ms buf
                    </div>
                  </div>
                  <span className="hub-role-tag">{formatHubRole(hub.hub_role)}</span>
                </button>
              ))}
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
              <span className="panel-toggle-meta">{showDiagnostics ? "Hide ▲" : "α / θ ▼"}</span>
            </button>
            {showDiagnostics && (
              <div className="panel-body">
                <div className="diag-row">
                  <span className="diag-key">Locked Hub</span>
                  <span className="diag-val">
                    {telemetry.hub_name || "—"}
                    {telemetry.hub_role ? ` (${formatHubRole(telemetry.hub_role)})` : ""}
                  </span>
                </div>
                <div className="diag-row">
                  <span className="diag-key">Clock Skew (α)</span>
                  <span className="diag-val">{telemetry.alpha.toFixed(7)}</span>
                </div>
                <div className="diag-row">
                  <span className="diag-key">Base Offset (θ)</span>
                  <span className="diag-val">{telemetry.theta.toFixed(2)} µs</span>
                </div>
                <div className="diag-row">
                  <span className="diag-key">Hub Trim Offset</span>
                  <span className="diag-val">{(telemetry.trim_us / 1000).toFixed(1)} ms</span>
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
              <span className="panel-toggle-meta">{showChecklist ? "Hide ▲" : "Checklist ▼"}</span>
            </button>
            {showChecklist && (
              <div className="panel-body">
                <ul className="checklist-list">
                  <li className="checklist-item">
                    <span className="check-dot" />
                    <span>
                      Join the same Wi-Fi (5 GHz preferred) or connect the Hub device to this
                      phone&apos;s Hotspot.
                    </span>
                  </li>
                  <li className="checklist-item">
                    <span className="check-dot" />
                    <span>
                      Start Broadcast on the Hub (PC or another phone) with UDP 8080 &amp; 8081
                      open.
                    </span>
                  </li>
                  <li className="checklist-item">
                    <span className="check-dot" />
                    <span>
                      Allow Notifications &amp; set Battery to Unrestricted for screen-off sync.
                    </span>
                  </li>
                </ul>
              </div>
            )}
          </section>

          <footer className="action-footer">
            <button
              type="button"
              onClick={handleNodeToggle}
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
        </>
      ) : (
        <>
          <section className="metrics-grid" aria-label="Hub Telemetry">
            <div className="metric-chip">
              <span className="metric-label">Listeners</span>
              <span className="metric-value">{hubTelemetry.active_clients}</span>
            </div>
            <div className="metric-chip">
              <span className="metric-label">Buffer</span>
              <span className="metric-value">{hubTelemetry.buffer_ms.toFixed(0)} ms</span>
            </div>
            <div className="metric-chip">
              <span className="metric-label">Trim</span>
              <span className="metric-value good">{trimMs > 0 ? `+${trimMs}` : trimMs} ms</span>
            </div>
          </section>

          <section className="panel-card">
            <div className="panel-body">
              <div className="diag-row">
                <span className="diag-key">Hub Display Name</span>
              </div>
              <input
                className="text-input"
                type="text"
                maxLength={32}
                value={hubNameInput}
                disabled={hubTelemetry.is_broadcasting || isConnecting}
                onChange={(e) => setHubNameInput(e.target.value)}
                placeholder={caps.default_hub_name}
              />

              <div className="source-grid">
                <button
                  type="button"
                  className={`source-btn ${captureSource === "playback" ? "selected" : ""}`}
                  disabled={
                    !caps.supports_playback_capture ||
                    hubTelemetry.is_broadcasting ||
                    isConnecting
                  }
                  onClick={() => setCaptureSource("playback")}
                >
                  <span className="source-btn-title">Internal Audio</span>
                  <span className="source-btn-sub">
                    {caps.supports_playback_capture
                      ? "Android 10+ Media Loopback"
                      : "Requires Android 10+"}
                  </span>
                </button>
                <button
                  type="button"
                  className={`source-btn ${captureSource === "mic" ? "selected" : ""}`}
                  disabled={hubTelemetry.is_broadcasting || isConnecting}
                  onClick={() => setCaptureSource("mic")}
                >
                  <span className="source-btn-title">Microphone</span>
                  <span className="source-btn-sub">Works with any app / API 24+</span>
                </button>
              </div>

              <div className="trim-control">
                <div className="trim-header">
                  <span>Global Sync Trim (All Nodes)</span>
                  <span>{trimMs > 0 ? `+${trimMs}` : trimMs} ms</span>
                </div>
                <input
                  className="trim-slider"
                  type="range"
                  min={-50}
                  max={50}
                  step={1}
                  value={trimMs}
                  disabled={!hubTelemetry.is_broadcasting}
                  onChange={(e) => handleTrimChange(Number(e.target.value))}
                />
              </div>

              <p className="hint-note">
                Tip: Unrooted Android cannot mute third-party speaker audio while capturing it. Use
                wired/BT headphones or silence media volume (if pre-volume tap) to avoid room echo.
              </p>
            </div>
          </section>

          {hubTelemetry.clients.length > 0 && (
            <section className="panel-card">
              <div className="panel-header-row">
                <span className="panel-title">Connected Listeners</span>
                <span className="panel-toggle-meta">{hubTelemetry.clients.length} active</span>
              </div>
              <div className="hub-list">
                {hubTelemetry.clients.map((c) => (
                  <div key={c.id} className="hub-item">
                    <div>
                      <div className="hub-item-name">{c.ip}</div>
                      <div className="hub-item-meta">
                        Headroom {c.headroom_ms.toFixed(0)} ms · Healed {c.drops_recovered} · Lost{" "}
                        {c.drops_unrecovered}
                      </div>
                    </div>
                    <span className="hub-role-tag">{c.late ? "Late" : "Synced"}</span>
                  </div>
                ))}
              </div>
            </section>
          )}

          <footer className="action-footer">
            <button
              type="button"
              onClick={handleHubToggle}
              disabled={isConnecting}
              className={`connect-btn ${hubTelemetry.is_broadcasting ? "disconnect" : "connect"}`}
            >
              {isConnecting && <span className="btn-spinner" aria-hidden="true" />}
              <span>
                {isConnecting
                  ? "REQUESTING PERMISSION..."
                  : hubTelemetry.is_broadcasting
                    ? "STOP BROADCAST"
                    : "START SHARE AUDIO"}
              </span>
            </button>
          </footer>
        </>
      )}
    </main>
  );
}

export default App;
