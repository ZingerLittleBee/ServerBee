import Foundation
import XCTest
@testable import ServerBee

@MainActor
final class ActionViewModelsErrorTests: XCTestCase {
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
        auth.setServerUrl("https://actions.test")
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

    private func assertNotDockerCopy(_ message: String?, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNotNil(message, file: file, line: line)
        let text = message ?? ""
        XCTAssertFalse(text.localizedCaseInsensitiveContains("docker"), "Unexpected Docker copy: \(text)", file: file, line: line)
        XCTAssertNotEqual(text, String(localized: "The agent is offline."), file: file, line: line)
    }

    func testIncidentActionsUseDomainSpecificErrorMessages() async {
        let api = makeClient()
        let actions = IncidentActionsViewModel()

        AuthenticationURLProtocol.handler = { $0.respond(403, data: Data()) }
        let created403 = await actions.create(title: "Outage", severity: .major, isPublic: true, apiClient: api)
        XCTAssertFalse(created403)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Admin permission required"))

        AuthenticationURLProtocol.handler = { $0.respond(404, data: Data()) }
        let updated404 = await actions.addUpdate(incidentId: "inc-1", status: .monitoring, message: "Watching", apiClient: api)
        XCTAssertFalse(updated404)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Incident not found."))

        AuthenticationURLProtocol.handler = { $0.respond(500, data: Data()) }
        let deleted500 = await actions.delete(incidentId: "inc-1", apiClient: api)
        XCTAssertFalse(deleted500)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Couldn't delete incident."))

        AuthenticationURLProtocol.handler = { $0.respond(422, data: Data(#"{"error":{"message":"Title too long"}}"#.utf8)) }
        let created422 = await actions.create(title: "Outage", severity: .minor, isPublic: false, apiClient: api)
        XCTAssertFalse(created422)
        XCTAssertEqual(actions.errorMessage, "Title too long")
    }

    func testMaintenanceActionsUseDomainSpecificErrorMessages() async {
        let api = makeClient()
        let actions = MaintenanceActionsViewModel()
        let createReq = CreateMaintenanceRequest(
            title: "Upgrade",
            description: nil,
            startAt: "2026-12-28T00:00:00Z",
            endAt: "2026-12-28T01:00:00Z",
            serverIdsJson: nil,
            isPublic: true
        )

        AuthenticationURLProtocol.handler = { $0.respond(403, data: Data()) }
        let created403 = await actions.create(createReq, apiClient: api)
        XCTAssertFalse(created403)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Admin permission required"))

        AuthenticationURLProtocol.handler = { $0.respond(404, data: Data()) }
        let updated404 = await actions.update(id: "m-1", UpdateMaintenanceRequest(title: "Renamed"), apiClient: api)
        XCTAssertFalse(updated404)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Maintenance window not found."))

        AuthenticationURLProtocol.handler = { $0.respond(502, data: Data()) }
        let deleted502 = await actions.delete(id: "m-1", apiClient: api)
        XCTAssertFalse(deleted502)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Couldn't delete maintenance window."))
    }

    func testSecurityEventDeleteUsesDomainSpecificErrorMessages() async {
        let api = makeClient()
        let actions = SecurityEventActionsViewModel()

        AuthenticationURLProtocol.handler = { $0.respond(403, data: Data()) }
        let deleted403 = await actions.delete(id: "ev-1", apiClient: api)
        XCTAssertFalse(deleted403)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Admin permission required"))

        AuthenticationURLProtocol.handler = { $0.respond(404, data: Data()) }
        let deleted404 = await actions.delete(id: "ev-1", apiClient: api)
        XCTAssertFalse(deleted404)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Security event not found."))

        AuthenticationURLProtocol.handler = { $0.respond(500, data: Data()) }
        let deleted500 = await actions.delete(id: "ev-1", apiClient: api)
        XCTAssertFalse(deleted500)
        assertNotDockerCopy(actions.errorMessage)
        XCTAssertEqual(actions.errorMessage, String(localized: "Couldn't delete security event."))
    }

    func testServiceMonitorRunCheckUsesDomainSpecificErrorMessages() async {
        let api = makeClient()
        let viewModel = ServiceMonitorDetailViewModel()

        AuthenticationURLProtocol.handler = { $0.respond(403, data: Data()) }
        await viewModel.runCheck(monitorId: "mon-1", apiClient: api)
        assertNotDockerCopy(viewModel.errorMessage)
        XCTAssertEqual(viewModel.errorMessage, String(localized: "Admin permission required"))

        AuthenticationURLProtocol.handler = { $0.respond(404, data: Data()) }
        await viewModel.runCheck(monitorId: "mon-1", apiClient: api)
        assertNotDockerCopy(viewModel.errorMessage)
        XCTAssertEqual(viewModel.errorMessage, String(localized: "Service monitor not found."))

        AuthenticationURLProtocol.handler = { $0.respond(503, data: Data()) }
        await viewModel.runCheck(monitorId: "mon-1", apiClient: api)
        assertNotDockerCopy(viewModel.errorMessage)
        XCTAssertEqual(viewModel.errorMessage, String(localized: "Couldn't run monitor check."))
    }
}
