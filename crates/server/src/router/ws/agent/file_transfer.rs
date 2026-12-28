//! File control-response relay and download/upload transfer streaming.
//!
//! Control responses (list/stat/read/op) relay to pending HTTP requests via
//! the AgentManager. Download chunks stream into a server-side temp file;
//! upload acks wake the HTTP upload handler through per-transfer pending keys.

use std::sync::Arc;

use crate::service::agent_manager::AgentManager;
use crate::state::AppState;
use serverbee_common::protocol::{AgentMessage, ServerMessage};

/// Relay a file control response (list/stat/read/op result) to the pending
/// HTTP request that initiated it.
pub(super) fn relay_control_response(
    state: &Arc<AppState>,
    server_id: &str,
    msg_id: &str,
    msg: &AgentMessage,
) {
    if !state
        .agent_manager
        .dispatch_pending_response(server_id, msg_id, msg.clone())
    {
        tracing::debug!("Orphaned file control response for msg_id={msg_id}");
    }
}

/// Transfer ids are agent-supplied, so only the agent a transfer was started
/// on may drive it. Unknown transfers are ignored silently (late frames after
/// cleanup); transfers owned by another server are dropped with a warning.
fn sender_owns_transfer(state: &Arc<AppState>, server_id: &str, transfer_id: &str) -> bool {
    match state.file_transfers.server_id_of(transfer_id) {
        Some(owner) if owner == server_id => true,
        Some(owner) => {
            tracing::warn!(
                "Dropping file transfer frame for {transfer_id}: server_id mismatch (transfer={owner}, sender={server_id})"
            );
            false
        }
        None => false,
    }
}

/// Close and delete the temp file for a failed download, mark the transfer
/// failed, and best-effort tell the agent to cancel streaming.
async fn fail_download(state: &Arc<AppState>, server_id: &str, transfer_id: &str, reason: String) {
    state.file_transfers.remove_file_handle(transfer_id);
    if let Some(path) = state.file_transfers.temp_file_path(transfer_id) {
        let _ = tokio::fs::remove_file(&path).await;
    }
    state.file_transfers.mark_failed(transfer_id, reason);
    if let Some(sender) = state.agent_manager.get_sender(server_id) {
        let _ = sender.try_send(ServerMessage::FileDownloadCancel {
            transfer_id: transfer_id.to_string(),
        });
    }
}

pub(super) async fn on_download_ready(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    size: u64,
) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    let Some(info) = state.file_transfers.get(transfer_id) else {
        return;
    };
    if info.direction != "download" || info.status != "pending" {
        tracing::warn!(
            "Ignoring unexpected file_download_ready for transfer {transfer_id} (direction={}, status={})",
            info.direction,
            info.status
        );
        return;
    }

    let max_size = state.config.file.max_upload_size;
    if size > max_size {
        tracing::warn!(
            "Rejecting download {transfer_id} from {server_id}: declared size {size} exceeds limit {max_size}"
        );
        fail_download(
            state,
            server_id,
            transfer_id,
            format!("Download size {size} exceeds limit of {max_size} bytes"),
        )
        .await;
        return;
    }

    state.file_transfers.update_size(transfer_id, size);
    state.file_transfers.mark_in_progress(transfer_id);
    // Create the temp file and keep it open for the duration of the transfer
    if let Some(path) = state.file_transfers.temp_file_path(transfer_id) {
        match tokio::fs::File::create(&path).await {
            Ok(file) => {
                state.file_transfers.store_file_handle(transfer_id, file);
            }
            Err(e) => {
                tracing::error!("Failed to create temp file for transfer {transfer_id}: {e}");
                fail_download(
                    state,
                    server_id,
                    transfer_id,
                    format!("Failed to create temp file: {e}"),
                )
                .await;
            }
        }
    }
}

pub(super) async fn on_download_chunk(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    offset: u64,
    data: &str,
) {
    use base64::Engine;
    use tokio::io::{AsyncSeekExt, AsyncWriteExt};
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    let Some(info) = state.file_transfers.get(transfer_id) else {
        return;
    };
    if info.direction != "download" || info.status != "in_progress" {
        return;
    }
    let Some(expected_size) = info.file_size else {
        fail_download(
            state,
            server_id,
            transfer_id,
            "Download chunk received before declared size".into(),
        )
        .await;
        return;
    };
    let max_size = state.config.file.max_upload_size;
    if expected_size > max_size {
        fail_download(
            state,
            server_id,
            transfer_id,
            format!("Download size {expected_size} exceeds limit of {max_size} bytes"),
        )
        .await;
        return;
    }

    if let Some(file_handle) = state.file_transfers.get_file_handle(transfer_id) {
        match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(bytes) => {
                let end_offset = match offset.checked_add(bytes.len() as u64) {
                    Some(end) => end,
                    None => {
                        tracing::warn!(
                            "Rejecting download chunk for {transfer_id}: offset overflow (offset={offset}, len={})",
                            bytes.len()
                        );
                        fail_download(
                            state,
                            server_id,
                            transfer_id,
                            "Invalid chunk offset: arithmetic overflow".into(),
                        )
                        .await;
                        return;
                    }
                };

                if offset != info.bytes_transferred {
                    tracing::warn!(
                        "Rejecting out-of-sequence download chunk for {transfer_id}: offset={offset}, expected={}",
                        info.bytes_transferred
                    );
                    fail_download(
                        state,
                        server_id,
                        transfer_id,
                        format!(
                            "Invalid chunk offset {offset}: expected {}",
                            info.bytes_transferred
                        ),
                    )
                    .await;
                    return;
                }

                if end_offset > expected_size || end_offset > max_size {
                    tracing::warn!(
                        "Rejecting oversized download chunk for {transfer_id}: end={end_offset}, expected_size={expected_size}, max_size={max_size}"
                    );
                    fail_download(
                        state,
                        server_id,
                        transfer_id,
                        format!(
                            "Download chunk exceeds declared/maximum size ({end_offset} > {expected_size})"
                        ),
                    )
                    .await;
                    return;
                }

                let result = async {
                    let mut file = file_handle.lock().await;
                    file.seek(std::io::SeekFrom::Start(offset)).await?;
                    file.write_all(&bytes).await?;
                    Ok::<(), std::io::Error>(())
                }
                .await;
                match result {
                    Ok(()) => {
                        state
                            .file_transfers
                            .update_progress(transfer_id, end_offset);
                    }
                    Err(e) => {
                        tracing::error!("Failed to write chunk for transfer {transfer_id}: {e}");
                        fail_download(state, server_id, transfer_id, format!("Write error: {e}"))
                            .await;
                    }
                }
            }
            Err(e) => {
                tracing::error!("Failed to decode base64 chunk for transfer {transfer_id}: {e}");
                fail_download(
                    state,
                    server_id,
                    transfer_id,
                    format!("Base64 decode error: {e}"),
                )
                .await;
            }
        }
    }
}

pub(super) fn on_download_end(state: &Arc<AppState>, server_id: &str, transfer_id: &str) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    state.file_transfers.remove_file_handle(transfer_id);
    if let Some(info) = state.file_transfers.get(transfer_id)
        && info.direction == "download"
        && info.status == "in_progress"
    {
        state.file_transfers.mark_ready(transfer_id);
    }
}

pub(super) fn on_download_error(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    error: &str,
) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    state.file_transfers.remove_file_handle(transfer_id);
    state
        .file_transfers
        .mark_failed(transfer_id, error.to_string());
}

pub(super) fn on_upload_ack(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    offset: u64,
    msg: &AgentMessage,
) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    state.file_transfers.update_progress(transfer_id, offset);
    let ack_key = AgentManager::upload_ack_key(transfer_id);
    state
        .agent_manager
        .dispatch_pending_response(server_id, &ack_key, msg.clone());
}

pub(super) fn on_upload_complete(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    msg: &AgentMessage,
) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    state.file_transfers.mark_ready(transfer_id);
    let complete_key = AgentManager::upload_complete_key(transfer_id);
    state
        .agent_manager
        .dispatch_pending_response(server_id, &complete_key, msg.clone());
}

pub(super) fn on_upload_error(
    state: &Arc<AppState>,
    server_id: &str,
    transfer_id: &str,
    error: &str,
    msg: &AgentMessage,
) {
    if !sender_owns_transfer(state, server_id, transfer_id) {
        return;
    }
    state
        .file_transfers
        .mark_failed(transfer_id, error.to_string());
    // The HTTP handler may be waiting on either an ack or complete key — try both.
    let ack_key = AgentManager::upload_ack_key(transfer_id);
    let complete_key = AgentManager::upload_complete_key(transfer_id);
    if !state
        .agent_manager
        .dispatch_pending_response(server_id, &complete_key, msg.clone())
    {
        state
            .agent_manager
            .dispatch_pending_response(server_id, &ack_key, msg.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, FileConfig};
    use crate::service::file_transfer::TransferDirection;
    use crate::test_utils::setup_test_db;
    use base64::Engine;

    async fn test_state(max_upload_size: u64) -> (Arc<AppState>, tempfile::TempDir) {
        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        config.file = FileConfig { max_upload_size };
        let state = AppState::new(db, config).await.unwrap();
        (state, tmp)
    }

    #[tokio::test]
    async fn on_download_ready_rejects_size_over_limit_without_creating_temp_file() {
        let (state, _tmp) = test_state(64).await;
        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "usr-1".into(),
                TransferDirection::Download,
                "/etc/big".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();

        on_download_ready(&state, "srv-1", &tid, 65).await;

        let info = state.file_transfers.get(&tid).unwrap();
        assert_eq!(info.status, "failed");
        assert!(
            info.error
                .as_deref()
                .unwrap_or("")
                .contains("exceeds limit"),
            "expected size limit error, got {:?}",
            info.error
        );
        assert!(
            !temp_path.exists(),
            "rejected download must not create temp file"
        );
        assert!(state.file_transfers.get_file_handle(&tid).is_none());

        // Subsequent FileDownloadEnd must NOT flip failed transfer back to ready.
        on_download_end(&state, "srv-1", &tid);
        assert_eq!(state.file_transfers.get(&tid).unwrap().status, "failed");
    }

    #[tokio::test]
    async fn on_download_chunk_rejects_oversized_write_beyond_declared_size() {
        let (state, _tmp) = test_state(1024).await;
        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "usr-1".into(),
                TransferDirection::Download,
                "/tmp/small.bin".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();

        on_download_ready(&state, "srv-1", &tid, 8).await;
        let payload = base64::engine::general_purpose::STANDARD.encode(vec![b'A'; 16]);
        on_download_chunk(&state, "srv-1", &tid, 0, &payload).await;

        let info = state.file_transfers.get(&tid).unwrap();
        assert_eq!(info.status, "failed");
        assert!(state.file_transfers.get_file_handle(&tid).is_none());
        assert!(
            !temp_path.exists(),
            "temp file must be removed when chunk exceeds declared size"
        );
    }

    #[tokio::test]
    async fn on_download_chunk_rejects_sparse_file_seek_gap() {
        let (state, _tmp) = test_state(1024).await;
        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "usr-1".into(),
                TransferDirection::Download,
                "/tmp/sparse.bin".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();

        on_download_ready(&state, "srv-1", &tid, 1000).await;
        let payload = base64::engine::general_purpose::STANDARD.encode(b"hole");
        // Jumping ahead to offset 512 when bytes_transferred == 0 would create a sparse file.
        on_download_chunk(&state, "srv-1", &tid, 512, &payload).await;

        let info = state.file_transfers.get(&tid).unwrap();
        assert_eq!(info.status, "failed");
        assert!(state.file_transfers.get_file_handle(&tid).is_none());
        assert!(
            !temp_path.exists(),
            "temp file must be deleted on sparse seek attempt"
        );
    }

    #[tokio::test]
    async fn on_download_chunk_rejects_offset_overflow() {
        let (state, _tmp) = test_state(1024).await;
        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "usr-1".into(),
                TransferDirection::Download,
                "/tmp/overflow.bin".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();

        on_download_ready(&state, "srv-1", &tid, 16).await;
        let payload = base64::engine::general_purpose::STANDARD.encode(b"abcd");
        on_download_chunk(&state, "srv-1", &tid, u64::MAX - 2, &payload).await;

        let info = state.file_transfers.get(&tid).unwrap();
        assert_eq!(info.status, "failed");
        assert!(state.file_transfers.get_file_handle(&tid).is_none());
        assert!(!temp_path.exists());
    }

    #[tokio::test]
    async fn on_download_sequential_chunks_succeed_within_limit() {
        let (state, _tmp) = test_state(64).await;
        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "usr-1".into(),
                TransferDirection::Download,
                "/tmp/ok.bin".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();

        on_download_ready(&state, "srv-1", &tid, 10).await;
        let c1 = base64::engine::general_purpose::STANDARD.encode(b"hell");
        let c2 = base64::engine::general_purpose::STANDARD.encode(b"oworld");
        on_download_chunk(&state, "srv-1", &tid, 0, &c1).await;
        on_download_chunk(&state, "srv-1", &tid, 4, &c2).await;
        on_download_end(&state, "srv-1", &tid);

        let info = state.file_transfers.get(&tid).unwrap();
        assert_eq!(info.status, "ready");
        assert_eq!(info.bytes_transferred, 10);
        assert_eq!(tokio::fs::read(&temp_path).await.unwrap(), b"helloworld");
    }
}
