// shared/indicators_core/src/bin/catalog_server.rs
// Minimal HTTP server exposing the live indicator catalog.
// Build/run with --features server
use axum::{routing::get, Router, response::IntoResponse};
use axum::http::{HeaderMap, HeaderValue};
use indicators_core::descriptors;
use std::{net::SocketAddr, time::{SystemTime, UNIX_EPOCH}};

#[tokio::main]
async fn main() {
    // Bind address; override with CATALOG_ADDR (e.g., "0.0.0.0:8080")
    let addr: SocketAddr = std::env::var("CATALOG_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".to_string())
        .parse()
        .expect("parse CATALOG_ADDR");

    let app = Router::new()
        .route("/catalog", get(get_catalog))
        .route("/version", get(get_version));

    println!("catalog_server listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn get_catalog() -> impl IntoResponse {
    let data = descriptors();                           // Vec<IndicatorDescriptor>
    let body = serde_json::to_vec(&data).expect("json");
    let etag = etag_for(&body);

    let mut headers = HeaderMap::new();
    headers.insert("Content-Type", HeaderValue::from_static("application/json"));
    headers.insert("ETag", HeaderValue::from_str(&etag).unwrap());
    headers.insert("Cache-Control", HeaderValue::from_static("no-store"));
    // permissive CORS in case you ever hit this from a browser app
    headers.insert("Access-Control-Allow-Origin", HeaderValue::from_static("*"));

    (headers, body)
}

async fn get_version() -> impl IntoResponse {
    // Simple monotonic-ish version (unix time) plus count of descriptors
    let data = descriptors();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let version = format!("{}-{}", now, data.len());
    version
}

fn etag_for(bytes: &[u8]) -> String {
    let hash = blake3::hash(bytes);
    format!("W/\"{}\"", hash.to_hex()) // weak ETag is fine
}