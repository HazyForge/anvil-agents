import SwiftUI

struct PairingView: View {
    let store: ChatStore

    @State private var daemonURL = "http://100.64.0.1:4180"
    @State private var pairingCode = ""
    @State private var deviceName = "iPhone"
    @State private var manualToken = ""
    @State private var showManualToken = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Daemon URL (e.g. http://archlinux:4180)", text: $daemonURL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("One-time Pairing Code (XXXX-XXXX)", text: $pairingCode)
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                    TextField("Device Label", text: $deviceName)
                } header: {
                    Text("Pair with Anvil Daemon")
                } footer: {
                    Text("Target your Arch Linux follower (or any peer). Writes forward transparently to the elected WSL leader. Mint a code on that host with: anvil-agentd pair --label \"iPhone\" --surface mobile")
                }

                if let errorText = store.pairingError, !errorText.isEmpty {
                    Section {
                        Label(errorText, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                    }
                }

                Section {
                    Button {
                        store.pairAndConnect(
                            baseURL: daemonURL,
                            code: pairingCode,
                            deviceLabel: deviceName
                        )
                    } label: {
                        HStack {
                            Spacer()
                            if store.isPairing {
                                ProgressView()
                                    .padding(.trailing, 6)
                            }
                            Text(store.isPairing ? "Pairing…" : "Pair & Connect")
                                .fontWeight(.semibold)
                            Spacer()
                        }
                    }
                    .disabled(
                        store.isPairing
                            || daemonURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                            || pairingCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    )
                }

                Section {
                    DisclosureGroup("Connect with Existing Bearer Token", isExpanded: $showManualToken) {
                        SecureField("anv_...", text: $manualToken)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Button("Connect with Token") {
                            store.connectWithToken(
                                baseURL: daemonURL,
                                bearerToken: manualToken,
                                deviceLabel: deviceName
                            )
                        }
                        .disabled(
                            daemonURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || manualToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        )
                    }
                }
            }
            .navigationTitle("Anvil Chat")
        }
    }
}
