import XCTest
@testable import ServerBee

final class CountryFlagTests: XCTestCase {
    func testValidAsciiCountryCodesReturnFlagEmoji() {
        XCTAssertEqual(CountryFlag.emoji(for: "US"), "🇺🇸")
        XCTAssertEqual(CountryFlag.emoji(for: "jp"), "🇯🇵")
        XCTAssertEqual(CountryFlag.emoji(for: " gB\n"), "🇬🇧")
        XCTAssertEqual(CountryFlag.emoji(for: "DE"), "🇩🇪")
    }

    func testNonAsciiTwoLetterStringsReturnNil() {
        XCTAssertNil(CountryFlag.emoji(for: "ÉÉ"))
        XCTAssertNil(CountryFlag.emoji(for: "ΩΩ"))
        XCTAssertNil(CountryFlag.emoji(for: "中国"))
        XCTAssertNil(CountryFlag.emoji(for: "БГ"))
        XCTAssertNil(CountryFlag.emoji(for: "äö"))
    }

    func testSingleCharactersThatUppercaseToTwoAsciiLettersReturnNil() {
        // "ß".uppercased() == "SS" and "ﬁ".uppercased() == "FI"; neither is an ISO 3166-1 alpha-2 code.
        XCTAssertNil(CountryFlag.emoji(for: "ß"))
        XCTAssertNil(CountryFlag.emoji(for: "ﬁ"))
        XCTAssertNil(CountryFlag.emoji(for: "e\u{0301}a"))
    }

    func testMissingOrMalformedCodesReturnNil() {
        XCTAssertNil(CountryFlag.emoji(for: nil))
        XCTAssertNil(CountryFlag.emoji(for: ""))
        XCTAssertNil(CountryFlag.emoji(for: "   "))
        XCTAssertNil(CountryFlag.emoji(for: "A"))
        XCTAssertNil(CountryFlag.emoji(for: "USA"))
        XCTAssertNil(CountryFlag.emoji(for: "U1"))
        XCTAssertNil(CountryFlag.emoji(for: "12"))
    }
}
