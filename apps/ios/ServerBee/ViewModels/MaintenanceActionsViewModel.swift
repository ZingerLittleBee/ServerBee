import SwiftUI

/// Admin actions on maintenance windows: create, edit, and delete. Mirrors
/// `IncidentActionsViewModel`. Both the routes and this UI are admin-only.
@MainActor
@Observable
final class MaintenanceActionsViewModel {
    var isWorking = false
    var errorMessage: String?

    func create(_ request: CreateMaintenanceRequest, apiClient: APIClient) async -> Bool {
        await perform(fallback: String(localized: "Couldn't create maintenance window.")) {
            let _: Maintenance = try await apiClient.post("/api/maintenances", body: request)
        }
    }

    func update(id: String, _ request: UpdateMaintenanceRequest, apiClient: APIClient) async -> Bool {
        await perform(
            notFoundMessage: String(localized: "Maintenance window not found."),
            fallback: String(localized: "Couldn't update maintenance window.")
        ) {
            let _: Maintenance = try await apiClient.put("/api/maintenances/\(id)", body: request)
        }
    }

    func delete(id: String, apiClient: APIClient) async -> Bool {
        await perform(
            notFoundMessage: String(localized: "Maintenance window not found."),
            fallback: String(localized: "Couldn't delete maintenance window.")
        ) {
            let _: String = try await apiClient.delete("/api/maintenances/\(id)")
        }
    }

    private func perform(
        notFoundMessage: String? = nil,
        fallback: String,
        _ action: () async throws -> Void
    ) async -> Bool {
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            try await action()
            return true
        } catch {
            errorMessage = APIError.actionMessage(
                for: error,
                notFoundMessage: notFoundMessage,
                fallback: fallback
            )
            return false
        }
    }
}
