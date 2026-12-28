import Foundation
import XCTest
@testable import ServerBee

@MainActor
final class ServerIpQualityViewModelTests: XCTestCase {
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
        auth.setServerUrl("https://ip-quality.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "fixture-access",
            accessExpiresInSecs: 900,
            refreshToken: "fixture-refresh",
            refreshExpiresInSecs: 3_600,
            tokenType: "Bearer",
            user: MobileUser(id: "admin-1", username: "admin", role: "admin"),
            revocationToken: "fixture-proof",
            mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        return APIClient(authManager: auth)
    }

    func testRecheckCancellationStopsPollingWithoutBurstRequests() async throws {
        let api = makeClient()
        let viewModel = ServerIpQualityViewModel(pollInterval: .seconds(5))
        let postCompleted = expectation(description: "recheck POST completed")
        let log = AuthenticationRequestLog()

        AuthenticationURLProtocol.handler = { request in
            _ = log.append(request.request)
            if request.request.url?.path == "/api/ip-quality/servers/srv-1/check" {
                request.respond(200, data: Data(#"{"data":"ok"}"#.utf8))
                postCompleted.fulfill()
            } else {
                request.respond(200, data: Data(#"{"data":{"server_id":"srv-1","unlock_results":[]}}"#.utf8))
            }
        }

        let recheckTask = Task {
            await viewModel.recheck(serverId: "srv-1", apiClient: api)
        }
        await fulfillment(of: [postCompleted], timeout: 3)
        // Give recheck a moment to enter the poll sleep, then cancel.
        try await Task.sleep(for: .milliseconds(50))
        recheckTask.cancel()
        await recheckTask.value

        XCTAssertFalse(viewModel.isChecking)
        XCTAssertNil(viewModel.checkError)
        let pollRequests = log.snapshot().filter { $0.url?.path == "/api/ip-quality/servers/srv-1" }
        XCTAssertTrue(pollRequests.isEmpty, "Cancelling recheck during sleep must not fire a burst of poll requests")
    }
}
