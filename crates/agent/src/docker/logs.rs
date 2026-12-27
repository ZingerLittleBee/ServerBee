use bollard::Docker;
use bollard::container::LogsOptions;
use futures_util::StreamExt;
use serverbee_common::docker_types::DockerLogEntry;
use serverbee_common::protocol::AgentMessage;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

const LOG_BATCH_SIZE: usize = 50;
const LOG_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Spawn a background task that streams container logs and sends batched entries.
pub fn spawn_log_session(
    docker: Docker,
    session_id: String,
    container_id: String,
    tail: Option<u64>,
    follow: bool,
    agent_tx: mpsc::Sender<AgentMessage>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(e) =
            run_log_stream(&docker, &session_id, &container_id, tail, follow, &agent_tx).await
        {
            tracing::warn!(
                "Log session {session_id} for container {container_id} ended with error: {e}"
            );
        }
        tracing::debug!("Log session {session_id} finished");
    })
}

async fn run_log_stream(
    docker: &Docker,
    session_id: &str,
    container_id: &str,
    tail: Option<u64>,
    follow: bool,
    agent_tx: &mpsc::Sender<AgentMessage>,
) -> anyhow::Result<()> {
    let tail_str = tail.map(|t| t.to_string()).unwrap_or_else(|| "100".into());

    let options = LogsOptions::<String> {
        follow,
        stdout: true,
        stderr: true,
        timestamps: true,
        tail: tail_str,
        ..Default::default()
    };

    let mut stream = docker.logs(container_id, Some(options));
    let mut batch: Vec<DockerLogEntry> = Vec::with_capacity(LOG_BATCH_SIZE);
    let mut batch_started = Instant::now();

    loop {
        if batch.is_empty() {
            match stream.next().await {
                Some(Ok(output)) => {
                    let (stream_name, message) = parse_log_output(&output);
                    let (timestamp, msg) = split_timestamp(&message);

                    batch.push(DockerLogEntry {
                        timestamp,
                        stream: stream_name,
                        message: msg,
                    });

                    if batch.len() >= LOG_BATCH_SIZE {
                        flush_batch(session_id, &mut batch, agent_tx).await;
                    } else {
                        batch_started = Instant::now();
                    }
                }
                Some(Err(e)) => return Err(e.into()),
                None => return Ok(()),
            }
            continue;
        }

        let remaining = LOG_FLUSH_INTERVAL.saturating_sub(batch_started.elapsed());
        let timeout = tokio::time::sleep(remaining);
        tokio::pin!(timeout);

        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Ok(output)) => {
                        let (stream_name, message) = parse_log_output(&output);
                        let (timestamp, msg) = split_timestamp(&message);

                        batch.push(DockerLogEntry {
                            timestamp,
                            stream: stream_name,
                            message: msg,
                        });

                        if batch.len() >= LOG_BATCH_SIZE {
                            flush_batch(session_id, &mut batch, agent_tx).await;
                        }
                    }
                    Some(Err(e)) => {
                        if !batch.is_empty() {
                            flush_batch(session_id, &mut batch, agent_tx).await;
                        }
                        return Err(e.into());
                    }
                    None => {
                        if !batch.is_empty() {
                            flush_batch(session_id, &mut batch, agent_tx).await;
                        }
                        return Ok(());
                    }
                }
            }
            _ = &mut timeout => {
                if !batch.is_empty() {
                    flush_batch(session_id, &mut batch, agent_tx).await;
                }
            }
        }
    }
}

async fn flush_batch(
    session_id: &str,
    batch: &mut Vec<DockerLogEntry>,
    agent_tx: &mpsc::Sender<AgentMessage>,
) {
    let entries = std::mem::take(batch);
    let msg = AgentMessage::DockerLog {
        session_id: session_id.to_string(),
        entries,
    };
    if agent_tx.send(msg).await.is_err() {
        tracing::debug!("Log session {session_id}: agent channel closed");
    }
}

fn parse_log_output(output: &bollard::container::LogOutput) -> (String, String) {
    match output {
        bollard::container::LogOutput::StdOut { message } => (
            "stdout".into(),
            String::from_utf8_lossy(message).to_string(),
        ),
        bollard::container::LogOutput::StdErr { message } => (
            "stderr".into(),
            String::from_utf8_lossy(message).to_string(),
        ),
        bollard::container::LogOutput::StdIn { message } => {
            ("stdin".into(), String::from_utf8_lossy(message).to_string())
        }
        bollard::container::LogOutput::Console { message } => (
            "console".into(),
            String::from_utf8_lossy(message).to_string(),
        ),
    }
}

/// Split a log line into (timestamp, message) if timestamps are enabled.
/// Docker log timestamps look like: "2026-03-18T10:00:00.000000000Z rest of message"
fn split_timestamp(line: &str) -> (Option<String>, String) {
    // Timestamps are typically 30+ chars like "2026-03-18T10:00:00.000000000Z "
    // The timestamp is always ASCII, so we can safely index by bytes for the checks,
    // but must use find(' ') on the full string to avoid splitting inside multi-byte chars.
    if line.len() > 31
        && line.as_bytes().get(4) == Some(&b'-')
        && line.as_bytes().get(10) == Some(&b'T')
        && let Some(space_pos) = line.find(' ')
        && space_pos <= 35
    {
        let ts = line[..space_pos].to_string();
        let msg = line[space_pos + 1..].to_string();
        return (Some(ts), msg);
    }
    (None, line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::container::LogOutput;

    #[test]
    fn test_parse_log_output_invalid_utf8_is_lossy() {
        // Invalid UTF-8 bytes must be replaced, not panic.
        let out = LogOutput::StdOut {
            message: vec![0xff, 0xfe, 0x66].into(),
        };
        let (stream, msg) = parse_log_output(&out);
        assert_eq!(stream, "stdout");
        assert!(
            msg.contains('\u{FFFD}'),
            "invalid utf8 must produce the replacement char, got {msg:?}"
        );
    }

    #[tokio::test]
    async fn test_flush_batch_sends_and_drains() {
        // flush_batch must take the batch (leaving it empty) and deliver a
        // DockerLog message carrying those entries.
        let (tx, mut rx) = mpsc::channel::<AgentMessage>(4);
        let mut batch = vec![
            DockerLogEntry {
                timestamp: Some("2026-03-18T10:00:00Z".into()),
                stream: "stdout".into(),
                message: "line1".into(),
            },
            DockerLogEntry {
                timestamp: None,
                stream: "stderr".into(),
                message: "line2".into(),
            },
        ];

        flush_batch("sess-1", &mut batch, &tx).await;

        assert!(batch.is_empty(), "batch must be drained after flush");
        let received = rx.recv().await.expect("a message must be delivered");
        match received {
            AgentMessage::DockerLog {
                session_id,
                entries,
            } => {
                assert_eq!(session_id, "sess-1", "session id must be propagated");
                assert_eq!(entries.len(), 2, "all batched entries must be sent");
                assert_eq!(entries[0].message, "line1");
                assert_eq!(entries[1].stream, "stderr");
            }
            other => panic!("expected DockerLog message, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_flush_batch_closed_channel_does_not_panic() {
        // When the receiver is dropped the send fails silently (logged only).
        let (tx, rx) = mpsc::channel::<AgentMessage>(1);
        drop(rx);
        let mut batch = vec![DockerLogEntry {
            timestamp: None,
            stream: "stdout".into(),
            message: "orphan".into(),
        }];

        // Must not panic even though the channel is closed.
        flush_batch("sess-closed", &mut batch, &tx).await;
        assert!(batch.is_empty(), "batch is still drained on send failure");
    }

    #[test]
    fn test_parse_and_split_pipeline_matches_stream_path() {
        // Mirrors the run_log_stream hot path: parse the daemon frame, then split
        // the timestamp. This covers the same composition without a live stream.
        let out = LogOutput::StdErr {
            message: b"2026-03-18T10:00:00.000000000Z boom".to_vec().into(),
        };
        let (stream_name, message) = parse_log_output(&out);
        let (timestamp, msg) = split_timestamp(&message);
        let entry = DockerLogEntry {
            timestamp,
            stream: stream_name,
            message: msg,
        };
        assert_eq!(entry.stream, "stderr", "stderr frame maps to stderr stream");
        assert_eq!(
            entry.timestamp.as_deref(),
            Some("2026-03-18T10:00:00.000000000Z"),
            "embedded timestamp is split out of the decoded frame"
        );
        assert_eq!(
            entry.message, "boom",
            "trailing payload becomes the message"
        );
    }

    #[tokio::test]
    async fn test_flush_batch_empty_batch_sends_empty_entries() {
        // Flushing an already-empty batch still emits a DockerLog with no entries.
        let (tx, mut rx) = mpsc::channel::<AgentMessage>(1);
        let mut batch: Vec<DockerLogEntry> = Vec::new();

        flush_batch("sess-empty", &mut batch, &tx).await;

        let received = rx.recv().await.expect("a message must still be delivered");
        match received {
            AgentMessage::DockerLog {
                session_id,
                entries,
            } => {
                assert_eq!(session_id, "sess-empty", "session id is still propagated");
                assert!(
                    entries.is_empty(),
                    "no entries are carried for an empty batch"
                );
            }
            other => panic!("expected DockerLog message, got {other:?}"),
        }
    }
}
