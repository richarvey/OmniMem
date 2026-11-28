//! Summaries and digest extraction against a scripted model: what comes
//! back when the model answers, refuses, fails, or replies with something
//! that isn't the JSON it was asked for.

use std::sync::Mutex;

use omnimem_core::{LanguageModel, LlmError};
use omnimem_rss::{DigestItem, extract_items, fallback_summary, is_refusal, summarise};

const MODEL: &str = "claude-haiku-5-5";
const URL: &str = "https://blog.example.org/let-chains";

/// A model that gives one reply to everything, or fails every call, and
/// keeps what it was asked.
struct Scripted {
    reply: Result<String, String>,
    asked: Mutex<Vec<(String, String, u32)>>,
}

impl Scripted {
    fn replying(reply: &str) -> Self {
        Self {
            reply: Ok(reply.to_owned()),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn failing(why: &str) -> Self {
        Self {
            reply: Err(why.to_owned()),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<(String, String, u32)> {
        self.asked.lock().unwrap().clone()
    }
}

impl LanguageModel for Scripted {
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        self.asked
            .lock()
            .unwrap()
            .push((model.to_owned(), prompt.to_owned(), max_tokens));
        self.reply.clone().map_err(LlmError::from)
    }
}

fn extracted(reply: &str) -> Option<Vec<DigestItem>> {
    extract_items(
        Some(&Scripted::replying(reply)),
        MODEL,
        "This Week in Rust",
        URL,
        "the newsletter's text",
    )
}

fn item(title: &str) -> DigestItem {
    DigestItem {
        title: title.to_owned(),
        who: "The Rust project".to_owned(),
        what: "Stabilised let chains".to_owned(),
        why: "Fewer nested ifs".to_owned(),
    }
}

const ONE_ITEM: &str = r#"{"title": "Let chains land", "who": "The Rust project", "what": "Stabilised let chains", "why": "Fewer nested ifs"}"#;

#[test]
fn a_summary_is_the_models_reply_trimmed_and_the_model_sees_only_the_start_of_a_long_article() {
    let model = Scripted::replying("  Let chains are stable in 1.96.\n");
    let long = "word ".repeat(2_000);
    let summary = summarise(Some(&model), MODEL, "Let chains", URL, &long);
    assert_eq!(summary.as_deref(), Some("Let chains are stable in 1.96."));

    let asked = model.asked();
    assert_eq!(asked.len(), 1);
    let (asked_model, prompt, max_tokens) = &asked[0];
    assert_eq!((asked_model.as_str(), *max_tokens), (MODEL, 256));
    assert!(prompt.contains("Title: Let chains\nURL: https://blog.example.org/let-chains\n\n"));
    assert!(
        prompt.ends_with(&long[..3_000]),
        "three thousand characters and no more"
    );
    assert!(!prompt.contains(&long[..3_005]));
}

#[test]
fn with_no_model_or_a_failed_call_the_summary_is_the_start_of_the_article() {
    let content = "Let chains let an if hold several patterns at once.";
    let expected = fallback_summary("Let chains", content);
    assert_eq!(expected, format!("Let chains. {content}"));
    assert_eq!(
        summarise(None, MODEL, "Let chains", URL, content),
        Some(expected.clone())
    );
    let down = Scripted::failing("the API is overloaded");
    assert_eq!(
        summarise(Some(&down), MODEL, "Let chains", URL, content),
        Some(expected)
    );
    assert_eq!(
        down.asked().len(),
        1,
        "one call: the client does the retrying"
    );
}

#[test]
fn a_model_that_declines_gives_no_summary_rather_than_its_apology() {
    for refusal in [
        "I'm unable to open that link.",
        "Sorry, I cannot browse the web.",
        "I DON'T HAVE ACCESS to external sites.",
    ] {
        assert!(is_refusal(refusal), "{refusal}");
        let model = Scripted::replying(refusal);
        assert_eq!(summarise(Some(&model), MODEL, "T", URL, "content"), None);
        assert_eq!(
            extract_items(Some(&model), MODEL, "T", URL, "content"),
            None
        );
    }
    // An article about access isn't a refusal to read it.
    assert!(!is_refusal("The post explains how to access the registry."));
}

#[test]
fn items_are_read_from_a_json_array_fenced_or_not() {
    let plain = format!("[{ONE_ITEM}]");
    assert_eq!(extracted(&plain), Some(vec![item("Let chains land")]));
    let fenced = format!("```json\n[{ONE_ITEM}]\n```");
    assert_eq!(extracted(&fenced), Some(vec![item("Let chains land")]));
    let padded = format!("\n\n  ```\n[{ONE_ITEM}]\n```  \n");
    assert_eq!(extracted(&padded), Some(vec![item("Let chains land")]));
    // A fence the model never closed still holds the array.
    let unclosed = format!("```json\n[{ONE_ITEM}]");
    assert_eq!(extracted(&unclosed), Some(vec![item("Let chains land")]));
}

#[test]
fn the_model_is_asked_once_with_the_title_the_address_and_a_capped_article() {
    let model = Scripted::replying(&format!("[{ONE_ITEM}]"));
    let long = "x".repeat(13_000);
    extract_items(
        Some(&model),
        "another-model",
        "This Week in Rust",
        URL,
        &long,
    )
    .unwrap();
    let asked = model.asked();
    assert_eq!(asked.len(), 1);
    let (asked_model, prompt, max_tokens) = &asked[0];
    assert_eq!((asked_model.as_str(), *max_tokens), ("another-model", 4096));
    assert!(prompt.contains("Return ONLY a valid JSON array of objects."));
    assert!(prompt.contains(
        "Article title: This Week in Rust\nArticle URL: https://blog.example.org/let-chains\n\n"
    ));
    assert!(prompt.ends_with(&"x".repeat(12_000)));
    assert!(!prompt.contains(&"x".repeat(12_001)));
}

#[test]
fn a_reply_that_is_not_a_list_of_items_gives_nothing() {
    // Not JSON, JSON of the wrong shape, and a fence with nothing after it.
    for reply in [
        "Here are the items you asked for:",
        "[{\"title\": \"cut off\", \"who\":",
        ONE_ITEM,
        "\"just a string\"",
        "42",
        "```json",
        "```",
        "",
    ] {
        assert_eq!(extracted(reply), None, "{reply:?}");
    }
    // A list with nothing usable in it.
    for reply in [
        "[]",
        "[1, \"two\", null, [3]]",
        r#"[{"title": "No who, what or why"}]"#,
        r#"[{"title": "t", "who": "w", "what": "x"}]"#,
    ] {
        assert_eq!(extracted(reply), None, "{reply:?}");
    }
}

#[test]
fn only_whole_items_are_kept_and_their_fields_are_text() {
    let reply = format!(
        r#"[
            {ONE_ITEM},
            {{"title": "Missing its why", "who": "w", "what": "x"}},
            "not an object",
            {{"title": "  Typed fields  ", "who": 7, "what": true, "why": null, "extra": "ignored"}}
        ]"#
    );
    let items = extracted(&reply).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], item("Let chains land"));
    assert_eq!(
        items[1],
        DigestItem {
            title: "Typed fields".to_owned(),
            who: "7".to_owned(),
            what: "True".to_owned(),
            why: "None".to_owned(),
        }
    );
}

#[test]
fn with_no_model_or_a_failed_call_there_are_no_items() {
    assert_eq!(extract_items(None, MODEL, "T", URL, "content"), None);
    let down = Scripted::failing("the API is overloaded");
    assert_eq!(extract_items(Some(&down), MODEL, "T", URL, "content"), None);
    assert_eq!(down.asked().len(), 1);
}
