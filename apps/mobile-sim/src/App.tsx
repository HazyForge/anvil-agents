import React, { useEffect, useMemo, useState } from "react";
import { MobileSimController } from "./mobileCoreBridge";
import type { MobileChatSnapshot, SimScenarioId } from "./types";
import { DEVICE_PRESETS, IphoneBezel, type DevicePreset } from "./components/IphoneBezel";
import { PairingView } from "./components/PairingView";
import { ChatView } from "./components/ChatView";

export const App: React.FC = () => {
  const controller = useMemo(() => new MobileSimController(), []);
  const [snapshot, setSnapshot] = useState<MobileChatSnapshot | null>(null);
  const [scenario, setScenario] = useState<SimScenarioId>("ubuntu_leader_multi_host");
  const [devicePreset, setDevicePreset] = useState<DevicePreset>("iphone16pro");
  const [showKeyboard, setShowKeyboard] = useState(false);
  const [showInspector, setShowInspector] = useState(false);
  const [isPaired, setIsPaired] = useState(true);
  const [isPairing, setIsPairing] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);
  const [liveUrl, setLiveUrl] = useState("http://127.0.0.1:4180");

  useEffect(() => {
    let unsub: (() => void) | null = null;
    void controller.init().then((initial) => {
      setSnapshot(initial);
      unsub = controller.subscribe((next) => setSnapshot(next));
    });
    return () => {
      if (unsub) unsub();
    };
  }, [controller]);

  const selectScenario = (next: SimScenarioId) => {
    setScenario(next);
    setPairError(null);
    if (next === "live") {
      setIsPaired(true);
      void controller.connectLive(liveUrl, "");
    } else if (next === "pairing") {
      setIsPaired(false);
      controller.loadScenario("pairing");
    } else {
      setIsPaired(true);
      controller.loadScenario(next);
    }
  };

  return (
    <div className="sim-shell">
      <aside className="sim-panel">
        <div className="sim-brand">
          <span className="sim-badge">WASM CORE</span>
          <h1>Anvil Mobile Simulator</h1>
          <p>
            Powered directly by Rust <code>anvil-mobile-core</code> (same{" "}
            <code>MobileChatStore</code> reducer &amp; snapshot schema used by SwiftUI via UniFFI).
          </p>
        </div>

        <div className="sim-section">
          <div className="sim-section-title">Live Daemon Connection</div>
          <input
            className="sim-input"
            value={liveUrl}
            onChange={(e) => setLiveUrl(e.target.value)}
            placeholder="http://127.0.0.1:4180"
          />
          <button
            type="button"
            className={`sim-btn ${scenario === "live" ? "active" : ""}`}
            onClick={() => selectScenario("live")}
          >
            Connect Live (Loopback / LAN)
          </button>
        </div>

        <div className="sim-section">
          <div className="sim-section-title">Interactive UI Scenarios</div>
          {(
            [
              ["ubuntu_leader_multi_host", "Ubuntu Leader + Arch Online"],
              ["arch_follower_active", "Arch Follower + Thinking"],
              ["failed_send_retry", "Failed Send + Retry"],
              ["auth_revoked", "Auth Revoked (401)"],
              ["pairing", "Pairing Screen"],
            ] as [SimScenarioId, string][]
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={`sim-btn ${scenario === id ? "active" : ""}`}
              onClick={() => selectScenario(id)}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="sim-section">
          <div className="sim-section-title">Inject Rust Activity Event</div>
          <div className="sim-pill-grid">
            <button
              type="button"
              className="sim-mini-btn"
              onClick={() => controller.injectMockActivity({ state: "idle" })}
            >
              Idle
            </button>
            <button
              type="button"
              className="sim-mini-btn"
              onClick={() => controller.injectMockActivity({ state: "buffering", count: 2 })}
            >
              Buffering
            </button>
            <button
              type="button"
              className="sim-mini-btn"
              onClick={() =>
                controller.injectMockActivity({
                  state: "thinking",
                  summary: "Running cargo test on archlinux",
                })
              }
            >
              Thinking
            </button>
            <button
              type="button"
              className="sim-mini-btn"
              onClick={() => controller.injectMockActivity({ state: "composing" })}
            >
              Composing
            </button>
          </div>
        </div>

        <div className="sim-section">
          <div className="sim-section-title">Device Frame</div>
          <select
            className="sim-select"
            value={devicePreset}
            onChange={(e) => setDevicePreset(e.target.value as DevicePreset)}
          >
            {Object.entries(DEVICE_PRESETS).map(([k, v]) => (
              <option key={k} value={k}>
                {v.label}
              </option>
            ))}
          </select>
          <label className="sim-toggle">
            <input
              type="checkbox"
              checked={showKeyboard}
              onChange={(e) => setShowKeyboard(e.target.checked)}
            />
            <span>Show iOS software keyboard</span>
          </label>
          <label className="sim-toggle">
            <input
              type="checkbox"
              checked={showInspector}
              onChange={(e) => setShowInspector(e.target.checked)}
            />
            <span>Inspect raw Rust WASM snapshot</span>
          </label>
        </div>
      </aside>

      <main className="sim-stage">
        <IphoneBezel preset={devicePreset} showKeyboard={showKeyboard}>
          {!snapshot ? (
            <div className="ios-empty">Loading Rust WASM core…</div>
          ) : !isPaired ? (
            <PairingView
              defaultUrl={liveUrl}
              errorText={pairError}
              isPairing={isPairing}
              onPair={async (url, code, label) => {
                setIsPairing(true);
                setPairError(null);
                try {
                  const creds = await controller.pairWithCode(url, code, label);
                  setLiveUrl(creds.baseUrl);
                  setScenario("live");
                  setIsPaired(true);
                  await controller.connectLive(creds.baseUrl, creds.token, creds.deviceLabel);
                } catch (err) {
                  setPairError(err instanceof Error ? err.message : String(err));
                } finally {
                  setIsPairing(false);
                }
              }}
              onConnectDirect={async (url, token, label) => {
                setLiveUrl(url);
                setScenario("live");
                setIsPaired(true);
                await controller.connectLive(url, token, label);
              }}
            />
          ) : (
            <ChatView
              snapshot={snapshot}
              onDraftChange={(text) => controller.setDraft(text)}
              onSend={(text) => void controller.sendMessage(text)}
              onRetry={(localId) => void controller.retryFailedMessage(localId)}
              onReplyPending={(id, choice) => void controller.replyToPending(id, choice)}
              onSelectWorker={(label) => controller.setTargetWorker(label)}
              onLoadOlder={() => void controller.loadOlderMessages()}
              onRefresh={() => void controller.refreshStatus()}
              onUnpair={() => {
                controller.disconnect();
                setIsPaired(false);
                setScenario("pairing");
              }}
            />
          )}
        </IphoneBezel>

        {showInspector && snapshot && (
          <pre className="sim-inspector">{JSON.stringify(snapshot, null, 2)}</pre>
        )}
      </main>
    </div>
  );
};
