import SwiftUI

/// Drives the interactive traceroute flow: trigger a run, poll the snapshot
/// until it completes, and list recent history. Traceroute is member-allowed
/// (read-only diagnostic) but does dispatch an agent task, so the UI surfaces a
/// clear run affordance and requires the server to be online.
@MainActor
@Observable
final class TracerouteViewModel {
    var target: String = ""
    var protocolValue: TraceProtocol = .icmp

    var snapshot: TracerouteSnapshot?
    var history: [TracerouteRecordSummary] = []

    var isRunning = false
    var isLoadingHistory = false
    var errorMessage: String?

    private var pollTask: Task<Void, Never>?
    private var pollGeneration: UInt64 = 0

    /// Max polls before giving up (2s interval → ~60s ceiling).
    private let maxPolls: Int
    private let pollInterval: Duration

    init(maxPolls: Int = 30, pollInterval: Duration = .seconds(2)) {
        self.maxPolls = max(1, maxPolls)
        self.pollInterval = pollInterval
    }

    func loadHistory(serverId: String, apiClient: APIClient) async {
        isLoadingHistory = true
        defer { isLoadingHistory = false }
        do {
            history = try await apiClient.get("/api/servers/\(serverId)/traceroute?limit=20")
        } catch {
            AppLog.viewModel.error("Traceroute history failed: \(String(describing: error), privacy: .public)")
        }
    }

    /// Trigger a new traceroute and begin polling for results.
    func run(serverId: String, apiClient: APIClient) async {
        let trimmed = target.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }

        let generation = beginNewSession()
        errorMessage = nil
        snapshot = nil
        isRunning = true

        do {
            let response: TriggerTracerouteResponse = try await apiClient.post(
                "/api/servers/\(serverId)/traceroute",
                body: TriggerTracerouteRequest(target: trimmed, protocolValue: protocolValue)
            )
            guard pollGeneration == generation else { return }
            if Task.isCancelled {
                isRunning = false
                return
            }
            startPolling(serverId: serverId, requestId: response.requestId, generation: generation, apiClient: apiClient)
        } catch {
            guard pollGeneration == generation else { return }
            if Task.isCancelled || error is CancellationError {
                isRunning = false
                return
            }
            isRunning = false
            errorMessage = friendlyMessage(for: error)
        }
    }

    /// Open a completed/in-progress run from history.
    func open(serverId: String, requestId: String, apiClient: APIClient) async {
        let generation = beginNewSession()
        errorMessage = nil
        snapshot = nil
        isRunning = true
        startPolling(serverId: serverId, requestId: requestId, generation: generation, apiClient: apiClient)
    }

    func cancel() {
        _ = beginNewSession()
        isRunning = false
    }

    /// Delete one history record. Removes it locally on success.
    func deleteRecord(serverId: String, requestId: String, apiClient: APIClient) async {
        do {
            try await apiClient.deleteVoid("/api/servers/\(serverId)/traceroute/\(requestId)")
            history.removeAll { $0.requestId == requestId }
            if snapshot?.requestId == requestId { snapshot = nil }
        } catch {
            errorMessage = friendlyMessage(for: error)
        }
    }

    /// Clear the entire history for this server.
    func clearHistory(serverId: String, apiClient: APIClient) async {
        do {
            try await apiClient.deleteVoid("/api/servers/\(serverId)/traceroute")
            history = []
            snapshot = nil
        } catch {
            errorMessage = friendlyMessage(for: error)
        }
    }

    private func beginNewSession() -> UInt64 {
        pollTask?.cancel()
        pollTask = nil
        pollGeneration &+= 1
        return pollGeneration
    }

    private func startPolling(serverId: String, requestId: String, generation: UInt64, apiClient: APIClient) {
        pollTask = Task { [weak self] in
            guard let self else { return }
            var attempts = 0
            while !Task.isCancelled && self.pollGeneration == generation {
                attempts += 1
                do {
                    let snap: TracerouteSnapshot = try await apiClient.get(
                        "/api/servers/\(serverId)/traceroute/\(requestId)"
                    )
                    guard !Task.isCancelled, self.pollGeneration == generation else { return }
                    self.snapshot = snap
                    if snap.completed || snap.error != nil {
                        self.isRunning = false
                        self.pollTask = nil
                        await self.loadHistory(serverId: serverId, apiClient: apiClient)
                        return
                    }
                } catch {
                    guard !Task.isCancelled, self.pollGeneration == generation else { return }
                    // Snapshot may 404 briefly before the agent reports; keep trying.
                    if attempts >= self.maxPolls {
                        self.isRunning = false
                        self.pollTask = nil
                        self.errorMessage = self.friendlyMessage(for: error)
                        return
                    }
                }
                guard !Task.isCancelled, self.pollGeneration == generation else { return }
                if attempts >= self.maxPolls {
                    self.isRunning = false
                    self.pollTask = nil
                    if self.snapshot?.completed != true {
                        self.errorMessage = String(localized: "Traceroute timed out")
                    }
                    return
                }
                do {
                    try await Task.sleep(for: self.pollInterval)
                } catch {
                    return
                }
            }
        }
    }

    private func friendlyMessage(for error: Error) -> String {
        if case APIError.httpError(let code, _) = error {
            if code == 409 || code == 503 { return String(localized: "Server is offline") }
            if code == 403 { return String(localized: "Not permitted") }
        }
        return String(localized: "Traceroute failed")
    }
}
