import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

interface ClientData {
  id: number;
  ip: string;
  last_seen: number;
  drops_recovered: number;
  drops_unrecovered: number;
  buffer_ms: number;
}

interface HubStats {
  buffer_ms: number;
  fec_mode: string;
}

function App() {
  const [status, setStatus] = useState("System Idle");
  const [isLive, setIsLive] = useState(false);
  const [clients, setClients] = useState<Record<number, ClientData & { ui_ts: number }>>({});
  const [hubStats, setHubStats] = useState<HubStats>({
    buffer_ms: 100,
    fec_mode: "Auto HiFi PCM16 + FEC",
  });

  useEffect(() => {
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
          if (now - data.ui_ts > 8000) {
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
        const response = await invoke<string>("start_broadcast");
        setStatus(response);
        setIsLive(true);
      } catch (e) {
        setStatus(`Error: ${e}`);
      }
    }
  }

  return (
    <div style={{ backgroundColor: "#121212", color: "#E0E0E0", minHeight: "100vh", padding: "36px", fontFamily: "Segoe UI, sans-serif" }}>
      <div style={{ borderBottom: "1px solid #2A2A2A", paddingBottom: "18px", marginBottom: "26px" }}>
        <h1 style={{ margin: 0, color: "#FFFFFF", fontSize: "28px" }}>Master Audio Hub</h1>
        <p style={{ color: "#888", marginTop: "5px" }}>Zero-Config Automatic Synchronization Engine</p>
      </div>

      <div style={{ backgroundColor: "#1E1E1E", padding: "26px", borderRadius: "12px", boxShadow: "0 4px 8px rgba(0,0,0,0.35)" }}>
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "20px" }}>
          <div style={{ display: "flex", alignItems: "center", gap: "20px" }}>
            <button
              onClick={handleBroadcastToggle}
              style={{
                backgroundColor: isLive ? "#D32F2F" : "#388E3C",
                color: "white",
                border: "none",
                padding: "13px 26px",
                borderRadius: "6px",
                fontSize: "15px",
                fontWeight: "bold",
                cursor: "pointer",
              }}
            >
              {isLive ? "STOP BROADCAST" : "START AUDIO BROADCAST"}
            </button>

            <div style={{ display: "flex", flexDirection: "column" }}>
              <span style={{ fontSize: "11px", color: "#888" }}>SYSTEM STATUS</span>
              <span style={{ fontSize: "15px", color: isLive ? "#4CAF50" : "#E0E0E0", fontWeight: 500 }}>{status}</span>
            </div>
          </div>

          <div style={{ textAlign: "right", fontSize: "12px", fontFamily: "monospace", color: "#AAA" }}>
            <div>Auto Buffer: <strong style={{ color: "#FFF" }}>{hubStats.buffer_ms.toFixed(0)} ms</strong></div>
            <div>{hubStats.fec_mode}</div>
          </div>
        </div>
      </div>

      <div style={{ marginTop: "32px" }}>
        <h2 style={{ color: "#AAA", fontSize: "15px", textTransform: "uppercase", letterSpacing: "1px" }}>
          Connected Devices ({Object.keys(clients).length})
        </h2>
        <div style={{ backgroundColor: "#1E1E1E", padding: "18px", borderRadius: "12px", marginTop: "12px", minHeight: "90px" }}>
          {Object.keys(clients).length === 0 ? (
            <p style={{ color: "#666", textAlign: "center", fontStyle: "italic", margin: "24px 0" }}>
              No active connections detected...
            </p>
          ) : (
            <ul style={{ listStyle: "none", padding: 0, margin: 0 }}>
              {Object.values(clients).map((c) => (
                <li
                  key={c.id}
                  style={{
                    backgroundColor: "#2A2A2A",
                    padding: "12px 16px",
                    borderRadius: "8px",
                    marginBottom: "10px",
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    borderLeft: "4px solid #4CAF50",
                  }}
                >
                  <span style={{ fontWeight: "bold", color: "#FFF", fontFamily: "monospace" }}>{c.ip}</span>
                  <span style={{ fontSize: "12px", fontFamily: "monospace", color: "#AAA" }}>
                    FEC Rec: {c.drops_recovered} · Buf: {c.buffer_ms.toFixed(0)} ms
                  </span>
                  <span style={{ color: "#4CAF50", fontSize: "13px", fontWeight: "bold" }}>● SYNCED</span>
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
