import SwiftUI

/// Shown above every tab while all work is paused, or when a Pause All request failed.
struct GlobalPauseBannerView: View {
    let store: GlobalPauseStore

    var body: some View {
        if let state = store.state, state.globalPaused {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "pause.circle.fill")
                    .font(.subheadline)
                    .foregroundStyle(.orange)
                    .accessibilityHidden(true)

                VStack(alignment: .leading, spacing: 2) {
                    Text(headline(for: state))
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.primary)
                    Text(detail(for: state))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let error = store.error {
                        Text(error)
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                Button {
                    store.resumeAll()
                } label: {
                    if store.activity == nil {
                        Text("Resume All")
                    } else {
                        ProgressView()
                            .controlSize(.small)
                    }
                }
                .font(.footnote.weight(.semibold))
                .buttonStyle(.borderedProminent)
                .tint(.orange)
                .disabled(!store.canAct)
                .accessibilityLabel(store.activity == .pausing ? "Pausing" : "Resume All")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 9)
            .background(Color(red: 0.16, green: 0.11, blue: 0.05))
        } else if let error = store.error {
            HStack(spacing: 10) {
                Text(error)
                    .font(.footnote)
                    .foregroundStyle(.red)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button("Dismiss") { store.error = nil }
                    .font(.footnote.weight(.semibold))
                    .buttonStyle(.bordered)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            .background(Color(red: 0.16, green: 0.05, blue: 0.06))
        }
    }

    private func headline(for state: GlobalPauseState) -> String {
        var text = "All work paused"
        if let at = state.pausedAt {
            let time = Calendar.current.isDateInToday(at)
                ? at.formatted(date: .omitted, time: .shortened)
                : at.formatted(date: .abbreviated, time: .shortened)
            text += " since \(time)"
        }
        if let reason = state.reason, !reason.isEmpty {
            text += ": \(reason)"
        }
        return text
    }

    private func detail(for state: GlobalPauseState) -> String {
        if store.activity == .pausing {
            return "Stopping active builders…"
        }
        let staying = state.projectsStayingPaused
        if staying > 0 {
            return "Work items stay in the queue. Resume All leaves \(staying) project\(staying == 1 ? "" : "s") paused, as before."
        }
        return "Work items stay in the queue. Resume All restores every project."
    }
}

/// Compact icon toggle for top bars.
struct GlobalPauseIconButton: View {
    let store: GlobalPauseStore

    var body: some View {
        Button {
            if store.isPaused {
                store.resumeAll()
            } else {
                store.askToPause()
            }
        } label: {
            Group {
                if store.activity == nil {
                    Image(systemName: store.isPaused ? "play.fill" : "pause.fill")
                } else {
                    ProgressView()
                        .controlSize(.mini)
                }
            }
            .font(.subheadline.weight(.semibold))
            .frame(width: 30, height: 30)
            .background(Color.white.opacity(0.07), in: Circle())
            .foregroundStyle(store.isPaused ? Color.orange : Color.secondary)
        }
        .buttonStyle(.plain)
        .disabled(!store.canAct)
        .accessibilityLabel(store.isPaused ? "Resume All" : "Pause All")
    }
}

/// Menu row for the Chat title menu.
struct GlobalPauseMenuButton: View {
    let store: GlobalPauseStore

    var body: some View {
        Button {
            if store.isPaused {
                store.resumeAll()
            } else {
                store.askToPause()
            }
        } label: {
            Label(
                store.isPaused ? "Resume All" : "Pause All…",
                systemImage: store.isPaused ? "play.circle" : "pause.circle"
            )
        }
        .disabled(!store.canAct)
    }
}

/// Confirms Pause All, with an optional reason other devices will see.
struct GlobalPausePromptModifier: ViewModifier {
    @Bindable var store: GlobalPauseStore

    func body(content: Content) -> some View {
        content.alert("Pause all work?", isPresented: $store.showPausePrompt) {
            TextField("Reason (optional)", text: $store.reasonDraft)
            Button("Cancel", role: .cancel) {}
            Button("Pause All") { store.pauseAll() }
        } message: {
            Text("Stops builders and background loops to free CPU and RAM. Work items stay in the queue.")
        }
    }
}
