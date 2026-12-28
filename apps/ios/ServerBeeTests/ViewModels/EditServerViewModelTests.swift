import Foundation
import XCTest
@testable import ServerBee

@MainActor
final class EditServerViewModelTests: XCTestCase {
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

    private func encodeObject(_ request: UpdateServerRequest) throws -> [String: Any] {
        let data = try JSONEncoder.snakeCase.encode(request)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func makeClient() -> APIClient {
        let auth = AuthManager()
        auth.setServerUrl("https://edit-server.test")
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

    nonisolated private static func requestBody(_ request: URLRequest) -> [String: Any] {
        var data = request.httpBody ?? Data()
        if data.isEmpty, let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var buffer = [UInt8](repeating: 0, count: 1024)
            while stream.hasBytesAvailable {
                let count = stream.read(&buffer, maxLength: buffer.count)
                if count <= 0 { break }
                data.append(contentsOf: buffer.prefix(count))
            }
        }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }

    func testBuildRequestTrimsPaddedTrafficLimitGiB() throws {
        let viewModel = EditServerViewModel()
        viewModel.name = "Edge"
        viewModel.trafficLimitGiBText = " 100 \n"

        let encoded = try encodeObject(viewModel.buildRequest())
        XCTAssertEqual((encoded["traffic_limit"] as? NSNumber)?.int64Value, 107_374_182_400)

        viewModel.trafficLimitGiBText = "   \n  "
        let cleared = try encodeObject(viewModel.buildRequest())
        XCTAssertTrue(cleared["traffic_limit"] is NSNull)
    }

    func testBuildRequestSafelyIgnoresNonFiniteNegativeAndOverflowTrafficLimitAndPrice() throws {
        let invalidTrafficInputs = ["inf", "-inf", "Infinity", "nan", "NaN", "-5", "1e20", "1e308", "8589934592", "abc"]
        for raw in invalidTrafficInputs {
            let viewModel = EditServerViewModel()
            viewModel.name = "Edge"
            viewModel.trafficLimitGiBText = raw

            let encoded = try encodeObject(viewModel.buildRequest())
            XCTAssertNil(encoded["traffic_limit"], "Invalid traffic limit '\(raw)' must not crash or encode a bogus value")
        }

        for rawPrice in ["inf", "-inf", "nan", "NaN"] {
            let viewModel = EditServerViewModel()
            viewModel.name = "Edge"
            viewModel.priceText = rawPrice

            let encoded = try encodeObject(viewModel.buildRequest())
            XCTAssertNil(encoded["price"], "Non-finite price '\(rawPrice)' must be omitted instead of breaking JSON encoding")
        }
    }

    func testSaveSkipsTagsPutWhenLoadedTagsWereUnsortedAndUnchanged() async throws {
        let api = makeClient()
        let viewModel = EditServerViewModel()
        let log = AuthenticationRequestLog()
        AuthenticationURLProtocol.handler = { request in
            _ = log.append(request.request)
            switch (request.request.httpMethod, request.request.url?.path) {
            case ("GET", "/api/servers/srv-1/tags"):
                request.respond(200, data: Data(#"{"data":["web","prod"]}"#.utf8))
            case ("PUT", "/api/servers/srv-1"):
                request.respond(200, data: Data(#"{"data":{"id":"srv-1","name":"Renamed"}}"#.utf8))
            case ("PUT", "/api/servers/srv-1/tags"):
                request.respond(200, data: Data(#"{"data":["edge","prod","web"]}"#.utf8))
            default:
                request.respond(404, data: Data())
            }
        }

        await viewModel.loadTags(serverId: "srv-1", apiClient: api)
        viewModel.name = "Renamed"

        let savedUnchanged = await viewModel.save(serverId: "srv-1", apiClient: api)
        XCTAssertTrue(savedUnchanged)
        XCTAssertEqual(
            log.snapshot().map { "\($0.httpMethod ?? "") \($0.url?.path ?? "")" },
            ["GET /api/servers/srv-1/tags", "PUT /api/servers/srv-1"],
            "Unsorted original tags matching sorted parsedTags() must not trigger a redundant PUT /tags"
        )

        viewModel.tagsText = "web, prod, edge"
        let savedChanged = await viewModel.save(serverId: "srv-1", apiClient: api)
        XCTAssertTrue(savedChanged)
        let tagPuts = log.snapshot().filter { $0.httpMethod == "PUT" && $0.url?.path == "/api/servers/srv-1/tags" }
        XCTAssertEqual(tagPuts.count, 1)
        let sentTags = Self.requestBody(try XCTUnwrap(tagPuts.first))["tags"] as? [String]
        XCTAssertEqual(sentTags, ["edge", "prod", "web"])
    }
}
