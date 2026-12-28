import XCTest
@testable import ServerBee

@MainActor
final class SettingsViewModelTests: XCTestCase {
    func test_logout_callsUnregisterBeforeClearAuth() async throws {
        let authManager = AuthManager()
        // Seed an authenticated state so we can observe the post-clearAuth flip.
        authManager.isAuthenticated = true

        // The spy captures authManager.isAuthenticated at the moment unregister
        // runs. If unregister fires BEFORE clearAuth, this snapshot is `true`.
        let pushManager = SpyPushNotificationManager(authManager: authManager)
        let recorder = LogoutRecorder()

        let sut = SettingsViewModel()
        await sut.logout(
            authManager: authManager,
            unregisterPush: pushManager.unregister(context:),
            closeWebSocket: { recorder.recordWebSocketClose() }
        )

        XCTAssertTrue(pushManager.unregisterCalled, "unregister() must be called during logout")
        XCTAssertEqual(
            pushManager.authenticatedSnapshotAtUnregister,
            true,
            "unregister() must run BEFORE clearAuth() — at that point isAuthenticated should still be true"
        )
        XCTAssertFalse(
            authManager.isAuthenticated,
            "clearAuth() must still run, leaving isAuthenticated == false"
        )
        XCTAssertTrue(recorder.webSocketCloseCalled, "closeWebSocket() must be called during logout")
    }

    func test_logout_closesWebSocketBeforeClearAuth() async throws {
        let authManager = AuthManager()
        authManager.isAuthenticated = true

        let pushManager = SpyPushNotificationManager(authManager: authManager)
        let recorder = LogoutRecorder()
        // Snapshot authentication state at the moment the WS close hook runs.
        let captureAuth: @MainActor () -> Void = { [weak authManager] in
            // captured snapshot
            recorder.authenticatedSnapshotAtClose = authManager?.isAuthenticated ?? false
        }

        let sut = SettingsViewModel()
        await sut.logout(
            authManager: authManager,
            unregisterPush: pushManager.unregister(context:),
            closeWebSocket: {
                captureAuth()
                recorder.recordWebSocketClose()
            }
        )

        XCTAssertTrue(recorder.webSocketCloseCalled, "closeWebSocket() must be called")
        XCTAssertEqual(
            recorder.authenticatedSnapshotAtClose,
            true,
            "closeWebSocket() must run BEFORE clearAuth() — at that point isAuthenticated should still be true"
        )
        XCTAssertFalse(authManager.isAuthenticated)
    }

    func test_logout_closesWebSocketBeforeUnregister() async throws {
        let authManager = AuthManager()
        authManager.isAuthenticated = true

        let recorder = LogoutRecorder()

        let sut = SettingsViewModel()
        await sut.logout(
            authManager: authManager,
            unregisterPush: { _ in recorder.recordUnregister() },
            closeWebSocket: { recorder.recordWebSocketClose() }
        )

        XCTAssertEqual(
            recorder.orderedEvents,
            ["webSocketClose", "unregister"],
            "Logout must close the WebSocket before calling unregister so the server doesn't see reconnect attempts during the unregister window"
        )
    }
}

// MARK: - Test doubles

@MainActor
final class SpyPushNotificationManager {
    let backingAuthManager: AuthManager

    private(set) var unregisterCalled = false
    private(set) var authenticatedSnapshotAtUnregister: Bool?

    init(authManager: AuthManager) {
        self.backingAuthManager = authManager
    }

    func unregister(context: MobileAuthenticationContext?) async {
        unregisterCalled = true
        authenticatedSnapshotAtUnregister = backingAuthManager.isAuthenticated
    }
}

/// Records the relative ordering of logout-step side effects so a test can
/// assert (for example) that the WebSocket is closed before unregister runs.
@MainActor
final class LogoutRecorder {
    private(set) var orderedEvents: [String] = []
    var authenticatedSnapshotAtClose: Bool?

    var webSocketCloseCalled: Bool { orderedEvents.contains("webSocketClose") }

    func recordWebSocketClose() { orderedEvents.append("webSocketClose") }
    func recordUnregister() { orderedEvents.append("unregister") }
}
