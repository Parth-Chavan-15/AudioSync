import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import "./App.css";

interface ClientData {
  id: number;
  ip: string;
  last_seen: number;
  drops_recovered: number;
  drops_unrecovered: number;
  underruns: number;
  headroom_us: number;
  buffer_us: number;
  buffer_ms: number;
  late: boolean;
}

interface ClientsSnapshot {
  clients: ClientData[];
  buffer_us: number;
  buffer_ms: number;
  fec_mode: string;
  rms: number;
  is_live: boolean;
  capture_device: string;
  mirror_status: string;
  port_8080_ok: boolean;
  port_8080_error: string | null;
}

interface BroadcastStateEvent {
  is_live: boolean;
  status: string;
}

interface AdapterIpInfo {
  name: string;
  ip: string;
  is_hotspot_or_lan: boolean;
}

interface HubPreflight {
  ipv4_addresses: AdapterIpInfo[];
  port_8080_ok: boolean;
  port_8080_error: string | null;
  capture_device: string;
  mirror_status: string;
  is_live: boolean;
}

function App() {
  const [status, setStatus] = useState("System Idle");
  const [isLive, setIsLive] = useState(false);
  const [isToggling, setIsToggling] = useState(false);
  const [copiedIp, setCopiedIp] = useState<string | null>(null);
  const [clients, setClients] = useState<ClientData[]>([]);
  const [hubStats, setHubStats] = useState({
    buffer_ms: 100,
    fec_mode: "Auto HiFi PCM16 + FEC",
    rms: 0,
  });
  const [preflight, setPreflight] = useState<HubPreflight>({
    ipv4_addresses: [],
    port_8080_ok: true,
    port_8080_error: null,
    capture_device: "Detecting default playback device...",
    mirror_status: "Checking...",
    is_live: false,
  });

  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const rmsRef = useRef<number>(0);
  const isLiveRef = useRef<boolean>(false);

  async function refreshPreflight() {
    try {
      const info = await invoke<HubPreflight>("get_hub_preflight");
      setPreflight(info);
      setIsLive(info.is_live);
      isLiveRef.current = info.is_live;
    } catch {
      // Ignore transient startup invocation failures
    }
  }

  useEffect(() => {
    let cancelled = false;
    const unlisteners: UnlistenFn[] = [];

    const register = async () => {
      const u1 = await listen<ClientsSnapshot>("clients-snapshot", (event) => {
        if (cancelled) return;
        const p = event.payload;
        setClients(p.clients);
        setHubStats({
          buffer_ms: p.buffer_ms,
          fec_mode: p.fec_mode,
          rms: p.rms,
        });
        rmsRef.current = p.rms;
        setIsLive(p.is_live);
        isLiveRef.current = p.is_live;
        setPreflight((prev) => ({
          ...prev,
          is_live: p.is_live,
          port_8080_ok: p.port_8080_ok,
          port_8080_error: p.port_8080_error,
          capture_device: p.capture_device || prev.capture_device,
          mirror_status: p.mirror_status || prev.mirror_status,
        }));
      });
      if (cancelled) {
        u1();
      } else {
        unlisteners.push(u1);
      }

      const u2 = await listen<BroadcastStateEvent>("broadcast-state", (event) => {
        if (cancelled) return;
        setIsLive(event.payload.is_live);
        isLiveRef.current = event.payload.is_live;
        setStatus(event.payload.status);
        if (!event.payload.is_live) {
          rmsRef.current = 0;
        }
        void refreshPreflight();
      });
      if (cancelled) {
        u2();
      } else {
        unlisteners.push(u2);
      }

      const u3 = await listen<string>("hub-preflight-error", (event) => {
        if (cancelled) return;
        setPreflight((prev) => ({
          ...prev,
          port_8080_ok: false,
          port_8080_error: event.payload,
        }));
      });
      if (cancelled) {
        u3();
      } else {
        unlisteners.push(u3);
      }
    };

    void register();
    void refreshPreflight();

    return () => {
      cancelled = true;
      for (const fn of unlisteners) {
        fn();
      }
    };
  }, []);

  // 60 fps Canvas RMS waveform meter (zero React state churn)
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const barCount = 48;
    const bars = new Float32Array(barCount);
    let smoothLevel = 0;
    let peakHold = 0;
    let animId = 0;
    let phase = 0;
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

    const render = () => {
      const dpr = window.devicePixelRatio || 1;
      const rect = canvas.getBoundingClientRect();
      const targetW = Math.max(1, Math.floor(rect.width * dpr));
      const targetH = Math.max(1, Math.floor(rect.height * dpr));
      if (canvas.width !== targetW || canvas.height !== targetH) {
        canvas.width = targetW;
        canvas.height = targetH;
      }

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      const w = rect.width;
      const h = rect.height;
      ctx.clearRect(0, 0, w, h);

      const targetRms = isLiveRef.current ? Math.min(1, Math.max(0, rmsRef.current * 2.4)) : 0;
      smoothLevel = smoothLevel * 0.78 + targetRms * 0.22;
      peakHold = Math.max(peakHold * 0.985, smoothLevel);
      phase += reducedMotion ? 0 : 0.14;

      // Centerline grid
      ctx.strokeStyle = "rgba(148, 163, 184, 0.12)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(0, h * 0.5);
      ctx.lineTo(w, h * 0.5);
      ctx.stroke();

      const gap = 3;
      const barW = Math.max(2, (w - gap * (barCount - 1)) / barCount);
      const grad = ctx.createLinearGradient(0, h, 0, 0);
      grad.addColorStop(0, "#06b6d4");
      grad.addColorStop(0.65, "#22d3ee");
      grad.addColorStop(1, "#34d399");

      for (let i = 0; i < barCount; i++) {
        const wave = reducedMotion
          ? 1
          : 0.55 + 0.45 * Math.sin(phase + i * 0.34) * Math.cos(phase * 0.45 - i * 0.17);
        const targetBar = isLiveRef.current
          ? Math.max(0.05, smoothLevel * (0.45 + 0.55 * wave))
          : 0.04;
        bars[i] = bars[i] * 0.72 + targetBar * 0.28;

        const barH = Math.max(3, bars[i] * (h - 10));
        const x = i * (barW + gap);
        const y = (h - barH) * 0.5;
        ctx.fillStyle = isLiveRef.current ? grad : "rgba(100, 116, 139, 0.35)";
        ctx.beginPath();
        ctx.roundRect(x, y, barW, barH, 2);
        ctx.fill();
      }

      if (isLiveRef.current && peakHold > 0.02) {
        const peakY = h * 0.5 - peakHold * (h * 0.44);
        ctx.strokeStyle = "rgba(52, 211, 153, 0.45)";
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(0, peakY);
        ctx.lineTo(w, peakY);
        ctx.stroke();
      }

      animId = requestAnimationFrame(render);
    };

    animId = requestAnimationFrame(render);
    return () => cancelAnimationFrame(animId);
  }, []);

  async function handleBroadcastToggle() {
    if (isToggling) return;
    setIsToggling(true);
    try {
      if (isLive) {
        const response = await invoke<string>("stop_broadcast");
        setStatus(response);
        setIsLive(false);
        isLiveRef.current = false;
      } else {
        setStatus("Initializing WASAPI loopback...");
        const response = await invoke<string>("start_broadcast");
        setStatus(response);
        setIsLive(true);
        isLiveRef.current = true;
      }
      await refreshPreflight();
    } catch (e) {
      setStatus(`Error: ${String(e)}`);
      setIsLive(false);
      isLiveRef.current = false;
    } finally {
      setIsToggling(false);
    }
  }

  async function handleCopyIp(ip: string) {
    try {
      await navigator.clipboard.writeText(ip);
      setCopiedIp(ip);
      setTimeout(() => setCopiedIp((cur) => (cur === ip ? null : cur)), 1500);
    } catch {
      // Clipboard may be unavailable
    }
  }

  const rmsDb =
    hubStats.rms > 1e-4 ? `${(20 * Math.log10(hubStats.rms)).toFixed(1)} dBFS` : "-∞ dBFS";

  return (
    <div className="hub-shell">
      <header className="hub-header">
        <div className="brand-wrap">
          <div className="brand-badge" aria-hidden="true">
            <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
              <path d="M12 3v18" />
              <path d="M8 7v10" />
              <path d="M16 7v10" />
              <path d="M4 10v4" />
              <path d="M20 10v4" />
            </svg>
          </div>
          <div>
            <h1 className="brand-title">AudioSync Hub</h1>
            <p className="brand-subtitle">
              Zero-Config Sub-Millisecond Multi-Device Broadcast Engine
            </p>
          </div>
        </div>

        <div className="header-actions">
          <span className={`live-pill ${isLive ? "is-live" : ""}`}>
            <span className="live-dot" />
            {isLive ? "Live" : "Idle"}
          </span>
          <button
            type="button"
            className="ghost-btn"
            onClick={() => void refreshPreflight()}
          >
            Refresh Preflight
          </button>
        </div>
      </header>

      {!preflight.port_8080_ok && preflight.port_8080_error && (
        <div className="alert-banner" role="alert">
          <span>
            <strong>Port 8080 Error:</strong> {preflight.port_8080_error}
          </span>
        </div>
      )}

      <section className="hero-card">
        <div className="hero-top">
          <div className="hero-control">
            <button
              type="button"
              onClick={() => void handleBroadcastToggle()}
              disabled={isToggling}
              className={`hero-btn ${isLive ? "is-live" : ""}`}
            >
              {isToggling
                ? "Working..."
                : isLive
                  ? "Stop Broadcast"
                  : "Start Audio Broadcast"}
            </button>

            <div className="status-block">
              <span className="status-label">Broadcast Status</span>
              <span
                className={`status-text ${status.startsWith("Error:") ? "is-error" : ""}`}
              >
                {status}
              </span>
            </div>
          </div>
        </div>

        <div className="telemetry-strip">
          <div className="metric-chip">
            <span className="metric-label">Target Buffer</span>
            <span className="metric-value cyan">{hubStats.buffer_ms.toFixed(0)} ms</span>
          </div>
          <div className="metric-chip">
            <span className="metric-label">FEC & Codec</span>
            <span className="metric-value">{hubStats.fec_mode}</span>
          </div>
          <div className="metric-chip">
            <span className="metric-label">Active Nodes</span>
            <span className="metric-value">{clients.length}</span>
          </div>
          <div className="metric-chip">
            <span className="metric-label">Capture Level</span>
            <span className="metric-value">{isLive ? rmsDb : "Muted"}</span>
          </div>
        </div>

        <div className="meter-wrap">
          <div className="meter-head">
            <span className="meter-title">Master Output RMS Waveform</span>
            <span className="meter-rms">
              {isLive ? `${(hubStats.rms * 100).toFixed(0)}% RMS` : "Standby"}
            </span>
          </div>
          <canvas ref={canvasRef} className="meter-canvas" />
        </div>
      </section>

      <div className="panels-grid">
        <section className="panel-card">
          <div className="panel-head">
            <h2 className="panel-title">Network &amp; Audio Preflight</h2>
            <span className={`badge ${preflight.port_8080_ok ? "badge-ok" : "badge-err"}`}>
              {preflight.port_8080_ok ? "UDP :8080 Ready" : "UDP :8080 Blocked"}
            </span>
          </div>

          <div className="preflight-grid">
            <div className="preflight-box">
              <span className="metric-label">Local LAN / Hotspot IPv4</span>
              {preflight.ipv4_addresses.length === 0 ? (
                <span className="preflight-sub">
                  No active non-loopback IPv4 adapter detected. Connect to Wi-Fi or enable Mobile Hotspot.
                </span>
              ) : (
                <div className="ip-list">
                  {preflight.ipv4_addresses.map((adapter) => (
                    <button
                      type="button"
                      key={`${adapter.name}-${adapter.ip}`}
                      className="ip-pill"
                      onClick={() => void handleCopyIp(adapter.ip)}
                      title={`Click to copy ${adapter.ip}`}
                    >
                      <span className="ip-mono">
                        {copiedIp === adapter.ip ? "Copied!" : adapter.ip}
                      </span>
                      <span className="ip-iface">{adapter.name}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>

            <div className="preflight-box">
              <span className="metric-label">Active WASAPI Capture Device</span>
              <span className="preflight-sub" style={{ color: "#eef4ff", fontWeight: 600 }}>
                {preflight.capture_device}
              </span>
              <span
                className={`badge ${
                  preflight.mirror_status.startsWith("Mirroring") ||
                  preflight.mirror_status.startsWith("Virtual sink detected")
                    ? "badge-cyan"
                    : "badge-ok"
                }`}
              >
                {preflight.mirror_status}
              </span>
            </div>
          </div>

          <div className="firewall-tip">
            <strong>Firewall &amp; Discovery Tip:</strong> Ensure your Wi-Fi or Windows Mobile
            Hotspot profile is set to <strong>Private</strong> (not Public), or allow inbound UDP
            ports <strong>8080</strong> &amp; <strong>8081</strong> in Windows Defender Firewall if
            phones cannot discover the Hub automatically.
          </div>
        </section>

        <section className="panel-card">
          <div className="panel-head">
            <h2 className="panel-title">Connected Devices ({clients.length})</h2>
            <span className="badge badge-cyan">8 Hz Live Snapshot</span>
          </div>

          {clients.length === 0 ? (
            <div className="empty-devices">
              No active receiver nodes detected yet. Open AudioSync Node on your phone or secondary
              PC on the same LAN/Hotspot.
            </div>
          ) : (
            <div className="devices-grid">
              {clients.map((c) => {
                const headroomMs = c.headroom_us / 1000;
                const fillPct = Math.max(
                  0,
                  Math.min(100, (headroomMs / Math.max(1, c.buffer_ms)) * 100),
                );
                const lowHeadroom = isLive && c.headroom_us <= 15_000;
                const statusBadge = c.late
                  ? { cls: "badge-err", label: "LATE / DROPPING" }
                  : lowHeadroom
                    ? { cls: "badge-warn", label: "LOW HEADROOM" }
                    : { cls: "badge-ok", label: "SYNCED" };

                return (
                  <article
                    key={c.id}
                    className={`device-card ${
                      c.late ? "is-late" : lowHeadroom ? "is-warn" : ""
                    }`}
                  >
                    <div className="device-top">
                      <div>
                        <div className="device-ip">{c.ip}</div>
                        <div className="device-id">
                          Node #{c.id.toString(16).slice(-6)} · {c.underruns} underruns
                        </div>
                      </div>
                      <span className={`badge ${statusBadge.cls}`}>{statusBadge.label}</span>
                    </div>

                    <div className="device-stats">
                      <div className="stat-cell">
                        <span className="stat-k">FEC Rec</span>
                        <span className="stat-v">{c.drops_recovered}</span>
                      </div>
                      <div className="stat-cell">
                        <span className="stat-k">Unrec Drops</span>
                        <span className="stat-v">{c.drops_unrecovered}</span>
                      </div>
                      <div className="stat-cell">
                        <span className="stat-k">Headroom</span>
                        <span className="stat-v">{headroomMs.toFixed(1)} ms</span>
                      </div>
                    </div>

                    <div
                      className="headroom-bar-track"
                      title={`Queue headroom ${headroomMs.toFixed(1)} ms / ${c.buffer_ms.toFixed(0)} ms target`}
                    >
                      <div
                        className="headroom-bar-fill"
                        style={{ width: `${fillPct}%` }}
                      />
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

export default App;
