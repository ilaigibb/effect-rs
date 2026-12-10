//! An API declaration, mirroring `effect/http-api/HttpApi`: its groups, and which middleware
//! applies to which endpoint.

use std::any::{TypeId, type_name};

use crate::http_api::http_api_group::{EndpointDecl, HttpApiGroup};
use crate::http_api::http_api_middleware::HttpApiMiddleware;
use crate::http_api::http_api_security::HttpApiSecurity;

#[derive(Debug, Clone)]
pub struct HttpApi {
    pub name: &'static str,
    pub groups: Vec<HttpApiGroup>,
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

impl MiddlewareDecl {
    pub(crate) fn of<M: HttpApiMiddleware>() -> Self {
        Self {
            type_id: TypeId::of::<M>(),
            name: type_name::<M>(),
            security: M::security(),
        }
    }
}
