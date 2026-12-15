import SwiftUI

struct ContentView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 18) {
                    connectionHeader
                    if let connectionError = model.connectionError {
                        ErrorCard(message: connectionError) {
                            Task { await model.connect() }
                        }
                    }
                    if model.profile == nil {
                        ContentUnavailableView(
                            "还没有节点",
                            systemImage: "plus.server",
                            description: Text("先配置 mini1 和独立凭据，再建立只读连接。")
                        )
                        Button("配置 mini1") {
                            model.showingSettings = true
                        }
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier("configure-node-button")
                        .frame(maxWidth: .infinity)
                    } else {
                        statusSection
                        lanesSection
                    }
                }
                .padding()
            }
            .background(Color(.systemGroupedBackground))
            .navigationTitle("Genome")
            .toolbar {
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button {
                        Task { await model.connect() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新节点")
                    .accessibilityIdentifier("refresh-button")
                    .disabled(model.isConnecting || model.profile == nil)
                    Button {
                        model.showingSettings = true
                    } label: {
                        Image(systemName: "slider.horizontal.3")
                    }
                    .accessibilityLabel("节点设置")
                    .accessibilityIdentifier("settings-button")
                }
            }
            .task { model.load() }
            .refreshable { await model.connect() }
            .sheet(isPresented: Binding(
                get: { model.showingSettings },
                set: { model.showingSettings = $0 }
            )) {
                NodeSettingsView(model: model)
            }
        }
    }

    private var connectionHeader: some View {
        HStack(spacing: 12) {
            Image(systemName: "network")
                .font(.title2)
                .foregroundStyle(Color.accentColor)
                .frame(width: 42, height: 42)
                .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
            VStack(alignment: .leading, spacing: 3) {
                Text(model.profile?.name ?? "未配置节点")
                    .font(.headline)
                Text(connectionSubtitle)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Circle()
                .fill(statusColor)
                .frame(width: 10, height: 10)
                .accessibilityHidden(true)
        }
        .accessibilityElement(children: .combine)
    }

    private var connectionSubtitle: String {
        if model.isConnecting || model.nodes.isLoading { return "正在通过 STCP 读取节点" }
        if model.connectionError != nil { return "连接需要处理" }
        if model.nodes.status != nil { return "STCP · 只读 · 已同步" }
        return "仅读取，不提交任务"
    }

    private var statusColor: Color {
        if model.connectionError != nil { return .orange }
        return model.nodes.status == nil ? .secondary : .green
    }

    private var statusSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("节点概览")
                .font(.title3.weight(.semibold))
            if let status = model.nodes.status {
                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                    MetricView(title: "Lane", value: status.lanes, icon: "point.split.diamondpath")
                    MetricView(title: "后台执行", value: status.backgroundActive, icon: "bolt.horizontal.circle")
                    MetricView(title: "待确认", value: status.pendingProposals, icon: "checkmark.circle.badge.questionmark")
                    MetricView(title: "待审批", value: status.pendingApprovalCount, icon: "hand.raised.circle")
                }
                Text("\(status.version) · \(status.model)")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            } else if model.nodes.isLoading {
                HStack {
                    ProgressView()
                    Text("正在读取真实节点状态")
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .center)
                .padding()
            }
            if let lastUpdated = model.nodes.lastUpdated {
                Text("更新于 \(lastUpdated.formatted(date: .omitted, time: .standard))")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(16)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 18))
    }

    private var lanesSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("任务 Lane")
                .font(.title3.weight(.semibold))
            if model.nodes.lanes.isEmpty && model.nodes.phase == .ready {
                ContentUnavailableView(
                    "暂无任务",
                    systemImage: "tray",
                    description: Text("节点还没有 Lane；这里只展示真实工作记录。")
                )
                .frame(minHeight: 180)
            } else {
                ForEach(model.nodes.lanes) { lane in
                    LaneRow(lane: lane)
                        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 14))
                }
            }
            Text("只读摘要 · 不保存节点完整历史")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }
}

private struct MetricView: View {
    let title: String
    let value: Int
    let icon: String

    var body: some View {
        HStack {
            Image(systemName: icon)
                .foregroundStyle(Color.accentColor)
            VStack(alignment: .leading) {
                Text(value, format: .number)
                    .font(.title2.weight(.semibold))
                Text(title)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
        }
        .padding(12)
        .background(Color(.tertiarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 12))
    }
}

private struct LaneRow: View {
    let lane: LaneSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                Text(lane.latestWorkStatus ?? "active")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Color.accentColor)
                Spacer()
                Text(lane.updatedAt)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Text(lane.objective)
                .font(.body.weight(.medium))
                .fixedSize(horizontal: false, vertical: true)
            if let summary = lane.summary, !summary.isEmpty {
                Text(summary)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
            }
        }
        .padding(14)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("lane-\(lane.id)")
    }
}

private struct ErrorCard: View {
    let message: String
    let retry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label(message, systemImage: "exclamationmark.triangle")
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            Button("重试连接", action: retry)
                .buttonStyle(.bordered)
                .accessibilityIdentifier("retry-connection-button")
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 14))
    }
}

#if DEBUG
#Preview("正常") {
    ContentView(model: .preview())
}
#endif
