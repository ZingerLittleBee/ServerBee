//! Outbound wire helper: one place that owns "agent message → JSON text
//! frame" so handlers never touch serde or the WS sink shape directly.

use std::time::Duration;

use futures_util::SinkExt;
use serverbee_common::protocol::AgentMessage;
use tokio_tungstenite::tungstenite::Message;

pub(crate) const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Serialize an agent message and send it as a WS text frame with the default
/// bounded write timeout so a stalled / half-open socket never hangs the loop.
pub(crate) async fn send_msg<S>(write: &mut S, msg: &AgentMessage) -> anyhow::Result<()>
where
    S: SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    send_msg_with_timeout(write, msg, WS_WRITE_TIMEOUT).await
}

pub(crate) async fn send_msg_with_timeout<S>(
    write: &mut S,
    msg: &AgentMessage,
    timeout: Duration,
) -> anyhow::Result<()>
where
    S: SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let json = serde_json::to_string(msg)?;
    send_frame_with_timeout(write, Message::Text(json.into()), timeout).await
}

pub(crate) async fn send_frame_with_timeout<S>(
    write: &mut S,
    frame: Message,
    timeout: Duration,
) -> anyhow::Result<()>
where
    S: SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    tokio::time::timeout(timeout, write.send(frame))
        .await
        .map_err(|_| {
            anyhow::anyhow!("WebSocket write timed out after {}ms", timeout.as_millis())
        })??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct StalledSink;

    impl futures_util::Sink<Message> for StalledSink {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn start_send(self: Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn send_msg_with_timeout_errors_on_stalled_sink() {
        let mut sink = StalledSink;
        let err = send_msg_with_timeout(&mut sink, &AgentMessage::Pong, Duration::from_millis(50))
            .await
            .expect_err("stalled sink must time out");
        assert!(
            err.to_string().contains("timed out"),
            "unexpected error: {err}"
        );
    }
}
