//! The panel through `Panel::handle`, the router with no sign-in in front.

use std::sync::Arc;

use axum::http::{Request, Response};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig, RememberOptions};
use omnimem_settings::Panel;
use omnimem_store::Store;

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0.0f32; VECTOR_DIM];
                v[t.len() % VECTOR_DIM] = 1.0;
                v
            })
            .collect())
    }
}

async fn get(panel: &Panel, uri: &str) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::get(format!("omnimem://localhost{uri}"))
                .body(Vec::new())
                .unwrap(),
        )
        .await
}

fn text(response: &Response<Vec<u8>>) -> String {
    String::from_utf8_lossy(response.body()).into_owned()
}

fn engine() -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    ))
}

#[tokio::test]
async fn pages_wait_for_the_engine_then_show_the_dashboard() {
    let panel = Panel::new();
    let starting = get(&panel, "/").await;
    assert_eq!(starting.status(), 200);
    assert!(text(&starting).contains("opening its store"));

    panel.set_failure("could not bind 127.0.0.1:8765".into());
    assert!(text(&get(&panel, "/").await).contains("could not bind 127.0.0.1:8765"));

    let engine = engine();
    let tags = vec!["rust".to_owned()];
    engine
        .remember(
            "The panel renders the dashboard in-process",
            &RememberOptions {
                project: Some("omnimem"),
                tags: Some(&tags),
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    engine
        .set_project_context(
            "omnimem",
            "Memory for agents",
            "rust",
            "ship 7.0",
            "porting",
            None,
            None,
        )
        .unwrap();
    // An article summary: its preview reads as a sentence, cut with an ellipsis.
    engine
        .remember(
            &format!("# Summary\nDocker Sandboxes' kits {}", "x".repeat(200)),
            &RememberOptions {
                project: Some("omnimem"),
                namespace: "knowledge",
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    panel.set_engine(engine);

    let dashboard = get(&panel, "/?refresh=1").await;
    let html = text(&dashboard);
    assert_eq!(dashboard.status(), 200, "{html}");
    assert!(html.contains("3 memories"), "{html}");
    assert!(
        html.contains("Summary: Docker Sandboxes&#39; kits x") && html.contains("x…</a>"),
        "{html}"
    );
    assert!(
        html.contains("Requires your attention") && html.contains("Nothing needs your attention"),
        "{html}"
    );
    assert!(
        html.contains("Busiest projects") && html.contains("/projects/omnimem"),
        "{html}"
    );
    assert!(html.contains("The panel renders the dashboard in-process"));
    assert!(html.contains("<title>Dashboard — OmniMem</title>"));
    assert!(
        html.contains("aria-current=\"page\"><span class=\"nav-label\">Dashboard"),
        "the sidebar marks the page"
    );
    assert!(
        html.contains("width: 100.0%"),
        "each namespace's one memory fills its state bar: {html}"
    );
}

#[tokio::test]
async fn static_files_are_embedded_and_nothing_else_is_served() {
    let panel = Panel::new();
    let css = get(&panel, "/static/style.css").await;
    assert_eq!(css.status(), 200);
    assert_eq!(css.headers()["content-type"], "text/css; charset=utf-8");
    assert!(css.body().len() > 40_000);
    assert_eq!(
        get(&panel, "/static/fonts/onest-variable-latin.woff2")
            .await
            .headers()["content-type"],
        "font/woff2"
    );
    assert_eq!(get(&panel, "/static/htmx.min.js").await.status(), 200);
    assert_eq!(get(&panel, "/static/../Cargo.toml").await.status(), 404);
}

#[tokio::test]
async fn unported_pages_say_so() {
    let panel = Panel::new();
    let pending = get(&panel, "/metrics?format=prometheus").await;
    assert_eq!(pending.status(), 200);
    assert!(text(&pending).contains("<code>/metrics</code> isn't in the panel yet"));
}

#[tokio::test]
async fn links_in_pages_point_under_the_admin_root() {
    let panel = Panel::new();
    panel.set_engine(engine());
    let html = text(&get(&panel, "/").await);
    assert!(html.contains(r#"href="/admin/memories""#), "{html}");
    // Static files carry the build's asset hash, so they can be cached.
    assert!(html.contains(r#"src="/admin/static/panel.js?v="#), "{html}");
    assert!(!html.contains(concat!("href=\"", "/memories")), "{html}");
}
