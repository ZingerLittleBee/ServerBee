import SwiftUI

/// Backs the admin "Edit server" form: prefills from `ServerConfig`, loads the
/// group list + current tags, and PUTs `/api/servers/{id}` (+ `/tags`).
@MainActor
@Observable
final class EditServerViewModel {
    // Basic
    var name = ""
    var groupId = ""          // "" = no group
    var tagsText = ""
    var remark = ""
    var publicRemark = ""
    var hidden = false
    var weight = 0
    // Billing
    var priceText = ""
    var currency = ""         // "" = none
    var billingCycle = ""     // "" = none
    var billingStartDayText = ""
    var automaticRenewal = false
    private(set) var supportsAutomaticRenewal = false
    var hasExpiry = false
    var expiryDate = Date()
    var billingTimezone = "UTC" {
        didSet {
            guard lastValidBillingTimezone != billingTimezone,
                  let date = BillingDate.string(from: expiryDate, timezone: lastValidBillingTimezone),
                  let converted = BillingDate.date(from: date, timezone: billingTimezone) else { return }
            expiryDate = converted
            lastValidBillingTimezone = billingTimezone
        }
    }
    var expiryTimezone: TimeZone { TimeZone(identifier: billingTimezone) ?? .gmt }
    var expiryCalendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = expiryTimezone
        return calendar
    }
    var trafficLimitGiBText = ""
    var trafficLimitType = "" // "" = none

    var groups: [ServerGroup] = []
    var isSaving = false
    var errorMessage: String?
    private var originalTags: [String] = []
    private var originalAutomaticRenewal = false
    private var originalExpiryDate: String?
    private var originalBillingTimezone = "UTC"
    private var lastValidBillingTimezone = "UTC"

    static let gibibyte = 1_073_741_824.0

    func prefill(from config: ServerConfig) {
        name = config.name
        groupId = config.groupId ?? ""
        remark = config.remark ?? ""
        publicRemark = config.publicRemark ?? ""
        hidden = config.hidden ?? false
        weight = config.weight ?? 0
        priceText = config.price.map { Self.trim(String(format: "%.2f", $0)) } ?? ""
        currency = config.currency ?? ""
        billingCycle = config.billingCycle ?? ""
        billingStartDayText = config.billingStartDay.map(String.init) ?? ""
        supportsAutomaticRenewal = config.renewal != nil
        automaticRenewal = config.renewal?.enabled ?? false
        originalAutomaticRenewal = automaticRenewal
        billingTimezone = config.renewal?.billingTimezone ?? "UTC"
        originalBillingTimezone = billingTimezone
        originalExpiryDate = config.renewal?.expiryDate
            ?? config.expiredDate.flatMap { BillingDate.string(from: $0, timezone: billingTimezone) }
        hasExpiry = originalExpiryDate != nil
        if let date = originalExpiryDate, let expiry = BillingDate.date(from: date, timezone: billingTimezone) {
            expiryDate = expiry
        }
        if let limit = config.trafficLimit {
            trafficLimitGiBText = Self.trim(String(format: "%.2f", Double(limit) / Self.gibibyte))
        }
        trafficLimitType = config.trafficLimitType ?? ""
    }

    func loadGroups(apiClient: APIClient) async {
        groups = (try? await apiClient.get("/api/server-groups")) ?? []
    }

    func loadTags(serverId: String, apiClient: APIClient) async {
        if let tags: [String] = try? await apiClient.get("/api/servers/\(serverId)/tags") {
            originalTags = Array(Set(tags)).sorted()
            tagsText = tags.joined(separator: ", ")
        }
    }

    /// Trims a trailing ".00" / ".0" from a formatted number for nicer prefill.
    private static func trim(_ string: String) -> String {
        var result = string
        if result.contains(".") {
            while result.hasSuffix("0") { result.removeLast() }
            if result.hasSuffix(".") { result.removeLast() }
        }
        return result
    }
}

extension EditServerViewModel {
    /// Parse the comma/space-separated tag text, applying the server's rules so
    /// the user gets immediate feedback. Returns nil + sets errorMessage on a
    /// validation failure.
    private func parsedTags() -> [String]? {
        let raw = tagsText
            .split(whereSeparator: { $0 == "," || $0.isWhitespace })
            .map { String($0) }
        var seen: Set<String> = []
        var result: [String] = []
        for tag in raw where !seen.contains(tag) {
            guard tag.count <= 16,
                  tag.allSatisfy({ $0.isLetter || $0.isNumber || "_-.".contains($0) }) else {
                errorMessage = String(format: String(localized: "Invalid tag: %@"), tag)
                return nil
            }
            seen.insert(tag)
            result.append(tag)
        }
        guard result.count <= 8 else {
            errorMessage = String(localized: "At most 8 tags are allowed.")
            return nil
        }
        return result.sorted()
    }

    /// Validation concerns the resulting form, so switching off and clearing
    /// the deadline/interval in one save remains valid. Recurrence is server-owned.
    var automaticRenewalPrerequisiteMessage: String? {
        guard TimeZone(identifier: billingTimezone) != nil else {
            return String(localized: "Choose a valid billing timezone.")
        }
        guard hasExpiry, BillingDate.string(from: expiryDate, timezone: billingTimezone) != nil else {
            return String(localized: "Automatic renewal requires an expiry date.")
        }
        guard ["monthly", "quarterly", "yearly"].contains(billingCycle) else {
            return String(localized: "Automatic renewal requires a monthly, quarterly, or yearly cycle.")
        }
        return nil
    }

    var renewalValidationMessage: String? {
        automaticRenewal ? automaticRenewalPrerequisiteMessage : nil
    }

    func buildRequest() -> UpdateServerRequest {
        var request = UpdateServerRequest()
        request.name = name.trimmingCharacters(in: .whitespaces)
        request.weight = weight
        request.hidden = hidden
        request.remark = remark
        request.publicRemark = publicRemark
        request.groupId = groupId.isEmpty ? .clear : .set(groupId)
        request.currency = currency.isEmpty ? .clear : .set(currency)
        request.billingCycle = billingCycle.isEmpty ? .clear : .set(billingCycle)
        request.trafficLimitType = trafficLimitType.isEmpty ? .clear : .set(trafficLimitType)
        request.price = tri(from: priceText) { text in
            Double(text).flatMap { $0.isFinite ? $0 : nil }
        }
        request.billingStartDay = tri(from: billingStartDayText, Int.init)
        let selectedDate = hasExpiry ? BillingDate.string(from: expiryDate, timezone: billingTimezone) : nil
        let dateChanged = selectedDate != originalExpiryDate
        let timezoneChanged = billingTimezone != originalBillingTimezone
        let enabledChanged = supportsAutomaticRenewal && automaticRenewal != originalAutomaticRenewal
        if dateChanged || timezoneChanged || enabledChanged {
            var renewal = UpdateRenewalRequest()
            if enabledChanged { renewal.enabled = automaticRenewal }
            if dateChanged {
                if let selectedDate { renewal.expiryDate = .set(selectedDate) } else { renewal.expiryDate = .clear }
            }
            if timezoneChanged { renewal.billingTimezone = .set(billingTimezone) }
            request.renewal = renewal
        }
        request.trafficLimit = tri(from: trafficLimitGiBText) { text in
            guard let gib = Double(text), gib.isFinite, gib >= 0 else { return nil }
            let bytes = (gib * Self.gibibyte).rounded()
            guard bytes.isFinite else { return nil }
            return Int64(exactly: bytes)
        }
        return request
    }

    /// Empty text => clear; parseable => set; unparseable => leave unchanged.
    private func tri<T>(from text: String, _ parse: (String) -> T?) -> Tri<T> {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return .clear }
        if let value = parse(trimmed) { return .set(value) }
        return .unchanged
    }
}

extension EditServerViewModel {
    /// PUT the server config and (if changed) the tag set. Returns true on success.
    func save(serverId: String, apiClient: APIClient) async -> Bool {
        let trimmedName = name.trimmingCharacters(in: .whitespaces)
        guard !trimmedName.isEmpty else {
            errorMessage = String(localized: "Name is required.")
            return false
        }
        guard TimeZone(identifier: billingTimezone) != nil else {
            errorMessage = String(localized: "Choose a valid billing timezone.")
            return false
        }
        if let message = renewalValidationMessage {
            errorMessage = message
            return false
        }
        errorMessage = nil
        guard let tags = parsedTags() else { return false }

        isSaving = true
        defer { isSaving = false }
        do {
            let _: ServerConfig = try await apiClient.put("/api/servers/\(serverId)", body: buildRequest())
            if tags != originalTags {
                let _: [String] = try await apiClient.put("/api/servers/\(serverId)/tags", body: SetTagsRequest(tags: tags))
                originalTags = tags
            }
            return true
        } catch {
            errorMessage = AccountSecurityViewModel.message(
                for: error, fallback: String(localized: "Couldn't save changes.")
            )
            return false
        }
    }
}
