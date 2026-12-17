//! @title Serving and calling an imported HttpApi
//!
//! `import!` of an `HttpApi` brings a struct and a module named after it. The module holds a module
//! per group: a type per endpoint, a type per part it declares (`GetPackageParams`,
//! `SearchQuery`, ...), and a `Client` with a method per endpoint. A top-level group's endpoints
//! sit in the API's module itself, as they sit at the root of Effect's client.
//!
//! `CatalogApi::api()` is what `HttpApiBuilder` serves, and `CatalogApi::client` calls it like
//! `HttpApiClient.make`. The `HttpClient` under it takes Effect's middleware: `map_request`,
//! `with_rate_limiter` and `retry_transient`.
use std::time::Duration;

use rsfx::http::http::HeaderValue;
use rsfx::http::http::header::USER_AGENT;
use rsfx::http::{HttpClient, HttpServer, RetryTransient, WithRateLimiter};
use rsfx::http_api::{
    Body, ByteStream, ClientError, HttpApiBuilder, HttpApiClient, Json, ServerRequest,
};
use rsfx::import;
use rsfx::persistence::RateLimiter;
use rsfx::schedule::Schedule;

import!({ CatalogApi, Package, PackageNotFound } from "@acme/contracts/catalog");

use catalog_api::packages::{
    DownloadArchive, DownloadArchiveParams, GetPackage, GetPackageParams, Search, SearchQuery,
};

fn packages() -> Vec<Package> {
    vec![Package {
        name: "rsfx".into(),
        downloads: 42,
    }]
}

async fn serve(server: HttpServer) -> std::io::Result<()> {
    let app = HttpApiBuilder::new(CatalogApi::api())
        // Each handler returns the endpoint's success or one of its declared errors.
        .handle(
            GetPackage,
            |request: ServerRequest<GetPackage>| async move {
                let name = request.params.name;
                let found = packages().into_iter().find(|package| package.name == name);
                found.map(Json).ok_or(PackageNotFound {})
            },
        )
        // A `StreamUint8Array` is a `Body`: a file would go out with `Body::stream`, chunk by chunk.
        .handle(DownloadArchive, |_| async move {
            Ok(ByteStream(Body::full("archive bytes")))
        })
        .handle(Search, |request: ServerRequest<Search>| async move {
            let SearchQuery { q, limit } = request.query;
            let mut found: Vec<Package> = packages()
                .into_iter()
                .filter(|package| package.name.contains(&q))
                .collect();
            found.truncate(limit.map_or(usize::MAX, |limit| limit as usize));
            Ok(Json(found))
        })
        // An endpoint without a handler fails here, not at the first request.
        .build()
        .expect("every endpoint has a handler");
    server.serve(app).await
}

/// `HttpClient.mapRequest`, `withRateLimiter` and `retryTransient`, in Effect's order: the retry
/// wraps the limiter, so each retry takes a token too.
fn http_client() -> HttpClient {
    HttpClient::new()
        .map_request(|mut request| {
            request
                .headers_mut()
                .insert(USER_AGENT, HeaderValue::from_static("acme/1.0"));
            request
        })
        .with_rate_limiter(WithRateLimiter {
            limiter: RateLimiter::memory(),
            key: "catalog".into(),
            limit: 300,
            window: Duration::from_secs(60),
            times: None,
        })
        .retry_transient(RetryTransient {
            times: Some(3),
            schedule: Schedule::exponential(Duration::from_millis(250)),
        })
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", server.local_addr()?);
    tokio::spawn(serve(server));

    let client = CatalogApi::client(HttpApiClient::with_http_client(url, http_client()));
    let found = client
        .packages
        .get_package(GetPackageParams {
            name: "rsfx".into(),
        })
        .await;
    assert_eq!(found.expect("found").downloads, 42);
    // A declared error is `ClientError::Failure`; a status the endpoint never declared, a body
    // that does not decode, or a transport error are the other variants.
    let missing = client
        .packages
        .get_package(GetPackageParams {
            name: "nope".into(),
        })
        .await;
    assert!(matches!(
        missing,
        Err(ClientError::Failure(PackageNotFound {}))
    ));
    // The client hands back the `Body` as it arrives; `chunk` reads it a piece at a time.
    let params = DownloadArchiveParams {
        name: "rsfx".into(),
    };
    let mut archive = client
        .packages
        .download_archive(params)
        .await
        .expect("found");
    let mut size = 0;
    while let Some(chunk) = archive.chunk().await {
        size += chunk.expect("read").len();
    }
    assert_eq!(size, "archive bytes".len());
    let query = SearchQuery {
        q: "rs".into(),
        limit: Some(10),
    };
    assert_eq!(
        client.packages.search(query).await.expect("searched").len(),
        1
    );
    Ok(())
}
