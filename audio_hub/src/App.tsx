import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

interface ClientData {
  ip: string;
  last_seen: number;
}

function App() {
  const [status, setStatus] = useState("System Idle");
  const [isLive, setIsLive] = useState(false);
  const [clients, setClients] = useState<Record<string, number>>({});

  useEffect(() => {
    // Listen for UDP pings from the Rust backend
    const setupListener = async () => {
      const unlisten = await listen<ClientData>("client-ping", (event) => {
        setClients((prev) => ({
          ...prev,
          [event.payload.ip]: Date.now(),
        }));
      });
      return unlisten;
    };

    let unlistenFn: () => void;
    setupListener().then((fn) => { unlistenFn = fn; });

    // Clean up stale clients (if we haven't heard from them in 3 seconds, drop them)
    const cleanupInterval = setInterval(() => {
      const now = Date.now();
      setClients((prev) => {
        const next = { ...prev };
        let changed = false;
        for (const [ip, lastSeen] of Object.entries(next)) {
          if (now - lastSeen > 3000) {
            delete next[ip];
            changed = true;
          }
        }
        return changed ? next : prev;
      });
    }, 1000);

    return () => {
      if (unlistenFn) unlistenFn();
      clearInterval(cleanupInterval);
    };
  }, []);

  async function handleBroadcastToggle() {
    if (isLive) {
      const response = await invoke("stop_broadcast");
      setStatus(response as string);
      setIsLive(false);
    } else {
      try {
        const response = await invoke("start_broadcast");
        setStatus(response as string);
        setIsLive(true);
      } catch (e) {
        setStatus(`Error: Ensure Spotify/audio is actively playing.`);
      }
    }
  }

  return (
    <div style={{ backgroundColor: "#121212", color: "#E0E0E0", minHeight: "100vh", padding: "40px", fontFamily: "Segoe UI, sans-serif" }}>
      
      <div style={{ borderBottom: "1px solid #333", paddingBottom: "20px", marginBottom: "30px" }}>
        <h1 style={{ margin: 0, color: "#FFFFFF", fontSize: "28px" }}>Master Audio Hub</h1>
        <p style={{ color: "#888", marginTop: "5px" }}>Synchronization & Broadcast Engine</p>
      </div>

      <div style={{ backgroundColor: "#1E1E1E", padding: "30px", borderRadius: "12px", boxShadow: "0 4px 6px rgba(0,0,0,0.3)" }}>
        <h2 style={{ marginTop: 0, color: "#AAA", fontSize: "16px", textTransform: "uppercase", letterSpacing: "1px" }}>Engine Controls</h2>
        
        <div style={{ display: "flex", alignItems: "center", gap: "20px", marginTop: "20px" }}>
          <button 
            onClick={handleBroadcastToggle}
            style={{
              backgroundColor: isLive ? "#D32F2F" : "#388E3C",
              color: "white",
              border: "none",
              padding: "12px 24px",
              borderRadius: "6px",
              fontSize: "16px",
              fontWeight: "bold",
              cursor: "pointer",
            }}
          >
            {isLive ? "STOP BROADCAST" : "START AUDIO BROADCAST"}
          </button>
          
          <div style={{ display: "flex", flexDirection: "column" }}>
            <span style={{ fontSize: "12px", color: "#888" }}>SYSTEM STATUS</span>
            <span style={{ fontSize: "15px", color: isLive ? "#4CAF50" : "#E0E0E0", fontWeight: "500" }}>{status}</span>
          </div>
        </div>
      </div>

      <div style={{ marginTop: "40px" }}>
        <h2 style={{ color: "#AAA", fontSize: "16px", textTransform: "uppercase", letterSpacing: "1px" }}>Connected Devices</h2>
        <div style={{ backgroundColor: "#1E1E1E", padding: "20px", borderRadius: "12px", marginTop: "15px", minHeight: "100px" }}>
          
          {Object.keys(clients).length === 0 ? (
            <p style={{ color: "#666", textAlign: "center", fontStyle: "italic", margin: "30px 0" }}>No active connections detected...</p>
          ) : (
            <ul style={{ listStyle: "none", padding: 0, margin: 0 }}>
              {Object.keys(clients).map((ip) => (
                <li key={ip} style={{ backgroundColor: "#2A2A2A", padding: "12px 16px", borderRadius: "8px", marginBottom: "10px", display: "flex", justifyContent: "space-between", alignItems: "center", borderLeft: "4px solid #4CAF50" }}>
                  <span style={{ fontWeight: "bold", color: "#FFF", fontFamily: "monospace" }}>{ip}</span>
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