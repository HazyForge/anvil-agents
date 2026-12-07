import Foundation
import Security

/// Minimal iOS Keychain wrapper storing only paired daemon credentials (`baseURL`, `bearerToken`,
/// `deviceLabel`). All protocol, pairing, networking, and state logic lives in Rust (`anvil-mobile-core`).
struct StoredCredentials: Codable, Equatable, Sendable {
    let baseURL: String
    let bearerToken: String
    let deviceID: String
    let deviceLabel: String
}

enum KeychainStore {
    private static let service = "com.hazyforge.anvilmobile.credentials"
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
