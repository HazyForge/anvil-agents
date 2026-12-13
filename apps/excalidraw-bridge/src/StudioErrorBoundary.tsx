import React from "react";

interface StudioErrorBoundaryState {
  hasError: boolean;
  errorMessage: string;
  errorStack?: string;
}

export class StudioErrorBoundary extends React.Component<
  { children: React.ReactNode },
  StudioErrorBoundaryState
> {
  constructor(props: { children: React.ReactNode }) {
    super(props);
    this.state = { hasError: false, errorMessage: "" };
  }

  static getDerivedStateFromError(error: unknown): StudioErrorBoundaryState {
    const err = error instanceof Error ? error : new Error(String(error));
    return {
      hasError: true,
      errorMessage: err.message || "Unexpected Studio UI error",
      errorStack: err.stack,
    };
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo): void {
    console.error("[Anvil Studio ErrorBoundary]", error, info.componentStack);
  }

  handleResetToFactory = (): void => {
    try {
      for (const key of Object.keys(window.localStorage)) {
        if (key.startsWith("anvil_studio_layout")) {
          window.localStorage.removeItem(key);
        }
      }
    } catch {
      // ignore storage failures
    }
    const url = new URL(window.location.href);
    url.searchParams.set("view", "factory");
    url.searchParams.delete("project");
    url.searchParams.delete("work");
    window.history.replaceState({}, "", url.toString());
    this.setState({ hasError: false, errorMessage: "", errorStack: undefined });
  };

  render(): React.ReactNode {
    if (!this.state.hasError) {
      return this.props.children;
    }

    return (
      <div
        role="alert"
        style={{
          minHeight: "100vh",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: 24,
          background: "#f8fafc",
          color: "#0f172a",
          fontFamily: "system-ui, -apple-system, sans-serif",
        }}
      >
        <div
          style={{
            maxWidth: 640,
            width: "100%",
            background: "#fff",
            border: "1px solid #fecaca",
            borderRadius: 12,
            padding: 24,
            boxShadow: "0 12px 32px rgba(15, 23, 42, 0.08)",
          }}
        >
          <h2 style={{ margin: "0 0 8px", color: "#b91c1c" }}>
            Anvil Studio encountered a view rendering error
          </h2>
          <p style={{ margin: "0 0 12px", color: "#334155", fontSize: 14 }}>
            Your daemon state is unaffected. Resetting the view clears persisted layout state and
            returns to Factory.
          </p>
          <pre
            style={{
              background: "#fef2f2",
              border: "1px solid #fecaca",
              borderRadius: 8,
              padding: 12,
              fontSize: 12,
              overflowX: "auto",
              margin: "0 0 16px",
              whiteSpace: "pre-wrap",
            }}
          >
            {this.state.errorMessage}
          </pre>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              onClick={this.handleResetToFactory}
              style={{
                background: "#2563eb",
                color: "#fff",
                border: "none",
                borderRadius: 8,
                padding: "8px 14px",
                fontWeight: 600,
                cursor: "pointer",
              }}
            >
              Reset View to Factory
            </button>
            <button
              type="button"
              onClick={() => window.location.reload()}
              style={{
                background: "#e2e8f0",
                color: "#0f172a",
                border: "none",
                borderRadius: 8,
                padding: "8px 14px",
                fontWeight: 600,
                cursor: "pointer",
              }}
            >
              Reload Page
            </button>
          </div>
        </div>
      </div>
    );
  }
}
