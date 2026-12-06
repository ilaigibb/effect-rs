//! An API declaration, mirroring `effect/http-api/HttpApi` and `HttpApiGroup`: groups of
//! endpoints, and which middleware applies to which endpoint.

use std::any::{TypeId, type_name};

use http::Method;

use crate::http_api_endpoint::HttpApiEndpoint;
use crate::http_api_middleware::HttpApiMiddleware;
use crate::http_api_security::HttpApiSecurity;

#[derive(Debug, Clone)]
pub struct HttpApi {
    pub name: &'static str,
    pub groups: Vec<HttpApiGroup>,
}

#[derive(Debug, Clone)]
pub struct HttpApiGroup {
    pub name: &'static str,
    /// Whether a generated client puts this group's endpoints at the top level.
    pub top_level: bool,
    pub endpoints: Vec<EndpointDecl>,
}

/// One endpoint of a group, with the middleware that applies to it.
#[derive(Debug, Clone)]
pub struct EndpointDecl {
    pub(crate) type_id: TypeId,
    pub name: &'static str,
    pub method: Method,
    pub path: &'static str,
    /// In the order added. The last one runs first.
    pub middleware: Vec<MiddlewareDecl>,
}

#[derive(Debug, Clone)]
pub struct MiddlewareDecl {
    pub(crate) type_id: TypeId,
    pub name: &'static str,
    pub security: Vec<HttpApiSecurity>,
}

impl HttpApi {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            groups: Vec::new(),
        }
    }

    #[allow(clippy::should_implement_trait, reason = "Effect's name")]
    pub fn add(mut self, group: HttpApiGroup) -> Self {
        self.groups.push(group);
        self
    }

    /// Applies `M` to every endpoint added so far.
    pub fn middleware<M: HttpApiMiddleware>(mut self) -> Self {
        for group in &mut self.groups {
            for endpoint in &mut group.endpoints {
                endpoint.middleware.push(MiddlewareDecl::of::<M>());
            }
        }
        self
    }

    pub fn endpoints(&self) -> impl Iterator<Item = (&HttpApiGroup, &EndpointDecl)> {
        self.groups.iter().flat_map(|group| {
            group
                .endpoints
                .iter()
                .map(move |endpoint| (group, endpoint))
        })
    }
}

impl HttpApiGroup {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            top_level: false,
            endpoints: Vec::new(),
        }
    }

    pub fn top_level(mut self) -> Self {
        self.top_level = true;
        self
    }

    #[allow(clippy::should_implement_trait, reason = "Effect's name")]
    pub fn add(mut self, endpoint: EndpointDecl) -> Self {
        self.endpoints.push(endpoint);
        self
    }

    /// Applies `M` to every endpoint added so far, as `HttpApiGroup.middleware` does.
    pub fn middleware<M: HttpApiMiddleware>(mut self) -> Self {
        for endpoint in &mut self.endpoints {
            endpoint.middleware.push(MiddlewareDecl::of::<M>());
        }
        self
    }
}

/// Declares `E` for a group.
pub fn endpoint<E: HttpApiEndpoint>() -> EndpointDecl {
    EndpointDecl {
        type_id: TypeId::of::<E>(),
        name: E::NAME,
        method: E::METHOD,
        path: E::PATH,
        middleware: Vec::new(),
    }
}

impl EndpointDecl {
    pub fn middleware<M: HttpApiMiddleware>(mut self) -> Self {
        self.middleware.push(MiddlewareDecl::of::<M>());
        self
    }
}

impl MiddlewareDecl {
    fn of<M: HttpApiMiddleware>() -> Self {
        Self {
            type_id: TypeId::of::<M>(),
            name: type_name::<M>(),
            security: M::security(),
        }
    }
}
