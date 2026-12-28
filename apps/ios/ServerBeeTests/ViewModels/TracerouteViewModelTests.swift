import Foundation
import XCTest
@testable import ServerBee

@MainActor
final class TracerouteViewModelTests: XCTestCase {
    override func setUp() async throws {
        URLProtocol.registerClass(AuthenticationURLProtocol.self)
    }

    override func tearDown() async throws {
        AuthenticationURLProtocol.handler = nil
        AuthenticationURLProtocol.cancelPending()
        URLProtocol.unregisterClass(AuthenticationURLProtocol.self)
        AuthManager().clearAuth()
        try? KeychainService.deleteThrowing(for: PrivateSessionRevocationStorage.key)
    }

    private func makeClient() -> APIClient {
        let auth = AuthManager()
        auth.setServerUrl("https://traceroute.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "fixture-access",
            accessExpiresInSecs: 900,
            refreshToken: "fixture-refresh",
            refreshExpiresInSecs: 3_600,
            tokenType: "Bearer",
            user: MobileUser(id: "u1", username: "alice", role: "member"),
            revocationToken: "fixture-proof",
            mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        return APIClient(authManager: auth)
    }

    private func snapshotPayload(requestId: String, completed: Bool = true) -> Data {
        Data("""
        {"data":{
          "request_id":"\(requestId)",
          "target":"1.1.1.1",
          "protocol":"icmp",
          "started_at":1700000000000,
          "round":1,
          "total_rounds":1,
          "completed":\(completed ? "true" : "false"),
          "hops":[]
        }}
        """.utf8)
    }

    func testCancelledPollResponseCannotOverwriteNewerRunSnapshotOrState() async throws {
        let api = makeClient()
        let viewModel = TracerouteViewModel(maxPolls: 2, pollInterval: .milliseconds(20))
        defer { viewModel.cancel() }

        let firstStarted = expectation(description: "first poll started")
        let secondStarted = expectation(description: "second poll started")
        let historyLoaded = expectation(description: "history refreshed after second run")
        let firstPoll = AuthenticationRequestLog()
        let secondPoll = AuthenticationRequestLog()

        AuthenticationURLProtocol.handler = { request in
            switch request.request.url?.path {
            case "/api/servers/srv-1/traceroute/req-1":
                firstPoll.hold(request)
                firstStarted.fulfill()
            case "/api/servers/srv-1/traceroute/req-2":
                secondPoll.hold(request)
                secondStarted.fulfill()
            case "/api/servers/srv-1/traceroute":
                request.respond(200, data: Data(#"{"data":[]}"#.utf8))
                historyLoaded.fulfill()
            default:
                request.respond(404, data: Data())
            }
        }

        await viewModel.open(serverId: "srv-1", requestId: "req-1", apiClient: api)
        await fulfillment(of: [firstStarted], timeout: 3)

        // Supersede req-1 with req-2 while req-1's poll request is still in flight.
        await viewModel.open(serverId: "srv-1", requestId: "req-2", apiClient: api)
        await fulfillment(of: [secondStarted], timeout: 3)

        // Deliver a completed response for the cancelled/superseded req-1 poll.
        try XCTUnwrap(firstPoll.takeHeld()).respond(200, data: snapshotPayload(requestId: "req-1", completed: true))
        try await Task.sleep(for: .milliseconds(50))

        XCTAssertNil(viewModel.snapshot, "A cancelled poll must not write a stale snapshot into a newer run")
        XCTAssertTrue(viewModel.isRunning, "A cancelled poll must not clear isRunning while a newer run is active")
        XCTAssertNil(viewModel.errorMessage)

        // Now complete req-2 and verify the newer run finishes cleanly.
        try XCTUnwrap(secondPoll.takeHeld()).respond(200, data: snapshotPayload(requestId: "req-2", completed: true))
        await fulfillment(of: [historyLoaded], timeout: 3)
        try await Task.sleep(for: .milliseconds(30))

        XCTAssertEqual(viewModel.snapshot?.requestId, "req-2")
        XCTAssertFalse(viewModel.isRunning)
    }

    func testCancelledPollFailureCannotClobberNewerRunErrorMessage() async throws {
        let api = makeClient()
        let viewModel = TracerouteViewModel(maxPolls: 1, pollInterval: .milliseconds(20))
        defer { viewModel.cancel() }

        let firstStarted = expectation(description: "first poll started")
        let secondStarted = expectation(description: "second poll started")
        let firstPoll = AuthenticationRequestLog()
        let secondPoll = AuthenticationRequestLog()

        AuthenticationURLProtocol.handler = { request in
            switch request.request.url?.path {
            case "/api/servers/srv-1/traceroute/req-1":
                firstPoll.hold(request)
                firstStarted.fulfill()
            case "/api/servers/srv-1/traceroute/req-2":
                secondPoll.hold(request)
                secondStarted.fulfill()
            default:
                request.respond(404, data: Data())
            }
        }

        await viewModel.open(serverId: "srv-1", requestId: "req-1", apiClient: api)
        await fulfillment(of: [firstStarted], timeout: 3)

        await viewModel.open(serverId: "srv-1", requestId: "req-2", apiClient: api)
        await fulfillment(of: [secondStarted], timeout: 3)

        // Failing the superseded req-1 at maxPolls == 1 must not clobber req-2's state.
        try XCTUnwrap(firstPoll.takeHeld()).respond(500, data: Data())
        try await Task.sleep(for: .milliseconds(50))

        XCTAssertTrue(viewModel.isRunning)
        XCTAssertNil(viewModel.errorMessage)
        XCTAssertNil(viewModel.snapshot)
    }

    func testExternalTaskCancellationDuringRunResetsIsRunningWithoutError() async throws {
        let api = makeClient()
        let viewModel = TracerouteViewModel(maxPolls: 2, pollInterval: .milliseconds(20))
        viewModel.target = "1.1.1.1"
        defer { viewModel.cancel() }

        let triggerStarted = expectation(description: "trigger POST started")
        let triggerRequest = AuthenticationRequestLog()
        let pollRequests = AuthenticationRequestLog()

        AuthenticationURLProtocol.handler = { request in
            switch request.request.url?.path {
            case "/api/servers/srv-1/traceroute" where request.request.httpMethod == "POST":
                triggerRequest.hold(request)
                triggerStarted.fulfill()
            default:
                _ = pollRequests.append(request.request)
                request.respond(404, data: Data())
            }
        }

        let runTask = Task {
            await viewModel.run(serverId: "srv-1", apiClient: api)
        }
        await fulfillment(of: [triggerStarted], timeout: 3)
        XCTAssertTrue(viewModel.isRunning)

        // Cancel the external task directly without invoking viewModel.cancel().
        runTask.cancel()
        await runTask.value

        XCTAssertFalse(viewModel.isRunning, "External task cancellation during run must reset isRunning to false")
        XCTAssertNil(viewModel.errorMessage, "External task cancellation must not surface a user-facing error")
        XCTAssertNil(viewModel.snapshot)
        XCTAssertTrue(pollRequests.snapshot().isEmpty)
        _ = triggerRequest.takeHeld()
    }
}
