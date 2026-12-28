import SwiftUI

@main
struct AnvilMobileApp: App {
    @UIApplicationDelegateAdaptor(AnvilAppDelegate.self) private var appDelegate
    @State private var store = ChatStore()

    var body: some Scene {
        WindowGroup {
            RootContainerView(store: store)
                .preferredColorScheme(.dark)
        }
    }
}

private struct RootContainerView: View {
    @Bindable var store: ChatStore

    var body: some View {
        Group {
            if store.isPaired {
                VStack(spacing: 0) {
                    GlobalPauseBannerView(store: store.globalPause)
                    PairedTabsContainerView(store: store)
                        .environment(store.guidelines.productSpec)
                }
                    .modifier(GlobalPausePromptModifier(store: store.globalPause))
                    .sheet(item: $store.discussContext) { ctx in
                        InboxDiscussSheetView(store: store, context: ctx)
                    }
                    .sheet(isPresented: $store.showPushSettingsSheet) {
                        PushSettingsSheetView(store: store)
                    }
                    .sheet(isPresented: Binding(
                        get: { store.browserHandoff.showAuthSheet },
                        set: { store.browserHandoff.showAuthSheet = $0 }
                    )) {
                        HarnessAuthListSheetView(store: store.browserHandoff)
                    }
                    .sheet(item: Binding(
                        get: { store.browserHandoff.activeSession },
                        set: { store.browserHandoff.activeSession = $0 }
                    )) { session in
                        BrowserHandoffSheetView(store: store.browserHandoff, session: session)
                    }
                    .sheet(isPresented: Binding(
                        get: { store.artifacts.showBrowserSheet },
                        set: { store.artifacts.showBrowserSheet = $0 }
                    )) {
                        ProjectArtifactsSheetView(artifactStore: store.artifacts)
                    }
                    .sheet(item: Binding(
                        get: { store.artifacts.activeArtifact },
                        set: { store.artifacts.activeArtifact = $0 }
                    )) { artifact in
                        ArtifactPlayerSheetView(artifactStore: store.artifacts, artifact: artifact)
                    }
                    .task {
                        await PushNotificationManager.shared.ensureRegisteredOnLaunch()
                    }
            } else {
                PairingView(store: store)
            }
        }
    }
}

private struct PairedTabsContainerView: View {
    @Bindable var store: ChatStore

    var body: some View {
        if #available(iOS 18.0, *) {
            TabView(selection: $store.selectedTab) {
                Tab("Inbox", systemImage: "rectangle.stack.fill", value: MobileAppTab.inbox) {
                    InboxReelsView(store: store)
                }
                .badge(store.inboxTotalCount)

                Tab("Chat", systemImage: "bubble.left.and.bubble.right.fill", value: MobileAppTab.chat) {
                    ChatView(store: store)
                }

                Tab("Guidelines", systemImage: "doc.text.magnifyingglass", value: MobileAppTab.guidelines) {
                    GuidelinesView(store: store, guidelines: store.guidelines)
                }

                Tab("Live Iso", systemImage: "cube.transparent", value: MobileAppTab.liveIso) {
                    LiveIsoTabView(store: store)
                }
            }
            .tint(.orange)
        } else {
            TabView(selection: $store.selectedTab) {
                InboxReelsView(store: store)
                    .tabItem {
                        Label("Inbox", systemImage: "rectangle.stack.fill")
                    }
                    .badge(store.inboxTotalCount)
                    .tag(MobileAppTab.inbox)

                ChatView(store: store)
                    .tabItem {
                        Label("Chat", systemImage: "bubble.left.and.bubble.right.fill")
                    }
                    .tag(MobileAppTab.chat)

                GuidelinesView(store: store, guidelines: store.guidelines)
                    .tabItem {
                        Label("Guidelines", systemImage: "doc.text.magnifyingglass")
                    }
                    .tag(MobileAppTab.guidelines)

                LiveIsoTabView(store: store)
                    .tabItem {
                        Label("Live Iso", systemImage: "cube.transparent")
                    }
                    .tag(MobileAppTab.liveIso)
            }
            .tint(.orange)
        }
    }
}

private struct LiveIsoTabView: View {
    let store: ChatStore

    var body: some View {
        NavigationStack {
            Group {
                if let isoURL = store.liveIsoURL {
                    LiveIsoWebView(url: isoURL)
                } else {
                    ContentUnavailableView(
                        "Live Iso Unavailable",
                        systemImage: "cube.transparent",
                        description: Text("Connect to a daemon endpoint to open the live isometric factory view.")
                    )
                }
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .navigationTitle("Live Iso")
            .navigationBarTitleDisplayMode(.inline)
        }
    }
}
