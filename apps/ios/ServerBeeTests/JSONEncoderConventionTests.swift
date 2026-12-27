import XCTest
@testable import ServerBee

final class JSONEncoderConventionTests: XCTestCase {
    func test_loginRequest_encodesViaCodingKeys_notKeyStrategy() throws {
        let req = MobileLoginRequest(
            username: "alice",
            password: "pw",
            installationId: "iid-1",
            deviceName: "iPhone",
            totpCode: nil
        )
        let data = try JSONEncoder.snakeCase.encode(req)
        let json = String(data: data, encoding: .utf8)!
        XCTAssertTrue(json.contains("\"installation_id\":\"iid-1\""),
                      "CodingKeys must produce snake_case for installation_id")
        XCTAssertTrue(json.contains("\"device_name\":\"iPhone\""),
                      "CodingKeys must produce snake_case for device_name")
    }
}
