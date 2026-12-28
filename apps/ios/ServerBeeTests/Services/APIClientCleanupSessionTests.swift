import Foundation
import XCTest
@testable import ServerBee

@MainActor
final class APIClientCleanupSessionTests: XCTestCase {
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

    func testResolveCleanupSessionReusesSharedEphemeralSession() {
        let first = APIClient.resolveCleanupSession(nil)
        let second = APIClient.resolveCleanupSession(nil)

        XCTAssertTrue(first === second, "Repeated cleanup calls must reuse the shared URLSession instead of leaking a new one per call")
        XCTAssertNil(first.configuration.httpCookieStorage)
        XCTAssertFalse(first.configuration.httpShouldSetCookies)
        XCTAssertNil(first.configuration.urlCredentialStorage)
        XCTAssertNil(first.configuration.urlCache)

        let custom = APIClient.makeCleanupSession(protocolClasses: [AuthenticationURLProtocol.self])
        defer { custom.finishTasksAndInvalidate() }
        XCTAssertTrue(APIClient.resolveCleanupSession(custom) === custom)
    }

    func testRevokeSessionReusesProvidedSessionAcrossMultipleCalls() async throws {
        let session = APIClient.makeCleanupSession(protocolClasses: [AuthenticationURLProtocol.self])
        defer { session.finishTasksAndInvalidate() }

        let auth = AuthManager(cleanupSession: session)
        auth.setServerUrl("https://revoke-reuse.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "access-1",
            accessExpiresInSecs: 900,
            refreshToken: "refresh-1",
            refreshExpiresInSecs: 3_600,
            tokenType: "Bearer",
            user: MobileUser(id: "u1", username: "alice", role: "admin"),
            revocationToken: "revocation-1",
            mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        let context = try XCTUnwrap(auth.captureContext())
        let log = AuthenticationRequestLog()
        AuthenticationURLProtocol.handler = { request in
            _ = log.append(request.request)
            request.respond(200, data: Data(#"{"data":"ok"}"#.utf8))
        }

        let client = APIClient(authManager: auth)
        try await client.revokeSession(context: context, session: session)
        try await client.revokeSession(context: context, session: session)

        XCTAssertEqual(log.snapshot().compactMap { $0.url?.path }, [
            "/api/mobile/auth/revoke",
            "/api/mobile/auth/revoke"
        ])
    }

    func testActionMessageUsesServerMessageOrDomainFallbackWithoutDockerCopy() {
        let serverBody = Data(#"{"error":{"message":"Custom server detail"}}"#.utf8)
        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.httpError(statusCode: 403, data: serverBody),
                notFoundMessage: "Resource not found.",
                fallback: "Action failed."
            ),
            "Custom server detail"
        )

        let blankBody = Data(#"{"error":{"message":"   "}}"#.utf8)
        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.httpError(statusCode: 403, data: blankBody),
                notFoundMessage: "Resource not found.",
                fallback: "Action failed."
            ),
            String(localized: "Admin permission required")
        )

        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.httpError(statusCode: 404, data: Data()),
                notFoundMessage: "Resource not found.",
                fallback: "Action failed."
            ),
            "Resource not found."
        )

        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.httpError(statusCode: 400, data: Data()),
                fallback: "Action failed."
            ),
            String(localized: "Check your input and try again")
        )

        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.httpError(statusCode: 500, data: Data()),
                fallback: "Action failed."
            ),
            "Action failed."
        )

        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.network(URLError(.timedOut)),
                fallback: "Action failed."
            ),
            "Action failed."
        )

        XCTAssertEqual(
            APIError.actionMessage(
                for: APIError.unauthorized,
                fallback: "Action failed."
            ),
            String(localized: "Session expired. Please log in again.")
        )
    }
}
