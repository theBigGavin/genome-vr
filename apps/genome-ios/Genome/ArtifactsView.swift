import SwiftUI

extension AppModel {
    func showArtifacts(_ lane: LaneSummary) {
        guard nodes.artifactDownload else { return }
        artifactLane = lane
        artifacts = []
        artifactResults = [:]
        artifactMessage = nil
        Task { await refreshArtifacts() }
    }

    func dismissArtifacts() {
        artifactLane = nil
        downloadingArtifacts = []
    }

    func refreshArtifacts() async {
        guard let profile, let lane = artifactLane, nodes.artifactDownload else { return }
        isLoadingArtifacts = true
        do {
            let records = try await nodes.artifacts(laneID: lane.id)
            guard profile.id == self.profile?.id, lane.id == artifactLane?.id else { return }
            artifacts = records
            artifactMessage = records.isEmpty ? "这个 Lane 还没有可下载的验收产物" : nil
        } catch {
            guard profile.id == self.profile?.id, lane.id == artifactLane?.id else { return }
            artifactMessage = error.localizedDescription
        }
        isLoadingArtifacts = false
    }

    func downloadArtifact(_ record: EvidenceSummary) async {
        guard let profile, artifactLane != nil, nodes.artifactDownload,
              !downloadingArtifacts.contains(record.id) else { return }
        downloadingArtifacts.insert(record.id)
        defer { downloadingArtifacts.remove(record.id) }
        do {
            let artifact = try await nodes.artifact(id: record.id)
            guard profile.id == self.profile?.id, artifactLane != nil else { return }
            let saved = try await Task.detached(priority: .utility) {
                try ArtifactSaver.save(artifact, nodeID: profile.id)
            }.value
            artifactResults[record.id] = "已保存：\(saved.lastPathComponent)"
        } catch {
            guard profile.id == self.profile?.id, artifactLane != nil else { return }
            artifactResults[record.id] = error.localizedDescription
        }
    }
}

struct ArtifactsView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            Group {
                if model.artifacts.isEmpty && !model.isLoadingArtifacts {
                    ContentUnavailableView(
                        "没有可下载产物",
                        systemImage: "shippingbox",
                        description: Text("仅显示验收成功且绑定当前工作区文件的记录")
                    )
                } else {
                    List {
                        ForEach(model.artifacts) { artifact in
                            VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
                                Text(artifact.artifactLocation)
                                    .font(.headline)
                                    .accessibilityIdentifier("artifact-name-\(artifact.id)")
                                Text(artifact.description)
                                    .font(.callout)
                                    .foregroundStyle(DesignTokens.textSecondary)
                                Text(artifact.contentHash)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(DesignTokens.textSecondary)
                                    .lineLimit(2)
                                Button {
                                    Task { await model.downloadArtifact(artifact) }
                                } label: {
                                    if model.downloadingArtifacts.contains(artifact.id) {
                                        ProgressView()
                                    } else {
                                        Label("校验并下载", systemImage: "arrow.down.circle")
                                    }
                                }
                                .buttonStyle(.borderedProminent)
                                .accessibilityIdentifier("download-artifact-\(artifact.id)")
                                .disabled(model.downloadingArtifacts.contains(artifact.id))
                                if let result = model.artifactResults[artifact.id] {
                                    Text(result)
                                        .font(.callout)
                                        .foregroundStyle(DesignTokens.text)
                                        .textSelection(.enabled)
                                        .accessibilityIdentifier("artifact-message-\(artifact.id)")
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("验收产物")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { model.dismissArtifacts() }
                        .accessibilityIdentifier("close-artifacts")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        Task { await model.refreshArtifacts() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新产物")
                    .accessibilityIdentifier("refresh-artifacts")
                    .disabled(model.isLoadingArtifacts)
                }
            }
            .safeAreaInset(edge: .bottom) {
                if let message = model.artifactMessage {
                    Text(message)
                        .font(.callout)
                        .padding(DesignTokens.screenPadding)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(DesignTokens.warningSoft)
                        .accessibilityIdentifier("artifact-message")
                }
            }
        }
        .tint(DesignTokens.accent)
    }
}
