# Anvil Agents — Thin SwiftUI iOS App (Rust UniFFI Core)

This iOS app keeps **100% of chat business logic in Rust** ([`crates/anvil-mobile-core`](../../crates/anvil-mobile-core)) via **Mozilla UniFFI 0.33** and uses **SwiftUI strictly as the visual layer**.

## Architecture Boundary

- **Rust (`crates/anvil-mobile-core`) owns everything non-visual:**
  - `anvil-protocol` wire framing & serialization
  - One-time pairing code claim (`POST /v1/pair/claim`)
  - Bearer token authentication & revocation handling (`AuthFailed`)
  - Pure-Rust TLS HTTP (`reqwest` + `rustls`) & WebSocket (`tokio-tungstenite`)
  - Self-healing WebSocket reconnect loop with exponential backoff & `(term, seq)` cursor catch-up
  - Optimistic message sends with UUID `idempotency_key`, deduplication, and failed-message retry
  - Paginated durable chat timeline (`GET /v1/chat/timeline`)
  - Actionable pending-reply inbox (`GET /v1/chat/pending` + `ResolvePendingReply`)
  - Cluster topology resolution (`archlinux (follower) → leader ubuntu-wsl`) & live activity mirroring
- **SwiftUI (`Sources/AnvilMobileApp`) owns ONLY presentation + iOS Keychain:**
  - `ChatStore.swift` — thin `@MainActor @Observable` adapter implementing `MobileChatObserver`
  - `KeychainStore.swift` — stores `{ baseURL, bearerToken, deviceID, deviceLabel }` in Keychain
  - `PairingView.swift` — pairing code & server URL entry
  - `ChatView.swift` / `QueueReceiptCardView.swift` — message bubbles, Markdown, queue receipts, pending-reply chips, activity pill, and composer

## Building for iPhone on macOS

1. Install Xcode, Rust (`aarch64-apple-ios` & `aarch64-apple-ios-sim`), and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`).
2. Build the Rust XCFramework and regenerate Swift bindings:
   ```bash
   ./apps/anvil-mobile-ios/scripts/build-ios-xcframework.sh release
   ```
3. Generate and open the Xcode project:
   ```bash
   cd apps/anvil-mobile-ios
   xcodegen generate
   open AnvilMobile.xcodeproj
   ```
4. Select your iPhone (or Simulator), set your Apple Developer signing team in Xcode Signing & Capabilities, and Run (`⌘R`).

## Testing Against Arch Linux Follower + WSL Leader

1. Ensure `anvil-agentd` on **WSL** is running as Leader and `anvil-agentd` on **Arch Linux** is peered as Follower (listening on your LAN / NetBird / Tailscale interface, e.g. `--http-bind 0.0.0.0:4180` or `--mesh-bind`).
2. On the **Arch Linux** host, mint a one-time pairing code:
   ```bash
   anvil-agentd pair --label "iPhone" --surface mobile
   ```
3. Either:
   - Enter your daemon URL (e.g. `http://anvil-agents.hazyforge.private:4180` over NetBird or `http://10.0.0.83:4180` on LAN) and pairing code in the **Anvil Agents iOS app**, **OR**
   - For immediate testing from Safari / Add-to-Home-Screen without Xcode, open the printed `Mobile PWA: http://<arch-ip>:4180/mobile#code=XXXX-XXXX` link directly on your iPhone.
