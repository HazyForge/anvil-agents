import SwiftUI
import UIKit

/// Compact banner shown in Chat whenever a harness requires sign-in or a Browser Handoff is active.
struct HarnessAuthBannerView: View {
    @Bindable var store: BrowserHandoffStore

    var body: some View {
        let waiting = store.waitingSessions
        let issues = store.authIssues
        if !waiting.isEmpty || !issues.isEmpty {
            VStack(spacing: 6) {
                ForEach(waiting) { session in
                    HStack(spacing: 8) {
                        Image(systemName: "safari.fill")
                            .foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(session.title)
                                .font(.caption.weight(.semibold))
                                .lineLimit(1)
                            Text(session.reason)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                        Spacer()
                        Button("Open") {
                            store.openSession(session)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                        .controlSize(.mini)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Color.orange.opacity(0.14))
                }

                if waiting.isEmpty, let first = issues.first, let target = first.loginTarget {
                    HStack(spacing: 8) {
                        Image(systemName: "person.badge.key.fill")
                            .foregroundStyle(.yellow)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(
                                issues.count == 1
                                    ? "\(first.displayName) needs sign-in"
                                    : "\(issues.count) harnesses need sign-in"
                            )
                            .font(.caption.weight(.semibold))
                            .lineLimit(1)
                            Text("via \(first.sourceNode)")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        if issues.count > 1 {
                            Button("View") {
                                store.showAuthSheet = true
                            }
                            .buttonStyle(.bordered)
                            .tint(.orange)
                            .controlSize(.mini)
                        }
                        Button(store.busyLoginKey == first.id ? "…" : (first.status == "unconfigured" ? "Sign in" : "Re-auth")) {
                            Task {
                                await store.startLogin(
                                    key: first.id,
                                    harness: target.harness,
                                    provider: target.provider,
                                    targetNode: first.sourceNode
                                )
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                        .controlSize(.mini)
                        .disabled(store.busyLoginKey != nil)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Color.yellow.opacity(0.12))
                }
            }
        }
    }
}

/// Sheet listing harnesses that need sign-in plus a quick picker for any harness/node.
struct HarnessAuthListSheetView: View {
    @Bindable var store: BrowserHandoffStore
    @Environment(\.dismiss) private var dismiss

    @State private var selectedHarness = "codex"
    @State private var targetNode = ""
    @State private var useDeviceCode = false

    private let harnesses = ["codex", "claude", "pi", "gemini", "agy"]

    var body: some View {
        NavigationStack {
            List {
                if let err = store.error {
                    Section {
                        Text(err).font(.caption).foregroundStyle(.red)
                    }
                }

                if !store.authIssues.isEmpty {
                    Section("Needs Sign-In / Re-auth") {
                        ForEach(store.authIssues) { item in
                            if let target = item.loginTarget {
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(item.displayName).font(.subheadline.weight(.semibold))
                                        Text("\(item.status) · via \(item.sourceNode)")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    Button(item.status == "unconfigured" ? "Sign in" : "Re-auth") {
                                        Task {
                                            await store.startLogin(
                                                key: item.id,
                                                harness: target.harness,
                                                provider: target.provider,
                                                targetNode: item.sourceNode
                                            )
                                            dismiss()
                                        }
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .tint(.orange)
                                    .controlSize(.small)
                                    .disabled(store.busyLoginKey != nil)
                                }
                            }
                        }
                    }
                }

                Section("Start Harness Sign-In") {
                    Picker("Harness", selection: $selectedHarness) {
                        ForEach(harnesses, id: \.self) { h in
                            Text(h).tag(h)
                        }
                    }
                    TextField("Target node (blank = local leader)", text: $targetNode)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                    Toggle("Use device code mode", isOn: $useDeviceCode)
                    Button("Sign in") {
                        Task {
                            await store.startLogin(
                                key: "manual",
                                harness: selectedHarness,
                                provider: selectedHarness == "pi" ? "google-ai-ultra" : nil,
                                targetNode: targetNode.trimmingCharacters(in: .whitespaces).isEmpty ? nil : targetNode.trimmingCharacters(in: .whitespaces),
                                deviceAuth: useDeviceCode
                            )
                            dismiss()
                        }
                    }
                    .disabled(store.busyLoginKey != nil)
                }
            }
            .navigationTitle("Harness Sign-In")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }
}

/// Interactive in-app Live Browser Handoff & OAuth Callback Relay sheet.
struct BrowserHandoffSheetView: View {
    @Bindable var store: BrowserHandoffStore
    let session: MobileBrowserHandoffSession
    @Environment(\.dismiss) private var dismiss

    @State private var frame: MobileBrowserHandoffFrame? = nil
    @State private var frameImage: UIImage? = nil
    @State private var loadingFrame = false
    @State private var textInput = ""
    @State private var oauthCallback = ""
    @State private var statusBanner: String? = nil
    @State private var errorBanner: String? = nil
    @State private var busy = false

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 6) {
                        Text(session.nodeLabel)
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Color.white.opacity(0.08), in: Capsule())
                        if let harness = session.harness {
                            Text(harness)
                                .font(.caption2.weight(.semibold))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(Color.orange.opacity(0.2), in: Capsule())
                        }
                        if let authStatus = session.authStatus {
                            Text(authStatus)
                                .font(.caption2.weight(.semibold))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background((authStatus == "verified" ? Color.green : Color.blue).opacity(0.2), in: Capsule())
                        }
                    }

                    Text(session.reason)
                        .font(.footnote)
                        .foregroundStyle(.secondary)

                    if let statusBanner {
                        Text(statusBanner).font(.caption).foregroundStyle(.green)
                    }
                    if let errorBanner = errorBanner ?? session.authError {
                        Text(errorBanner).font(.caption).foregroundStyle(.red)
                    }

                    if session.interactiveStream, session.isWaiting {
                        if let img = frameImage {
                            GeometryReader { geo in
                                Image(uiImage: img)
                                    .resizable()
                                    .aspectRatio(contentMode: .fit)
                                    .contentShape(Rectangle())
                                    .onTapGesture { loc in
                                        guard let frame else { return }
                                        let sx = (loc.x / max(geo.size.width, 1)) * Double(frame.width)
                                        let sy = (loc.y / max(geo.size.height, 1)) * Double(frame.height)
                                        Task { await sendInput(["action": "click", "x": sx, "y": sy]) }
                                    }
                            }
                            .frame(height: 280)
                            .clipShape(RoundedRectangle(cornerRadius: 10))
                        } else {
                            RoundedRectangle(cornerRadius: 10)
                                .fill(Color.white.opacity(0.05))
                                .frame(height: 200)
                                .overlay {
                                    Text(loadingFrame ? "Loading live frame…" : "Tap Refresh Frame to load browser view")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                        }

                        HStack {
                            TextField("Type text into focused field…", text: $textInput)
                                .textFieldStyle(.roundedBorder)
                            Button("Send") {
                                let toSend = textInput
                                textInput = ""
                                Task { await sendInput(["action": "type_text", "text": toSend]) }
                            }
                            .disabled(textInput.isEmpty || busy)
                        }
                        HStack(spacing: 8) {
                            ForEach(["Enter", "Tab", "Backspace"], id: \.self) { key in
                                Button(key) {
                                    Task { await sendInput(["action": "key_press", "key": key]) }
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.mini)
                                .disabled(busy)
                            }
                            Spacer()
                            Button("Refresh Frame") {
                                Task { await refreshFrame() }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                        }
                    }

                    if let code = session.deviceCode {
                        HStack {
                            Text("Device Code:")
                                .font(.caption.weight(.semibold))
                            Text(code)
                                .font(.system(.caption, design: .monospaced).weight(.bold))
                            Spacer()
                            Button("Copy") {
                                UIPasteboard.general.string = code
                                statusBanner = "Device code copied."
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                        }
                        .padding(10)
                        .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 10))
                    }

                    if let oauthRaw = session.oauthUrl, let url = URL(string: oauthRaw) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(BrowserHandoffClient.redactDisplayURL(oauthRaw))
                                .font(.system(.caption2, design: .monospaced))
                                .foregroundStyle(.secondary)
                            Link(destination: url) {
                                Label("Open OAuth URL in Safari", systemImage: "arrow.up.right.square")
                                    .frame(maxWidth: .infinity)
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(.orange)
                        }
                        .padding(10)
                        .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 10))
                    }

                    if session.isWaiting && (session.oauthUrl != nil || session.callbackPort != nil || session.harness != nil) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("OAuth Callback Relay")
                                .font(.caption.weight(.semibold))
                            TextField(
                                "Paste http://localhost:\(session.callbackPort ?? 1455)/… or code#state",
                                text: $oauthCallback
                            )
                            .textFieldStyle(.roundedBorder)
                            .autocorrectionDisabled()
                            .textInputAutocapitalization(.never)
                            Button("Relay to \(session.nodeLabel)") {
                                Task { await relayOAuth() }
                            }
                            .buttonStyle(.bordered)
                            .disabled(oauthCallback.trimmingCharacters(in: .whitespaces).isEmpty || busy)
                        }
                        .padding(10)
                        .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 10))
                    }
                }
                .padding(14)
            }
            .navigationTitle(session.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Close") {
                        Task {
                            _ = try? await store.closeSession(sessionId: session.sessionId)
                            dismiss()
                        }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    if session.harness != nil && session.isWaiting {
                        Button("Verify") {
                            Task { await verify() }
                        }
                        .disabled(busy)
                    } else {
                        Button("Done") {
                            Task {
                                _ = try? await store.completeSession(sessionId: session.sessionId)
                                dismiss()
                            }
                        }
                    }
                }
            }
            .task(id: session.sessionId) {
                while !Task.isCancelled && session.isWaiting {
                    if session.interactiveStream {
                        await refreshFrame()
                        try? await Task.sleep(for: .seconds(2.5))
                    } else if session.harness != nil {
                        await verify()
                        try? await Task.sleep(for: .seconds(3.0))
                    } else {
                        break
                    }
                }
            }
        }
    }

    private func refreshFrame() async {
        guard !loadingFrame else { return }
        loadingFrame = true
        defer { loadingFrame = false }
        do {
            let next = try await store.captureFrame(sessionId: session.sessionId)
            frame = next
            if let data = Data(base64Encoded: next.imageBase64), let img = UIImage(data: data) {
                frameImage = img
            }
            if let err = next.error { errorBanner = err }
        } catch {
            errorBanner = error.localizedDescription
        }
    }

    private func sendInput(_ payload: [String: Any]) async {
        busy = true
        defer { busy = false }
        do {
            let next = try await store.dispatchInput(sessionId: session.sessionId, payload: payload)
            frame = next
            if let data = Data(base64Encoded: next.imageBase64), let img = UIImage(data: data) {
                frameImage = img
            }
        } catch {
            errorBanner = error.localizedDescription
        }
    }

    private func relayOAuth() async {
        busy = true
        defer { busy = false }
        errorBanner = nil
        do {
            let msg = try await store.relayCallback(sessionId: session.sessionId, callbackURL: oauthCallback.trimmingCharacters(in: .whitespaces))
            oauthCallback = ""
            statusBanner = msg
            if session.harness != nil {
                try? await Task.sleep(for: .seconds(1.2))
                await verify()
            }
        } catch {
            errorBanner = error.localizedDescription
        }
    }

    private func verify() async {
        busy = true
        defer { busy = false }
        do {
            let updated = try await store.verifyAuth(sessionId: session.sessionId)
            if updated.isVerified {
                statusBanner = updated.completionNote ?? "Credentials verified."
            }
        } catch {
            errorBanner = error.localizedDescription
        }
    }
}
