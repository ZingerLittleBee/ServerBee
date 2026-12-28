import Foundation
import SwiftUI
import XCTest
@testable import ServerBee

/// Regression tests for Insights, Enrollment, and Settings view fixes (Wave C):
/// - `IOS2-BUG-003`: `IncidentsView` all-clear state with only inactive maintenances
/// - `IOS2-BUG-004`: `ServiceMonitorDetailView` recent uptime colour thresholds
/// - `IOS2-BUG-006`: `AddServerSheet` onboarding-replay error rendering & busy disable
/// - `IOS2-BUG-007`: `ServerLifecycleCard` config refresh on swipe-to-dismiss
/// - `IOS2-BUG-009`: `AccountHeaderRow` Privacy Mode IP masking (visible + VoiceOver)
/// - `IOS2-BUG-008`: `TaskDetailView` conditional dismiss only after successful delete
@MainActor
final class InsightsEnrollmentSettingsTests: XCTestCase {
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
        auth.setServerUrl("https://settings-views.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "fixture-access", accessExpiresInSecs: 900,
            refreshToken: "fixture-refresh", refreshExpiresInSecs: 3_600,
            tokenType: "Bearer", user: MobileUser(id: "admin-1", username: "admin", role: "admin"),
            revocationToken: "fixture-proof", mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        return APIClient(authManager: auth)
    }

    private func iosRootURL() -> URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
    }

    // MARK: - IOS2-BUG-003: IncidentsView

    func testIncidentsViewShowsAllClearForInactive() {
        let viewModel = InsightsViewModel()
        let pastMaintenance = Maintenance(
            id: "m-past",
            title: "Completed upgrade",
            description: nil,
            startAt: "2026-01-01T00:00:00Z",
            endAt: "2026-01-01T01:00:00Z",
            serverIdsJson: nil,
            isPublic: true,
            active: false,
            createdAt: "2025-12-31T00:00:00Z",
            updatedAt: "2026-01-01T01:00:00Z"
        )
        viewModel.maintenances = [pastMaintenance]

        let view = IncidentsView(viewModel: viewModel, isAdmin: false)
        XCTAssertTrue(viewModel.upcomingMaintenances.isEmpty)
        XCTAssertTrue(
            view.showsAllClear,
            "Status screen must show the all-clear empty state when only past/inactive maintenances exist"
        )

        let activeMaintenance = Maintenance(
            id: "m-active",
            title: "Scheduled reboot",
            description: nil,
            startAt: "2026-06-01T00:00:00Z",
            endAt: "2026-06-01T01:00:00Z",
            serverIdsJson: nil,
            isPublic: true,
            active: true,
            createdAt: "2026-05-30T00:00:00Z",
            updatedAt: "2026-05-30T00:00:00Z"
        )
        viewModel.maintenances.append(activeMaintenance)
        XCTAssertFalse(view.showsAllClear)
    }

    // MARK: - IOS2-BUG-004: ServiceMonitorDetailView

    func testMonitorUptimeColorUsesHealthThresholds() {
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 1.0), .serverOnline)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.99), .serverOnline)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.989), .warningAmber)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.95), .warningAmber)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.949), .serverOffline)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.51), .serverOffline)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.21), .serverOffline)
        XCTAssertEqual(ServiceMonitorDetailView.uptimeColor(for: 0.0), .serverOffline)
    }

    // MARK: - IOS2-BUG-006: AddServerSheet

    func testAddServerSheetHandlesReplayErrorState() async throws {
        AuthenticationURLProtocol.handler = { request in
            let path = request.request.url?.path ?? ""
            if path == "/api/servers" {
                let body = """
                {"data":{"server_id":"srv-9","replayed":true,"enrollment":null,
                "outstanding_offer":{"id":"off-1","code_prefix":"SBENROLL-AA",
                "expires_at":"2026-12-31T00:00:00Z","created_at":"2026-12-30T00:00:00Z"}}}
                """
                request.respond(200, data: Data(body.utf8))
            } else if path.hasSuffix("/replace") {
                request.respond(409, data: Data(#"{"error":{"message":"Offer expired"}}"#.utf8))
            } else {
                request.respond(404, data: Data())
            }
        }

        let viewModel = AgentLifecycleViewModel()
        _ = await viewModel.createServer(name: "edge-1", serverUrl: "https://panel.test", apiClient: client())
        let replay = try XCTUnwrap(viewModel.onboardingReplay)
        let offer = try XCTUnwrap(replay.outstandingOffer)

        await viewModel.replaceOffer(
            serverId: replay.serverId,
            offerId: offer.id,
            serverUrl: "https://panel.test",
            apiClient: client()
        )
        XCTAssertNil(viewModel.issued)
        XCTAssertNotNil(viewModel.onboardingReplay)
        XCTAssertEqual(viewModel.errorMessage, "Offer expired")

        let sourceURL = iosRootURL().appendingPathComponent("ServerBee/Views/Servers/Enrollment/AddServerSheet.swift")
        let source = try String(contentsOf: sourceURL, encoding: .utf8)
        XCTAssertTrue(source.contains(".disabled(viewModel.isWorking)"))
        let errorRange = try XCTUnwrap(source.range(of: "if let error = viewModel.errorMessage"))
        let footerRange = try XCTUnwrap(source.range(of: "Creates a pending server"))
        let between = String(source[footerRange.upperBound..<errorRange.lowerBound])
        XCTAssertTrue(
            between.contains("}\n                }"),
            "Error banner must sit outside the else branch so onboardingReplay errors are rendered"
        )
    }

    // MARK: - IOS2-BUG-007: ServerLifecycleCard

    func testLifecycleCardRefreshesOnSheetDismiss() throws {
        let sourceURL = iosRootURL().appendingPathComponent("ServerBee/Views/Servers/Enrollment/ServerLifecycleCard.swift")
        let source = try String(contentsOf: sourceURL, encoding: .utf8)
        XCTAssertTrue(
            source.contains(".sheet(item: $viewModel.issued, onDismiss: { onConfigChanged() })"),
            "Swipe-to-dismiss on the enrollment-code sheet must invoke onConfigChanged()"
        )
        let doneRange = try XCTUnwrap(source.range(of: "Button(String(localized: \"Done\"))"))
        let afterDone = String(source[doneRange.upperBound...].prefix(120))
        XCTAssertFalse(
            afterDone.contains("onConfigChanged()"),
            "Done button should rely on sheet onDismiss instead of firing onConfigChanged() twice"
        )
    }

    // MARK: - IOS2-BUG-009: SettingsView AccountHeaderRow

    func testAccountHeaderRowMasksIPsInPrivacyMode() throws {
        XCTAssertEqual(
            AccountHeaderRow.displayHost(for: "http://203.0.113.7:8080/panel/", privacyMode: true),
            "203.0.*.*:8080/panel"
        )
        XCTAssertEqual(
            AccountHeaderRow.displayHost(for: "http://203.0.113.7:8080/panel/", privacyMode: false),
            "203.0.113.7:8080/panel"
        )
        XCTAssertEqual(
            AccountHeaderRow.displayHost(for: "https://[2001:db8::1]:8443", privacyMode: true),
            "[2001:db8::*:*]:8443"
        )
        XCTAssertEqual(
            AccountHeaderRow.displayHost(for: "https://panel.example.com:8443/app", privacyMode: true),
            "panel.example.com:8443/app"
        )
        XCTAssertEqual(
            AccountHeaderRow.subtitleText(roleName: "Admin", serverUrl: "http://203.0.113.7:8080", privacyMode: true),
            "Admin · 203.0.*.*:8080"
        )
        XCTAssertEqual(
            AccountHeaderRow.accessibilityValueText(
                roleName: "Admin", serverUrl: "http://203.0.113.7:8080", privacyMode: true
            ),
            "Admin, http://203.0.*.*:8080"
        )
        XCTAssertEqual(
            AccountHeaderRow.accessibilityValueText(
                roleName: "Admin", serverUrl: "http://203.0.113.7:8080", privacyMode: false
            ),
            "Admin, http://203.0.113.7:8080"
        )

        let sourceURL = iosRootURL().appendingPathComponent("ServerBee/Views/Settings/SettingsView.swift")
        let source = try String(contentsOf: sourceURL, encoding: .utf8)
        let headerRange = try XCTUnwrap(source.range(of: "struct AccountHeaderRow: View"))
        let headerSource = String(source[headerRange.lowerBound...])
        XCTAssertTrue(headerSource.contains("@Environment(\\.privacyMode)"))
    }

    // MARK: - IOS2-BUG-008: TaskDetailView

    func testTaskDetailDeleteDismissesOnlyOnSuccess() async throws {
        AuthenticationURLProtocol.handler = { request in
            let method = request.request.httpMethod ?? "GET"
            if method == "GET" {
                let body = """
                {"data":[{"id":"t1","command":"uptime","server_ids":["s1"],
                "created_at":"2026-01-01T00:00:00Z","task_type":"scheduled",
                "name":"Check uptime","cron_expression":"*/5 * * * *","enabled":true,
                "timeout":30,"retry_count":0,"retry_interval":60,"last_run_at":null,"next_run_at":null}]}
                """
                request.respond(200, data: Data(body.utf8))
            } else if method == "DELETE" {
                request.respond(500, data: Data(#"{"error":{"message":"delete blocked"}}"#.utf8))
            } else {
                request.respond(404, data: Data())
            }
        }

        let viewModel = TasksViewModel()
        await viewModel.load(apiClient: client())
        let task = try XCTUnwrap(viewModel.tasks.first)
        let detail = TaskDetailView(task: task, viewModel: viewModel, isAdmin: true)

        let deletedOnFailure = await detail.performDelete(apiClient: client())
        XCTAssertFalse(deletedOnFailure, "Failed deletion must not dismiss TaskDetailView")
        XCTAssertEqual(viewModel.actionError, "delete blocked")
        XCTAssertEqual(viewModel.tasks.count, 1)

        AuthenticationURLProtocol.handler = { request in
            request.respond(200)
        }

        let deletedOnSuccess = await detail.performDelete(apiClient: client())
        XCTAssertTrue(deletedOnSuccess, "Successful deletion should allow dismissing TaskDetailView")
        XCTAssertNil(viewModel.actionError)
        XCTAssertTrue(viewModel.tasks.isEmpty)
    }
}
