// Process-wide interval counters only. Do not emit keys, channels, credentials,
// request paths or backend error strings.
use axum::{extract::Request, middleware::Next, response::Response};
use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

static REQUESTS: AtomicU64 = AtomicU64::new(0);
static LATENCY_US: AtomicU64 = AtomicU64::new(0);
static UNAUTHORIZED: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static DEADLINES: AtomicU64 = AtomicU64::new(0);
pub static CONNECT_FAILED: AtomicU64 = AtomicU64::new(0);
pub static DISCARDED: AtomicU64 = AtomicU64::new(0);
pub static POOL_WAIT: AtomicU64 = AtomicU64::new(0);

pub async fn observe(request: Request, next: Next) -> Response {
    let start = Instant::now();
    let response = next.run(request).await;
    REQUESTS.fetch_add(1, Relaxed);
    LATENCY_US.fetch_add(start.elapsed().as_micros() as u64, Relaxed);
    match response.status().as_u16() {
        401 => UNAUTHORIZED.fetch_add(1, Relaxed),
        429 => BUSY.fetch_add(1, Relaxed),
        504 => DEADLINES.fetch_add(1, Relaxed),
        500..=599 => FAILED.fetch_add(1, Relaxed),
        _ => 0,
    };
    response
}

pub async fn report() {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        eprintln!(
            "{}",
            serde_json::json!({
                "event":"gateway_interval",
                "requests": REQUESTS.swap(0, Relaxed),
                "total_latency_us": LATENCY_US.swap(0, Relaxed),
                "unauthorized": UNAUTHORIZED.swap(0, Relaxed),
                "overloaded": BUSY.swap(0, Relaxed),
                "other_5xx": FAILED.swap(0, Relaxed),
                "deadlines": DEADLINES.swap(0, Relaxed),
                "connect_failures": CONNECT_FAILED.swap(0, Relaxed),
                "discarded": DISCARDED.swap(0, Relaxed),
                "pool_waits": POOL_WAIT.swap(0, Relaxed),
            })
        );
    }
}
