import Foundation
import Security

/// One user-configured daemon endpoint (e.g. home LAN address, VPN/mesh address, or secondary peer)
/// saved alongside the paired device credentials so the user can switch routes without re-pairing.
struct SavedEndpoint: Codable, Equatable, Hashable, Identifiable, Sendable {
    let id: String
    var label: String
    var url: String

    init(id: String = UUID().uuidString, label: String, url: String) {
        self.id = id
        self.label = label
        self.url = url
    }

    static func normalizedURL(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        let withScheme: String
        if trimmed.contains("://") {
            withScheme = trimmed
        } else {
            withScheme = "http://\(trimmed)"
        }
        return withScheme.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
    }

    static func defaultLabel(for url: String) -> String {
        if let host = URLComponents(string: url)?.host, !host.isEmpty {
            return host
        }
        return url
    }
}

/// Minimal iOS Keychain wrapper storing paired daemon credentials (`baseURL`, `bearerToken`,
/// `deviceLabel`) and user-saved daemon endpoints. All protocol, pairing, networking, and state
/// logic lives in Rust (`anvil-mobile-core`).
struct StoredCredentials: Codable, Equatable, Sendable {
    let baseURL: String
    let bearerToken: String
    let deviceID: String
    let deviceLabel: String
    let savedEndpoints: [SavedEndpoint]

    private enum CodingKeys: String, CodingKey {
        case baseURL
        case bearerToken
        case deviceID
        case deviceLabel
        case savedEndpoints
    }

    init(
        baseURL: String,
        bearerToken: String,
        deviceID: String,
        deviceLabel: String,
        savedEndpoints: [SavedEndpoint]? = nil
    ) {
        let normalizedBase = SavedEndpoint.normalizedURL(baseURL)
        self.baseURL = normalizedBase.isEmpty ? baseURL : normalizedBase
        self.bearerToken = bearerToken
        self.deviceID = deviceID
        self.deviceLabel = deviceLabel
        self.savedEndpoints = Self.reconciledEndpoints(
            savedEndpoints ?? [],
            activeURL: self.baseURL
        )
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let rawBase = try container.decode(String.self, forKey: .baseURL)
        let normalizedBase = SavedEndpoint.normalizedURL(rawBase)
        let activeBase = normalizedBase.isEmpty ? rawBase : normalizedBase
        let token = try container.decode(String.self, forKey: .bearerToken)
        let devID = try container.decode(String.self, forKey: .deviceID)
        let devLabel = try container.decode(String.self, forKey: .deviceLabel)
        let decodedEndpoints = try container.decodeIfPresent([SavedEndpoint].self, forKey: .savedEndpoints) ?? []
        self.baseURL = activeBase
        self.bearerToken = token
        self.deviceID = devID
        self.deviceLabel = devLabel
        self.savedEndpoints = Self.reconciledEndpoints(decodedEndpoints, activeURL: activeBase)
    }

    static func reconciledEndpoints(_ endpoints: [SavedEndpoint], activeURL: String) -> [SavedEndpoint] {
        var result: [SavedEndpoint] = []
        var seenURLs: Set<String> = []

        for item in endpoints {
            let norm = SavedEndpoint.normalizedURL(item.url)
            guard !norm.isEmpty else { continue }
            let key = norm.lowercased()
            guard !seenURLs.contains(key) else { continue }
            seenURLs.insert(key)
            let trimmedLabel = item.label.trimmingCharacters(in: .whitespacesAndNewlines)
            result.append(
                SavedEndpoint(
                    id: item.id,
                    label: trimmedLabel.isEmpty ? SavedEndpoint.defaultLabel(for: norm) : trimmedLabel,
                    url: norm
                )
            )
        }

        let normActive = SavedEndpoint.normalizedURL(activeURL)
        if !normActive.isEmpty && !seenURLs.contains(normActive.lowercased()) {
            result.insert(
                SavedEndpoint(
                    label: SavedEndpoint.defaultLabel(for: normActive),
                    url: normActive
                ),
                at: 0
            )
        }
        return result
    }
}

enum KeychainStore {
    private static let service = "io.hazyforge.anvilchat.credentials"
    private static let account = "default-daemon"

    static func load() -> StoredCredentials? {
        let query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrAccount: account,
            kSecReturnData: true,
            kSecMatchLimit: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else {
            return nil
        }
        return try? JSONDecoder().decode(StoredCredentials.self, from: data)
    }

    static func save(_ credentials: StoredCredentials) {
        guard let data = try? JSONEncoder().encode(credentials) else { return }
        delete()
        let attrs: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrAccount: account,
            kSecValueData: data,
            kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        SecItemAdd(attrs as CFDictionary, nil)
    }

    static func delete() {
        let query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrAccount: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}
