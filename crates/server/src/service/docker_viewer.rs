use dashmap::DashMap;
use std::collections::HashSet;

pub struct DockerViewerTracker {
    viewers: DashMap<String, HashSet<String>>,
}

impl Default for DockerViewerTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DockerViewerTracker {
    pub fn new() -> Self {
        Self {
            viewers: DashMap::new(),
        }
    }

    /// Add a viewer. Returns true if this is the first viewer for this server.
    pub fn add_viewer(&self, server_id: &str, connection_id: &str) -> bool {
        let mut set = self.viewers.entry(server_id.to_string()).or_default();
        let was_empty = set.is_empty();
        set.insert(connection_id.to_string());
        was_empty
    }

    /// Remove a viewer. Returns true if this was the last viewer for this server.
    pub fn remove_viewer(&self, server_id: &str, connection_id: &str) -> bool {
        self.viewers
            .remove_if_mut(server_id, |_, set| {
                set.remove(connection_id) && set.is_empty()
            })
            .is_some()
    }

    pub fn has_viewers(&self, server_id: &str) -> bool {
        self.viewers
            .get(server_id)
            .is_some_and(|set| !set.is_empty())
    }

    pub fn is_viewer(&self, server_id: &str, connection_id: &str) -> bool {
        self.viewers
            .get(server_id)
            .is_some_and(|set| set.contains(connection_id))
    }

    /// Remove all subscriptions for a connection (browser disconnect).
    /// Returns vec of (server_id, was_last_viewer).
    pub fn remove_all_for_connection(&self, connection_id: &str) -> Vec<(String, bool)> {
        let server_ids: Vec<String> = self
            .viewers
            .iter()
            .filter(|entry| entry.value().contains(connection_id))
            .map(|entry| entry.key().clone())
            .collect();
        let mut results = Vec::new();
        for server_id in server_ids {
            let is_last = self.remove_viewer(&server_id, connection_id);
            results.push((server_id, is_last));
        }
        results
    }

    /// Remove all viewers for a server (e.g., capability revocation).
    /// Returns true if there were any viewers.
    pub fn remove_all_for_server(&self, server_id: &str) -> bool {
        self.viewers
            .remove(server_id)
            .is_some_and(|(_, set)| !set.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_first_viewer() {
        let tracker = DockerViewerTracker::new();
        assert!(tracker.add_viewer("srv1", "conn1"));
        assert!(!tracker.add_viewer("srv1", "conn2"));
    }

    #[test]
    fn test_last_viewer() {
        let tracker = DockerViewerTracker::new();
        tracker.add_viewer("srv1", "conn1");
        tracker.add_viewer("srv1", "conn2");
        assert!(!tracker.remove_viewer("srv1", "conn1"));
        assert!(tracker.remove_viewer("srv1", "conn2"));
    }

    #[test]
    fn test_has_viewers() {
        let tracker = DockerViewerTracker::new();
        assert!(!tracker.has_viewers("srv1"));
        tracker.add_viewer("srv1", "conn1");
        assert!(tracker.has_viewers("srv1"));
    }

    #[test]
    fn test_remove_all_for_connection() {
        let tracker = DockerViewerTracker::new();
        tracker.add_viewer("srv1", "conn1");
        tracker.add_viewer("srv2", "conn1");
        tracker.add_viewer("srv2", "conn2");

        let affected = tracker.remove_all_for_connection("conn1");
        assert_eq!(affected.len(), 2);
        assert!(affected.iter().any(|(id, last)| id == "srv1" && *last));
        assert!(affected.iter().any(|(id, last)| id == "srv2" && !*last));
    }

    #[test]
    fn test_remove_all_for_server() {
        let tracker = DockerViewerTracker::new();
        tracker.add_viewer("srv1", "conn1");
        tracker.add_viewer("srv1", "conn2");
        assert!(tracker.remove_all_for_server("srv1"));
        assert!(!tracker.has_viewers("srv1"));
        assert!(!tracker.remove_all_for_server("srv1"));
    }

    #[test]
    fn test_concurrent_add_and_remove_never_drops_active_viewer() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let tracker = Arc::new(DockerViewerTracker::new());
        let first_transitions = Arc::new(AtomicUsize::new(0));
        let last_transitions = Arc::new(AtomicUsize::new(0));
        let iterations = 25_000;

        let mut handles = Vec::new();
        for worker in 0..4 {
            let tracker = Arc::clone(&tracker);
            let first_transitions = Arc::clone(&first_transitions);
            let last_transitions = Arc::clone(&last_transitions);
            handles.push(std::thread::spawn(move || {
                let conn_id = format!("conn-{worker}");
                for _ in 0..iterations {
                    if tracker.add_viewer("srv1", &conn_id) {
                        first_transitions.fetch_add(1, Ordering::Relaxed);
                    }
                    // While conn_id is registered, the server MUST report active viewers.
                    assert!(
                        tracker.has_viewers("srv1"),
                        "active viewer {conn_id} was dropped by concurrent remove_viewer"
                    );
                    if tracker.remove_viewer("srv1", &conn_id) {
                        last_transitions.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }

        for handle in handles {
            handle.join().expect("worker thread panicked");
        }

        assert!(!tracker.has_viewers("srv1"));
        assert_eq!(
            first_transitions.load(Ordering::Relaxed),
            last_transitions.load(Ordering::Relaxed),
            "every first-viewer transition must match exactly one last-viewer transition"
        );
    }
}
