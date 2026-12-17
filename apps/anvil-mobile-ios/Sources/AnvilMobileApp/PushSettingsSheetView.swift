import SwiftUI
import UserNotifications

/// Native iOS Push Notification configuration & status sheet.
/// Supports direct APNs (.p8) delivery from `anvil-agentd`, per-device category/severity toggles,
/// live test push verification, and automatic local-notification fallback status.
struct PushSettingsSheetView: View {
    let store: ChatStore

    @Environment(\.dismiss) private var dismiss
    @State private var enabled: Bool = true
    @State private var selectedCategories: Set<String> = Set(Self.defaultActionCategories)
    @State private var minSeverity: String = "low"
    @State private var includeChatMessages: Bool = false
    @State private var hydratedFromDaemon = false

    private let pushManager = PushNotificationManager.shared

    private static let defaultActionCategories: [String] = [
        "question_awaiting_answer",
        "blocked_agent",
        "failed_task",
        "conflicting_change",
        "decision_awaiting_approval",
    ]

    private struct CategoryRow: Identifiable {
        let id: String
        let title: String
        let subtitle: String
        let icon: String
    }

    private static let allCategories: [CategoryRow] = [
        CategoryRow(
            id: "question_awaiting_answer",
            title: "Questions & Pending Replies",
            subtitle: "Agent & builder question cards awaiting your answer",
            icon: "questionmark.circle.fill"
        ),
        CategoryRow(
            id: "blocked_agent",
            title: "Blocked Agents & Handoffs",
            subtitle: "Waiting builders and interactive browser handoffs",
            icon: "hand.raised.fill"
        ),
        CategoryRow(
            id: "failed_task",
            title: "Failed Tasks & Errors",
            subtitle: "Errored builds, failed work items, or failed messages",
            icon: "exclamationmark.octagon.fill"
        ),
        CategoryRow(
            id: "conflicting_change",
            title: "Sync & Cluster Conflicts",
            subtitle: "Workspace sync conflicts or cluster divergence",
            icon: "arrow.triangle.branch"
        ),
        CategoryRow(
            id: "decision_awaiting_approval",
            title: "Goal Decisions & Approvals",
            subtitle: "Goal Director dispatches awaiting sign-off",
            icon: "checkmark.seal.fill"
        ),
        CategoryRow(
            id: "completed_awaiting_inspection",
            title: "Completed Awaiting Review",
            subtitle: "Finished work items ready for evidence approval",
            icon: "eye.fill"
        ),
        CategoryRow(
            id: "agent_waiting_resources",
            title: "Resource & Quota Alerts",
            subtitle: "Offline hosts, provider backoff, or disk pressure",
            icon: "gauge.with.dots.needle.33percent"
        ),
    ]

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("iOS Permission") {
                        Text(pushManager.permissionStatusLabel)
                            .foregroundStyle(pushManager.isAuthorized ? Color.green : Color.orange)
                            .fontWeight(.semibold)
                    }

                    LabeledContent("APNs Device Token") {
                        if let suffix = store.pushStatus?.tokenSuffix {
                            Text("Registered (…\(suffix))")
                                .font(.caption.monospaced())
                                .foregroundStyle(.green)
                        } else if let tok = pushManager.deviceTokenHex {
                            Text("Pending sync (…\(tok.suffix(8)))")
                                .font(.caption.monospaced())
                                .foregroundStyle(.orange)
                        } else {
                            Text("Not registered yet")
                                .foregroundStyle(.secondary)
                        }
                    }

                    LabeledContent("Daemon Direct APNs") {
                        if store.pushStatus?.apnsConfigured == true {
                            Text("Configured (\(store.pushStatus?.apnsEnvironment ?? "production"))")
                                .foregroundStyle(.green)
                                .fontWeight(.semibold)
                        } else {
                            Text("Local Fallback Only")
                                .foregroundStyle(.orange)
                                .fontWeight(.semibold)
                        }
                    }

                    if !pushManager.isAuthorized {
                        if pushManager.authorizationStatus == .denied {
                            Button("Open iOS Notification Settings") {
                                pushManager.openSystemNotificationSettings()
                            }
                            .tint(.orange)
                        } else {
                            Button("Enable iOS Notifications") {
                                pushManager.requestPermissionAndRegister()
                            }
                            .tint(.orange)
                        }
                    } else if store.pushStatus?.registeredOnDaemon != true {
                        Button("Sync Device Token with Daemon") {
                            store.syncCurrentDevicePushTokenIfReady()
                        }
                        .tint(.cyan)
                    }

                    if let regErr = pushManager.registrationError, !regErr.isEmpty {
                        Label(regErr, systemImage: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                    if let lastErr = store.pushStatus?.lastError, !lastErr.isEmpty {
                        Label("Last APNs error: \(lastErr)", systemImage: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(.orange)
                    }
                } header: {
                    Text("Delivery Status")
                } footer: {
                    if store.pushStatus?.apnsConfigured == true {
                        Text("Your Leader daemon sends Steward-deduplicated pushes directly via Apple APNs HTTP/2, even when the app is closed or off-LAN.")
                    } else {
                        Text("In-app local notifications work immediately while connected. To receive pushes while locked/off-LAN, configure your Apple APNs .p8 key on the Leader daemon:\nanvil-agentd push configure-apns --key-id <KEY_ID> --team-id CS54B27626 --key-file AuthKey_<KEY_ID>.p8")
                            .font(.caption2.monospaced())
                    }
                }

                Section {
                    Toggle("Enable Inbox Push Alerts", isOn: $enabled)
                        .tint(.orange)

                    Picker("Minimum Severity", selection: $minSeverity) {
                        Text("All Selected (Low+)").tag("low")
                        Text("Normal & Above").tag("normal")
                        Text("High & Critical Only").tag("high")
                        Text("Critical Only").tag("critical")
                    }

                    Toggle("Also Notify General Chat Replies", isOn: $includeChatMessages)
                        .tint(.cyan)
                } header: {
                    Text("Filtering")
                }

                Section {
                    ForEach(Self.allCategories) { row in
                        Toggle(
                            isOn: Binding(
                                get: { selectedCategories.contains(row.id) },
                                set: { isOn in
                                    if isOn {
                                        selectedCategories.insert(row.id)
                                    } else {
                                        selectedCategories.remove(row.id)
                                    }
                                }
                            )
                        ) {
                            Label {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(row.title)
                                        .font(.subheadline.weight(.medium))
                                    Text(row.subtitle)
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            } icon: {
                                Image(systemName: row.icon)
                                    .foregroundStyle(.orange)
                            }
                        }
                        .tint(.orange)
                        .disabled(!enabled)
                    }
                } header: {
                    Text("Inbox Categories")
                } footer: {
                    Text("All alerts wait for the Inbox Steward's dedup window and group rapid bursts into a single notification with your live open count badge.")
                }

                Section {
                    Button {
                        savePreferences()
                    } label: {
                        HStack {
                            Spacer()
                            if store.pushBusy {
                                ProgressView().controlSize(.small)
                            }
                            Text("Save Push Preferences")
                                .fontWeight(.semibold)
                            Spacer()
                        }
                    }
                    .disabled(store.pushBusy)

                    Button {
                        store.sendTestPush()
                    } label: {
                        HStack {
                            Spacer()
                            Label("Send Test Push Notification", systemImage: "bell.badge.waveform.fill")
                                .fontWeight(.semibold)
                            Spacer()
                        }
                    }
                    .tint(.cyan)
                    .disabled(store.pushBusy || store.pushStatus?.apnsConfigured != true)

                    if let feedback = store.pushFeedback, !feedback.isEmpty {
                        Text(feedback)
                            .font(.caption)
                            .foregroundStyle(store.pushFeedbackIsError ? Color.red : Color.green)
                    }
                }
            }
            .navigationTitle("Push Notifications")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .onAppear {
                pushManager.refreshAuthorizationStatus()
                store.refreshPushStatus()
                hydrateFromStore()
            }
            .onChange(of: store.pushStatus) { _, _ in
                if !hydratedFromDaemon {
                    hydrateFromStore()
                }
            }
        }
    }

    private func hydrateFromStore() {
        guard let prefs = store.pushStatus?.preferences else { return }
        enabled = prefs.enabled
        selectedCategories = Set(prefs.categories)
        minSeverity = prefs.minSeverity
        includeChatMessages = prefs.includeChatMessages
        hydratedFromDaemon = true
    }

    private func savePreferences() {
        let ordered = Self.allCategories
            .map(\.id)
            .filter { selectedCategories.contains($0) }
        store.updatePushPreferences(
            MobilePushPreferences(
                enabled: enabled,
                categories: ordered,
                minSeverity: minSeverity,
                includeChatMessages: includeChatMessages
            )
        )
    }
}
