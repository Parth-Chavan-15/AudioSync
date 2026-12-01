import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

interface ClientData {
  id: number;
  ip: string;
  last_seen: number;
  underruns: number;
  drops_recovered: number;
  drops_unrecovered: number;
  headroom_ms: number;
  trim_ms: number;
  buffer_ms: number;
}

interface HubStats {
  buffer_ms: number;
  fec_mode: string;
  packet_bytes: number;
}

interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
}

type LatencyProfile = "ultra_low" | "balanced" | "party";

function App() {
  const [status, setStatus] = useState("System Idle");
  const [isLive, setIsLive] = useState(false);
  const [clients, setClients] = useState<Record<number, ClientData & { ui_ts: number }>>({});
  const [devices, setDevices] = useState<AudioDeviceInfo[]>([]);
  const [hubIps, setHubIps] = useState<string[]>([]);
  const [captureId, setCaptureId] = useState<string>("default");
  const [localRenderId, setLocalRenderId] = useState<string>("none");
  const [localTrimMs, setLocalTrimMs] = useState<number>(0);
  const [profile, setProfile] = useState<LatencyProfile>("balanced");
  const [compactFec, setCompactFec] = useState<boolean>(false);
  const [hubStats, setHubStats] = useState<HubStats>({
    buffer_ms: 95,
    fec_mode: "HiFi PCM16 + 2x-FEC",
    packet_bytes: 0,
  });

  async function refreshDevicesAndIps() {
    try {
      const [devs, ips] = await Promise.all([
        invoke<AudioDeviceInfo[]>("list_audio_devices"),
        invoke<string[]>("list_hub_ips"),
      ]);
      setDevices(devs);
      setHubIps(ips);
    } catch {
      // ignore on startup retry
    }
  }

  useEffect(() => {
    refreshDevicesAndIps();

    const unlistenPing = listen<ClientData>("client-ping", (event) => {
      setClients((prev) => ({
        ...prev,
        [event.payload.id]: {
          ...event.payload,
          ui_ts: Date.now(),
        },
      }));
    });

    const unlistenStats = listen<HubStats>("hub-stats", (event) => {
      setHubStats(event.payload);
    });

    const cleanupInterval = setInterval(() => {
      const now = Date.now();
      setClients((prev) => {
        const next = { ...prev };
        let changed = false;
        for (const [id, data] of Object.entries(next)) {
          if (now - data.ui_ts > 4000) {
            delete next[Number(id)];
            changed = true;
          }
        }
        return changed ? next : prev;
      });
    }, 1000);

    return () => {
      unlistenPing.then((fn) => fn());
      unlistenStats.then((fn) => fn());
      clearInterval(cleanupInterval);
    };
  }, []);

  async function handleBroadcastToggle() {
    if (isLive) {
      const response = await invoke<string>("stop_broadcast");
      setStatus(response);
      setIsLive(false);
    } else {
      try {
        const response = await invoke<string>("start_broadcast", {
          captureDeviceId: captureId,
          localRenderDeviceId: localRenderId === "none" ? null : localRenderId,
          latencyProfile: profile,
        });
        setStatus(response);
        setIsLive(true);
      } catch (e) {
        setStatus(`Error: ${e}`);
      }
    }
  }

  async function handleProfileChange(next: LatencyProfile) {
    setProfile(next);
    const bufUs = await invoke<number>("set_latency_profile", { profile: next });
    setHubStats((prev) => ({ ...prev, buffer_ms: bufUs / 1000 }));
  }

  async function handleCompactToggle(next: boolean) {
    setCompactFec(next);
    await invoke("set_compact_fec", { enabled: next });
  }

  async function handleNodeTrim(clientId: number, trimMs: number) {
    if (clientId === 0) {
      setLocalTrimMs(trimMs);
    } else {
      setClients((prev) =>
        prev[clientId] ? { ...prev, [clientId]: { ...prev[clientId], trim_ms: trimMs } } : prev
      );
    }
    await invoke("set_node_trim", { clientId, trimMs });
  }

  return (
    <div style={{ backgroundColor: "#121212", color: "#E0E0E0", minHeight: "100vh", padding: "28px", fontFamily: "Segoe UI, sans-serif" }}>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "flex-end", borderBottom: "1px solid #2A2A2A", paddingBottom: "16px", marginBottom: "22px" }}>
        <div>
          <h1 style={{ margin: 0, color: "#FFFFFF", fontSize: "26px" }}>Master Audio Hub</h1>
          <p style={{ color: "#888", margin: "4px 0 0 0", fontSize: "13px" }}>
            Sub-Millisecond Synchronized Multi-Device Audio · Adaptive FEC Engine
          </p>
        </div>
        <div style={{ textAlign: "right" }}>
          <div style={{ fontSize: "11px", color: "#888", textTransform: "uppercase" }}>Hub LAN / Hotspot IPs</div>
          <div style={{ fontSize: "13px", fontFamily: "monospace", color: "#81C784", marginTop: "3px" }}>
            {hubIps.length > 0 ? hubIps.join(" · ") : "Detecting..."}
          </div>
        </div>
      </div>

      <div style={{ backgroundColor: "#1E1E1E", padding: "22px", borderRadius: "12px", boxShadow: "0 4px 10px rgba(0,0,0,0.35)", marginBottom: "20px" }}>
        <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: "16px", marginBottom: "18px" }}>
          <div>
            <label style={{ display: "block", fontSize: "11px", color: "#999", textTransform: "uppercase", marginBottom: "6px" }}>
              Audio Capture Source (System or Virtual Sink)
            </label>
            <select
              disabled={isLive}
              value={captureId}
              onChange={(e) => setCaptureId(e.target.value)}
              style={{ width: "100%", padding: "9px", backgroundColor: "#262626", color: "#FFF", border: "1px solid #3A3A3A", borderRadius: "6px" }}
            >
              <option value="default">Windows Default Output (Phones-Only / Hardware Mute)</option>
              {devices.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name} {d.is_default ? "(Default)" : ""}
                </option>
              ))}
            </select>
          </div>

          <div>
            <label style={{ display: "block", fontSize: "11px", color: "#999", textTransform: "uppercase", marginBottom: "6px" }}>
              Synced Local PC Output (Requires Virtual Capture Sink)
            </label>
            <select
              disabled={isLive}
              value={localRenderId}
              onChange={(e) => setLocalRenderId(e.target.value)}
              style={{ width: "100%", padding: "9px", backgroundColor: "#262626", color: "#FFF", border: "1px solid #3A3A3A", borderRadius: "6px" }}
            >
              <option value="none">Disabled (Broadcast to Mobile Nodes Only)</option>
              {devices.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name} {d.is_default ? "(Default)" : ""}
                </option>
              ))}
            </select>
          </div>
        </div>

        {localRenderId !== "none" && (
          <div style={{ backgroundColor: "#252525", padding: "10px 14px", borderRadius: "8px", marginBottom: "16px", display: "flex", alignItems: "center", justifyContent: "space-between", gap: "16px" }}>
            <span style={{ fontSize: "12px", color: "#BBB" }}>
              Local PC Speaker Trim ({localTrimMs >= 0 ? `+${localTrimMs.toFixed(1)}` : localTrimMs.toFixed(1)} ms)
            </span>
            <input
              type="range"
              min={-50}
              max={50}
              step={0.5}
              value={localTrimMs}
              onChange={(e) => handleNodeTrim(0, parseFloat(e.target.value))}
              style={{ flex: 1 }}
            />
          </div>
        )}

        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", justifyContent: "space-between", gap: "14px", marginBottom: "18px" }}>
          <div style={{ display: "flex", gap: "8px" }}>
            {(
              [
                ["ultra_low", "Ultra-Low (35–250ms)"],
                ["balanced", "Balanced (75–250ms)"],
                ["party", "2.4GHz Party (180–280ms)"],
              ] as [LatencyProfile, string][]
            ).map(([key, label]) => (
              <button
                key={key}
                onClick={() => handleProfileChange(key)}
                style={{
                  backgroundColor: profile === key ? "#1565C0" : "#2A2A2A",
                  color: "#FFF",
                  border: profile === key ? "1px solid #42A5F5" : "1px solid #3A3A3A",
                  padding: "7px 12px",
                  borderRadius: "6px",
                  fontSize: "12px",
                  cursor: "pointer",
                }}
              >
                {label}
              </button>
            ))}
          </div>

          <label style={{ display: "flex", alignItems: "center", gap: "8px", fontSize: "12px", color: "#CCC", cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={compactFec}
              onChange={(e) => handleCompactToggle(e.target.checked)}
            />
            Force 3x-FEC Hotspot Compact (&lt;600B packets)
          </label>
        </div>

        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "20px", borderTop: "1px solid #2A2A2A", paddingTop: "16px" }}>
          <div style={{ display: "flex", alignItems: "center", gap: "18px" }}>
            <button
              onClick={handleBroadcastToggle}
              style={{
                backgroundColor: isLive ? "#D32F2F" : "#2E7D32",
                color: "white",
                border: "none",
                padding: "11px 22px",
                borderRadius: "6px",
                fontSize: "15px",
                fontWeight: "bold",
                cursor: "pointer",
              }}
            >
              {isLive ? "STOP BROADCAST" : "START AUDIO BROADCAST"}
            </button>
            <div style={{ display: "flex", flexDirection: "column" }}>
              <span style={{ fontSize: "11px", color: "#888" }}>STATUS</span>
              <span style={{ fontSize: "14px", color: isLive ? "#4CAF50" : "#E0E0E0", fontWeight: 500 }}>{status}</span>
            </div>
          </div>

          <div style={{ textAlign: "right", fontSize: "12px", fontFamily: "monospace", color: "#AAA" }}>
            <div>Buf: <strong style={{ color: "#FFF" }}>{hubStats.buffer_ms.toFixed(1)} ms</strong></div>
            <div>{hubStats.fec_mode} {hubStats.packet_bytes > 0 ? `(${hubStats.packet_bytes} B)` : ""}</div>
          </div>
        </div>
      </div>

      <div>
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: "10px" }}>
          <h2 style={{ margin: 0, color: "#AAA", fontSize: "14px", textTransform: "uppercase", letterSpacing: "1px" }}>
            Connected Mobile Nodes ({Object.keys(clients).length})
          </h2>
          <button
            onClick={refreshDevicesAndIps}
            style={{ backgroundColor: "#262626", color: "#BBB", border: "1px solid #3A3A3A", padding: "4px 10px", borderRadius: "5px", fontSize: "11px", cursor: "pointer" }}
          >
            Refresh Devices & IPs
          </button>
        </div>

        <div style={{ backgroundColor: "#1E1E1E", padding: "16px", borderRadius: "12px", minHeight: "90px" }}>
          {Object.keys(clients).length === 0 ? (
            <p style={{ color: "#666", textAlign: "center", fontStyle: "italic", margin: "24px 0", fontSize: "13px" }}>
              No active connections detected... Tap CONNECT & SYNC on any phone on the same Wi-Fi or Hotspot.
            </p>
          ) : (
            <ul style={{ listStyle: "none", padding: 0, margin: 0 }}>
              {Object.values(clients).map((c) => (
                <li key={c.id} style={{ backgroundColor: "#262626", padding: "12px 16px", borderRadius: "8px", marginBottom: "10px", borderLeft: "4px solid #4CAF50" }}>
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                    <span style={{ fontWeight: "bold", color: "#FFF", fontFamily: "monospace", fontSize: "14px" }}>{c.ip}</span>
                    <span style={{ fontSize: "12px", fontFamily: "monospace", color: "#AAA" }}>
                      Margin: {c.headroom_ms.toFixed(1)} ms · FEC Rec: {c.drops_recovered} · Underruns: {c.underruns}
                    </span>
                    <span style={{ color: "#4CAF50", fontSize: "12px", fontWeight: "bold" }}>● SYNCED</span>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: "12px", marginTop: "8px" }}>
                    <span style={{ fontSize: "11px", color: "#999", width: "130px" }}>
                      Sync Trim ({c.trim_ms >= 0 ? `+${c.trim_ms.toFixed(1)}` : c.trim_ms.toFixed(1)} ms)
                    </span>
                    <input
                      type="range"
                      min={-50}
                      max={50}
                      step={0.5}
                      value={c.trim_ms}
                      onChange={(e) => handleNodeTrim(c.id, parseFloat(e.target.value))}
                      style={{ flex: 1 }}
                    />
                  </div>
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>
    </div>
  );
}

export default App;
