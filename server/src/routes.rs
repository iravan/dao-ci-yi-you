use crate::area::{self, MAX_TEXT_CHARS};
use crate::auth::Auth;
use crate::store::{LazyStore, PostError};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

const SWEEP_INTERVAL_SECS: u64 = 60;

#[derive(Clone)]
pub struct AppState {
    pub store: LazyStore,
    pub auth: Auth,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .nest(
            "/api",
            Router::new()
                .route("/config", get(config))
                .route("/areas", get(list_areas))
                .route(
                    "/areas/{area}/comments",
                    get(list_comments).post(post_comment),
                )
                .route("/heartbeat", post(heartbeat)),
        )
        .with_state(Arc::new(state))
}

#[derive(Deserialize)]
struct Bounds {
    south: f64,
    west: f64,
    north: f64,
    east: f64,
}

#[derive(Deserialize)]
struct PostBody {
    text: String,
}

#[derive(Deserialize)]
struct HeartbeatBody {
    latitude: f64,
    longitude: f64,
}

async fn config(State(state): State<Arc<AppState>>) -> Response {
    (
        [(
            header::CACHE_CONTROL,
            "public, max-age=60, s-maxage=300, stale-while-revalidate=600",
        )],
        Json(json!({ "step": state.store.step() })),
    )
        .into_response()
}

async fn list_areas(State(state): State<Arc<AppState>>, Query(bounds): Query<Bounds>) -> Response {
    if !bounds.south.is_finite()
        || !bounds.west.is_finite()
        || !bounds.north.is_finite()
        || !bounds.east.is_finite()
        || bounds.south >= bounds.north
    {
        return error(StatusCode::BAD_REQUEST, "bounds are invalid");
    }
    let Ok(store) = state.store.get().await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed");
    };
    let _ = store.maybe_sweep(SWEEP_INTERVAL_SECS).await;
    match store
        .busy(bounds.south, bounds.west, bounds.north, bounds.east)
        .await
    {
        Ok(areas) => Json(json!({ "areas": areas })).into_response(),
        Err(()) => error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed"),
    }
}

async fn list_comments(State(state): State<Arc<AppState>>, Path(area): Path<String>) -> Response {
    if area::parse_area(&area).is_none() {
        return error(StatusCode::BAD_REQUEST, "area is invalid");
    }
    let Ok(store) = state.store.get().await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed");
    };
    match store.comments(&area).await {
        Ok(comments) => Json(json!({ "comments": comments })).into_response(),
        Err(()) => error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed"),
    }
}

async fn post_comment(
    State(state): State<Arc<AppState>>,
    Path(area): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PostBody>,
) -> Response {
    if area::parse_area(&area).is_none() {
        return error(StatusCode::BAD_REQUEST, "area is invalid");
    }
    let text = body.text.trim();
    if text.is_empty() {
        return error(StatusCode::BAD_REQUEST, "text is empty");
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return error(StatusCode::BAD_REQUEST, "text is too long");
    }
    let Some(token) = bearer(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "sign in is required");
    };
    let user = match state.auth.verify(token).await {
        Ok(user) => user,
        Err(err) => {
            let status = if err.0 == "provider is not allowed" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::UNAUTHORIZED
            };
            return error(status, err.0);
        }
    };
    let Ok(store) = state.store.get().await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed");
    };
    match store.post(&user.id, &area, text).await {
        Ok((comment, _count)) => (StatusCode::CREATED, Json(comment)).into_response(),
        Err(PostError::NoToken) => error(StatusCode::FORBIDDEN, "a token is required"),
        Err(PostError::WrongArea) => error(StatusCode::FORBIDDEN, "that is not your block"),
        Err(PostError::Redis) => error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed"),
    }
}

async fn heartbeat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<HeartbeatBody>,
) -> Response {
    if !body.latitude.is_finite()
        || !body.longitude.is_finite()
        || !(-90.0..=90.0).contains(&body.latitude)
        || !(-180.0..=180.0).contains(&body.longitude)
    {
        return error(StatusCode::BAD_REQUEST, "coordinates are invalid");
    }
    let Some(token) = bearer(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "sign in is required");
    };
    let user = match state.auth.verify(token).await {
        Ok(user) => user,
        Err(err) => {
            let status = if err.0 == "provider is not allowed" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::UNAUTHORIZED
            };
            return error(status, err.0);
        }
    };
    let Ok(store) = state.store.get().await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed");
    };
    match store
        .heartbeat(&user.id, body.latitude, body.longitude)
        .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(()) => error(StatusCode::INTERNAL_SERVER_ERROR, "the store failed"),
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
