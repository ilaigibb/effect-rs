//! Serves and calls the TypeScript `ShopApi`, imported with `import!`. Its Effect twin is
//! conformance/import/http/server.ts.
//!
//!   shop serve        prints `{"port":N}`
//!   shop call <url>   makes http/calls.ts's calls, printing one outcome per line

#[macro_use]
extern crate rsfx;

use std::fmt::Debug;

use rsfx::http::HttpClient;
use rsfx::http_api::{
    Binary, Body, ByteStream, ClientError, Empty, Form, HttpApiBuilder, HttpApiClient, HttpServer,
    Json, ServerRequest, Text, WithHeaders,
};
use rsfx::schema::codec::serde::Serialize;
use rsfx::schema::{JsonString, Schema};
use serde_json::{Value, json};

import!({ ShopApi, DIGITS, Item, ItemNotFound, OutOfStock } from "@acme/contracts/shop");

use shop_api::items::*;

fn items() -> Vec<Item> {
    vec![
        Item {
            id: 1,
            name: "Lamp".into(),
            tags: vec!["home".into()],
        },
        Item {
            id: 2,
            name: "Rope".into(),
            tags: vec![],
        },
    ]
}

async fn serve() -> std::io::Result<()> {
    let app = HttpApiBuilder::new(ShopApi::api())
        .handle(GetItem, |request: ServerRequest<GetItem>| async move {
            let id = request.params.id;
            let item = items().into_iter().find(|item| item.id == id);
            item.map(Json).ok_or(ItemNotFound {})
        })
        .handle(ListItems, |request: ServerRequest<ListItems>| async move {
            let ListItemsQuery {
                limit,
                in_stock,
                tags,
                ids,
            } = request.query;
            let mut found: Vec<Item> = items()
                .into_iter()
                .filter(|item| {
                    ids.as_ref()
                        .is_none_or(|ids| ids.contains(&item.id.to_string()))
                })
                .filter(|item| {
                    tags.as_ref()
                        .is_none_or(|tags| item.tags.iter().any(|tag| tags.contains(tag)))
                })
                .filter(|_| in_stock != Some(false))
                .collect();
            if let Some(limit) = limit {
                found.truncate(limit as usize);
            }
            if let Some(shop) = request.headers.x_shop {
                found.push(Item {
                    id: 0,
                    name: format!("shop:{shop}"),
                    tags: vec![],
                });
            }
            Ok(Json(found))
        })
        .handle(
            CreateItem,
            |request: ServerRequest<CreateItem>| async move {
                let Json(CreateItemPayload { name, tags }) = request.payload;
                match name.as_str() {
                    "Lamp" => Err(CreateItemError {}),
                    _ => Ok(Json(Item { id: 3, name, tags })),
                }
            },
        )
        .handle(Buy, |request: ServerRequest<Buy>| async move {
            let Form(BuyPayload { quantity }) = request.payload;
            match request.params.id.as_str() {
                "1" | "2" if quantity > 5 => Err(BuyError::from(OutOfStock {
                    id: request.params.id.parse().expect("an id"),
                    restock: Some("soon".into()),
                })),
                "1" | "2" => Ok(Empty),
                _ => Err(ItemNotFound {}.into()),
            }
        })
        .handle(
            RemoveItem,
            |request: ServerRequest<RemoveItem>| async move {
                match request.params.id.as_str() {
                    "1" => Ok(()),
                    _ => Err(RemoveItemError {}),
                }
            },
        )
        .handle(Receipt, |request: ServerRequest<Receipt>| async move {
            Ok(ByteStream(request.payload.0))
        })
        .handle(Search, |request: ServerRequest<Search>| async move {
            let Form(SearchPayload { q, page }) = request.payload;
            Ok(Json(SearchSuccess([(q, page.unwrap_or(1))].into())))
        })
        .handle(Echo, |request: ServerRequest<Echo>| async move {
            Ok(Binary(request.payload.0))
        })
        .handle(Shout, |request: ServerRequest<Shout>| async move {
            Ok(Text(request.payload.0.to_uppercase()))
        })
        .handle(Page, |_: ServerRequest<Page>| async move {
            Ok(Text("<p>shop</p>".into()))
        })
        .handle(Latin, |_: ServerRequest<Latin>| async move {
            Ok(Text("shop".into()))
        })
        .handle(Labeled, |_: ServerRequest<Labeled>| async move {
            Ok(WithHeaders {
                body: Text("<p>shop</p>".into()),
                headers: LabeledSuccessHeaders {
                    content_type: "text/html; charset=utf-8".into(),
                },
            })
        })
        .handle(Part, |request: ServerRequest<Part>| async move {
            let range = request.headers.range.trim_start_matches("bytes=");
            let (first, last) = range.split_once('-').expect("a range");
            let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
            Ok(WithHeaders {
                body: ByteStream(Body::full(&DIGITS[first..=last])),
                headers: PartSuccessHeaders {
                    content_range: format!("bytes {first}-{last}/{}", DIGITS.len()),
                },
            })
        })
        .handle(shop_api::Health, |_| async {
            Ok(Json(shop_api::HealthSuccess::Ok))
        })
        .build()
        .expect("every endpoint has a handler");
    let server = HttpServer::bind("127.0.0.1:0").await?;
    println!("{{\"port\":{}}}", server.local_addr()?.port());
    server.serve(app).await
}

/// What a caller sees, as http/calls.ts writes it: the value or the typed error, as JSON.
fn outcome<T: Schema + Serialize + 'static, E: Schema + Serialize + Debug + 'static>(
    result: Result<T, ClientError<E>>,
) -> Value {
    match result {
        Ok(value) => json!({ "ok": rsfx::schema::encode(&value).expect("encodes") }),
        Err(ClientError::Failure(error)) => {
            json!({ "error": rsfx::schema::encode(&error).expect("encodes") })
        }
        Err(other) => json!({ "defect": other.to_string() }),
    }
}

async fn call(url: &str) {
    let client = ShopApi::client(HttpApiClient::with_http_client(url, HttpClient::new()));
    let items = &client.items;
    let get = |id| GetItemParams { id };
    let outcomes = [
        outcome(items.get_item(get(1)).await),
        outcome(items.get_item(get(9)).await),
        outcome(
            items
                .list_items(
                    ListItemsQuery {
                        limit: Some(1),
                        in_stock: Some(true),
                        tags: Some(JsonString(vec!["home".into()])),
                        ids: Some(vec!["1".into(), "2".into()]),
                    },
                    ListItemsHeaders {
                        x_shop: Some("main".into()),
                    },
                )
                .await,
        ),
        outcome(
            items
                .list_items(
                    ListItemsQuery {
                        limit: None,
                        in_stock: Some(false),
                        tags: None,
                        ids: None,
                    },
                    ListItemsHeaders { x_shop: None },
                )
                .await,
        ),
        outcome(
            items
                .create_item(CreateItemPayload {
                    name: "Kite".into(),
                    tags: vec!["toy".into()],
                })
                .await,
        ),
        outcome(
            items
                .create_item(CreateItemPayload {
                    name: "Lamp".into(),
                    tags: vec![],
                })
                .await,
        ),
        outcome(
            items
                .buy(BuyParams { id: "1".into() }, BuyPayload { quantity: 2 })
                .await,
        ),
        outcome(
            items
                .buy(BuyParams { id: "2".into() }, BuyPayload { quantity: 9 })
                .await,
        ),
        outcome(
            items
                .buy(BuyParams { id: "7".into() }, BuyPayload { quantity: 1 })
                .await,
        ),
        outcome(items.remove_item(RemoveItemParams { id: "1".into() }).await),
        outcome(items.remove_item(RemoveItemParams { id: "5".into() }).await),
        outcome(
            match items
                .receipt(ReceiptParams { id: 1 }, Body::full("paid"))
                .await
            {
                Ok(body) => {
                    Ok(String::from_utf8_lossy(&body.bytes().await.expect("reads")).into_owned())
                }
                Err(error) => Err(error),
            },
        ),
        outcome(
            items
                .search(SearchPayload {
                    q: "a b&c".into(),
                    page: Some(2),
                })
                .await,
        ),
        outcome(
            items
                .echo(rsfx::http_api::Bytes::from_static(b"abc"))
                .await
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        ),
        outcome(items.shout("hey".into()).await),
        outcome(
            match items
                .part(PartHeaders {
                    range: "bytes=4-7".into(),
                })
                .await
            {
                Ok(WithHeaders { body, headers }) => {
                    let digits = body.bytes().await.expect("reads");
                    Ok(format!(
                        "{} {}",
                        String::from_utf8_lossy(&digits),
                        headers.content_range
                    ))
                }
                Err(error) => Err(error),
            },
        ),
        outcome(client.health().await),
    ];
    for outcome in outcomes {
        println!("{outcome}");
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("serve") => serve().await,
        Some("call") => {
            call(args.get(2).expect("a base URL")).await;
            Ok(())
        }
        _ => panic!("usage: shop serve | shop call <url>"),
    }
}
