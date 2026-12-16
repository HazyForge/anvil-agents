import React from "react";

export interface AnvilErrorBoundaryProps {
  children: React.ReactNode;
  appName: string;
  theme?: "light" | "dark";
  subtitle?: string;
  primaryActionLabel?: string;
  onPrimaryAction?: () => void;
}

interface AnvilErrorBoundaryState {
  hasError: boolean;
  errorMessage: string;
}

export class AnvilErrorBoundary extends React.Component<
  AnvilErrorBoundaryProps,
  AnvilErrorBoundaryState
> {
  constructor(props: AnvilErrorBoundaryProps) {
    super(props);
    this.state = { hasError: false, errorMessage: "" };
  }

  static getDerivedStateFromError(error: unknown): AnvilErrorBoundaryState {
    const err = error instanceof Error ? error : new Error(String(error));
    return {
      hasError: true,
      errorMessage: err.message || "Unexpected UI rendering error",
    };
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo): void {
    console.error(`[${this.props.appName} ErrorBoundary]`, error, info.componentStack);
  }

  handlePrimaryAction = (): void => {
    try {
      this.props.onPrimaryAction?.();
    } catch {
      // ignore reset hook errors
    }
    this.setState({ hasError: false, errorMessage: "" });
  };

  render(): React.ReactNode {
    if (!this.state.hasError) {
      return this.props.children;
    }

    const dark = this.props.theme === "dark";
    return (
      <div
        role="alert"
        style={{
          minHeight: "100vh",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: 24,
          background: dark ? "#070c10" : "#f8fafc",
          color: dark ? "#e2e8f0" : "#0f172a",
          fontFamily: "system-ui, -apple-system, Segoe UI, sans-serif",
        }}
      >
        <div
          style={{
            maxWidth: 600,
            width: "100%",
            background: dark ? "#0f1720" : "#fff",
            border: dark ? "1px solid #1e293b" : "1px solid #fecaca",
            borderRadius: 12,
            padding: 24,
            boxShadow: dark
              ? "0 12px 32px rgba(0, 0, 0, 0.45)"
              : "0 12px 32px rgba(15, 23, 42, 0.08)",
          }}
        >
          <h2
            style={{
              margin: "0 0 8px",
              fontSize: 17,
              color: dark ? "#fca5a5" : "#b91c1c",
            }}
          >
            {this.props.appName} encountered a view rendering error
          </h2>
          {this.props.subtitle && (
            <p
              style={{
                margin: "0 0 12px",
                color: dark ? "#94a3b8" : "#334155",
                fontSize: 13.5,
              }}
            >
              {this.props.subtitle}
            </p>
          )}
          <pre
            style={{
              background: dark ? "#070c10" : "#fef2f2",
              border: dark ? "1px solid #334155" : "1px solid #fecaca",
              color: dark ? "#fca5a5" : "#991b1b",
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
            {this.props.onPrimaryAction && (
              <button
                type="button"
                onClick={this.handlePrimaryAction}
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
                {this.props.primaryActionLabel ?? "Recover View"}
              </button>
            )}
            <button
              type="button"
              onClick={() => window.location.reload()}
              style={{
                background: dark ? "#1e293b" : "#e2e8f0",
                color: dark ? "#e2e8f0" : "#0f172a",
                border: "none",
                borderRadius: 8,
                padding: "8px 14px",
                fontWeight: 600,
                cursor: "pointer",
              }}
            >
              Reload
            </button>
          </div>
        </div>
      </div>
    );
  }
}
