import Foundation

/// `{"type":"subscribe","container_id":…,"tail":…,"follow":…}` sent to the
/// docker-logs WebSocket once the server signals it is ready.
private struct DockerLogSubscribePayload: Encodable {
    let type = "subscribe"
    let containerId: String
    let tail: Int
    let follow: Bool

    enum CodingKeys: String, CodingKey {
        case type, tail, follow
        case containerId = "container_id"
    }
}

/// A log entry paired with a monotonic identifier so SwiftUI list identity and
/// auto-scroll tracking remain stable even after the ring buffer trims old lines.
struct DockerLogLine: Identifiable, Hashable, Sendable {
    let id: UInt64
    let entry: DockerLogEntry

    var timestamp: String? { entry.timestamp }
    var stream: String { entry.stream }
    var message: String { entry.message }
    var isError: Bool { entry.isError }
}

/// A decoded message from the docker-logs WebSocket (`/api/ws/docker/logs/{id}`).
enum DockerLogServerMessage: Equatable, Sendable {
    /// `{"type":"session","session_id":"…"}` — the server is ready; subscribe now.
    case session
    /// `{"type":"logs","entries":[…]}` — a batch of log lines.
    case logs([DockerLogEntry])
    case unknown
}

/// Streams a container's logs over a dedicated WebSocket and accumulates them
/// (admin-only, server-enforced). The wire protocol: connect → receive
/// `session` → send `subscribe` → receive `logs` batches → send `unsubscribe`.
@MainActor
@Observable
final class DockerLogsViewModel {
    var entries: [DockerLogLine] = []
    var isConnected = false
    var errorMessage: String?

    /// Monotonic identifier of the most recently appended entry (`nil` when empty).
    /// Advances on every new log batch even once the ring buffer is full at `maxEntries`.
    var latestEntryId: UInt64? { entries.last?.id }

    private var transport: WebSocketTransport?
    private var receiveLoop: Task<Void, Never>?
    private var connectionEpoch: UInt64 = 0
    private var nextEntryId: UInt64 = 0
    private let maxEntries: Int

    private let containerId: String
    private let tail: Int
    private let follow: Bool
    private let transportFactory: WebSocketTransportFactory

    init(
        containerId: String,
        tail: Int = 200,
        follow: Bool = true,
        maxEntries: Int = 1000,
        transportFactory: @escaping WebSocketTransportFactory = DefaultWebSocketTransportFactory.factory
    ) {
        self.containerId = containerId
        self.tail = tail
        self.follow = follow
        self.maxEntries = max(1, maxEntries)
        self.transportFactory = transportFactory
    }

    // MARK: - Pure parsing (unit-tested)

    static func parse(_ text: String) -> DockerLogServerMessage {
        guard let data = text.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = obj["type"] as? String
        else {
            return .unknown
        }
        switch type {
        case "session":
            return .session
        case "logs":
            guard let raw = obj["entries"] else { return .logs([]) }
            let entriesData = (try? JSONSerialization.data(withJSONObject: raw)) ?? Data()
            let entries = (try? JSONDecoder.snakeCase.decode([DockerLogEntry].self, from: entriesData)) ?? []
            return .logs(entries)
        default:
            return .unknown
        }
    }

    // MARK: - Lifecycle

    func start(serverUrl: String, accessToken: String, serverId: String) {
        guard transport == nil else { return }
        guard let url = Self.makeURL(serverUrl: serverUrl, serverId: serverId) else {
            errorMessage = String(localized: "Invalid server URL.")
            return
        }
        connectionEpoch &+= 1
        let epoch = connectionEpoch
        let newTransport = transportFactory(url, accessToken)
        transport = newTransport
        newTransport.resume()
        receiveLoop = Task { [weak self] in
            await self?.runReceiveLoop(on: newTransport, epoch: epoch)
        }
    }

    func stop() {
        connectionEpoch &+= 1
        let current = transport
        receiveLoop?.cancel()
        receiveLoop = nil
        transport = nil
        isConnected = false
        if let current {
            Task { try? await current.send(.string("{\"type\":\"unsubscribe\"}")) }
            current.cancel(with: .goingAway, reason: nil)
        }
    }

    func clear() {
        entries.removeAll()
    }

    // MARK: - Receive loop

    private func runReceiveLoop(on transport: WebSocketTransport, epoch: UInt64) async {
        while !Task.isCancelled, epoch == connectionEpoch {
            do {
                let message = try await transport.receive()
                guard !Task.isCancelled, epoch == connectionEpoch else { return }
                let text: String?
                switch message {
                case .string(let s): text = s
                case .data(let d): text = String(data: d, encoding: .utf8)
                @unknown default: text = nil
                }
                if let text {
                    await handle(Self.parse(text), on: transport)
                }
            } catch {
                guard !Task.isCancelled, epoch == connectionEpoch else { return }
                isConnected = false
                errorMessage = String(localized: "Log stream disconnected.")
                self.transport = nil
                self.receiveLoop = nil
                return
            }
        }
    }

    private func handle(_ message: DockerLogServerMessage, on transport: WebSocketTransport) async {
        switch message {
        case .session:
            isConnected = true
            errorMessage = nil
            await sendSubscribe(on: transport)
        case .logs(let batch):
            append(batch)
        case .unknown:
            break
        }
    }

    private func append(_ batch: [DockerLogEntry]) {
        guard !batch.isEmpty else { return }
        let lines = batch.map { entry -> DockerLogLine in
            nextEntryId &+= 1
            return DockerLogLine(id: nextEntryId, entry: entry)
        }
        entries.append(contentsOf: lines)
        if entries.count > maxEntries {
            entries.removeFirst(entries.count - maxEntries)
        }
    }

    // MARK: - Send

    private func sendSubscribe(on transport: WebSocketTransport) async {
        let payload = DockerLogSubscribePayload(containerId: containerId, tail: tail, follow: follow)
        guard let data = try? JSONEncoder.snakeCase.encode(payload),
              let text = String(data: data, encoding: .utf8)
        else { return }
        try? await transport.send(.string(text))
    }

    static func makeURL(serverUrl: String, serverId: String) -> URL? {
        var ws = serverUrl
        if ws.hasPrefix("https://") {
            ws = "wss://" + ws.dropFirst("https://".count)
        } else if ws.hasPrefix("http://") {
            ws = "ws://" + ws.dropFirst("http://".count)
        }
        if ws.hasSuffix("/") { ws = String(ws.dropLast()) }
        ws += "/api/ws/docker/logs/\(serverId)"
        return URL(string: ws)
    }
}
