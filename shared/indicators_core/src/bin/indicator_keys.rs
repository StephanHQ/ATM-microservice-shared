// shared/indicators_core/src/bin/indicator_keys.rs
use axum::{routing::post, Json, Router};
use indicators_core::key_format::{build_key, parse_key, IndicatorKeyParts, FORMAT_VERSION};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use tokio::net::TcpListener;

#[derive(Deserialize)]
struct BuildReq(indicators_core::key_format::IndicatorKeyParts);

#[derive(Serialize)]
struct BuildResp {
    key: String,
    format_version: u32,
}

#[derive(Deserialize)]
struct ParseReq {
    key: String,
}

#[derive(Serialize)]
struct ParseOk {
    parts: IndicatorKeyParts,
    format_version: u32,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let addr: SocketAddr = std::env::var("INDICATOR_KEYS_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8081".to_string())
        .parse()?;

    let app = Router::new()
        .route("/api/v1/key/build", post(build_handler))
        .route("/api/v1/key/parse", post(parse_handler));

    let listener = TcpListener::bind(addr).await?;
    println!("indicator-keys server listening on http://{}", addr);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn build_handler(Json(req): Json<BuildReq>) -> Json<BuildResp> {
    let key = build_key(&req.0);
    Json(BuildResp { key, format_version: FORMAT_VERSION })
}

async fn parse_handler(
    Json(req): Json<ParseReq>,
) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    match parse_key(&req.key) {
        Ok(parts) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!(ParseOk { parts, format_version: FORMAT_VERSION })),
        ),
        Err(e) => (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}