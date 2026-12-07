import React from "react";

export type DevicePreset = "iphone16pro" | "iphone16promax" | "iphonese";

export const DEVICE_PRESETS: Record<
  DevicePreset,
  { label: string; width: number; height: number; island: boolean; radius: number }
> = {
  iphone16pro: { label: "iPhone 16 Pro (393×852)", width: 393, height: 852, island: true, radius: 52 },
  iphone16promax: { label: "iPhone 16 Pro Max (430×932)", width: 430, height: 932, island: true, radius: 55 },
  iphonese: { label: "iPhone SE (375×667)", width: 375, height: 667, island: false, radius: 32 },
};

interface IphoneBezelProps {
  preset: DevicePreset;
  showKeyboard: boolean;
  children: React.ReactNode;
}

export const IphoneBezel: React.FC<IphoneBezelProps> = ({ preset, showKeyboard, children }) => {
  const spec = DEVICE_PRESETS[preset];
  const nowStr = new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });

  return (
    <div
      className="ios-bezel"
      style={{
        width: spec.width + 24,
        height: spec.height + 24,
        borderRadius: spec.radius + 8,
      }}
    >
      <div
        className="ios-screen"
        style={{
          width: spec.width,
          height: spec.height,
          borderRadius: spec.radius,
        }}
      >
        <div className="ios-statusbar">
          <span className="ios-time">{nowStr}</span>
          {spec.island && <div className="ios-dynamic-island" />}
          <span className="ios-indicators">5G · 94%</span>
        </div>

        <div className="ios-viewport">{children}</div>

        {showKeyboard && (
          <div className="ios-keyboard" aria-label="Simulated iOS Keyboard">
            <div className="kb-row">{"qwertyuiop".split("").map((k) => <span key={k} className="kb-key">{k}</span>)}</div>
            <div className="kb-row">{"asdfghjkl".split("").map((k) => <span key={k} className="kb-key">{k}</span>)}</div>
            <div className="kb-row">{"zxcvbnm".split("").map((k) => <span key={k} className="kb-key">{k}</span>)}</div>
            <div className="kb-row">
              <span className="kb-key kb-wide">123</span>
              <span className="kb-key kb-space">space</span>
              <span className="kb-key kb-wide kb-return">return</span>
            </div>
          </div>
        )}

        <div className="ios-home-indicator-wrap">
          <div className="ios-home-indicator" />
        </div>
      </div>
    </div>
  );
};
