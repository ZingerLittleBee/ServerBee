import Foundation
import XCTest
@testable import ServerBee

/// Regression tests for Account and Admin view fixes (Wave C):
/// - `IOS1-BUG-013`: `DevicesView` load error display and empty-state gating
/// - `IOS1-BUG-010`: `IpQualityConfigView` loading overlay after load failure
/// - `IOS1-BUG-012`: `NetworkProbeConfigView` loading overlay after load failure
/// - `IOS1-BUG-011`: `StatusPageConfigView` loading overlay after load failure
/// - `IOS1-BUG-014`: `RateLimitView` reset-all `actionError` display
/// - `IOS1-BUG-015`: `EditUserSheet` live persisted role baseline after saving
@MainActor
final class AdminAndAccountViewsRegressionTests: XCTestCase {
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

    private func client() -> APIClient {
        let auth = AuthManager()
        auth.setServerUrl("https://admin-views.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "fixture-access", accessExpiresInSecs: 900,
            refreshToken: "fixture-refresh", refreshExpiresInSecs: 3_600,
            tokenType: "Bearer", user: MobileUser(id: "admin-1", username: "admin", role: "admin"),
            revocationToken: "fixture-proof", mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        return APIClient(authManager: auth)
    }

    // MARK: - IOS1-BUG-013: DevicesView

    func testDevicesViewDisplaysLoadErrorOnFailure() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(500, data: Data(#"{"error":{"message":"server down"}}"#.utf8))
        }

        let viewModel = DevicesViewModel()
        await viewModel.load(apiClient: client())

        XCTAssertNotNil(viewModel.loadError)
        XCTAssertEqual(
            DevicesView.displayedError(actionError: viewModel.actionError, loadError: viewModel.loadError),
            viewModel.loadError
        )
        XCTAssertFalse(
            DevicesView.shouldShowEmptyState(
                hasDevices: !viewModel.devices.isEmpty,
                isLoading: viewModel.isLoading,
                loadError: viewModel.loadError
            ),
            "Failed loads must not be misreported as 'No active devices.'"
        )
    }

    func testDevicesViewShowsEmptyStateWhenClean() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(200, data: Data(#"{"data":[]}"#.utf8))
        }

        let viewModel = DevicesViewModel()
        await viewModel.load(apiClient: client())

        XCTAssertNil(DevicesView.displayedError(actionError: viewModel.actionError, loadError: viewModel.loadError))
        XCTAssertTrue(
            DevicesView.shouldShowEmptyState(
                hasDevices: !viewModel.devices.isEmpty,
                isLoading: viewModel.isLoading,
                loadError: viewModel.loadError
            )
        )
        XCTAssertEqual(
            DevicesView.displayedError(actionError: "Revoke failed", loadError: "Load failed"),
            "Revoke failed"
        )
    }

    // MARK: - IOS1-BUG-010 / 011 / 012: Admin config loading overlays

    func testIpQualityOverlayHidesAfterLoadFailure() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(500, data: Data(#"{"error":{"message":"db unavailable"}}"#.utf8))
        }

        let viewModel = IpQualityConfigViewModel()
        XCTAssertTrue(IpQualityConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: true))

        await viewModel.load(apiClient: client())

        XCTAssertFalse(viewModel.isLoading)
        XCTAssertNotNil(viewModel.loadError)
        XCTAssertFalse(
            IpQualityConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: viewModel.isLoading),
            "Loading spinner must not stay overlaid after initial load fails"
        )
        XCTAssertFalse(IpQualityConfigView.shouldShowLoadingOverlay(loaded: true, isLoading: true))
    }

    func testNetworkProbeOverlayHidesAfterLoadFailure() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(500, data: Data(#"{"error":{"message":"probe config error"}}"#.utf8))
        }

        let viewModel = NetworkProbeConfigViewModel()
        XCTAssertTrue(NetworkProbeConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: true))

        await viewModel.load(apiClient: client())

        XCTAssertFalse(viewModel.isLoading)
        XCTAssertNil(viewModel.setting)
        XCTAssertNotNil(viewModel.loadError)
        XCTAssertFalse(
            NetworkProbeConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: viewModel.isLoading),
            "Loading spinner must not stay overlaid after initial load fails"
        )
        XCTAssertFalse(NetworkProbeConfigView.shouldShowLoadingOverlay(loaded: true, isLoading: true))
    }

    func testStatusPageOverlayHidesAfterLoadFailure() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(500, data: Data(#"{"error":{"message":"status page error"}}"#.utf8))
        }

        let viewModel = StatusPageViewModel()
        XCTAssertTrue(StatusPageConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: true))

        await viewModel.load(apiClient: client())

        XCTAssertFalse(viewModel.isLoading)
        XCTAssertNil(viewModel.config)
        XCTAssertNotNil(viewModel.loadError)
        XCTAssertFalse(
            StatusPageConfigView.shouldShowLoadingOverlay(loaded: false, isLoading: viewModel.isLoading),
            "Loading spinner must not stay overlaid after initial load fails"
        )
        XCTAssertFalse(StatusPageConfigView.shouldShowLoadingOverlay(loaded: true, isLoading: true))
    }

    // MARK: - IOS1-BUG-014: RateLimitView

    func testRateLimitViewDisplaysResetActionError() async {
        AuthenticationURLProtocol.handler = { request in
            request.respond(500, data: Data(#"{"error":{"message":"reset failed"}}"#.utf8))
        }

        let viewModel = RateLimitViewModel()
        await viewModel.resetAll(apiClient: client())

        XCTAssertNil(viewModel.loadError)
        XCTAssertNotNil(viewModel.actionError)
        XCTAssertEqual(
            RateLimitView.displayedError(actionError: viewModel.actionError, loadError: viewModel.loadError),
            viewModel.actionError
        )
        XCTAssertEqual(
            RateLimitView.displayedError(actionError: nil, loadError: "Couldn't load rate limits"),
            "Couldn't load rate limits"
        )
    }

    // MARK: - IOS1-BUG-015: EditUserSheet

    func testEditUserSheetTracksSavedRoleBaseline() async throws {
        AuthenticationURLProtocol.handler = { request in
            let method = request.request.httpMethod ?? "GET"
            if method == "GET" {
                let body = """
                {"data":[{"id":"u1","username":"alice","role":"member","has_2fa":false,
                "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}]}
                """
                request.respond(200, data: Data(body.utf8))
            } else if method == "PUT" {
                let body = """
                {"data":{"id":"u1","username":"alice","role":"admin","has_2fa":false,
                "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z"}}
                """
                request.respond(200, data: Data(body.utf8))
            } else {
                request.respond(404, data: Data())
            }
        }

        let viewModel = UsersViewModel()
        await viewModel.load(apiClient: client())
        let snapshot = try XCTUnwrap(viewModel.users.first)

        // Sheet holds the immutable initial `member` snapshot.
        let sheet = EditUserSheet(viewModel: viewModel, user: snapshot, isSelf: false)
        XCTAssertEqual(sheet.persistedRole, "member")
        XCTAssertFalse(sheet.hasUnsavedRoleChange(selectedRole: "member"))
        XCTAssertTrue(sheet.hasUnsavedRoleChange(selectedRole: "admin"))

        let failure = await viewModel.setRole(id: snapshot.id, role: "admin", apiClient: client())
        XCTAssertNil(failure)

        XCTAssertEqual(sheet.persistedRole, "admin")
        XCTAssertFalse(
            sheet.hasUnsavedRoleChange(selectedRole: "admin"),
            "Save Role must hide once the new role is persisted"
        )
        XCTAssertTrue(
            sheet.hasUnsavedRoleChange(selectedRole: "member"),
            "Switching back to the previous role must re-enable Save Role"
        )
    }
}
