import SwiftUI

/// Strictly read-only native SwiftUI rendering of an app-verified inline `MobileQueueReceipt`.
struct QueueReceiptCardView: View {
    let receipt: MobileQueueReceipt

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                HStack(spacing: 5) {
                    Circle()
                        .fill(statusColor)
                        .frame(width: 7, height: 7)
                        .accessibilityHidden(true)
                    Text(receipt.projectName.isEmpty ? receipt.projectId : receipt.projectName)
                        .font(.caption.weight(.bold))
                        .foregroundStyle(.orange)
                }
                Spacer()
                Text(statusDisplay)
                    .font(.caption2.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(statusColor.opacity(0.18), in: Capsule())
                    .foregroundStyle(statusColor)
            }

            Text(receipt.goal)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)

            if !receipt.understood.isEmpty {
                Text(receipt.understood)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if receipt.items.count >= 2 || (receipt.status == "completed" && !receipt.items.isEmpty) {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(receipt.items, id: \.self) { item in
                        HStack(spacing: 8) {
                            Text(item.title)
                                .font(.caption)
                                .foregroundStyle(.primary)
                                .lineLimit(2)
                            Spacer()
                            Text(item.status.replacingOccurrences(of: "_", with: " "))
                                .font(.caption2)
                                .foregroundStyle(item.status == "completed" ? .mint : .secondary)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 7))
                    }
                }
                .padding(.top, 2)
            }

            if let nextStep = receipt.nextStep, !nextStep.isEmpty {
                Text("\(receipt.status == "completed" ? "Status" : "Next"): \(nextStep)")
                    .font(.caption2)
                    .foregroundStyle(receipt.status == "completed" ? .mint : .blue)
                    .padding(.top, 2)
            }
        }
        .padding(10)
        .background(Color(red: 0.07, green: 0.09, blue: 0.14), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(statusColor.opacity(0.35), lineWidth: 1)
        )
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(receipt.projectName), \(statusDisplay): \(receipt.goal)")
    }

    private var statusDisplay: String {
        switch receipt.status {
        case "completed": return "✓ Completed"
        case "in_progress": return "In progress"
        case "waiting_to_start": return "Waiting"
        case "updated": return "Updated"
        default: return "Queued"
        }
    }

    private var statusColor: Color {
        switch receipt.status {
        case "completed": return .mint
        case "in_progress": return .green
        case "waiting_to_start": return .yellow
        case "updated": return .blue
        default: return .orange
        }
    }
}
