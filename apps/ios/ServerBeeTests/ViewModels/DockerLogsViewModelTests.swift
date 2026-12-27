import Foundation
import XCTest
@testable import ServerBee

/// Regression tests for `DockerLogsViewModel` and `DockerLogsView`:
/// - iterative WebSocket receive loop (no recursive async frames per message),
/// - monotonic stable entry IDs and `latestEntryId` advancing past the ring-buffer cap.
@MainActor
final class DockerLogsViewModelTests: XCTestCase {
    private func waitUntil(
        timeout: TimeInterval = 2.0,
        condition: @MainActor () -> Bool
    ) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() >= deadline { return false }
            try? await Task.sleep(nanoseconds: 5_000_000)
        }
        return true
    }

    private func logsFrame(_ messages: [String], stream: String = "stdout") -> String {
        let items = messages.map { message in
            #"{"timestamp":"2026-06-15T00:00:00Z","stream":"\#(stream)","message":"\#(message)"}"#
        }
        return #"{"type":"logs","entries":[\#(items.joined(separator: ","))]}"#
    }

    // MARK: - Iterative receive loop & sustained streaming (IOS1-BUG-001)

    func test_stream_sustainsMoreThanBufferCapacityFramesWithoutDisconnect() async {
        let fake = FakeWebSocketTransport()
        let viewModel = DockerLogsViewModel(
            containerId: "c1",
            tail: 200,
            follow: true,
            maxEntries: 1000,
            transportFactory: { _, _ in fake }
        )

        viewModel.start(serverUrl: "https://demo.serverbee.app", accessToken: "tok", serverId: "srv1")
        await fake.enqueueText(#"{"type":"session","session_id":"s1"}"#)

        let connected = await waitUntil { viewModel.isConnected && !fake.sentMessages.isEmpty }
        XCTAssertTrue(connected, "expected session frame to connect and send subscribe")
        if case .string(let subscribeText)? = fake.sentMessages.first {
            XCTAssertTrue(subscribeText.contains(#""type":"subscribe""#))
            XCTAssertTrue(subscribeText.contains(#""container_id":"c1""#))
        } else {
            XCTFail("expected text subscribe message")
        }

        // Stream 1,250 separate WebSocket frames (exceeding the 1,000-line cap).
        let totalFrames = 1_250
        for index in 1 ... totalFrames {
            await fake.enqueueText(logsFrame(["line-\(index)"]))
        }

        let finished = await waitUntil(timeout: 5.0) { viewModel.latestEntryId == UInt64(totalFrames) }
        XCTAssertTrue(finished, "expected all \(totalFrames) frames to be received")
        XCTAssertEqual(viewModel.entries.count, 1000)
        XCTAssertEqual(viewModel.entries.first?.id, 251)
        XCTAssertEqual(viewModel.entries.first?.message, "line-251")
        XCTAssertEqual(viewModel.entries.last?.id, 1_250)
        XCTAssertEqual(viewModel.entries.last?.message, "line-1250")
        XCTAssertNil(viewModel.errorMessage)

        viewModel.stop()
        XCTAssertFalse(viewModel.isConnected)
        XCTAssertTrue(fake.isCancelled)
        XCTAssertNil(viewModel.errorMessage, "intentional stop must not report a disconnect error")
    }

    func test_stream_unexpectedDisconnectSetsErrorAndClearsConnection() async {
        let fake = FakeWebSocketTransport()
        let viewModel = DockerLogsViewModel(
            containerId: "c1",
            transportFactory: { _, _ in fake }
        )

        viewModel.start(serverUrl: "https://demo.serverbee.app", accessToken: "tok", serverId: "srv1")
        await fake.enqueueText(#"{"type":"session","session_id":"s1"}"#)
        let connected = await waitUntil { viewModel.isConnected }
        XCTAssertTrue(connected)

        await fake.failNextReceive(with: URLError(.networkConnectionLost))
        let disconnected = await waitUntil { !viewModel.isConnected && viewModel.errorMessage != nil }
        XCTAssertTrue(disconnected)
    }

    func test_receiveLoop_isIterativeNotRecursive() throws {
        let source = try String(
            contentsOfFile: #filePath.replacingOccurrences(
                of: "ServerBeeTests/ViewModels/DockerLogsViewModelTests.swift",
                with: "ServerBee/ViewModels/DockerLogsViewModel.swift"
            ),
            encoding: .utf8
        )
        XCTAssertTrue(
            source.contains("while !Task.isCancelled"),
            "DockerLogsViewModel must consume WebSocket frames iteratively instead of recursing"
        )
        XCTAssertFalse(
            source.contains("await receiveNext()"),
            "DockerLogsViewModel must not recursively await receiveNext()"
        )
    }

    // MARK: - Follow-mode tracking & stable IDs past ring-buffer cap (IOS2-BUG-002)

    func test_ringBufferTrim_keepsStableEntryIdsAndAdvancesLatestEntryId() async {
        let fake = FakeWebSocketTransport()
        let viewModel = DockerLogsViewModel(
            containerId: "c1",
            maxEntries: 3,
            transportFactory: { _, _ in fake }
        )

        viewModel.start(serverUrl: "https://demo.serverbee.app", accessToken: "tok", serverId: "srv1")
        await fake.enqueueText(logsFrame(["a", "b", "c"]))

        let filled = await waitUntil { viewModel.latestEntryId == 3 }
        XCTAssertTrue(filled)
        XCTAssertEqual(viewModel.entries.count, 3)
        XCTAssertEqual(viewModel.entries.map(\.id), [1, 2, 3])
        let countAtCap = viewModel.entries.count
        let idBeforeOverflow = viewModel.latestEntryId

        // Appending after the buffer is full leaves `entries.count` unchanged,
        // preserves existing retained row IDs, and still advances `latestEntryId`.
        await fake.enqueueText(logsFrame(["d"]))
        let overflowed = await waitUntil { viewModel.latestEntryId == 4 }
        XCTAssertTrue(overflowed)
        XCTAssertEqual(viewModel.entries.count, countAtCap)
        XCTAssertNotEqual(viewModel.latestEntryId, idBeforeOverflow)
        XCTAssertEqual(viewModel.entries.map(\.id), [2, 3, 4])
        XCTAssertEqual(viewModel.entries.map(\.message), ["b", "c", "d"])

        // A single batch larger than `maxEntries` trims cleanly with monotonic IDs.
        await fake.enqueueText(logsFrame(["e", "f", "g", "h", "i"]))
        let trimmedBatch = await waitUntil { viewModel.latestEntryId == 9 }
        XCTAssertTrue(trimmedBatch)
        XCTAssertEqual(viewModel.entries.map(\.id), [7, 8, 9])
        XCTAssertEqual(viewModel.entries.map(\.message), ["g", "h", "i"])

        // Clearing resets `latestEntryId` to nil, and subsequent lines never reuse old IDs.
        viewModel.clear()
        XCTAssertTrue(viewModel.entries.isEmpty)
        XCTAssertNil(viewModel.latestEntryId)

        await fake.enqueueText(logsFrame(["j"]))
        let afterClear = await waitUntil { viewModel.latestEntryId == 10 }
        XCTAssertTrue(afterClear)
        XCTAssertEqual(viewModel.entries.map(\.id), [10])
        XCTAssertEqual(viewModel.entries.map(\.message), ["j"])

        viewModel.stop()
    }

    func test_dockerLogsView_usesStableEntryIdentityAndLatestEntryIdForAutoScroll() throws {
        let source = try String(
            contentsOfFile: #filePath.replacingOccurrences(
                of: "ServerBeeTests/ViewModels/DockerLogsViewModelTests.swift",
                with: "ServerBee/Views/Servers/Detail/DockerLogsView.swift"
            ),
            encoding: .utf8
        )
        XCTAssertTrue(
            source.contains(".onChange(of: viewModel.latestEntryId)"),
            "DockerLogsView must observe latestEntryId so Follow keeps auto-scrolling past the 1,000-line cap"
        )
        XCTAssertFalse(
            source.contains(".onChange(of: viewModel.entries.count)"),
            "entries.count stops changing once the 1,000-line buffer is full"
        )
        XCTAssertFalse(
            source.contains(#"id: \.offset"#),
            "ForEach must key log rows by stable DockerLogLine.id instead of shifting array offsets"
        )
    }
}
