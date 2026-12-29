//! @title Calling an API that has no contract
//!
//! `HttpClientRequest` builds a request, `HttpClient` sends it, and `http_client_response` reads
//! what comes back. Each fails with an `HttpClientError`, whose `reason` is Effect's: `Transport`,
//! `Encode`, `InvalidUrl`, `StatusCode`, `Decode` or `EmptyBody`.
use std::time::Duration;

use rsfx::http::http::{Method, Request, Response, StatusCode};
use rsfx::http::{
    Body, HttpClient, HttpClientError, HttpClientErrorReason, HttpClientRequest, HttpRouter,
    HttpServer, RetryTransient, UrlParams, http_client_response,
};
use rsfx::schedule::Schedule;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct Project {
    id: String,
    downloads: u64,
}

struct Projects {
    client: HttpClient,
    url: String,
}

impl Projects {
    fn new(url: String) -> Self {
        let client = HttpClient::new()
            // A redirect is a response like any other until you ask to follow it. A token or a
            // cookie does not follow one to another origin.
            .follow_redirects(10)
            // Any status but a 2xx is an error from here on.
            .filter_status_ok()
            .timeout(Duration::from_secs(10))
            // Outermost, so it sees those errors and retries the ones that may pass, such as a 503.
            .retry_transient(RetryTransient {
                times: Some(3),
                schedule: Schedule::exponential(Duration::from_millis(250)),
            });
        Self { client, url }
    }

    /// `None` when there is no such project.
    async fn find(&self, id: &str) -> Result<Option<Project>, HttpClientError> {
        let request = HttpClientRequest::get(&self.url)
            .append_url("/project")
            // Encoded for you, so an id cannot add a parameter of its own.
            .set_url_param("id", id)
            .accept_json()
            .build()?;
        match self.client.execute(request).await {
            Ok(response) => http_client_response::json(response).await.map(Some),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn add(&self, project: &Project) -> Result<(), HttpClientError> {
        let request = HttpClientRequest::post(format!("{}/project", self.url))
            .bearer_token("secret")
            .body_json(project)
            .build()?;
        self.client.execute(request).await?;
        Ok(())
    }
}

async fn get_project(request: Request<Body>) -> Response<Body> {
    let query = UrlParams::parse(request.uri().query().unwrap_or_default());
    match query.get_first("id") {
        Some("sodium & friends") => {
            let project = r#"{"id":"sodium & friends","downloads":42}"#;
            Response::new(Body::full(project))
        }
        _ => {
            let mut missing = Response::new(Body::empty());
            *missing.status_mut() = StatusCode::NOT_FOUND;
            missing
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let router = HttpRouter::new().add(Method::GET, "/project", get_project)?;
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let projects = Projects::new(format!("http://{}", server.local_addr()?));
    tokio::spawn(server.serve(router));

    let found = projects.find("sodium & friends").await?.expect("found");
    assert_eq!(found.downloads, 42);
    assert!(projects.find("nope").await?.is_none());

    // The server has no route to add one.
    let error = projects.add(&found).await.expect_err("refused");
    match &error.reason {
        // The response is still there, to read what the server says is wrong.
        HttpClientErrorReason::StatusCode(response) => assert_eq!(response.status(), 404),
        // `Display` leaves the signatures of signed URLs out, so an error is safe to log.
        _ => println!("{error}"),
    }
    Ok(())
}
