import SwiftUI
import WebKit

/// Thin native SwiftUI wrapper displaying the always-on scrollable Rust WASM Live Iso view
/// served by `anvil-viz-server` (e.g. `http://anvil-agents.hazyforge.private:4177/live`).
struct LiveIsoWebView: View {
    let url: URL
    @State private var reloadNonce = 0
    @State private var isLoading = true
    @State private var loadError: String? = nil

    var body: some View {
        ZStack {
            LiveIsoWKWebView(
                url: url,
                reloadNonce: reloadNonce,
                isLoading: $isLoading,
                loadError: $loadError
            )
            .ignoresSafeArea(edges: .bottom)

            if isLoading && loadError == nil {
                VStack(spacing: 10) {
                    ProgressView()
                        .controlSize(.regular)
                    Text("Connecting to Live Iso…")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Text(url.absoluteString)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.secondary)
                }
                .padding(16)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
            }

            if let errorText = loadError {
                VStack(spacing: 10) {
                    Image(systemName: "wifi.exclamationmark")
                        .font(.title2)
                        .foregroundStyle(.orange)
                    Text("Live Iso Unreachable")
                        .font(.headline)
                    Text(errorText)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                    Text(url.absoluteString)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.secondary)
                    Button("Retry") {
                        loadError = nil
                        isLoading = true
                        reloadNonce += 1
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.orange)
                    .controlSize(.small)
                }
                .padding(18)
                .frame(maxWidth: 320)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16))
            }
        }
        .overlay(alignment: .bottomTrailing) {
            Button {
                loadError = nil
                isLoading = true
                reloadNonce += 1
            } label: {
                Image(systemName: "arrow.clockwise")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.primary)
                    .frame(width: 38, height: 38)
                    .background(.ultraThinMaterial, in: Circle())
                    .overlay(Circle().stroke(Color.white.opacity(0.14), lineWidth: 1))
            }
            .padding(.trailing, 14)
            .padding(.bottom, 16)
            .accessibilityLabel("Reload Live Iso")
        }
    }
}

private struct LiveIsoWKWebView: UIViewRepresentable {
    let url: URL
    let reloadNonce: Int
    @Binding var isLoading: Bool
    @Binding var loadError: String?

    func makeCoordinator() -> Coordinator {
        Coordinator(isLoading: $isLoading, loadError: $loadError)
    }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.allowsInlineMediaPlayback = true
        let webView = WKWebView(frame: .zero, configuration: config)
        webView.navigationDelegate = context.coordinator
        webView.isOpaque = false
        webView.backgroundColor = UIColor(red: 0.04, green: 0.055, blue: 0.08, alpha: 1.0)
        webView.scrollView.isScrollEnabled = false
        webView.scrollView.bounces = false
        context.coordinator.lastLoadedURL = url
        context.coordinator.lastReloadNonce = reloadNonce
        webView.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData))
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        if context.coordinator.lastLoadedURL != url || context.coordinator.lastReloadNonce != reloadNonce {
            context.coordinator.lastLoadedURL = url
            context.coordinator.lastReloadNonce = reloadNonce
            webView.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData))
        }
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate {
        @Binding var isLoading: Bool
        @Binding var loadError: String?
        var lastLoadedURL: URL?
        var lastReloadNonce: Int = -1

        init(isLoading: Binding<Bool>, loadError: Binding<String?>) {
            _isLoading = isLoading
            _loadError = loadError
        }

        func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
            isLoading = true
            loadError = nil
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            isLoading = false
            loadError = nil
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            isLoading = false
            loadError = error.localizedDescription
        }

        func webView(
            _ webView: WKWebView,
            didFailProvisionalNavigation navigation: WKNavigation!,
            withError error: Error
        ) {
            isLoading = false
            loadError = error.localizedDescription
        }
    }
}
