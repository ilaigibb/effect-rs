//! `HttpClient` on reqwest: a request from the window, sent from Rust, so CORS never applies.
//! Redirects and decompression follow `fetch`, which the TypeScript side wraps.

use futures_util::{Stream, StreamExt, stream};
use rsfx::schema::Uint8Array;

use crate::tauri_rpcs::{HttpExecute, HttpFailure, HttpFailureReason, HttpResponsePart};

fn failure(reason: HttpFailureReason, error: impl std::fmt::Display) -> HttpFailure {
    HttpFailure {
        reason,
        description: error.to_string(),
    }
}

/// The response's head, then its body chunk by chunk. Dropping the stream cancels the request.
pub fn execute(
    client: reqwest::Client,
    payload: HttpExecute,
) -> impl Stream<Item = Result<HttpResponsePart, HttpFailure>> + Send + 'static {
    let response = async move {
        let method = reqwest::Method::from_bytes(payload.method.as_bytes())
            .map_err(|error| failure(HttpFailureReason::Transport, error))?;
        let url = reqwest::Url::parse(&payload.url)
            .map_err(|error| failure(HttpFailureReason::InvalidUrl, error))?;
        let mut request = client.request(method, url);
        for (name, value) in payload.headers {
            request = request.header(name, value);
        }
        if let Some(body) = payload.body {
            request = request.body(body.0);
        }
        request
            .send()
            .await
            .map_err(|error| failure(HttpFailureReason::Transport, error))
    };
    stream::once(response).flat_map(|response| match response {
        Err(error) => stream::iter([Err(error)]).boxed(),
        Ok(response) => {
            let head = HttpResponsePart::Head {
                status: response.status().as_u16(),
                headers: response
                    .headers()
                    .iter()
                    .map(|(name, value)| {
                        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                        (name.as_str().to_owned(), value)
                    })
                    .collect(),
            };
            let body = response.bytes_stream().map(|chunk| match chunk {
                Ok(chunk) => Ok(HttpResponsePart::Body {
                    chunk: Uint8Array(chunk.to_vec()),
                }),
                Err(error) => Err(failure(HttpFailureReason::Transport, error)),
            });
            stream::iter([Ok(head)]).chain(body).boxed()
        }
    })
}
