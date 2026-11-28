//! What every page's tests share: an engine over an in-memory store, a
//! scratch folder, and requests as a browser sends them.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::{Request, Response};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_settings::Panel;
use omnimem_store::Store;

pub struct Flat;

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

/// A folder of this test's own, removed when the test ends.
pub struct Scratch(pub PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn scratch(name: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "omnimem-edges-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

pub fn engine_with(config: EngineConfig) -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        config,
    ))
}

pub fn engine() -> Arc<Engine> {
    engine_with(EngineConfig::default())
}

/// A panel with an engine behind it.
pub fn panel() -> (Panel, Arc<Engine>) {
    let engine = engine();
    let panel = Panel::new();
    panel.set_engine(engine.clone());
    (panel, engine)
}

pub async fn get(panel: &Panel, uri: &str) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::get(format!("omnimem://localhost{uri}"))
                .body(Vec::new())
                .unwrap(),
        )
        .await
}

pub async fn post(panel: &Panel, uri: &str, form: &str) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::post(format!("omnimem://localhost{uri}"))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form.as_bytes().to_vec())
                .unwrap(),
        )
        .await
}

/// A multipart body sent as it is, whole or not.
pub async fn multipart(panel: &Panel, uri: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::post(format!("omnimem://localhost{uri}"))
                .header("content-type", "multipart/form-data; boundary=XBOUNDARY")
                .body(body)
                .unwrap(),
        )
        .await
}

/// A multipart form: text fields, and at most one file as `(field, filename,
/// bytes)`.
pub async fn upload(
    panel: &Panel,
    uri: &str,
    fields: &[(&str, &str)],
    file: Option<(&str, &str, &[u8])>,
) -> Response<Vec<u8>> {
    let mut body = Vec::new();
    for (name, value) in fields {
        write!(
            body,
            "--XBOUNDARY\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .unwrap();
    }
    if let Some((field, filename, data)) = file {
        write!(
            body,
            "--XBOUNDARY\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .unwrap();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--XBOUNDARY--\r\n");
    multipart(panel, uri, body).await
}

/// A form whose file part stops before its closing boundary, as a dropped
/// connection leaves one.
pub fn torn_upload() -> Vec<u8> {
    b"--XBOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cut.zip\"\r\n\r\nhalf of a fi"
        .to_vec()
}

pub fn text(response: &Response<Vec<u8>>) -> String {
    String::from_utf8_lossy(response.body()).into_owned()
}

/// Where a redirect goes, as a panel path.
pub fn landed(response: &Response<Vec<u8>>) -> String {
    assert_eq!(response.status(), 303, "{}", text(response));
    response.headers()["x-omnimem-redirect"]
        .to_str()
        .unwrap()
        .to_owned()
}

/// A redirect's message or error, decoded as the page will show it.
pub fn said(response: &Response<Vec<u8>>) -> String {
    let location = landed(response);
    let encoded = location
        .split_once("message=")
        .or_else(|| location.split_once("error="))
        .map_or("", |(_, m)| m.split('#').next().unwrap_or(""));
    let bytes = encoded.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            out.push(u8::from_str_radix(&encoded[i + 1..i + 3], 16).unwrap_or(b'?'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// True for the page shown in place of one that needs the engine.
pub fn is_starting(response: &Response<Vec<u8>>) -> bool {
    response.status() == 200 && text(response).contains("opening its store")
}

/// Store an active memory with fields of the test's choosing.
pub fn store_memory(engine: &Engine, key: &str, fields: &[(&str, &str)]) {
    let now = format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    let mut row = omnimem_store::Fields::from([
        ("state".to_owned(), "active".to_owned()),
        ("created_at".to_owned(), now.clone()),
        ("updated_at".to_owned(), now),
    ]);
    for (name, value) in fields {
        row.insert((*name).to_owned(), (*value).to_owned());
    }
    let embedded = row.get("content").cloned().unwrap_or_default();
    let vector = engine.embed_texts(&[embedded.as_str()]).unwrap().remove(0);
    engine.store().upsert(key, &row, Some(&vector)).unwrap();
}
