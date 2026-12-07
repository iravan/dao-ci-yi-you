use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use server::auth::{test_token, Auth};
use server::routes::{router, AppState};
use server::store::{connect, LazyStore, Store};
use tower::ServiceExt;

const SECRET: &str = "test-secret";
const STEP: f64 = 0.001;
const RELEASE_SECS: u64 = 1;

async fn gate() -> tokio::sync::MutexGuard<'static, ()> {
    static GATE: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

async fn redis_store() -> Store {
    store_with(STEP, RELEASE_SECS).await
}

async fn store_with(step: f64, release_secs: u64) -> Store {
    let store = Store::new(
        connect("redis://127.0.0.1:6379/15")
            .await
            .expect("redis db 15"),
        step,
        release_secs,
    );
    let mut con = connect("redis://127.0.0.1:6379/15")
        .await
        .expect("redis db 15");
    let _: () = redis::cmd("FLUSHDB")
        .query_async(&mut con)
        .await
        .expect("flush");
    store
}

fn state(store: Store) -> AppState {
    AppState {
        store: LazyStore::from_store(store),
        auth: Auth::new(Some(SECRET.to_string()), None, vec!["google".to_string()]),
    }
}

#[tokio::test]
async fn public_reads_need_no_session_and_writes_do() {
    let _guard = gate().await;
    let app = router(state(redis_store().await));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/areas?south=0&west=0&north=1&east=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/areas/0:0/comments")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/areas/0:0/comments")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"text":"hello"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/heartbeat")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"latitude":0.0001,"longitude":0.0001}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_token_only_posts_in_its_own_area_and_is_spent() {
    let _guard = gate().await;
    let store = redis_store().await;
    store.heartbeat("ada", 0.0001, 0.0001).await.unwrap();
    let mut con = connect("redis://127.0.0.1:6379/15").await.unwrap();
    let _: () = redis::cmd("SET")
        .arg("token:ada")
        .arg("0:0")
        .arg("EX")
        .arg(45)
        .query_async(&mut con)
        .await
        .unwrap();

    let app = router(state(store));
    let token = test_token(SECRET, "google", "ada");
    let wrong = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/areas/1:1/comments")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"text":"no"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    let held: Option<String> = redis::cmd("GET")
        .arg("token:ada")
        .query_async(&mut con)
        .await
        .unwrap();
    assert_eq!(held.as_deref(), Some("0:0"));

    let posted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/areas/0:0/comments")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"text":"  hello  "}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(posted.status(), StatusCode::CREATED);
    let again = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/areas/0:0/comments")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"text":"again"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::FORBIDDEN);
    let held: Option<String> = redis::cmd("GET")
        .arg("token:ada")
        .query_async(&mut con)
        .await
        .unwrap();
    assert!(held.is_none());
}

#[tokio::test]
async fn one_comment_is_absent_from_the_map_and_an_aged_comment_is_dropped() {
    let _guard = gate().await;
    let store = redis_store().await;
    store.heartbeat("ada", 0.0001, 0.0001).await.unwrap();
    let mut con = connect("redis://127.0.0.1:6379/15").await.unwrap();
    let _: () = redis::cmd("SET")
        .arg("token:ada")
        .arg("0:0")
        .arg("EX")
        .arg(45)
        .query_async(&mut con)
        .await
        .unwrap();
    store.post("ada", "0:0", "only one").await.unwrap();
    let busy = store.busy(0.0, 0.0, 0.002, 0.002).await.unwrap();
    assert!(busy.is_empty());
    let comments = store.comments("0:0").await.unwrap();
    assert_eq!(comments.len(), 1);

    let old = r#"{"text":"gone","area":"0:0","created_at":"2000-01-01T00:00:00Z"}"#;
    let _: () = redis::pipe()
        .cmd("SET")
        .arg("comment:old")
        .arg(old)
        .arg("EX")
        .arg(86_400)
        .cmd("ZADD")
        .arg("area:0:0")
        .arg(0)
        .arg("old")
        .query_async(&mut con)
        .await
        .unwrap();
    let comments = store.comments("0:0").await.unwrap();
    assert!(comments.iter().all(|comment| comment.id != "old"));
}

#[tokio::test]
async fn heartbeat_grants_token_lazily_with_ttl_and_shares_presence() {
    let _guard = gate().await;
    let store = redis_store().await;
    let first = store.heartbeat("ada", 0.0001, 0.0001).await.unwrap();
    assert_eq!(first.area, "0:0");
    assert!(first.token.is_none());
    assert!(!first.cleared);
    assert_eq!(first.retry_after, Some(1));

    let moved = store.heartbeat("ada", 1.0001, 1.0001).await.unwrap();
    assert_eq!(moved.area, "1000:1000");
    assert!(moved.token.is_none());

    let mut con = connect("redis://127.0.0.1:6379/15").await.unwrap();
    let presence: String = redis::cmd("GET")
        .arg("presence:ada")
        .query_async(&mut con)
        .await
        .unwrap();
    assert_eq!(presence, "1000:1000");

    // Simulate cooldown elapsed.
    let _: () = redis::cmd("SET")
        .arg("wait:ada")
        .arg("1000:1000|0")
        .arg("EX")
        .arg(45)
        .query_async(&mut con)
        .await
        .unwrap();

    let app = router(state(store));
    let jwt = test_token(SECRET, "google", "ada");
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/heartbeat")
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"latitude":1.0001,"longitude":1.0001}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["area"], "1000:1000");
    assert_eq!(value["token"], "1000:1000");
    assert_eq!(value["cleared"], false);

    let ttl: i64 = redis::cmd("TTL")
        .arg("token:ada")
        .query_async(&mut con)
        .await
        .unwrap();
    assert!(ttl > 0 && ttl <= 45);
}

#[tokio::test]
async fn moving_blocks_clears_the_token() {
    let _guard = gate().await;
    let store = redis_store().await;
    store.heartbeat("ada", 0.0001, 0.0001).await.unwrap();
    let mut con = connect("redis://127.0.0.1:6379/15").await.unwrap();
    let _: () = redis::cmd("SET")
        .arg("token:ada")
        .arg("0:0")
        .arg("EX")
        .arg(45)
        .query_async(&mut con)
        .await
        .unwrap();
    let reply = store.heartbeat("ada", 1.0001, 1.0001).await.unwrap();
    assert_eq!(reply.area, "1000:1000");
    assert!(reply.cleared);
    assert!(reply.token.is_none());
    let token: Option<String> = redis::cmd("GET")
        .arg("token:ada")
        .query_async(&mut con)
        .await
        .unwrap();
    assert!(token.is_none());
}

#[tokio::test]
async fn a_disallowed_provider_cannot_post_or_heartbeat() {
    let _guard = gate().await;
    let app = router(state(redis_store().await));
    let token = test_token(SECRET, "email", "ada");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/areas/0:0/comments")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"text":"no"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/heartbeat")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"latitude":0.0001,"longitude":0.0001}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn two_live_comments_are_counted_and_a_fall_back_to_one_is_not() {
    let _guard = gate().await;
    let store = redis_store().await;
    store.heartbeat("ada", 0.0001, 0.0001).await.unwrap();
    let mut con = connect("redis://127.0.0.1:6379/15").await.unwrap();
    for text in ["one", "two"] {
        let _: () = redis::cmd("SET")
            .arg("token:ada")
            .arg("0:0")
            .arg("EX")
            .arg(45)
            .query_async(&mut con)
            .await
            .unwrap();
        store.post("ada", "0:0", text).await.unwrap();
    }
    let busy = store.busy(-0.01, -0.01, 0.01, 0.01).await.unwrap();
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0].count, 2);
    let comments = store.comments("0:0").await.unwrap();
    assert_eq!(comments.len(), 2);
    let first = comments[0].id.clone();
    let _: i32 = redis::cmd("DEL")
        .arg(format!("comment:{first}"))
        .query_async(&mut con)
        .await
        .unwrap();
    let _: i32 = redis::cmd("ZADD")
        .arg("expire")
        .arg(0)
        .arg(format!("0:0|{first}"))
        .query_async(&mut con)
        .await
        .unwrap();
    store.maybe_sweep(60).await.unwrap();
    let busy = store.busy(-0.01, -0.01, 0.01, 0.01).await.unwrap();
    assert!(busy.is_empty());
    assert_eq!(store.comments("0:0").await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_wider_step_puts_neighbours_in_one_block() {
    let _guard = gate().await;
    let wide = store_with(0.01, RELEASE_SECS).await;
    let first = wide.heartbeat("ada", 22.3194, 114.1698).await.unwrap();
    let second = wide.heartbeat("bo", 22.3151, 114.1651).await.unwrap();
    assert_eq!(first.area, "2231:11416");
    assert_eq!(first.area, second.area);

    let narrow = store_with(STEP, RELEASE_SECS).await;
    let left = narrow.heartbeat("ada", 22.3194, 114.1698).await.unwrap();
    let right = narrow.heartbeat("bo", 22.3151, 114.1651).await.unwrap();
    assert_ne!(left.area, right.area);
}

#[tokio::test]
async fn config_publishes_the_block_step_with_cache_header() {
    let _guard = gate().await;
    let app = router(state(redis_store().await));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(header::CACHE_CONTROL));
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["step"].as_f64(), Some(STEP));
}
