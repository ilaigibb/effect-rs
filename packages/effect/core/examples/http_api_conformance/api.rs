//! The conformance HttpApi in Rust: the twin of `conformance/http-api/api.ts`.

use std::convert::Infallible;

use rsfx::http_api::http_api_error::{
    BadRequest, Conflict, Forbidden, NotFound, ServiceUnavailable, Unauthorized,
    UnauthorizedNoContent,
};
use rsfx::http_api::{
    Accepted, ApiKeyLocation, Binary, ByteStream, Created, Form, HttpApi, HttpApiEndpoint,
    HttpApiError, HttpApiGroup, HttpApiMiddleware, HttpApiSecurity, Json, Method, Ndjson, Payload,
    PayloadSource, Sse, Success, Text, endpoint,
};
use rsfx::http_api::{EncodedPayload, EndpointError, StatusCode};
use rsfx::schema::Schema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct User {
    #[schema(safe_int)]
    pub id: i64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema, HttpApiError)]
#[serde(tag = "_tag")]
#[http_api(status = 404)]
pub struct UserNotFound {
    #[schema(safe_int)]
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema, HttpApiError)]
#[serde(tag = "_tag")]
#[http_api(status = 409)]
pub struct EmailTaken {
    pub email: String,
}

/// No status: Effect answers it with 500.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema, HttpApiError)]
#[serde(tag = "_tag")]
pub struct NoStatusError {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema, HttpApiError)]
#[serde(tag = "_tag")]
#[http_api(status = 403)]
pub struct Blocked {
    pub by: String,
}

#[derive(Debug, HttpApiError)]
pub enum RenameError {
    NotFound(UserNotFound),
    Forbidden(Forbidden),
}

#[derive(Debug, HttpApiError)]
pub enum BuiltinError {
    BadRequest(BadRequest),
    NotFound(NotFound),
    Conflict(Conflict),
    ServiceUnavailable(ServiceUnavailable),
    Unauthorized(UnauthorizedNoContent),
}

/// The value the auth middlewares provide.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentUser(pub User);

pub struct BearerAuth;
impl HttpApiMiddleware for BearerAuth {
    type Provides = CurrentUser;
    type Error = Unauthorized;
    fn security() -> Vec<HttpApiSecurity> {
        vec![HttpApiSecurity::bearer()]
    }
}

pub struct KeyAuth;
impl HttpApiMiddleware for KeyAuth {
    type Provides = CurrentUser;
    type Error = Unauthorized;
    fn security() -> Vec<HttpApiSecurity> {
        vec![
            HttpApiSecurity::api_key(ApiKeyLocation::Header, "x-api-key"),
            HttpApiSecurity::api_key(ApiKeyLocation::Query, "api_key"),
            HttpApiSecurity::api_key(ApiKeyLocation::Cookie, "session"),
        ]
    }
}

pub struct BasicAuth;
impl HttpApiMiddleware for BasicAuth {
    type Provides = CurrentUser;
    type Error = Unauthorized;
    fn security() -> Vec<HttpApiSecurity> {
        vec![HttpApiSecurity::basic()]
    }
}

pub struct Gate;
impl HttpApiMiddleware for Gate {
    type Provides = ();
    type Error = Blocked;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct UserId {
    #[schema(safe_int)]
    pub id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schema)]
pub struct ListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub search: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    #[schema(safe_int)]
    pub limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub tag: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct CreateUser {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct RequestId {
    #[serde(rename = "x-request-id")]
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Rename {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Item {
    #[schema(safe_int)]
    pub n: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct FormData {
    pub a: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub b: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Kind {
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Search {
    pub q: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    #[schema(safe_int)]
    pub page: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Which {
    pub which: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Numbers {
    #[serde(with = "rsfx::schema::number")]
    pub a: f64,
    #[schema(safe_int)]
    pub b: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schema)]
pub struct Flag {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    pub flag: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Sum {
    #[serde(with = "rsfx::schema::number")]
    pub sum: f64,
    pub flag: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Count {
    #[schema(safe_int)]
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct Rest {
    #[serde(rename = "*")]
    pub rest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
pub struct HookId {
    pub id: String,
}

/// `payload: [Item, FormData.pipe(asFormUrlEncoded())]`: two encodings, so its own type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schema)]
#[serde(untagged)]
pub enum MultiPayload {
    Item(Item),
    Form(FormData),
}

impl Payload for MultiPayload {
    fn content_types() -> &'static [&'static str] {
        &["application/json", "application/x-www-form-urlencoded"]
    }

    fn decode(content_type: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        if content_type == "application/json" {
            Json::<Item>::decode(content_type, source).map(|Json(item)| Self::Item(item))
        } else {
            Form::<FormData>::decode(content_type, source).map(|Form(form)| Self::Form(form))
        }
    }

    fn encode(self, has_body: bool) -> Result<EncodedPayload, String> {
        match self {
            Self::Item(item) => Json(item).encode(has_body),
            Self::Form(form) => Form(form).encode(has_body),
        }
    }
}

/// `success: [Item, FormData.pipe(status(202)), Created]`.
#[derive(Debug, Clone, PartialEq)]
pub enum StatusSuccess {
    Item(Item),
    Form(FormData),
    Created,
}

impl Success for StatusSuccess {
    fn into_response(self) -> Result<rsfx::http_api::http_api_error::Response, String> {
        match self {
            Self::Item(item) => Json::<Item>(item).into_response(),
            Self::Form(form) => Json::<FormData, 202>(form).into_response(),
            Self::Created => Created::default().into_response(),
        }
    }

    fn accepts(status: StatusCode) -> bool {
        matches!(status.as_u16(), 200..=202)
    }

    async fn from_response(
        response: rsfx::http_api::http_api_error::Response,
    ) -> Result<Self, String> {
        match response.status().as_u16() {
            200 => Json::<Item>::from_response(response)
                .await
                .map(|Json(item)| Self::Item(item)),
            202 => Json::<FormData, 202>::from_response(response)
                .await
                .map(|Json(form)| Self::Form(form)),
            _ => Ok(Self::Created),
        }
    }
}

macro_rules! endpoints {
    ($(
        $name:ident = $method:ident $path:literal as $id:literal {
            $params:ty, $query:ty, $headers:ty, $payload:ty => $success:ty, $error:ty
        }
    )*) => {$(
        #[derive(Debug, Clone, Copy)]
        pub struct $name;
        impl HttpApiEndpoint for $name {
            const NAME: &'static str = $id;
            const METHOD: Method = Method::$method;
            const PATH: &'static str = $path;
            type Params = $params;
            type Query = $query;
            type Headers = $headers;
            type Payload = $payload;
            type Success = $success;
            type Error = $error;

            fn error_response(error: $error) -> rsfx::http_api::http_api_error::Response {
                EndpointError::into_response(error)
            }

            fn error_from_response(status: StatusCode, body: &[u8]) -> Option<$error> {
                EndpointError::from_response(status, body)
            }
        }
    )*};
}

endpoints! {
    GetUser = GET "/users/:id" as "get" { UserId, (), (), () => Json<User>, UserNotFound }
    ListUsers = GET "/users" as "list" { (), ListQuery, (), () => Json<Vec<User>>, Infallible }
    CreateUserEndpoint = POST "/users" as "create" { (), (), (), Json<CreateUser> => Json<User, 201>, EmailTaken }
    RenameUser = PATCH "/users/:id" as "rename" { UserId, (), RequestId, Json<Rename> => Json<User>, RenameError }
    RemoveUser = DELETE "/users/:id" as "remove" { UserId, (), (), () => (), UserNotFound }

    NoStatus = GET "/misc/no-status" as "noStatus" { (), (), (), () => (), NoStatusError }
    Defect = GET "/misc/defect" as "defect" { (), (), (), () => Json<String>, Infallible }
    Builtin = GET "/misc/builtin/:kind" as "builtin" { Kind, (), (), () => (), BuiltinError }
    EchoText = POST "/misc/text" as "text" { (), (), (), Text => Text, Infallible }
    EchoBytes = POST "/misc/bytes" as "bytes" { (), (), (), Binary => Binary, Infallible }
    EchoStream = POST "/misc/stream" as "stream" { (), (), (), ByteStream<200, 16> => ByteStream, Infallible }
    StreamSize = POST "/misc/stream/size" as "streamSize" { (), (), (), ByteStream<200, 16> => Text, Infallible }
    EchoForm = POST "/misc/form" as "form" { (), (), (), Form<FormData> => Json<FormData>, Infallible }
    Multi = POST "/misc/multi" as "multi" { (), (), (), MultiPayload => Json<MultiPayload>, Infallible }
    SearchEndpoint = GET "/misc/search" as "search" { (), (), (), Form<Search> => Json<Search>, Infallible }
    StatusEndpoint = GET "/misc/status/:which" as "status" { Which, (), (), () => StatusSuccess, Infallible }
    AcceptedEndpoint = POST "/misc/accepted" as "accepted" { (), (), (), () => Accepted, Infallible }
    NumbersEndpoint = GET "/misc/numbers/:a/:b" as "numbers" { Numbers, Flag, (), () => Json<Sum>, Infallible }
    NdjsonEndpoint = GET "/misc/ndjson" as "ndjson" { (), Count, (), () => Ndjson<Item>, Infallible }
    SseEndpoint = GET "/misc/sse" as "sse" { (), Count, (), () => Sse<Item>, Infallible }
    Gated = GET "/misc/gated" as "gated" { (), (), (), () => (), Blocked }
    Files = GET "/misc/files/*" as "files" { Rest, (), (), () => Text, Infallible }
    HookPost = POST "/misc/hook/:id" as "hookPost" { HookId, (), (), Text => Text, Infallible }
    HookGet = GET "/misc/hook/:id" as "hookGet" { HookId, (), (), () => Json<String>, Infallible }
    HookStatic = GET "/misc/hook/static" as "hookStatic" { (), (), (), () => Json<String>, Infallible }
    SseFail = GET "/misc/sse-fail" as "sseFail" { (), (), (), () => Sse<Item, Blocked>, Infallible }

    Bearer = GET "/secure/bearer" as "bearer" { (), (), (), () => Json<User>, Unauthorized }
    Key = GET "/secure/key" as "key" { (), (), (), () => Json<User>, Unauthorized }
    Basic = GET "/secure/basic" as "basic" { (), (), (), () => Json<User>, Unauthorized }
    Both = GET "/secure/both" as "both" { (), (), (), () => Json<User>, BothError }
    SecureItem = GET "/secure/item/:id" as "item" { UserId, (), (), () => Json<User>, ItemError }

    Health = GET "/health" as "health" { (), (), (), () => (), Infallible }
}

#[derive(Debug, HttpApiError)]
pub enum BothError {
    Unauthorized(Unauthorized),
    Blocked(Blocked),
}

#[derive(Debug, HttpApiError)]
pub enum ItemError {
    Unauthorized(Unauthorized),
    NotFound(UserNotFound),
}

pub fn api() -> HttpApi {
    HttpApi::new("conformance")
        .add(
            HttpApiGroup::new("users")
                .add(endpoint::<GetUser>())
                .add(endpoint::<ListUsers>())
                .add(endpoint::<CreateUserEndpoint>())
                .add(endpoint::<RenameUser>())
                .add(endpoint::<RemoveUser>()),
        )
        .add(
            HttpApiGroup::new("misc")
                .add(endpoint::<NoStatus>())
                .add(endpoint::<Defect>())
                .add(endpoint::<Builtin>())
                .add(endpoint::<EchoText>())
                .add(endpoint::<EchoBytes>())
                .add(endpoint::<EchoStream>())
                .add(endpoint::<StreamSize>())
                .add(endpoint::<EchoForm>())
                .add(endpoint::<Multi>())
                .add(endpoint::<SearchEndpoint>())
                .add(endpoint::<StatusEndpoint>())
                .add(endpoint::<AcceptedEndpoint>())
                .add(endpoint::<NumbersEndpoint>())
                .add(endpoint::<NdjsonEndpoint>())
                .add(endpoint::<SseEndpoint>())
                .add(endpoint::<Gated>().middleware::<Gate>())
                .add(endpoint::<Files>())
                .add(endpoint::<HookPost>())
                .add(endpoint::<HookGet>())
                .add(endpoint::<HookStatic>())
                .add(endpoint::<SseFail>()),
        )
        .add(
            HttpApiGroup::new("secure")
                .add(endpoint::<Bearer>().middleware::<BearerAuth>())
                .add(endpoint::<Key>().middleware::<KeyAuth>())
                .add(endpoint::<Basic>().middleware::<BasicAuth>())
                .add(
                    endpoint::<Both>()
                        .middleware::<BearerAuth>()
                        .middleware::<Gate>(),
                )
                .add(endpoint::<SecureItem>().middleware::<BearerAuth>()),
        )
        .add(
            HttpApiGroup::new("health")
                .top_level()
                .add(endpoint::<Health>()),
        )
}
