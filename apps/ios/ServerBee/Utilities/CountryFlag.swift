import Foundation

enum CountryFlag {
    /// Convert an ISO 3166-1 alpha-2 country code to its flag emoji.
    /// Returns `nil` for missing or malformed codes.
    static func emoji(for countryCode: String?) -> String? {
        guard let trimmed = countryCode?.trimmingCharacters(in: .whitespacesAndNewlines),
              trimmed.unicodeScalars.count == 2
        else {
            return nil
        }
        let base: UInt32 = 0x1F1E6 // Regional Indicator Symbol Letter A
        var scalarView = String.UnicodeScalarView()
        for scalar in trimmed.unicodeScalars {
            let uppercaseValue: UInt32
            switch scalar.value {
            case 65...90: // 'A'...'Z'
                uppercaseValue = scalar.value
            case 97...122: // 'a'...'z'
                uppercaseValue = scalar.value - 32
            default:
                return nil
            }
            guard let regionalIndicator = UnicodeScalar(base + (uppercaseValue - 65)) else {
                return nil
            }
            scalarView.append(regionalIndicator)
        }
        return String(scalarView)
    }
}
