import React, { useState } from "react";

interface PairingViewProps {
  defaultUrl: string;
  errorText: string | null;
  isPairing: boolean;
  onPair: (baseUrl: string, code: string, label: string) => void;
  onConnectDirect: (baseUrl: string, token: string, label: string) => void;
}

/** 1:1 visual equivalent of `PairingView.swift`. */
export const PairingView: React.FC<PairingViewProps> = ({
  defaultUrl,
  errorText,
  isPairing,
  onPair,
  onConnectDirect,
}) => {
  const [daemonUrl, setDaemonUrl] = useState(defaultUrl);
  const [code, setCode] = useState("");
  const [deviceLabel, setDeviceLabel] = useState("iPhone 16 Pro (Sim)");
  const [token, setToken] = useState("");
  const [showToken, setShowToken] = useState(false);

  return (
    <div className="ios-pairing">
      <div className="ios-nav-large-title">Anvil Agents</div>

      <div className="ios-form-group">
        <div className="ios-form-header">PAIR WITH ANVIL DAEMON</div>
        <div className="ios-form-card">
          <input
            className="ios-form-input"
            value={daemonUrl}
            onChange={(e) => setDaemonUrl(e.target.value)}
            placeholder="http://10.0.0.83:4180"
          />
          <div className="ios-divider" />
          <input
            className="ios-form-input"
            value={code}
            onChange={(e) => setCode(e.target.value.toUpperCase())}
            placeholder="One-time Pairing Code (XXXX-XXXX)"
          />
          <div className="ios-divider" />
          <input
            className="ios-form-input"
            value={deviceLabel}
            onChange={(e) => setDeviceLabel(e.target.value)}
            placeholder="Device Label"
          />
        </div>
        <div className="ios-form-footer">
          Target your Ubuntu Leader or Arch Linux Follower. Mint a code via{" "}
          <code>anvil-agentd pair --label "iPhone" --surface mobile</code>.
        </div>
      </div>

      {errorText && <div className="ios-inline-error">{errorText}</div>}

      <button
        type="button"
        className="ios-primary-btn"
        disabled={isPairing || !daemonUrl.trim() || !code.trim()}
        onClick={() => onPair(daemonUrl, code, deviceLabel)}
      >
        {isPairing ? "Pairing…" : "Pair & Connect"}
      </button>

      <div className="ios-form-group">
        <button
          type="button"
          className="ios-disclosure-btn"
          onClick={() => setShowToken((v) => !v)}
        >
          <span>Connect with Token / Local Dev Loopback</span>
          <span>{showToken ? "▾" : "▸"}</span>
        </button>
        {showToken && (
          <div className="ios-form-card" style={{ marginTop: 8 }}>
            <input
              className="ios-form-input"
              type="password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder="anv_... (leave empty for 127.0.0.1 loopback)"
            />
            <div className="ios-divider" />
            <button
              type="button"
              className="ios-secondary-row-btn"
              onClick={() => onConnectDirect(daemonUrl, token, deviceLabel)}
            >
              Connect Directly
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
