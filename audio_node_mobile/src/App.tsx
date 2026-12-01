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
}

function App() {
  const [isConnected, setIsConnected] = useState(false);
  const [telemetry, setTelemetry] = useState<SyncTelemetry>({
    status: "Ready to Connect",
    alpha: 1.0,
    theta: 0.0,
    latency: 0.0,
    buffer_ms: 100.0,
    drops_recovered: 0,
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
        await invoke("connect_to_hub");
        setIsConnected(true);
      } catch (e) {
        setTelemetry((prev) => ({ ...prev, status: `Error: ${e}` }));
      }
    }
  }

  return (
    <div style={{ backgroundColor: "#0A0A0A", color: "#E0E0E0", minHeight: "100vh", display: "flex", flexDirection: "column", padding: "20px", fontFamily: "sans-serif" }}>
      <div style={{ textAlign: "center", marginTop: "40px", marginBottom: "36px" }}>
        <h1 style={{ margin: 0, color: "#FFFFFF", fontSize: "32px" }}>Audio Node</h1>
        <p style={{ color: "#4CAF50", marginTop: "5px", fontWeight: "bold", fontSize: "13px" }}>AUTOMATIC SINGLE-SPEAKER SYNC</p>
      </div>

      <div style={{ backgroundColor: "#1A1A1A", padding: "24px", borderRadius: "16px", boxShadow: "0 8px 16px rgba(0,0,0,0.5)", marginBottom: "30px" }}>
        <h2 style={{ margin: "0 0 18px 0", fontSize: "14px", color: "#888", textTransform: "uppercase", letterSpacing: "1px" }}>Network Telemetry</h2>

        <div style={{ display: "flex", flexDirection: "column", gap: "14px" }}>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #333", paddingBottom: "10px" }}>
            <span style={{ color: "#AAA" }}>Status</span>
            <span style={{ color: "#FFF", fontWeight: "bold", textAlign: "right" }}>{telemetry.status}</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #333", paddingBottom: "10px" }}>
            <span style={{ color: "#AAA" }}>Clock Skew (α)</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.alpha.toFixed(7)}</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #333", paddingBottom: "10px" }}>
            <span style={{ color: "#AAA" }}>Base Offset (θ)</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.theta.toFixed(2)} µs</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", borderBottom: "1px solid #333", paddingBottom: "10px" }}>
            <span style={{ color: "#AAA" }}>Avg Latency · Auto Buf</span>
            <span style={{ color: "#FFF", fontFamily: "monospace" }}>{telemetry.latency.toFixed(2)} ms · {telemetry.buffer_ms.toFixed(0)} ms</span>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between" }}>
            <span style={{ color: "#AAA" }}>FEC Packets Healed</span>
            <span style={{ color: "#81C784", fontFamily: "monospace" }}>{telemetry.drops_recovered}</span>
          </div>
        </div>
      </div>

      <button
        onClick={handleToggle}
        style={{
          marginTop: "auto",
          marginBottom: "20px",
          backgroundColor: isConnected ? "#D32F2F" : "#388E3C",
          color: "white",
          border: "none",
          padding: "20px",
          borderRadius: "12px",
          fontSize: "18px",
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
