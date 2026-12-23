# Anvil Agents Desktop

Chat-first, cross-platform (Windows 11 + Linux) daily-driver desktop application for `anvil-agentd`, built with **Tauri 2** (native Rust backend speaking `anvil-protocol` directly) and a lightweight React/TypeScript WebView.

## What It Includes

- **Chat-first daily driver**: Centered reading column with Markdown + copyable code blocks, verified inline Queue Receipt cards, multi-chat stacks, full-text archive search (`Ctrl+K`), optimistic sending with idempotency retry, target worker node selection, and live Ops terminal cards.
- **Pending Replies & Live Browser Handoffs**: Inline warm-amber action banners in chat plus a unified `Inbox` tab for one-click approvals, choices, and remote interactive browser handoff / OAuth callback relay.
- **Runs & Projects Drawer** (`Ctrl+.`): Live active builder runs (harness, tool activity, rolling summary, plan steps, Pause/Resume/Abort), PM inbox queues, project work items (Steer/Cancel/Feed), and read-only cross-node Workspace Files & Diff inspection.
- **Product Spec**: Read, create, and amend each project's `docs/PRODUCT_SPEC.md`, and approve, edit, or reject proposed changes and conflicts one card at a time.
- **Pause All / Resume All**: Stop all builders and background loops from the chat header, and later restore each project's earlier pause setting. Synced live with Studio, mobile, and the CLI.
- **System Tray & Close-to-Tray**: Live status icon (`online`, `active`, `needs attention`, `offline`), dynamic tooltip, unread/pending jump item, New Chat, and one-click Connection Profile switching straight from the tray menu.
- **Native OS Notifications**: Windows 11 Toasts and Linux D-Bus/libnotify alerts for live pending replies, browser handoffs, and finished/failed builder runs (suppressed during replay and optionally when the window is focused).
- **Connection & Peer Switcher + Pairing**: Preconfigured for `Local WSL Prod` (`http://127.0.0.1:4180`) and `Arch Linux Peer` (`http://127.0.0.1:4181`), plus live cluster topology switching, NetBird/Tailscale mesh discovery, and one-time pairing code claim (`ClientSurface::Desktop`). Device bearer tokens stay strictly in the native Rust config file and are never sent to JavaScript.

## Keyboard Shortcuts

- `Ctrl+N` — Create a fresh chat stack
- `Ctrl+K` — Search chat archive & quick-jump palette
- `Ctrl+.` — Toggle right Runs & Projects drawer
- `Ctrl+B` — Toggle left sidebar
- `Ctrl+,` — Open Connections, Pairing & Settings

## Build & Install

### Linux / WSLg

```bash
./scripts/build-desktop.sh
anvil-desktop
```

### Windows 11 (Native `.exe` talking to WSL2 / LAN / NetBird)

Run in Windows PowerShell (from this repo or via `\\wsl.localhost\...`):

```powershell
powershell -ExecutionPolicy Bypass -File "\\wsl.localhost\Ubuntu\home\<user>\path\to\anvil-agents\scripts\build-desktop.ps1" -Launch
```

This builds `anvil-desktop.exe` with your Windows Rust MSVC toolchain, installs it to `%LOCALAPPDATA%\Programs\AnvilAgentsDesktop\anvil-desktop.exe`, and adds **Anvil Agents** to your Start Menu.

## Pairing with a Remote Peer (NetBird / Tailscale / LAN)

On the target daemon host:

```bash
anvil-agentd pair --label "My Desktop" --surface desktop
```

Then open **Connections → Pair with Code** (`Ctrl+,`) in Anvil Agents Desktop and enter the daemon URL and one-time code.
