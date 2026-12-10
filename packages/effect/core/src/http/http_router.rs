//! Routes requests to handlers by method and path, as Effect's `HttpRouter`. Paths match as
//! [`find_my_way`](crate::http::find_my_way) matches them, and a request no route takes gets an empty
//! 404.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::{Method, Request, Response, StatusCode};

use crate::http::find_my_way::{RouteError, Router};
use crate::http::{Body, Handler, empty_response};

type BoxHandler = Arc<
    dyn Fn(Request<Body>) -> Pin<Box<dyn Future<Output = Response<Body>> + Send>> + Send + Sync,
>;

#[derive(Clone, Default)]
pub struct HttpRouter {
    router: Arc<Router<BoxHandler>>,
}

impl HttpRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a route, as `HttpRouter.add`. `path` uses Effect's syntax; see [`Router::add`].
    pub fn add(
        mut self,
        method: Method,
        path: &str,
        handler: impl Handler,
    ) -> Result<Self, RouteError> {
        let handler: BoxHandler = Arc::new(move |request| Box::pin(handler.call(request)));
        Arc::make_mut(&mut self.router).add(method, path, handler)?;
        Ok(self)
    }
}

impl Handler for HttpRouter {
    fn call(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Response<Body>> + Send + 'static {
        let target = request
            .uri()
            .path_and_query()
            .map_or("/", |target| target.as_str());
        let handler = self
            .router
            .find(request.method(), target)
            .map(|found| Arc::clone(found.value));
        async move {
            match handler {
                Some(handler) => handler(request).await,
                None => empty_response(StatusCode::NOT_FOUND),
            }
        }
    }
}
