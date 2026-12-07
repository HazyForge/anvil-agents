import SwiftUI

@main
struct AnvilMobileApp: App {
    @State private var store = ChatStore()

    var body: some Scene {
        WindowGroup {
            RootContainerView(store: store)
                .preferredColorScheme(.dark)
        }
    }
}

private struct RootContainerView: View {
    let store: ChatStore

    var body: some View {
        if store.isPaired {
            ChatView(store: store)
        } else {
            PairingView(store: store)
        }
    }
}
