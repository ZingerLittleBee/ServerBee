import Foundation
import XCTest
@testable import ServerBee

/// Regression tests for `DockerContainerDetailView` resolving live container
/// metadata and stats from `DockerViewModel` after Start/Stop/Restart actions.
@MainActor
final class DockerContainerDetailViewTests: XCTestCase {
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
        auth.setServerUrl("https://docker.test")
        auth.handleLoginResponse(MobileTokenResponse(
            accessToken: "fixture-access", accessExpiresInSecs: 900,
            refreshToken: "fixture-refresh", refreshExpiresInSecs: 3_600,
            tokenType: "Bearer", user: MobileUser(id: "admin", username: "admin", role: "admin"),
            revocationToken: "fixture-proof", mobileSessionId: "11111111-1111-4111-8111-111111111111"
        ))
        return APIClient(authManager: auth)
    }

    private func makeContainer(
        id: String = "abc123",
        state: String,
        status: String
    ) -> DockerContainer {
        DockerContainer(
            id: id,
            name: "/web",
            image: "nginx:alpine",
            state: state,
            status: status,
            created: 1_710_000_000,
            ports: [DockerPort(privatePort: 80, publicPort: 8080, portType: "tcp", ip: "0.0.0.0")],
            labels: ["app": "web"]
        )
    }

    private func makeStats(id: String = "abc123", cpuPercent: Double) -> DockerContainerStats {
        DockerContainerStats(
            id: id,
            name: "web",
            cpuPercent: cpuPercent,
            memoryUsage: 52_428_800,
            memoryLimit: 536_870_912,
            memoryPercent: 9.8,
            networkRx: 1_048_576,
            networkTx: 524_288,
            blockRead: 0,
            blockWrite: 10_240
        )
    }

    func test_resolvedContainerAndStats_updateLiveAfterStopAction() async {
        let viewModel = DockerViewModel()
        let running = makeContainer(state: "running", status: "Up 3 hours")
        let initialStats = makeStats(cpuPercent: 14.2)
        viewModel.containers = [running]
        viewModel.statsById = [running.id: initialStats]
        viewModel.hasLoaded = true

        // Sheet holds the immutable initial `running` snapshot.
        let detail = DockerContainerDetailView(
            serverId: "srv-1",
            container: running,
            stats: initialStats,
            isAdmin: true,
            viewModel: viewModel
        )
        XCTAssertTrue(detail.resolvedContainer.isRunning)
        XCTAssertEqual(detail.resolvedStats?.cpuPercent, 14.2)

        AuthenticationURLProtocol.handler = { request in
            let path = request.request.url?.path ?? ""
            if path.hasSuffix("/action") {
                request.respond(200, data: Data(#"{"data":{"success":true,"error":null}}"#.utf8))
            } else if path.hasSuffix("/containers") {
                let body = """
                {"data":{"containers":[{"id":"abc123","name":"/web","image":"nginx:alpine",
                "state":"exited","status":"Exited (0) 1 second ago","created":1710000000,
                "ports":[],"labels":{"app":"web"}}]}}
                """
                request.respond(200, data: Data(body.utf8))
            } else if path.hasSuffix("/stats") {
                request.respond(200, data: Data(#"{"data":{"stats":[]}}"#.utf8))
            } else {
                request.respond(404, data: Data())
            }
        }

        let ok = await viewModel.perform(.stop(timeout: nil), on: running.id, serverId: "srv-1", apiClient: client())
        XCTAssertTrue(ok)

        XCTAssertEqual(detail.resolvedContainer.state, "exited")
        XCTAssertFalse(detail.resolvedContainer.isRunning)
        XCTAssertEqual(detail.resolvedContainer.status, "Exited (0) 1 second ago")
        XCTAssertNil(detail.resolvedStats, "stopped container must drop stale stats from the initial snapshot")
    }

    func test_resolvedContainerAndStats_updateLiveAfterStartAction() async throws {
        let viewModel = DockerViewModel()
        let stopped = makeContainer(state: "exited", status: "Exited (0) 2 hours ago")
        viewModel.containers = [stopped]
        viewModel.statsById = [:]
        viewModel.hasLoaded = true

        // Sheet opens on a stopped container with nil stats.
        let detail = DockerContainerDetailView(
            serverId: "srv-1",
            container: stopped,
            stats: nil,
            isAdmin: true,
            viewModel: viewModel
        )
        XCTAssertFalse(detail.resolvedContainer.isRunning)
        XCTAssertNil(detail.resolvedStats)

        AuthenticationURLProtocol.handler = { request in
            let path = request.request.url?.path ?? ""
            if path.hasSuffix("/action") {
                request.respond(200, data: Data(#"{"data":{"success":true,"error":null}}"#.utf8))
            } else if path.hasSuffix("/containers") {
                let body = """
                {"data":{"containers":[{"id":"abc123","name":"/web","image":"nginx:alpine",
                "state":"running","status":"Up 2 seconds","created":1710000000,
                "ports":[{"private_port":80,"public_port":8080,"port_type":"tcp","ip":"0.0.0.0"}],
                "labels":{"app":"web"}}]}}
                """
                request.respond(200, data: Data(body.utf8))
            } else if path.hasSuffix("/stats") {
                let body = """
                {"data":{"stats":[{"id":"abc123","name":"web","cpu_percent":6.5,"memory_usage":52428800,
                "memory_limit":536870912,"memory_percent":9.8,"network_rx":1048576,
                "network_tx":524288,"block_read":0,"block_write":10240}]}}
                """
                request.respond(200, data: Data(body.utf8))
            } else {
                request.respond(404, data: Data())
            }
        }

        let ok = await viewModel.perform(.start, on: stopped.id, serverId: "srv-1", apiClient: client())
        XCTAssertTrue(ok)

        XCTAssertEqual(detail.resolvedContainer.state, "running")
        XCTAssertTrue(detail.resolvedContainer.isRunning)
        XCTAssertEqual(detail.resolvedContainer.status, "Up 2 seconds")
        let liveStats = try XCTUnwrap(detail.resolvedStats)
        XCTAssertEqual(liveStats.cpuPercent, 6.5, accuracy: 0.001)
    }

    func test_resolvedFallbacks_preserveSnapshotBeforeLoadAndDropStatsAfterRemoval() {
        let viewModel = DockerViewModel()
        let snapshot = makeContainer(state: "running", status: "Up 1 hour")
        let initialStats = makeStats(cpuPercent: 3.1)

        let detail = DockerContainerDetailView(
            serverId: "srv-1",
            container: snapshot,
            stats: initialStats,
            isAdmin: true,
            viewModel: viewModel
        )

        // Before `viewModel` has loaded, fall back to the passed snapshot and stats.
        XCTAssertEqual(detail.resolvedContainer, snapshot)
        XCTAssertEqual(detail.resolvedStats, initialStats)

        // Once loaded with the container removed, fall back safely to snapshot metadata
        // while dropping stale stats.
        viewModel.hasLoaded = true
        viewModel.containers = []
        viewModel.statsById = [:]
        XCTAssertEqual(detail.resolvedContainer, snapshot)
        XCTAssertNil(detail.resolvedStats)
    }
}
