import SwiftUI

/// Admin actions on incidents: create a new incident and append a status update
/// (which also advances the incident's status / resolves it server-side).
@MainActor
@Observable
final class IncidentActionsViewModel {
    var isWorking = false
    var errorMessage: String?

    /// Create an incident. `serverIds` nil/empty applies it to all servers.
    /// Returns true on success.
    func create(
        title: String,
        severity: IncidentSeverity,
        isPublic: Bool,
        serverIds: [String]? = nil,
        apiClient: APIClient
    ) async -> Bool {
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            let _: Incident = try await apiClient.post(
                "/api/incidents",
                body: CreateIncidentRequest(
                    title: title,
                    severity: severity.rawValue,
                    isPublic: isPublic,
                    serverIdsJson: (serverIds?.isEmpty ?? true) ? nil : serverIds
                )
            )
            return true
        } catch {
            errorMessage = APIError.actionMessage(
                for: error,
                fallback: String(localized: "Couldn't create incident.")
            )
            return false
        }
    }

    /// Append a status update (advances the incident status; `resolved` resolves it).
    func addUpdate(incidentId: String, status: IncidentStatus, message: String, apiClient: APIClient) async -> Bool {
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            let _: IncidentUpdate = try await apiClient.post(
                "/api/incidents/\(incidentId)/updates",
                body: CreateIncidentUpdateRequest(status: status.rawValue, message: message)
            )
            return true
        } catch {
            errorMessage = APIError.actionMessage(
                for: error,
                notFoundMessage: String(localized: "Incident not found."),
                fallback: String(localized: "Couldn't post incident update.")
            )
            return false
        }
    }

    /// Delete an incident. Returns true on success.
    func delete(incidentId: String, apiClient: APIClient) async -> Bool {
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            let _: String = try await apiClient.delete("/api/incidents/\(incidentId)")
            return true
        } catch {
            errorMessage = APIError.actionMessage(
                for: error,
                notFoundMessage: String(localized: "Incident not found."),
                fallback: String(localized: "Couldn't delete incident.")
            )
            return false
        }
    }
}
