//! The HTTP server: `GET /health` (also as `/<network>/health`) and `GET /metrics`.

use {
    crate::{
        health::{Status, health},
        metrics::render,
    },
    axum::{
        Json, Router,
        extract::State,
        http::{StatusCode, header},
        response::IntoResponse,
        routing::get,
    },
    std::{
        sync::{Arc, Mutex, MutexGuard},
        time::Instant,
    },
};

/// State shared by the loop (writer) and the server (reader).
pub struct Shared {
    pub network: String,
    /// Lamports.
    pub low_balance: u64,
    pub status: Mutex<Status>,
}

impl Shared {
    /// The status. A panic while holding the lock can't leave it half
    /// written in a way that matters here, so poisoning is ignored.
    pub fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }
}

async fn health_handler(State(shared): State<Arc<Shared>>) -> impl IntoResponse {
    let h = health(&shared.status(), Instant::now(), shared.low_balance);
    (StatusCode::from_u16(h.code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(h.body))
}

async fn metrics_handler(State(shared): State<Arc<Shared>>) -> impl IntoResponse {
    let text = render(&shared.network, &shared.status(), Instant::now());
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text)
}

pub fn router(shared: Arc<Shared>) -> Router {
    // `/<network>/health` too: the public ingress shares one host across
    // networks and forwards the path unchanged.
    let by_network = format!("/{}/health", shared.network);
    Router::new()
        .route("/health", get(health_handler))
        .route(&by_network, get(health_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(shared)
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::schedule::{Observation, SLOT_DURATION},
        axum::{body::Body, http::Request},
        http_body_util::BodyExt,
        std::time::Instant,
        tower::ServiceExt,
    };

    async fn get(router: Router, path: &str) -> (u16, serde_json::Value) {
        let response = router.oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
        let code = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (code, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn health_is_503_until_a_check_then_200() {
        let shared = Arc::new(Shared { network: "devnet".into(), low_balance: 1, status: Default::default() });
        let (code, body) = get(router(shared.clone()), "/health").await;
        assert_eq!((code, body["reason"].as_str()), (503, Some("no check has completed yet")));
        shared.status.lock().unwrap().record_success(
            Observation { epoch: 3, current: Some(3), balance: 2, slot_index: 0, slots_in_epoch: 10, slot_duration: SLOT_DURATION, absolute_slot: 1 },
            Instant::now(),
        );
        let (code, body) = get(router(shared), "/health").await;
        assert_eq!((code, body["epoch"].as_u64()), (200, Some(3)));
    }

    /// The public ingress shares one host across networks and forwards
    /// `/<network>/health` unchanged (Traefik ignores nginx's rewrite-target).
    #[tokio::test]
    async fn health_also_answers_under_its_network_and_only_its_own() {
        let shared = Arc::new(Shared { network: "devnet".into(), low_balance: 1, status: Default::default() });
        let (code, body) = get(router(shared.clone()), "/devnet/health").await;
        assert_eq!((code, body["reason"].as_str()), (503, Some("no check has completed yet")));
        let (code, _) = get(router(shared), "/mainnet/health").await;
        assert_eq!(code, 404);
    }

    #[tokio::test]
    async fn metrics_is_prometheus_text() {
        let shared = Arc::new(Shared { network: "devnet".into(), low_balance: 1, status: Default::default() });
        let response = router(shared).oneshot(Request::get("/metrics").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.headers()["content-type"], "text/plain; version=0.0.4");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8(bytes.to_vec()).unwrap().contains("epoch_stakes_check_failures_consecutive{network=\"devnet\"} 0"));
    }
}
