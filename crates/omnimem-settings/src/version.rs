//! `/version-check`: a marker in the sidebar when a newer stable release is
//! out (`web_ui/routes/version_check.py`). The services' background check
//! files the latest stable release in the store (`omnimem_app::run_update_checks`),
//! so this only reads it back: the panel itself never goes to the network. A
//! development build, whose version isn't plain numbers, never shows the
//! marker, and `UPDATE_CHECK=false` turns it off.

use axum::extract::State;
use axum::response::{Html, IntoResponse, Response};
use omnimem_engine::release::newer_release;

use crate::PanelState;
use crate::render::page;

pub(crate) async fn check(State(state): State<PanelState>) -> Response {
    marker(&state, env!("CARGO_PKG_VERSION")).await
}

/// The marker as a build of version `running` shows it.
async fn marker(state: &PanelState, running: &'static str) -> Response {
    let Some(engine) = state.engine() else {
        return Html("").into_response();
    };
    let store = engine.store().clone();
    // A kv read, but SQLite all the same, so off the async workers.
    let latest = tokio::task::spawn_blocking(move || newer_release(&store, running))
        .await
        .ok()
        .flatten();
    match latest {
        Some(latest) => page(
            state.templates(),
            "partials/version_update.html",
            context! {
                release_url => omnimem_engine::release::release_url(&latest),
                latest_version => latest,
            },
        ),
        None => Html("").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
    use omnimem_engine::release::record_latest_release;
    use omnimem_engine::{Engine, EngineConfig};
    use omnimem_store::Store;

    use super::*;

    struct Flat;

    impl TextEmbedder for Flat {
        fn dimension(&self) -> usize {
            VECTOR_DIM
        }
        fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
            Ok(texts.iter().map(|_| vec![0.0f32; VECTOR_DIM]).collect())
        }
    }

    async fn shown(state: &PanelState, running: &'static str) -> String {
        let response = marker(state, running).await;
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        String::from_utf8_lossy(&body).into_owned()
    }

    // The route answers for this build, which between releases is a
    // development one and never shows the marker: a release build's answer
    // is checked here, against versions of the test's choosing.
    #[tokio::test]
    async fn a_release_build_links_to_the_newer_release_and_a_development_build_never_does() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let panel = crate::Panel::new();
        assert_eq!(shown(&panel.state, "7.0.0").await, "", "no engine yet");
        panel.set_engine(Arc::new(Engine::new(
            store.clone(),
            Arc::new(Flat),
            EngineConfig::default(),
        )));
        assert_eq!(shown(&panel.state, "7.0.0").await, "", "nothing recorded");

        record_latest_release(&store, "7.1.2").unwrap();
        let html = shown(&panel.state, "7.0.0").await;
        assert!(html.contains(r#"class="version-update""#), "{html}");
        assert!(html.contains("v7.1.2 available"), "{html}");
        assert!(
            html.contains(&format!(
                r#"href="{}""#,
                omnimem_engine::release::release_url("7.1.2")
            )),
            "{html}"
        );
        assert!(html.contains("/releases/tag/v7.1.2"), "{html}");

        assert_eq!(shown(&panel.state, "7.1.2").await.trim(), "", "up to date");
        assert_eq!(shown(&panel.state, "7.2.0").await.trim(), "", "ahead of it");
        assert_eq!(
            shown(&panel.state, "7.0.0-dev").await.trim(),
            "",
            "a development build is never told"
        );
    }
}
