//! `/experience` and `/experience/graveyard`: effort, outcomes, breakthroughs
//! and abandoned approaches across episodic memories
//! (`web_ui/routes/experience.py`).

use std::collections::HashMap;
use std::fmt::Write as _;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use omnimem_core::Namespace;
use omnimem_engine::Engine;
use omnimem_engine::pyfmt::round_to;
use omnimem_store::{Fields, MemoryFilter};
use serde_json::{Value, json};

use crate::PanelState;
use crate::pages::{blocking, quote, starting};
use crate::render::page;

const EFFORTFUL_PAGE_SIZE: usize = 10;
const OUTCOMES: [&str; 3] = ["succeeded", "pivoted", "abandoned"];

/// `int(float(raw))`: a whole effort score, when there is a usable one.
fn effort(raw: Option<&String>) -> Option<i64> {
    raw.and_then(|r| r.trim().parse::<f64>().ok())
        .filter(|e| e.is_finite())
        .map(|e| e.trunc() as i64)
}

/// Episodic memories that carry `present` (optionally for one project, on
/// the `project` field alone), with `fields`. Both are cut in SQL, as the
/// engine's `experience_summary` does, so the page reads the memories it
/// shows rather than every episodic memory in full.
fn episodic(
    engine: &Engine,
    project: &str,
    present: &str,
    fields: &[&str],
) -> omnimem_engine::Result<Vec<(String, Fields)>> {
    let filter = MemoryFilter {
        project_field: (!project.is_empty()).then(|| project.to_owned()),
        present_any: vec![present.to_owned()],
        ..MemoryFilter::default()
    };
    Ok(engine
        .store()
        .list_memories(Namespace::Episodic, &filter, fields)?)
}

fn abandoned_approaches(row: &Fields) -> Vec<Value> {
    row.get("abandoned_approaches")
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(Value::is_object)
        .collect()
}

/// The summary's two charts: how attempts ended as shares of one bar, and
/// how hard they were as five columns, each split by how it ended, so it
/// shows at a glance whether the hard ones are the ones that were abandoned.
fn charts(outcomes: &HashMap<&str, usize>, by_effort: &[[u64; 3]; 5]) -> Value {
    use crate::chart::pct;
    let ended = |name: &str| outcomes.get(name).copied().unwrap_or(0) as u64;
    let total: u64 = OUTCOMES.iter().map(|o| ended(o)).sum();
    let peak = by_effort
        .iter()
        .map(|score| score.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    let efforts: Vec<Value> = by_effort
        .iter()
        .enumerate()
        .map(|(i, score)| {
            let count: u64 = score.iter().sum();
            json!({
                "score": i + 1,
                "count": count,
                "pct": pct(count, peak),
                "succeeded": score[0], "pivoted": score[1], "abandoned": score[2],
                "succeeded_pct": pct(score[0], count),
                "pivoted_pct": pct(score[1], count),
                "abandoned_pct": pct(score[2], count),
            })
        })
        .collect();
    json!({
        "total": total,
        "succeeded_pct": pct(ended("succeeded"), total),
        "pivoted_pct": pct(ended("pivoted"), total),
        "abandoned_pct": pct(ended("abandoned"), total),
        "efforts": efforts,
    })
}

pub(crate) async fn summary(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let project = query.get("project").cloned().unwrap_or_default();
    let outcome_filter = query
        .get("outcome")
        .filter(|o| OUTCOMES.contains(&o.as_str()))
        .cloned()
        .unwrap_or_default();
    let requested_page = query
        .get("page")
        .and_then(|p| p.trim().parse::<i64>().ok())
        .unwrap_or(1)
        .max(1) as usize;

    let scan_project = project.clone();
    let rows = match blocking(move || {
        episodic(
            &engine,
            &scan_project,
            "effort_score",
            &["effort_score", "outcome", "content", "breakthrough"],
        )
    })
    .await
    {
        Ok(rows) => rows,
        Err(failure) => return failure,
    };

    let mut count = 0usize;
    let mut total_effort = 0i64;
    let mut outcomes: HashMap<&str, usize> = OUTCOMES.iter().map(|o| (*o, 0)).collect();
    let mut effortful: Vec<Value> = Vec::new();
    let mut breakthroughs: Vec<Value> = Vec::new();
    // Efforts 1 to 5, each split by how the attempt ended (in OUTCOMES' order).
    let mut by_effort_outcome = [[0u64; 3]; 5];
    for (key, row) in &rows {
        let Some(effort) = effort(row.get("effort_score")) else {
            continue;
        };
        let outcome = row
            .get("outcome")
            .cloned()
            .unwrap_or_else(|| "unknown".to_owned());
        count += 1;
        total_effort += effort;
        if let Some(n) = outcomes.get_mut(outcome.as_str()) {
            *n += 1;
        }
        if let (Some(score), Some(ended)) = (
            usize::try_from(effort - 1)
                .ok()
                .and_then(|i| by_effort_outcome.get_mut(i)),
            OUTCOMES.iter().position(|o| *o == outcome),
        ) {
            score[ended] += 1;
        }
        let content: String = row
            .get("content")
            .map(|c| crate::render::clip(c, crate::render::preview::EFFORTFUL))
            .unwrap_or_default();
        effortful.push(json!({
            "key": key, "content": content, "effort_score": effort, "outcome": outcome,
        }));
        if let Some(breakthrough) = row.get("breakthrough").filter(|b| !b.is_empty()) {
            breakthroughs.push(json!({
                "key": key, "content": content, "effort_score": effort,
                "outcome": outcome, "breakthrough": breakthrough,
            }));
        }
    }
    let by_effort =
        |a: &Value, b: &Value| b["effort_score"].as_i64().cmp(&a["effort_score"].as_i64());
    effortful.sort_by(by_effort);
    breakthroughs.sort_by(by_effort);
    breakthroughs.truncate(5);

    let avg_effort = if count > 0 {
        json!(round_to(total_effort as f64 / count as f64, 2))
    } else {
        json!(0)
    };
    if !outcome_filter.is_empty() {
        effortful.retain(|m| m["outcome"] == outcome_filter.as_str());
    }
    let charts = charts(&outcomes, &by_effort_outcome);
    let total_pages = effortful.len().div_ceil(EFFORTFUL_PAGE_SIZE).max(1);
    let current = requested_page.min(total_pages);
    let effortful: Vec<Value> = effortful
        .into_iter()
        .skip((current - 1) * EFFORTFUL_PAGE_SIZE)
        .take(EFFORTFUL_PAGE_SIZE)
        .collect();

    // Writing into a String cannot fail.
    let mut extra_params = String::new();
    if !outcome_filter.is_empty() {
        let _ = write!(extra_params, "&outcome={}", quote(&outcome_filter));
    }
    if !project.is_empty() {
        let _ = write!(extra_params, "&project={}", quote(&project));
    }
    let template = if headers.get("HX-Request").is_some_and(|v| v == "true") {
        "experience/_effortful.html"
    } else {
        "experience/summary.html"
    };
    page(
        state.templates(),
        template,
        context! {
            current_page => "experience",
            count,
            avg_effort,
            outcomes,
            charts,
            effortful,
            outcome_filter,
            page => current,
            total_pages,
            base_url => "/experience",
            extra_params,
            breakthroughs,
            project,
        },
    )
}

pub(crate) async fn graveyard(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let project = query.get("project").cloned().unwrap_or_default();
    let q = query
        .get("q")
        .map(|q| q.trim().to_lowercase())
        .unwrap_or_default();
    let scan_project = project.clone();
    let rows = match blocking(move || {
        episodic(
            &engine,
            &scan_project,
            "abandoned_approaches",
            &["abandoned_approaches", "effort_score"],
        )
    })
    .await
    {
        Ok(rows) => rows,
        Err(failure) => return failure,
    };

    // One entry per approach name (case-insensitive), keeping the most
    // effortful memory that recorded it.
    let mut unique: Vec<(String, Value)> = Vec::new();
    for (key, row) in &rows {
        let effort = effort(row.get("effort_score").filter(|e| !e.is_empty()));
        for approach in abandoned_approaches(row) {
            let get = |field: &str, default: &str| {
                approach
                    .get(field)
                    .cloned()
                    .unwrap_or_else(|| json!(default))
            };
            let name = get("name", "?");
            let folded = name
                .as_str()
                .map_or_else(|| name.to_string(), str::to_owned)
                .to_lowercase();
            let item = json!({
                "name": name,
                "type": get("type", "?"),
                "reason": get("reason", ""),
                "attempted_at": get("attempted_at", ""),
                "effort_score": effort,
                "memory_key": key,
            });
            match unique.iter_mut().find(|(n, _)| *n == folded) {
                Some((_, kept)) => {
                    if effort.unwrap_or(0) > kept["effort_score"].as_i64().unwrap_or(0) {
                        *kept = item;
                    }
                }
                None => unique.push((folded, item)),
            }
        }
    }
    let mut abandoned: Vec<Value> = unique
        .into_iter()
        .map(|(_, item)| item)
        .filter(|item| {
            q.is_empty()
                || ["name", "type", "reason"]
                    .iter()
                    .any(|f| item[f].as_str().unwrap_or("").to_lowercase().contains(&q))
        })
        .collect();
    abandoned.sort_by(|a, b| {
        b["effort_score"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["effort_score"].as_i64().unwrap_or(0))
    });
    page(
        state.templates(),
        "experience/graveyard.html",
        context! { current_page => "graveyard", abandoned, project, q },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_scores_truncate_like_int_of_float() {
        assert_eq!(effort(Some(&"4.9".to_owned())), Some(4));
        assert_eq!(effort(Some(&"3".to_owned())), Some(3));
        assert_eq!(effort(Some(&"lots".to_owned())), None);
        assert_eq!(effort(None), None);
    }
}
