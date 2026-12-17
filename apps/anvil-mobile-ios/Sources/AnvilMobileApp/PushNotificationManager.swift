import Foundation
import Observation
import UIKit
import UserNotifications

/// Deep-link payload parsed from either an APNs remote push or an in-app local fallback notification.
struct PushDeepLink: Equatable, Sendable {
    let surface: String
    let entryId: String?
    let messageId: String?
}

/// Manages iOS notification permissions, APNs device token registration, local fallback notifications,
/// app-icon badge counts, and deep-link routing into Inbox Reels.
@Observable
@MainActor
final class PushNotificationManager {
    static let shared = PushNotificationManager()

    var authorizationStatus: UNAuthorizationStatus = .notDetermined
    var deviceTokenHex: String? = nil
    var detectedEnvironment: String = PushNotificationManager.detectApnsEnvironment()
    var registrationError: String? = nil
    var activeForegroundEntryId: String? = nil

    @ObservationIgnored var onDeviceTokenReceived: (@MainActor (String, String) -> Void)?
    @ObservationIgnored var onDeepLinkTapped: (@MainActor (PushDeepLink) -> Void)?
    @ObservationIgnored private var pendingDeepLink: PushDeepLink? = nil
    @ObservationIgnored private var locallyNotifiedFingerprints: Set<String> = []
    @ObservationIgnored private var hasSeededLocalInbox = false

    private init() {}

    var isAuthorized: Bool {
        authorizationStatus == .authorized
            || authorizationStatus == .provisional
            || authorizationStatus == .ephemeral
    }

    var permissionStatusLabel: String {
        switch authorizationStatus {
        case .authorized: return "Allowed"
        case .provisional: return "Provisional"
        case .ephemeral: return "Ephemeral"
        case .denied: return "Denied in iOS Settings"
        case .notDetermined: return "Not Requested"
        @unknown default: return "Unknown"
        }
    }

    func refreshAuthorizationStatus() {
        Task {
            _ = await refreshAuthorizationStatusAsync()
        }
    }

    @discardableResult
    func refreshAuthorizationStatusAsync() async -> UNAuthorizationStatus {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        self.authorizationStatus = settings.authorizationStatus
        if self.isAuthorized {
            UIApplication.shared.registerForRemoteNotifications()
        }
        return settings.authorizationStatus
    }

    func ensureRegisteredOnLaunch() async {
        let status = await refreshAuthorizationStatusAsync()
        if status == .notDetermined {
            await requestPermissionAndRegisterAsync()
        }
    }

    func requestPermissionAndRegister() {
        Task {
            await requestPermissionAndRegisterAsync()
        }
    }

    func requestPermissionAndRegisterAsync() async {
        do {
            let granted = try await UNUserNotificationCenter.current().requestAuthorization(
                options: [.alert, .badge, .sound]
            )
            let settings = await UNUserNotificationCenter.current().notificationSettings()
            self.authorizationStatus = settings.authorizationStatus
            if granted || self.isAuthorized {
                self.registrationError = nil
                UIApplication.shared.registerForRemoteNotifications()
            }
        } catch {
            self.registrationError = error.localizedDescription
        }
    }

    func openSystemNotificationSettings() {
        guard let url = URL(string: UIApplication.openNotificationSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }

    func handleRegisteredDeviceToken(_ tokenData: Data) {
        let hex = tokenData.map { String(format: "%02x", $0) }.joined()
        self.deviceTokenHex = hex
        self.registrationError = nil
        self.detectedEnvironment = Self.detectApnsEnvironment()
        onDeviceTokenReceived?(hex, detectedEnvironment)
    }

    func handleRegistrationFailure(_ error: Error) {
        self.registrationError = error.localizedDescription
    }

    func deliverDeepLink(_ link: PushDeepLink) {
        if let onDeepLinkTapped {
            onDeepLinkTapped(link)
        } else {
            pendingDeepLink = link
        }
    }

    func handleNotificationTap(userInfo: [AnyHashable: Any]) {
        deliverDeepLink(Self.parseDeepLink(from: userInfo))
    }

    func consumePendingDeepLink() -> PushDeepLink? {
        defer { pendingDeepLink = nil }
        return pendingDeepLink
    }

    func syncBadgeCount(_ count: Int) {
        let clamped = max(0, count)
        Task {
            try? await UNUserNotificationCenter.current().setBadgeCount(clamped)
        }
    }

    /// Local notification fallback when APNs is not yet configured on the daemon (or while testing
    /// locally over LAN/VPN). Deduplicates by `(entry.id, fingerprint)` so entries only alert once.
    func syncLocalFallbackNotifications(
        inbox: MobileExecutionInbox?,
        apnsConfigured: Bool,
        preferences: MobilePushPreferences?
    ) {
        guard let inbox else { return }
        syncBadgeCount(Int(inbox.totalCount))

        let keys = inbox.entries.map { entryKey(for: $0) }
        if !hasSeededLocalInbox {
            hasSeededLocalInbox = true
            locallyNotifiedFingerprints.formUnion(keys)
            return
        }

        // Only fire local notifications when APNs is NOT configured (avoid double alerts)
        // and the user granted notification permissions.
        guard !apnsConfigured, isAuthorized else {
            locallyNotifiedFingerprints.formUnion(keys)
            return
        }

        let effectivePrefs = preferences ?? MobilePushPreferences(
            enabled: true,
            categories: [
                "question_awaiting_answer",
                "blocked_agent",
                "failed_task",
                "conflicting_change",
                "decision_awaiting_approval",
            ],
            minSeverity: "low",
            includeChatMessages: false
        )
        guard effectivePrefs.enabled else {
            locallyNotifiedFingerprints.formUnion(keys)
            return
        }

        let allowedCategories = Set(effectivePrefs.categories)
        let minRank = Self.severityRank(effectivePrefs.minSeverity)
        var freshEntries: [MobileInboxEntry] = []

        for entry in inbox.entries {
            let key = entryKey(for: entry)
            if locallyNotifiedFingerprints.contains(key) {
                continue
            }
            locallyNotifiedFingerprints.insert(key)
            if allowedCategories.contains(entry.category)
                && Self.severityRank(entry.severity) >= minRank
            {
                freshEntries.append(entry)
            }
        }

        guard let top = freshEntries.first else { return }
        let content = UNMutableNotificationContent()
        if freshEntries.count == 1 {
            if let pid = top.projectId, !pid.isEmpty {
                content.title = "\(top.categoryLabel) · \(pid)"
            } else {
                content.title = "Anvil \(top.categoryLabel)"
            }
            content.subtitle = top.title
            content.body = top.summary
        } else {
            content.title = "\(freshEntries.count) Inbox Items Need You"
            content.subtitle = "\(top.categoryLabel) · \(top.title)"
            let rest = freshEntries.dropFirst().prefix(2).map(\.title).joined(separator: " · ")
            content.body = rest.isEmpty ? top.summary : rest
        }
        content.sound = .default
        content.badge = NSNumber(value: Int(inbox.totalCount))
        content.threadIdentifier = "anvil-inbox"
        content.userInfo = [
            "anvil": [
                "surface": "inbox_reels",
                "entry_id": top.id,
                "category": top.category,
                "open_count": Int(inbox.totalCount),
            ]
        ]

        let req = UNNotificationRequest(
            identifier: "anvil-local-\(top.id)-\(Int(Date().timeIntervalSince1970))",
            content: content,
            trigger: nil
        )
        UNUserNotificationCenter.current().add(req)
    }

    func resetLocalTracking() {
        hasSeededLocalInbox = false
        locallyNotifiedFingerprints.removeAll()
        syncBadgeCount(0)
    }

    private func entryKey(for entry: MobileInboxEntry) -> String {
        let fp = entry.fingerprint ?? "\(entry.title)|\(entry.summary)"
        return "\(entry.id)::\(fp)"
    }

    private static func severityRank(_ severity: String) -> Int {
        switch severity.lowercased() {
        case "critical": return 3
        case "high": return 2
        case "normal": return 1
        default: return 0
        }
    }

    nonisolated static func parseDeepLink(from userInfo: [AnyHashable: Any]) -> PushDeepLink {
        if let anvil = userInfo["anvil"] as? [AnyHashable: Any] {
            let surface = (anvil["surface"] as? String) ?? "inbox_reels"
            let entryId = anvil["entry_id"] as? String
            let messageId = anvil["message_id"] as? String
            return PushDeepLink(surface: surface, entryId: entryId, messageId: messageId)
        }
        return PushDeepLink(surface: "inbox_reels", entryId: nil, messageId: nil)
    }

    /// Inspect the embedded provisioning profile (when present) and build configuration so
    /// Xcode debug builds register as `sandbox` while TestFlight / App Store builds register as `production`.
    private static func detectApnsEnvironment() -> String {
        if let profileURL = Bundle.main.url(forResource: "embedded", withExtension: "mobileprovision"),
           let data = try? Data(contentsOf: profileURL),
           let raw = String(data: data, encoding: .isoLatin1)
        {
            if raw.contains("<key>aps-environment</key>") {
                if let range = raw.range(of: "<key>aps-environment</key>") {
                    let tail = raw[range.upperBound...].prefix(160)
                    if tail.contains("<string>development</string>") {
                        return "sandbox"
                    }
                    if tail.contains("<string>production</string>") {
                        return "production"
                    }
                }
            }
        }
        #if DEBUG
        return "sandbox"
        #else
        return "production"
        #endif
    }
}

/// Bridges UIKit APNs device token & `UNUserNotificationCenterDelegate` callbacks into `PushNotificationManager`.
@MainActor
final class AnvilAppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        PushNotificationManager.shared.refreshAuthorizationStatus()
        return true
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        PushNotificationManager.shared.handleRegisteredDeviceToken(deviceToken)
    }

    func application(
        _ application: UIApplication,
        didFailToRegisterForRemoteNotificationsWithError error: Error
    ) {
        PushNotificationManager.shared.handleRegistrationFailure(error)
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let link = PushNotificationManager.parseDeepLink(from: notification.request.content.userInfo)
        let suppressingSameActiveCard = await MainActor.run {
            if let entryId = link.entryId,
               let activeId = PushNotificationManager.shared.activeForegroundEntryId,
               activeId == entryId
            {
                return true
            }
            return false
        }
        return suppressingSameActiveCard ? [.badge] : [.banner, .sound, .badge]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        let link = PushNotificationManager.parseDeepLink(from: response.notification.request.content.userInfo)
        await MainActor.run {
            PushNotificationManager.shared.deliverDeepLink(link)
        }
    }
}
