import Foundation

extension AppModel {
    func showTaskDetail(_ lane: LaneSummary) {
        guard nodes.laneEventSupport, let profile else { return }
        let saved = commandDrafts.load(nodeID: followUpDraftKey(nodeID: profile.id, laneID: lane.id))
        detailLane = lane
        laneEvents = []
        laneDetailMessage = saved == nil ? nil : "上次提交未确认受理，可使用原命令 ID 重试"
        followUpDraft = saved?.objective ?? ""
        lastFollowUpCommandID = saved?.id
        Task { await refreshLaneEvents() }
    }

    func dismissTaskDetail() {
        detailLane = nil
        isSendingFollowUp = false
    }

    func refreshLaneEvents() async {
        guard let profile, let lane = detailLane else { return }
        isLoadingLaneEvents = true
        do {
            var after: UInt64?
            var records: [SessionEventSummary] = []
            var identifiers = Set<UInt64>()
            var completed = false
            for _ in 0..<100 {
                let page = try await nodes.laneEvents(id: lane.id, after: after, limit: 100)
                for event in page.items {
                    guard identifiers.insert(event.seq).inserted else { throw AppError.duplicateRecord }
                    records.append(event)
                }
                if !page.hasMore {
                    completed = true
                    break
                }
                guard let next = page.nextCursor, next != after else { throw AppError.invalidCursor }
                after = next
            }
            guard completed else { throw AppError.paginationLimit }
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneEvents = records
            laneDetailMessage = records.isEmpty ? "还没有执行记录" : nil
        } catch {
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneDetailMessage = error.localizedDescription
        }
        isLoadingLaneEvents = false
    }

    func updateFollowUp(_ text: String) {
        followUpDraft = text
    }

    func sendFollowUp() async {
        guard let profile, let lane = detailLane, nodes.laneContinueSupport, !isSendingFollowUp else { return }
        let objective = followUpDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !objective.isEmpty else {
            laneDetailMessage = "请输入要补充或追问的内容"
            return
        }
        let key = followUpDraftKey(nodeID: profile.id, laneID: lane.id)
        let draft: CommandDraft
        do {
            draft = followUpCommandDraft(
                existing: commandDrafts.load(nodeID: key),
                nodeID: profile.id,
                laneID: lane.id,
                objective: objective,
                newID: UUID().uuidString.lowercased()
            )
            try commandDrafts.save(draft)
        } catch {
            laneDetailMessage = error.localizedDescription
            return
        }
        let id = draft.id
        isSendingFollowUp = true
        laneDetailMessage = nil
        lastFollowUpCommandID = id
        do {
            let command = try await nodes.continueLane(id: id, laneID: lane.id, objective: objective)
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            commandDrafts.clear(nodeID: key)
            lastFollowUpCommandID = command.id
            followUpDraft = ""
            laneDetailMessage = command.status == "waiting_confirmation"
                ? "补充要求已形成新提案，请到“待我处理”确认后执行"
                : command.message
            nodes.refresh()
        } catch {
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneDetailMessage = "\(error.localizedDescription)；重试将沿用原命令 ID"
        }
        isSendingFollowUp = false
    }
}
