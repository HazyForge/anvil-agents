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
  - Curated Execution Inbox for vertical Reels triage (`GetExecutionInbox`, canonical inbox actions, Steward curation/restore, Direct Discuss via `RouteInterAgentMessage`, Aside Advisor via `SendChatAside`)
  - Direct APNs device token registration & preference sync (`RegisterPushToken`, `UpdatePushPreferences`, `SendTestPush`)
  - Cluster topology resolution (`archlinux (follower) → leader ubuntu-wsl`) & live activity mirroring
- **SwiftUI (`Sources/AnvilMobileApp`) owns ONLY presentation + iOS Keychain + APNs/UNUserNotificationCenter glue:**
  - `ChatStore.swift` — thin `@MainActor @Observable` adapter implementing `MobileChatObserver`
  - `KeychainStore.swift` — stores `{ baseURL, bearerToken, deviceID, deviceLabel }` in Keychain
  - `PushNotificationManager.swift` — APNs device token bridge, live app badge counts, local notification fallback, and deep links into Inbox Reels
  - `InboxReelsView.swift` / `InboxDiscussSheetView.swift` / `PushSettingsSheetView.swift` — vertical swipe Reels Execution Inbox, Direct Discuss + Aside sheet, and push preference controls
  - `ProductSpecStore.swift` / `ProductSpecViews.swift` — read, create, and amend `docs/PRODUCT_SPEC.md` (Guidelines → Product Spec) and resolve per-change/conflict cards in Chat and Inbox Reels. Saving and resolving need the `admin` device scope; default pairings can read and send changes for review
  - `GlobalPauseClient.swift` / `GlobalPauseStore.swift` / `GlobalPauseViews.swift` — Pause All / Resume All and the paused banner. Exception to the Rust-only networking rule: this calls `/v1/runtime/pause` and `/v1/runtime/resume` and follows `global_pause_changed` over its own `/v1/ws` connection in Swift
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
   - Enter your daemon URL (e.g. `http://anvil-host.local:4180` over VPN/mesh or `http://<lan-ip>:4180` on LAN) and pairing code in the **Anvil Agents iOS app**, **OR**
     - For immediate testing from Safari / Add-to-Home-Screen without Xcode, open the printed `Mobile PWA: http://<arch-ip>:4180/mobile#code=XXXX-XXXX` link directly on your iPhone.

## Configuring Direct iOS Push Notifications (APNs `.p8`)

The Leader `anvil-agentd` delivers Steward-deduplicated, burst-coalesced push notifications directly over Apple APNs HTTP/2 (works locked, backgrounded, or off-LAN, with live badge counts and deep links straight to the Inbox Reel card). Until APNs is configured, the iOS app automatically uses local notifications while connected.

1. In Apple Developer → **Certificates, Identifiers & Profiles → Keys**, create a key with **Apple Push Notifications service (APNs)** enabled and download `AuthKey_<KEY_ID>.p8`.
2. Make sure the Push Notifications capability is enabled for App ID `io.hazyforge.anvilchat` (already declared in `Resources/AnvilMobile.entitlements`).
3. Configure the Leader daemon once (persists with `0600` permissions under `<data_dir>/apns_config.json`, or use `ANVIL_APNS_*` env vars):
   ```bash
   anvil-agentd push configure-apns \
     --key-id <KEY_ID> \
     --team-id CS54B27626 \
     --key-file /path/to/AuthKey_<KEY_ID>.p8 \
     --bundle-id io.hazyforge.anvilchat
   ```
4. Verify status and send a test alert to your paired iPhone:
   ```bash
   anvil-agentd push status
   anvil-agentd push devices
   anvil-agentd push test
   ```
