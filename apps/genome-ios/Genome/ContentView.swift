import SwiftUI

struct ContentView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: DesignTokens.sectionSpacing) {
                    connectionHeader
                    if let connectionError = displayedConnectionError {
                        ErrorCard(message: connectionError) {
                            Task { await model.connect() }
                        }
                    }
                    if let commandMessage = model.commandMessage {
                        ScrollView {
                            Text(commandMessage)
                                .font(.callout)
                                .foregroundStyle(DesignTokens.text)
                                .padding(DesignTokens.rowSpacing)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .accessibilityIdentifier("command-result")
                        }
                        .frame(maxWidth: .infinity, maxHeight: 180)
                        .background(DesignTokens.surface, in: RoundedRectangle(cornerRadius: DesignTokens.rowRadius))
                    }
                    if model.profile == nil {
                        ContentUnavailableView(
                            "还没有节点",
                            systemImage: "plus.server",
                            description: Text("先配置 mini1 和独立凭据，再建立只读连接。")
                        )
                        Button("配置 mini1") {
                            model.showAddNode()
                        }
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier("configure-node-button")
                        .frame(maxWidth: .infinity)
                    } else {
                        statusSection
                        lanesSection
                    }
                }
                .padding(DesignTokens.screenPadding)
            }
            .background(DesignTokens.background)
            .navigationTitle("Genome")
            .toolbar {
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button {
                        model.showApprovals()
                    } label: {
                        Image(systemName: "checkmark.shield")
                    }
                    .accessibilityLabel("远程审批")
                    .accessibilityIdentifier("show-approvals-button")
                    .disabled(!model.nodes.remoteApproval || model.isConnecting)
                    Button {
                        model.showCommand()
                    } label: {
                        Image(systemName: "plus")
                    }
                    .accessibilityLabel("提交任务")
                    .accessibilityIdentifier("show-command-button")
                    .disabled(!model.nodes.commandSubmission || model.isConnecting)
                    Menu {
                        ForEach(model.profiles, id: \.id) { profile in
                            Button {
                                model.selectNode(profile.id)
                            } label: {
                                if profile.id == model.profile?.id {
                                    Label(profile.name, systemImage: "checkmark")
                                } else {
                                    Text(profile.name)
                                }
                            }
                            .accessibilityIdentifier("select-node-\(profile.id)")
                        }
                        Divider()
                        Button("添加节点") { model.showAddNode() }
                            .accessibilityIdentifier("add-node-button")
                    } label: {
                        Image(systemName: "server.rack")
                    }
                    .accessibilityLabel("节点列表")
                    .accessibilityIdentifier("node-switcher")
                    Button {
                        Task { await model.connect() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新节点")
                    .accessibilityIdentifier("refresh-button")
                    .disabled(model.isConnecting || model.profile == nil)
                    Button {
                        model.showSettings()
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
            .sheet(isPresented: Binding(
                get: { model.showingCommand },
                set: { model.showingCommand = $0 }
            )) {
                CommandView(model: model)
            }
            .sheet(isPresented: Binding(
                get: { model.showingApprovals },
                set: { model.showingApprovals = $0 }
            )) {
                ApprovalsView(model: model)
            }
            .sheet(item: Binding(
                get: { model.artifactLane },
                set: { if $0 == nil { model.dismissArtifacts() } }
            )) { _ in
                ArtifactsView(model: model)
            }
        }
        .tint(DesignTokens.accent)
    }

    private var connectionHeader: some View {
        HStack(spacing: DesignTokens.mediumSpacing) {
            Image(systemName: "network")
                .font(.title2)
                .foregroundStyle(DesignTokens.accent)
                .frame(width: DesignTokens.connectionIcon, height: DesignTokens.connectionIcon)
                .background(DesignTokens.accentSoft, in: RoundedRectangle(cornerRadius: DesignTokens.mediumSpacing))
            VStack(alignment: .leading, spacing: 3) {
                Text(model.profile?.name ?? "未配置节点")
                    .font(.headline)
                    .foregroundStyle(DesignTokens.text)
                Text(connectionSubtitle)
                    .font(.subheadline)
                    .foregroundStyle(DesignTokens.textSecondary)
            }
            Spacer()
            Circle()
                .fill(statusColor)
                .frame(width: DesignTokens.statusDot, height: DesignTokens.statusDot)
                .accessibilityHidden(true)
        }
        .accessibilityElement(children: .combine)
    }

    private var displayedConnectionError: String? {
        if let connectionError = model.connectionError { return connectionError }
        if case .failed(let message) = model.nodes.phase { return message }
        return nil
    }

    private var connectionSubtitle: String {
        if model.isConnecting || model.nodes.isLoading { return "正在通过 STCP 读取节点" }
        if displayedConnectionError != nil { return "连接需要处理" }
        if model.nodes.status != nil {
            return model.nodes.commandSubmission ? "STCP · 已同步" : "STCP · 只读 · 已同步"
        }
        return "仅读取，不提交任务"
    }

    private var statusColor: Color {
        if displayedConnectionError != nil { return DesignTokens.warning }
        return model.nodes.status == nil ? DesignTokens.textSecondary : DesignTokens.success
    }

    private var statusSection: some View {
        VStack(alignment: .leading, spacing: DesignTokens.mediumSpacing) {
            Text("节点概览")
                .font(.title3.weight(.semibold))
                .foregroundStyle(DesignTokens.text)
            if let status = model.nodes.status {
                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: DesignTokens.smallSpacing) {
                    MetricView(title: "Lane", value: status.lanes, icon: "point.split.diamondpath")
                    MetricView(title: "后台执行", value: status.backgroundActive, icon: "bolt.horizontal.circle")
                    MetricView(title: "待确认", value: status.pendingProposals, icon: "checkmark.circle.badge.questionmark")
                    MetricView(title: "待审批", value: status.pendingApprovalCount, icon: "hand.raised.circle")
                }
                Text("\(status.version) · \(status.model)")
                    .font(.footnote)
                    .foregroundStyle(DesignTokens.textSecondary)
                    .lineLimit(2)
            } else if model.nodes.isLoading {
                HStack {
                    ProgressView()
                    Text("正在读取真实节点状态")
                        .foregroundStyle(DesignTokens.textSecondary)
                }
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(DesignTokens.screenPadding)
            }
            if let lastUpdated = model.nodes.lastUpdated {
                Text("更新于 \(lastUpdated.formatted(date: .omitted, time: .standard))")
                    .font(.caption)
                    .foregroundStyle(DesignTokens.textSecondary)
            }
        }
        .padding(DesignTokens.screenPadding)
        .background(DesignTokens.surface, in: RoundedRectangle(cornerRadius: DesignTokens.cardRadius))
    }

    private var lanesSection: some View {
        VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
            Text("任务 Lane")
                .font(.title3.weight(.semibold))
                .foregroundStyle(DesignTokens.text)
            if model.nodes.lanes.isEmpty && model.nodes.phase == .ready {
                ContentUnavailableView(
                    "暂无任务",
                    systemImage: "tray",
                    description: Text("节点还没有 Lane；这里只展示真实工作记录。")
                )
                .frame(minHeight: 180)
            } else {
                ForEach(model.nodes.lanes) { lane in
                    LaneRow(
                        lane: lane,
                        expanded: model.expandedLanes.contains(lane.id),
                        artifactDownload: model.nodes.artifactDownload,
                        onToggle: { model.toggleLane(lane.id) },
                        onShowArtifacts: { model.showArtifacts(lane) }
                    )
                    .background(DesignTokens.surface, in: RoundedRectangle(cornerRadius: DesignTokens.rowRadius))
                }
            }
            Text("只读摘要 · 不保存节点完整历史")
                .font(.caption)
                .foregroundStyle(DesignTokens.textSecondary)
        }
    }
}

private struct MetricView: View {
    let title: String
    let value: Int
    let icon: String

    var body: some View {
        HStack(spacing: DesignTokens.smallSpacing) {
            Image(systemName: icon)
                .foregroundStyle(DesignTokens.accent)
            VStack(alignment: .leading) {
                Text(value, format: .number)
                    .font(.title2.weight(.semibold))
                    .foregroundStyle(DesignTokens.text)
                Text(title)
                    .font(.caption)
                    .foregroundStyle(DesignTokens.textSecondary)
            }
            Spacer()
        }
        .padding(DesignTokens.mediumSpacing)
        .background(DesignTokens.surfaceSubtle, in: RoundedRectangle(cornerRadius: DesignTokens.metricRadius))
    }
}

private struct LaneRow: View {
    let lane: LaneSummary
    let expanded: Bool
    let artifactDownload: Bool
    let onToggle: () -> Void
    let onShowArtifacts: () -> Void

    private var statusColor: Color {
        switch LanePresentation.statusKind(lane.latestWorkStatus) {
        case .success: DesignTokens.success
        case .failure: DesignTokens.error
        case .warning: DesignTokens.warning
        case .active: DesignTokens.accent
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
            HStack {
                Text(lane.latestWorkStatus ?? "active")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(statusColor)
                Spacer()
                Text(LanePresentation.timestamp(lane.updatedAt))
                    .font(.caption2)
                    .foregroundStyle(DesignTokens.textSecondary)
                    .lineLimit(1)
                Image(systemName: expanded ? "chevron.up" : "chevron.down")
                    .font(.caption2)
                    .foregroundStyle(DesignTokens.textSecondary)
            }
            Text(lane.objective)
                .font(.body.weight(.medium))
                .foregroundStyle(DesignTokens.text)
                .lineLimit(expanded ? nil : 3)
                .fixedSize(horizontal: false, vertical: true)
            if let summary = lane.summary, !summary.isEmpty {
                Text(summary)
                    .font(.footnote)
                    .foregroundStyle(DesignTokens.textSecondary)
                    .lineLimit(expanded ? nil : 2)
            }
            if expanded && artifactDownload {
                Button("产物", action: onShowArtifacts)
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier("show-artifacts-\(lane.id)")
            }
        }
        .padding(DesignTokens.rowSpacing)
        .contentShape(Rectangle())
        .onTapGesture(perform: onToggle)
        .accessibilityElement(children: expanded && artifactDownload ? .contain : .combine)
        .accessibilityAddTraits(expanded && artifactDownload ? [] : .isButton)
        .accessibilityHint(expanded ? "收起任务详情" : "展开任务详情")
        .accessibilityIdentifier("lane-\(lane.id)")
    }
}

private struct ErrorCard: View {
    let message: String
    let retry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: DesignTokens.mediumSpacing) {
            Label(message, systemImage: "exclamationmark.triangle")
                .accessibilityIdentifier("connection-error")
                .font(.callout)
                .foregroundStyle(DesignTokens.text)
                .fixedSize(horizontal: false, vertical: true)
            Button("重试连接", action: retry)
                .buttonStyle(.bordered)
                .accessibilityIdentifier("retry-connection-button")
        }
        .padding(DesignTokens.rowSpacing)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(DesignTokens.warningSoft, in: RoundedRectangle(cornerRadius: DesignTokens.rowRadius))
    }
}

#if DEBUG
#Preview("正常") {
    ContentView(model: .preview())
}
#endif
