import { useState, useEffect } from "react";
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
  drops_unrecovered: number;
  underruns: number;
}

function App() {
  const [isConnected, setIsConnected] = useState(false);
  const [hubIp, setHubIp] = useState("");
  const [trimMs, setTrimMs] = useState(0);
  const [telemetry, setTelemetry] = useState<SyncTelemetry>({
    status: "Ready to Connect",
    alpha: 1.0,
    theta: 0.0,
    latency: 0.0,
    buffer_ms: 95.0,
    drops_recovered: 0,
    drops_unrecovered: 0,
    underruns: 0,
  });

  useEffect(() => {
    const setupListener = async () => {
      const unlisten = await listen<SyncTelemetry>("sync-update", (event) => {
        setTelemetry(event.payload);
      });
      return unlisten;
    };

    let unlistenFn: () => void;
    setupListener().then((fn) => {
      unlistenFn = fn;
    });
    return () => {
      if (unlistenFn) unlistenFn();
    };
  }, []);

  async function handleToggle() {
    if (isConnected) {
      await invoke("disconnect");
      setIsConnected(false);
      setTelemetry((prev) => ({ ...prev, status: "Disconnected." }));
    } else {
      try {
        await invoke("connect_to_hub", {
          hubIp: hubIp.trim() ? hubIp.trim() : null,
        });
        setIsConnected(true);
      } catch (e) {
        setTelemetry((prev) => ({ ...prev, status: `Error: ${e}` }));
      }
    }
  }

  async function handleTrimChange(val: number) {
    setTrimMs(val);
    await invoke("set_local_trim", { trimMs: val });
  }

  return (
    <div style={{ backgroundColor: "#0A0A0A", color: "#E0E0E0", minHeight: "100vh", display: "flex", flexDirection: "column", padding: "20px", fontFamily: "sans-serif" }}>
      <div style={{ textAlign: "center", marginTop: "24px", marginBottom: "24px" }}>
        <h1 style={{ margin: 0, color: "#FFFFFF", fontSize: "30px" }}>Audio Node</h1>
        <p style={{ color: "#4CAF50", marginTop: "4px", fontWeight: "bold", fontSize: "13px" }}>UNIVERSAL MULTI-SPEAKER SYNC</p>
      </div>

      <div style={{ backgroundColor: "#1A1A1A", padding: "18px", borderRadius: "14px", marginBottom: "16px" }}>
        <label style={{ display: "block", fontSize: "11px", color: "#888", textTransform: "uppercase", marginBottom: "6px" }}>
          Hub IP (Leave Blank for Auto LAN / Hotspot Discovery)
        </label>
        <input
          type="text"
          disabled={isConnected}
          placeholder="Auto-Discover (e.g. 192.168.1.50)"
          value={hubIp}
          onChange={(e) => setHubIp(e.target.value)}
          style={{
            width: "100%",
            boxSizing: "border-box",
            backgroundColor: "#111",
            color: "#FFF",
            border: "1px solid #333",
            borderRadius: "8px",
            padding: "10px 12px",
            fontSize: "14px",
            fontFamily: "monospace",
          }}
        />
      </div>

      <div style={{ backgroundColor: "#1A1A1A", padding: "20px", borderRadius: "16px", boxShadow: "0 8px 16px rgba(0,0,0,0.5)", marginBottom: "18px" }}>
        <h2 style={{ margin: "0 0 14px 0", fontSize: "13px", color: "#888", textTransform: "uppercase", letterSpacing: "1px" }}>Network Telemetry</h2>

        <div style={{ display: "flex", flexDirection: "column", gap: "11px", fontSize: "14px" }}>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #2D2D2D", paddingBottom: "8px" }}>
            <span style={{ color: "#AAA" }}>Status</span>
            <span style={{ color: "#FFF", fontWeight: "bold", textAlign: "right" }}>{telemetry.status}</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #2D2D2D", paddingBottom: "8px" }}>
            <span style={{ color: "#AAA" }}>Clock Skew (α)</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.alpha.toFixed(7)}</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #2D2D2D", paddingBottom: "8px" }}>
            <span style={{ color: "#AAA" }}>Base Offset (θ)</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.theta.toFixed(2)} µs</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #2D2D2D", paddingBottom: "8px" }}>
            <span style={{ color: "#AAA" }}>Network RTT/2 · Buffer</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.latency.toFixed(2)} ms · {telemetry.buffer_ms.toFixed(0)} ms</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between" }}>
            <span style={{ color: "#AAA" }}>FEC Fixed / Lost / Underruns</span>
            <span style={{ color: "#81C784", fontFamily: "monospace" }}>
              {telemetry.drops_recovered} / {telemetry.drops_unrecovered} / {telemetry.underruns}
            </span>
          </div>
        </div>
      </div>

      <div style={{ backgroundColor: "#1A1A1A", padding: "16px 20px", borderRadius: "14px", marginBottom: "18px" }}>
        <div style={{ display: "flex", justifyContent: "space-between", fontSize: "12px", color: "#AAA", marginBottom: "6px" }}>
          <span>Fine Sync Trim (- = Earlier, + = Later)</span>
          <span style={{ fontFamily: "monospace", color: "#FFF" }}>{trimMs >= 0 ? `+${trimMs.toFixed(1)}` : trimMs.toFixed(1)} ms</span>
        </div>
        <input
          type="range"
          min={-50}
          max={50}
          step={0.5}
          value={trimMs}
          onChange={(e) => handleTrimChange(parseFloat(e.target.value))}
          style={{ width: "100%" }}
        />
      </div>

      <button
        onClick={handleToggle}
        style={{
          marginTop: "auto",
          marginBottom: "12px",
          backgroundColor: isConnected ? "#D32F2F" : "#388E3C",
          color: "white",
          border: "none",
          padding: "18px",
          borderRadius: "12px",
          fontSize: "17px",
          fontWeight: "900",
          letterSpacing: "1px",
          boxShadow: "0 4px 12px rgba(0,0,0,0.3)",
        }}
      >
        {isConnected ? "DISCONNECT" : "CONNECT & SYNC"}
      </button>
    </div>
  );
}

export default App;
