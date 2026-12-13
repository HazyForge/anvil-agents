import SwiftUI

struct PairingView: View {
    let store: ChatStore

    @State private var daemonURL = ""
    @State private var primaryLabel = ""
    @State private var alternateURL = ""
    @State private var alternateLabel = ""
    @State private var pairingCode = ""
    @State private var deviceName = "iPhone"
    @State private var manualToken = ""
    @State private var showManualToken = false

    private var extraSavedEndpoints: [SavedEndpoint] {
        var list: [SavedEndpoint] = []
        let normPrimary = SavedEndpoint.normalizedURL(daemonURL)
        if !normPrimary.isEmpty {
            let label = primaryLabel.trimmingCharacters(in: .whitespacesAndNewlines)
            list.append(
                SavedEndpoint(
                    label: label.isEmpty ? SavedEndpoint.defaultLabel(for: normPrimary) : label,
                    url: normPrimary
                )
            )
        }
        let normAlt = SavedEndpoint.normalizedURL(alternateURL)
        if !normAlt.isEmpty {
            let label = alternateLabel.trimmingCharacters(in: .whitespacesAndNewlines)
            list.append(
                SavedEndpoint(
                    label: label.isEmpty ? SavedEndpoint.defaultLabel(for: normAlt) : label,
                    url: normAlt
                )
            )
        }
        return list
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Daemon URL (e.g. http://host:4180)", text: $daemonURL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("Endpoint Label (optional)", text: $primaryLabel)
                    TextField("One-time Pairing Code (XXXX-XXXX)", text: $pairingCode)
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                    TextField("Device Label", text: $deviceName)
                } header: {
                    Text("Pair with Anvil Daemon")
                } footer: {
                    Text("Target your leader or any follower peer. Mint a code on that host with: anvil-agentd pair --label \"iPhone\" --surface mobile")
                }

                Section {
                    TextField("Alternate URL (optional, e.g. VPN / LAN)", text: $alternateURL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    if !alternateURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        TextField("Alternate Label (optional)", text: $alternateLabel)
                    }
                } header: {
                    Text("Saved Switch Endpoint")
                } footer: {
                    Text("Save a second address for quick switching between local and remote networks without re-pairing. You can add or edit endpoints anytime in Daemon Info.")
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
                            baseURL: SavedEndpoint.normalizedURL(daemonURL),
                            code: pairingCode,
                            deviceLabel: deviceName,
                            initialEndpoints: extraSavedEndpoints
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
                                baseURL: SavedEndpoint.normalizedURL(daemonURL),
                                bearerToken: manualToken,
                                deviceLabel: deviceName,
                                initialEndpoints: extraSavedEndpoints
                            )
                        }
                        .disabled(
                            daemonURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || manualToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        )
                    }
                }
            }
            .navigationTitle("Anvil Agents")
        }
    }
}
