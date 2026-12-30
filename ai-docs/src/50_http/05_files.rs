//! @title Serving files and taking uploads
//!
//! `HttpStaticServer` serves a folder and nothing outside it. `Multipart` reads a form as it
//! arrives, so an upload is never whole in memory.
use rsfx::Scope;
use rsfx::file_system as fs;
use rsfx::http::http::header::CONTENT_TYPE;
use rsfx::http::http::{HeaderValue, Method, Request, Response, StatusCode};
use rsfx::http::multipart::Part;
use rsfx::http::{
    Body, HttpClient, HttpRouter, HttpServer, HttpStaticServer, Multipart, MultipartError,
    MultipartLimits, empty_response,
};

/// Reads each part as it comes. The short way is
/// `rsfx::scoped(|scope| async move { form.persisted(&scope).await })`: it writes the files to a
/// temporary folder that goes when the scope closes. A handler needs `scoped` for that, since a
/// client that leaves ends the handler before it could close a `Scope::new()` of its own.
async fn read_upload(request: Request<Body>) -> Result<u64, MultipartError> {
    let (parts, body) = request.into_parts();
    // Only fields have a limit by default. A server that strangers reach sets the rest.
    let limits = MultipartLimits {
        max_parts: Some(20),
        max_file_size: Some(64 * 1024 * 1024),
        max_total_size: Some(256 * 1024 * 1024),
        ..MultipartLimits::default()
    };
    let mut form = Multipart::new(&parts.headers, body, limits)?;
    let mut size = 0;
    while let Some(part) = form.next_part().await? {
        match part {
            Part::Field(field) => println!("{} is {}", field.key, field.value),
            // `file.name` is whatever the client sent: never make a path of it.
            Part::File(mut file) => {
                while let Some(chunk) = file.chunk().await? {
                    size += chunk.len() as u64;
                }
            }
        }
    }
    Ok(size)
}

async fn upload(request: Request<Body>) -> Response<Body> {
    match read_upload(request).await {
        Ok(size) => Response::new(Body::full(size.to_string())),
        // 413 over a limit, 400 for a body that is not multipart.
        Err(error) => empty_response(error.status()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scope = Scope::new();
    let folder = fs::make_temp_directory_scoped(&scope, fs::TempOptions::default()).await?;
    fs::write_file_string(folder.join("index.html"), "<h1>Hello</h1>").await?;

    // Types, ETags, `304 Not Modified` and ranges come with it.
    let files = HttpStaticServer::new(&folder)?
        .prefix("/app")
        // Unknown pages get `index.html`, for an app that routes in the browser.
        .spa(true)
        .cache_control(HeaderValue::from_static("no-cache"));
    let router = HttpRouter::new().add(Method::GET, "/app/*", files)?.add(
        Method::POST,
        "/upload",
        upload,
    )?;
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", server.local_addr()?);
    tokio::spawn(server.serve(router));

    let client = HttpClient::new();
    let page = Request::get(format!("{url}/app/")).body(Body::empty())?;
    let page = client.execute(page).await?;
    assert_eq!(page.headers()[CONTENT_TYPE], "text/html; charset=utf-8");

    let form = "--b\r\nContent-Disposition: form-data; name=\"icon\"; filename=\"a.png\"\r\n\r\n\
                pixels\r\n--b--\r\n";
    let upload = Request::post(format!("{url}/upload"))
        .header(CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::full(form))?;
    let answer = client.execute(upload).await?;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.into_body().bytes().await.unwrap(), "6");
    scope.close().await;
    Ok(())
}
