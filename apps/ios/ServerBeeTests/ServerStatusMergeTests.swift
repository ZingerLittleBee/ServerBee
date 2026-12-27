import XCTest
@testable import ServerBee

final class ServerStatusMergeTests: XCTestCase {
    func test_merge_preservesOnline_whenIncomingOnlineIsNil() {
        var local = ServerStatus(id: "s1", name: "Local", online: true, cpuUsage: 10)
        let partial = ServerStatus(id: "s1", name: "Local", cpuUsage: 42)
        local.merge(from: partial)
        XCTAssertEqual(local.online, true, "merge with nil online must preserve local")
        XCTAssertEqual(local.cpuUsage, 42)
    }

    func test_merge_appliesOnline_whenIncomingProvidesIt() {
        var local = ServerStatus(id: "s1", name: "Local", online: true)
        let incoming = ServerStatus(id: "s1", name: "Local", online: false)
        local.merge(from: incoming)
        XCTAssertEqual(local.online, false)
    }

    func test_merge_ignoresZeroCapacityFromRuntimeUpdate() {
        var local = ServerStatus(
            id: "s1", name: "Local", online: true,
            memoryTotal: 8_589_934_592, memoryUsed: 4_294_967_296,
            diskTotal: 21_474_836_480, diskUsed: 10_737_418_240
        )
        let incoming = ServerStatus(
            id: "s1", name: "Local", online: true,
            memoryTotal: 0, memoryUsed: 5_368_709_120,
            diskTotal: 0, diskUsed: 11_811_160_064
        )

        local.merge(from: incoming)

        XCTAssertEqual(local.memoryTotal, 8_589_934_592)
        XCTAssertEqual(local.memoryUsed, 5_368_709_120)
        XCTAssertEqual(local.diskTotal, 21_474_836_480)
        XCTAssertEqual(local.diskUsed, 11_811_160_064)
    }
}
