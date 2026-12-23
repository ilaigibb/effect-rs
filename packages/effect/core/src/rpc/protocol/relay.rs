//! Forwards one RPC client to one RPC server, message by message, without knowing their group:
//! a server `Protocol` facing the client joined to a client `Protocol` facing the server, as a
//! proxy that signs requests for its callers needs.

use std::sync::{Arc, Mutex};

use crate::socket::{CloseEvent, Frame, Socket};
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::rpc::rpc_message::{headers_from_value, headers_to_value};
use crate::rpc::rpc_serialization::DecodeError;
use crate::rpc::{Headers, RpcSerialization};

/// Relays the RPC client on `client` to the RPC server on `server` until either side closes,
/// then closes the other, so the server interrupts whatever the client left running.
///
/// `rewrite` sees each request's headers before they go on, such as to swap the caller's
/// credentials for the proxy's own. Interrupts, acks and pings pass through untouched. Each
/// side has its own serialization; over a byte stream use one that frames its messages.
pub async fn relay(
    client: Socket,
    client_serialization: RpcSerialization,
    server: Socket,
    server_serialization: RpcSerialization,
    mut rewrite: impl FnMut(&mut Headers) + Send,
) {
    let (client_reader, client_writer) = client.split();
    let (server_reader, mut server_writer) = server.split();
    let client_writer = tokio::sync::Mutex::new(client_writer);
    // One parser for the client's side: JSON-RPC answers a batch with one frame, so encoding
    // needs to know what decoding saw.
    let client_parser = Arc::new(Mutex::new(client_serialization.parser()));

    let to_server = async {
        let encoder = server_serialization.parser();
        let mut frames = client_reader.text();
        while let Some(Ok(text)) = frames.next().await {
            let decoded = client_parser.lock().unwrap().decode(&text);
            let messages = match decoded {
                Ok(messages) => messages,
                // Answer as the server would have, had the client reached it directly.
                Err(error) => {
                    let defect = json!({ "_tag": "Defect", "defect": error.defect() });
                    let frame = client_parser.lock().unwrap().encode(&defect);
                    // Held through the 1009, so no reply lands between it and the defect.
                    let mut client_writer = client_writer.lock().await;
                    if let Some(frame) = frame {
                        let _ = client_writer.write(Frame::Text(frame)).await;
                    }
                    if error == DecodeError::MaxBufferSizeExceeded {
                        let event = CloseEvent::new(1009, error.to_string());
                        let _ = client_writer.close(event).await;
                        return Some(frames);
                    }
                    continue;
                }
            };
            for mut message in messages {
                // Effect's server reads a missing `headers` as none, so `rewrite` sees it so too.
                if message.get("_tag").and_then(Value::as_str) == Some("Request")
                    && let Some(mut headers) = message
                        .get("headers")
                        .map_or_else(|| Some(Headers::default()), headers_from_value)
                {
                    rewrite(&mut headers);
                    message["headers"] = headers_to_value(&headers);
                }
                let Some(frame) = encoder.encode(&message) else {
                    continue;
                };
                if server_writer.write(Frame::Text(frame)).await.is_err() {
                    return None;
                }
            }
        }
        let _ = server_writer.close(CloseEvent::default()).await;
        None
    };

    let to_client = async {
        let mut decoder = server_serialization.parser();
        let mut frames = server_reader.text();
        while let Some(Ok(text)) = frames.next().await {
            let Ok(messages) = decoder.decode(&text) else {
                break;
            };
            for message in messages {
                let frame = client_parser.lock().unwrap().encode(&message);
                let Some(frame) = frame else { continue };
                if client_writer
                    .lock()
                    .await
                    .write(Frame::Text(frame))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        let _ = client_writer
            .lock()
            .await
            .close(CloseEvent::default())
            .await;
    };

    let too_large = tokio::select! {
        unread = to_server => unread,
        _ = to_client => None,
    };
    // Only once `to_client` is gone: its next write to the closed client would end the drain.
    if let Some(frames) = too_large {
        let _ = server_writer.close(CloseEvent::default()).await;
        frames.drain().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::rpc_serialization::MAX_BUFFER_SIZE;

    /// Effect's server reads a request without `headers` as one with none, so `rewrite` still
    /// decides what it carries.
    #[tokio::test]
    async fn a_request_without_headers_is_rewritten() {
        let (client, client_end) = tokio::io::duplex(4096);
        let (server, server_end) = tokio::io::duplex(4096);
        tokio::spawn(relay(
            Socket::from_stream(client_end),
            RpcSerialization::Ndjson,
            Socket::from_stream(server_end),
            RpcSerialization::Ndjson,
            |headers| headers.set("x-user", "relayed"),
        ));
        let (_reader, mut writer) = Socket::from_stream(client).split();
        let request = r#"{"_tag":"Request","id":"1","tag":"echo","payload":{}}"#;
        writer
            .write(Frame::Text(format!("{request}\n")))
            .await
            .unwrap();
        let (reader, _writer) = Socket::from_stream(server).split();
        let text = reader.text().next().await.unwrap().unwrap();
        let relayed: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(relayed["headers"], json!([["x-user", "relayed"]]));
    }

    /// A reset here would lose the client its 1009 while the server still has replies to send.
    #[tokio::test]
    async fn a_client_closed_for_an_oversized_frame_is_not_cut_off_by_a_reply() {
        let (client, client_end) = tokio::io::duplex(1 << 20);
        let (server, server_end) = tokio::io::duplex(4096);
        tokio::spawn(relay(
            Socket::from_stream(client_end),
            RpcSerialization::Ndjson,
            Socket::from_stream(server_end),
            RpcSerialization::Ndjson,
            |_| {},
        ));
        let (reader, mut writer) = Socket::from_stream(client).split();
        let oversized = "a".repeat(MAX_BUFFER_SIZE + 1);
        writer.write(Frame::Text(oversized)).await.unwrap();
        let replies: Vec<_> = reader.text().collect().await;
        assert_eq!(replies.len(), 1, "the defect, then the close");

        let (server_reader, mut server_writer) = Socket::from_stream(server).split();
        let reply = Frame::Text("{\"_tag\":\"Pong\"}\n".into());
        let _ = server_writer.write(reply).await;
        let _: Vec<_> = server_reader.text().collect().await;
        writer.write(Frame::Text("more".into())).await.unwrap();
    }
}
