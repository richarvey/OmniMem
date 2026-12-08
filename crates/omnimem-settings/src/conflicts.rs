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
