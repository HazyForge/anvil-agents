import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import "./styles.css";

interface ErrorBoundaryState {
  error: Error | null;
}

class DesktopErrorBoundary extends React.Component<
  { children: React.ReactNode },
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo): void {
    console.error("Anvil Desktop render error:", error, info.componentStack);
  }

  render() {
    if (this.state.error) {
      return (
        <div
          style={{
            minHeight: "100vh",
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            background: "#070c10",
            color: "#e2e8f0",
            padding: 24,
            fontFamily: "system-ui, -apple-system, Segoe UI, sans-serif",
          }}
        >
          <div
            style={{
              maxWidth: 560,
              width: "100%",
              background: "#0f1720",
              border: "1px solid #1e293b",
              borderRadius: 12,
              padding: 20,
              display: "flex",
              flexDirection: "column",
              gap: 12,
            }}
          >
            <h2 style={{ margin: 0, fontSize: 16 }}>Anvil Desktop hit a UI rendering error</h2>
            <pre
              style={{
                margin: 0,
                padding: 12,
                borderRadius: 8,
                background: "#070c10",
                color: "#fca5a5",
                fontSize: 12,
                whiteSpace: "pre-wrap",
                wordBreak: "break-word",
                maxHeight: 240,
                overflow: "auto",
              }}
            >
              {this.state.error.message || String(this.state.error)}
            </pre>
            <div style={{ display: "flex", gap: 8 }}>
              <button
                type="button"
                onClick={() => this.setState({ error: null })}
                style={{
                  padding: "7px 14px",
                  borderRadius: 8,
                  border: "1px solid #334155",
                  background: "#1e293b",
                  color: "#f8fafc",
                  cursor: "pointer",
                }}
              >
                Retry Render
              </button>
              <button
                type="button"
                onClick={() => window.location.reload()}
                style={{
                  padding: "7px 14px",
                  borderRadius: 8,
                  border: "none",
                  background: "#2563eb",
                  color: "#ffffff",
                  cursor: "pointer",
                }}
              >
                Reload Window
              </button>
            </div>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <DesktopErrorBoundary>
      <App />
    </DesktopErrorBoundary>
  </React.StrictMode>
);
