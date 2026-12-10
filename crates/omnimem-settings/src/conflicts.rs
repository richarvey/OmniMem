//! Telepathy's conflicts in the panel: what two of a person's machines
//! changed without seeing each other (a memory's trust, an accepted skill,
//! a contradiction's resolution). They are listed where the pending skills
//! and contradictions are, each side labelled with the machine that said
//! it, and nothing is chosen until a person picks a side here.
//!
//! The pick is a person's act: the click is audited, and what it writes
//! travels to the other machines as an ordinary later change, which
//! settles the conflict there too.

use std::collections::HashMap;

use axum::Form;
use axum::extract::State;
use axum::response::Response;
use omnimem_engine::{Engine, EngineError};
use serde_json::Value;

use crate::PanelState;
use crate::pages::{blocking, quote, see_other, starting};

/// The conflicts of one kind, for a page to list.
pub(crate) fn of_kind(engine: &Engine, kind: &str) -> omnimem_engine::Result<Vec<Value>> {
    Ok(engine
        .telepathy_conflicts()?
        .into_iter()
        .filter(|c| c["kind"] == kind)
        .collect())
}

fn text(form: &HashMap<String, String>, name: &str) -> String {
    form.get(name).map_or("", |v| v.trim()).to_owned()
}

/// The machines that have a side in any of `conflicts`, by the label each
/// is listed under, with how many conflicts each has a side in: one "keep
/// this machine's trust" button each.
pub(crate) fn machines_in(conflicts: &[Value]) -> Vec<Value> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for conflict in conflicts {
        for side in conflict["sides"].as_array().into_iter().flatten() {
            if let Some(label) = side["label"].as_str() {
                *counts.entry(label.to_owned()).or_default() += 1;
            }
        }
    }
    counts
        .into_iter()
        .map(|(label, count)| serde_json::json!({"label": label, "count": count}))
        .collect()
}

/// POST `/telepathy/settle-trust`: keep one machine's trust on every trust
/// conflict the page listed (`key`, repeated) in one click, the click being
/// the person's say-so as for one. A conflict that arrived after the page
/// was shown isn't among them, so it's never settled unseen.
pub(crate) async fn settle_trust_all(
    State(state): State<PanelState>,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let machine = form
        .iter()
        .find(|(k, _)| k == "machine")
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default();
    let shown: Vec<String> = form
        .iter()
        .filter(|(k, _)| k == "key")
        .map(|(_, v)| v.clone())
        .collect();
    let done = blocking(move || {
        match engine.settle_trust_conflicts(
            &machine,
            &shown,
            Some("Kept one machine's trust for all, in the settings panel"),
        ) {
            Ok(done) => {
                let plural = |n: usize| if n == 1 { "y" } else { "ies" };
                let mut message = format!(
                    "Kept {machine}'s trust on {} memor{}. Your other machines take it as they next sync.",
                    done.settled,
                    plural(done.settled)
                );
                if done.gone > 0 {
                    message.push_str(&format!(" {} had already been settled.", done.gone));
                }
                if done.no_side > 0 {
                    message.push_str(&format!(
                        " {} had no side from {machine} and were left.",
                        done.no_side
                    ));
                }
                Ok(Ok(message))
            }
            Err(EngineError::Invalid(problem)) => Ok(Err(problem)),
            Err(e) => Err(e),
        }
    })
    .await;
    state.invalidate_counts();
    match done {
        Ok(Ok(message)) => see_other(&format!("/contradictions?message={}", quote(&message))),
        Ok(Err(problem)) => see_other(&format!("/contradictions?error={}", quote(&problem))),
        Err(failure) => failure,
    }
}

/// POST `/telepathy/settle`: take one side of a conflict. `kind`, `key`
/// (and `other` for a pair), `side` (its index as listed), an optional
/// `reason`, and `back`, the page to go back to.
pub(crate) async fn settle(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let back = match text(&form, "back").as_str() {
        "skills" => "/skills",
        _ => "/contradictions",
    };
    let (kind, key, other) = (
        text(&form, "kind"),
        text(&form, "key"),
        text(&form, "other"),
    );
    let side = text(&form, "side").parse::<usize>().ok();
    let reason = text(&form, "reason");
    let done = blocking(move || {
        let Some(side) = side else {
            return Ok(Err("Choose a side.".to_owned()));
        };
        let other = Some(other.as_str()).filter(|o| !o.is_empty());
        let reason = Some(reason.as_str()).filter(|r| !r.is_empty());
        match engine.settle_conflict(&kind, &key, other, side, reason, "panel") {
            Ok(_) => Ok(Ok("Settled on every machine as they next sync.".to_owned())),
            Err(EngineError::Invalid(problem)) => Ok(Err(problem)),
            Err(e) => Err(e),
        }
    })
    .await;
    state.invalidate_counts();
    match done {
        Ok(Ok(message)) => see_other(&format!("{back}?message={}", quote(&message))),
        Ok(Err(problem)) => see_other(&format!("{back}?error={}", quote(&problem))),
        Err(failure) => failure,
    }
}
