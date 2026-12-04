//! The MCP handler: tool listing, dispatch to the engine, telemetry.

use std::sync::Arc;
use std::time::Instant;

use omnimem_engine::{
    AsOf, DocumentOptions, DomainFilter, Engine, EngineError, HumanApproval, ProposalCheck,
    RecallOptions, RememberOptions, ResolutionReview, ResolveRequest, Retire, SkillReview,
};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::schemars::JsonSchema;
use rmcp::service::{Peer, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tracing::{error, info, warn};

use crate::approval::{self, APPROVAL_TIMEOUT, Answer};
use crate::args::{
    Archive, Bless, Briefing, BulkProject, CheckContradictions, CompileProject, CompileSkill,
    Deprioritise, DeprioritiseProject, DomainArg, DumpToFile, EndValidity, FindDuplicates,
    FindSkills, Forget, GetSkill, Key, KeyOrQuery, ListProjects, LogAbandoned, MemoryAudit,
    MentionQuery, NoArgs, OptionalProject, ProjectName, PromoteKnowledge, Query, Recall,
    RecallDetail, RecallIndex, RecentKnowledge, RecordExperience, Reindex, Remember,
    RememberDocument, RestoreFromFile, Retag, RetireArg, SetLicence, SetProjectContext,
    SetProvenance, SubmitSessionLog, SuppressTopic, Topic, UpdateProjectState,
};
use crate::descriptions as d;

/// 6.x's `meta:tool_metrics:{tool}` counters.
const METRICS_PREFIX: &str = "meta:tool_metrics:";

fn schema<T: JsonSchema>() -> Arc<JsonObject> {
    let schema = rmcp::schemars::schema_for!(T);
    match serde_json::to_value(schema) {
        Ok(Value::Object(mut object)) => {
            object.remove("$schema");
            object.remove("title");
            if !object.contains_key("properties") {
                object.insert("properties".into(), Value::Object(JsonObject::new()));
            }
            let mut object = Value::Object(object);
            unwrap_descriptions(&mut object);
            drop_null_defaults(&mut object);
            let Value::Object(object) = object else {
                unreachable!("an object stays one")
            };
            Arc::new(object)
        }
        _ => Arc::new(JsonObject::new()),
    }
}

/// A parameter's description is its doc comment in `args.rs`, which is
/// wrapped to fit the source. A client has no use for those line breaks.
fn unwrap_descriptions(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            for (name, value) in object.iter_mut() {
                match value {
                    Value::String(text) if name == "description" => {
                        *text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                    other => unwrap_descriptions(other),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(unwrap_descriptions),
        _ => {}
    }
}

/// schemars writes `"default": null` on every optional parameter, which says
/// nothing its absence doesn't and is sent some hundred times a session.
fn drop_null_defaults(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            if object.get("default") == Some(&Value::Null) {
                object.remove("default");
            }
            object.values_mut().for_each(drop_null_defaults);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_null_defaults),
        _ => {}
    }
}

/// What a tool does to the store, which a client is told as MCP's tool
/// annotations: whether it can skip asking before a call, and how loudly to
/// ask. They are hints, and they are OmniMem's word about its own tools, so
/// a tool that is wrongly called harmless here is a lie told to every client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Changes no memory. A recall counts as one: what it records about
    /// itself (its log, a recall count) is bookkeeping, not a change anyone
    /// asked for or could regret.
    Read,
    /// Writes something new each time it is called.
    Add,
    /// Writes, and calling it again with the same arguments leaves things
    /// as the first call did. Reversible changes (deprioritise, archive,
    /// suppress) and ones that replace a value (retag, a project's context)
    /// are here, not under `Delete`: no memory is lost.
    Repeatable,
    /// Deletes for good.
    Delete,
}

fn tool(
    name: &'static str,
    description: &'static str,
    schema: Arc<JsonObject>,
    effect: Effect,
) -> Tool {
    // Only what differs from what MCP assumes of a tool that says nothing
    // (it writes, it may destroy, it isn't safe to repeat), since every
    // session pays for each hint. Nothing is said about the open world
    // either: three tools can send text to Anthropic when a key is set, and
    // for the rest the claim isn't worth its length on fifty tools.
    let hints = ToolAnnotations::new();
    let hints = match effect {
        Effect::Read => hints.read_only(true),
        Effect::Add => hints.destructive(false),
        Effect::Repeatable => hints.destructive(false).idempotent(true),
        Effect::Delete => hints.destructive(true).idempotent(true),
    };
    Tool::new(name, description, schema).annotate(hints)
}

pub(crate) fn tools() -> Vec<Tool> {
    vec![
        tool("version", d::VERSION, schema::<NoArgs>(), Effect::Read),
        tool("remember", d::REMEMBER, schema::<Remember>(), Effect::Add),
        tool(
            "remember_document",
            d::REMEMBER_DOCUMENT,
            schema::<RememberDocument>(),
            Effect::Add,
        ),
        tool("recall", d::RECALL, schema::<Recall>(), Effect::Read),
        tool(
            "recall_index",
            d::RECALL_INDEX,
            schema::<RecallIndex>(),
            Effect::Read,
        ),
        tool(
            "recall_detail",
            d::RECALL_DETAIL,
            schema::<RecallDetail>(),
            Effect::Read,
        ),
        tool(
            "deprioritise",
            d::DEPRIORITISE,
            schema::<Deprioritise>(),
            Effect::Repeatable,
        ),
        tool(
            "archive",
            d::ARCHIVE,
            schema::<Archive>(),
            Effect::Repeatable,
        ),
        tool(
            "reinstate",
            d::REINSTATE,
            schema::<KeyOrQuery>(),
            Effect::Repeatable,
        ),
        tool("retag", d::RETAG, schema::<Retag>(), Effect::Repeatable),
        tool("forget", d::FORGET, schema::<Forget>(), Effect::Delete),
        tool(
            "suppress_topic",
            d::SUPPRESS_TOPIC,
            schema::<SuppressTopic>(),
            Effect::Repeatable,
        ),
        tool(
            "unsuppress_topic",
            d::UNSUPPRESS_TOPIC,
            schema::<Topic>(),
            Effect::Repeatable,
        ),
        tool(
            "list_suppressions",
            d::LIST_SUPPRESSIONS,
            schema::<NoArgs>(),
            Effect::Read,
        ),
        tool(
            "find_duplicates",
            d::FIND_DUPLICATES,
            schema::<FindDuplicates>(),
            Effect::Read,
        ),
        tool("health", d::HEALTH, schema::<NoArgs>(), Effect::Read),
        tool(
            "queue_status",
            d::QUEUE_STATUS,
            schema::<NoArgs>(),
            Effect::Read,
        ),
        tool(
            "dump_to_file",
            d::DUMP_TO_FILE,
            schema::<DumpToFile>(),
            Effect::Add,
        ),
        tool(
            "restore_from_file",
            d::RESTORE_FROM_FILE,
            schema::<RestoreFromFile>(),
            Effect::Repeatable,
        ),
        tool(
            "list_backups",
            d::LIST_BACKUPS,
            schema::<NoArgs>(),
            Effect::Read,
        ),
        tool(
            "record_experience",
            d::RECORD_EXPERIENCE,
            schema::<RecordExperience>(),
            Effect::Repeatable,
        ),
        tool(
            "log_abandoned",
            d::LOG_ABANDONED,
            schema::<LogAbandoned>(),
            Effect::Add,
        ),
        tool(
            "get_experience",
            d::GET_EXPERIENCE,
            schema::<Key>(),
            Effect::Read,
        ),
        tool(
            "experience_summary",
            d::EXPERIENCE_SUMMARY,
            schema::<OptionalProject>(),
            Effect::Read,
        ),
        tool(
            "warn_if_abandoned",
            d::WARN_IF_ABANDONED,
            schema::<Query>(),
            Effect::Read,
        ),
        tool(
            "set_project_context",
            d::SET_PROJECT_CONTEXT,
            schema::<SetProjectContext>(),
            Effect::Repeatable,
        ),
        tool(
            "get_project_context",
            d::GET_PROJECT_CONTEXT,
            schema::<ProjectName>(),
            Effect::Read,
        ),
        tool(
            "list_projects",
            d::LIST_PROJECTS,
            schema::<ListProjects>(),
            Effect::Read,
        ),
        tool(
            "compile_project_domains",
            d::COMPILE_PROJECT_DOMAINS,
            schema::<CompileProject>(),
            Effect::Repeatable,
        ),
        tool(
            "update_project_state",
            d::UPDATE_PROJECT_STATE,
            schema::<UpdateProjectState>(),
            Effect::Repeatable,
        ),
        tool(
            "delete_project",
            d::DELETE_PROJECT,
            schema::<BulkProject>(),
            Effect::Delete,
        ),
        tool(
            "deprioritise_project",
            d::DEPRIORITISE_PROJECT,
            schema::<DeprioritiseProject>(),
            Effect::Repeatable,
        ),
        tool(
            "reinstate_project",
            d::REINSTATE_PROJECT,
            schema::<BulkProject>(),
            Effect::Repeatable,
        ),
        tool(
            "compile_project_context",
            d::COMPILE_PROJECT_CONTEXT,
            schema::<CompileProject>(),
            Effect::Repeatable,
        ),
        tool(
            "memory_audit",
            d::MEMORY_AUDIT,
            schema::<MemoryAudit>(),
            Effect::Read,
        ),
        tool(
            "why_did_you_mention",
            d::WHY_DID_YOU_MENTION,
            schema::<MentionQuery>(),
            Effect::Read,
        ),
        tool(
            "explain_memory",
            d::EXPLAIN_MEMORY,
            schema::<Key>(),
            Effect::Read,
        ),
        tool(
            "end_validity",
            d::END_VALIDITY,
            schema::<EndValidity>(),
            Effect::Repeatable,
        ),
        tool(
            "submit_session_log",
            d::SUBMIT_SESSION_LOG,
            schema::<SubmitSessionLog>(),
            Effect::Repeatable,
        ),
        tool(
            "reindex",
            d::REINDEX,
            schema::<Reindex>(),
            Effect::Repeatable,
        ),
        tool(
            "set_licence",
            d::SET_LICENCE,
            schema::<SetLicence>(),
            Effect::Repeatable,
        ),
        tool(
            "set_provenance",
            d::SET_PROVENANCE,
            schema::<SetProvenance>(),
            Effect::Repeatable,
        ),
        tool(
            "check_contradictions",
            d::CHECK_CONTRADICTIONS,
            schema::<CheckContradictions>(),
            Effect::Repeatable,
        ),
        tool("briefing", d::BRIEFING, schema::<Briefing>(), Effect::Add),
        tool(
            "recent_knowledge",
            d::RECENT_KNOWLEDGE,
            schema::<RecentKnowledge>(),
            Effect::Read,
        ),
        tool(
            "compile_skill",
            d::COMPILE_SKILL,
            schema::<CompileSkill>(),
            Effect::Add,
        ),
        tool(
            "find_skills",
            d::FIND_SKILLS,
            schema::<FindSkills>(),
            Effect::Read,
        ),
        tool(
            "get_skill",
            d::GET_SKILL,
            schema::<GetSkill>(),
            Effect::Read,
        ),
        tool("bless", d::BLESS, schema::<Bless>(), Effect::Repeatable),
        tool(
            "promote_knowledge",
            d::PROMOTE_KNOWLEDGE,
            schema::<PromoteKnowledge>(),
            Effect::Repeatable,
        ),
    ]
}

/// Why a call failed, in the terms a client sees.
enum CallError {
    UnknownTool(String),
    /// Bad arguments or a validation failure: a tool error the agent reads.
    Invalid(String),
    Internal(String),
}

impl From<EngineError> for CallError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Invalid(message) => Self::Invalid(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, CallError> {
    serde_json::from_value(args).map_err(|e| CallError::Invalid(format!("Invalid arguments: {e}")))
}

fn domain(arg: Option<DomainArg>) -> Option<DomainFilter> {
    arg.map(DomainFilter::from)
}

fn dispatch(engine: &Engine, name: &str, args: Value) -> Result<Value, CallError> {
    let e = engine;
    Ok(match name {
        "version" => e.version(),
        "remember" => {
            let a: Remember = parse(args)?;
            e.remember(
                &a.content,
                &RememberOptions {
                    project: a.project.as_deref(),
                    tags: a.tags.as_deref(),
                    namespace: &a.namespace,
                    force: a.force,
                    mode: a.mode.as_deref(),
                    licence: a.licence.as_deref(),
                    provenance: a.provenance.as_deref(),
                    valid_from: a.valid_from.as_deref(),
                    valid_to: a.valid_to.as_deref(),
                },
            )?
        }
        "remember_document" => {
            let a: RememberDocument = parse(args)?;
            e.remember_document(
                &a.content,
                &DocumentOptions {
                    chunk_strategy: &a.chunk_strategy,
                    chunk_size: a.chunk_size,
                    project: a.project.as_deref(),
                    tags: a.tags.as_deref(),
                    namespace: &a.namespace,
                    mode: a.mode.as_deref(),
                    licence: a.licence.as_deref(),
                    provenance: a.provenance.as_deref(),
                },
            )?
        }
        "recall" => {
            let a: Recall = parse(args)?;
            let domains = domain(a.domain_filter);
            e.recall(
                &a.query,
                &RecallOptions {
                    top_k: a.top_k,
                    namespaces: a.namespaces.as_deref(),
                    project_filter: a.project_filter.as_deref(),
                    expand_queries: a.expand_queries,
                    domain_filter: domains.as_ref(),
                    as_of: AsOf::parse(a.valid_at.as_deref(), a.known_at.as_deref())?,
                },
            )?
        }
        "recall_index" => {
            let a: RecallIndex = parse(args)?;
            let domains = domain(a.domain_filter);
            e.recall_index(
                &a.query,
                a.snippet_length,
                &RecallOptions {
                    top_k: a.top_k,
                    namespaces: a.namespaces.as_deref(),
                    project_filter: a.project_filter.as_deref(),
                    expand_queries: a.expand_queries,
                    domain_filter: domains.as_ref(),
                    as_of: AsOf::parse(a.valid_at.as_deref(), a.known_at.as_deref())?,
                },
            )?
        }
        "recall_detail" => e.recall_detail(&parse::<RecallDetail>(args)?.keys)?,
        "deprioritise" => {
            let a: Deprioritise = parse(args)?;
            e.deprioritise(&a.key_or_query, &a.reason, a.reinstate_hints.as_deref())?
        }
        "archive" => {
            let a: Archive = parse(args)?;
            e.archive(&a.key_or_query, a.reason.as_deref())?
        }
        "reinstate" => e.reinstate(&parse::<KeyOrQuery>(args)?.key_or_query)?,
        "retag" => {
            let a: Retag = parse(args)?;
            e.retag(&a.key, a.tags, a.add, a.remove)?
        }
        "forget" => {
            let a: Forget = parse(args)?;
            e.forget(&a.key_or_query, a.confirm)?
        }
        "suppress_topic" => {
            let a: SuppressTopic = parse(args)?;
            e.suppress_topic(&a.topic, a.reason.as_deref())?
        }
        "unsuppress_topic" => e.unsuppress_topic(&parse::<Topic>(args)?.topic)?,
        "list_suppressions" => e.list_suppressions()?,
        "find_duplicates" => {
            let a: FindDuplicates = parse(args)?;
            e.find_duplicates(&a.namespace, a.threshold, a.project_filter.as_deref())?
        }
        "health" => e.health()?,
        "queue_status" => e.queue_status()?,
        "dump_to_file" => e.dump_to_file(parse::<DumpToFile>(args)?.filename.as_deref())?,
        "restore_from_file" => {
            let a: RestoreFromFile = parse(args)?;
            e.restore_from_file(&a.filename, a.dry_run)?
        }
        "list_backups" => e.list_backups()?,
        "record_experience" => {
            let a: RecordExperience = parse(args)?;
            e.record_experience(
                &a.key,
                a.effort_score,
                &a.outcome,
                a.iterations,
                a.abandoned_approaches,
                a.breakthrough.as_deref(),
                a.gotchas.as_deref(),
                a.lesson.as_deref(),
            )?
        }
        "log_abandoned" => {
            let a: LogAbandoned = parse(args)?;
            e.log_abandoned(&a.key, &a.name, &a.kind, &a.reason)?
        }
        "get_experience" => e.get_experience(&parse::<Key>(args)?.key)?,
        "experience_summary" => {
            e.experience_summary(parse::<OptionalProject>(args)?.project.as_deref())?
        }
        "warn_if_abandoned" => e.warn_if_abandoned(&parse::<Query>(args)?.query)?,
        "set_project_context" => {
            let a: SetProjectContext = parse(args)?;
            let domains = domain(a.domains);
            e.set_project_context(
                &a.project_name,
                &a.description,
                &a.stack,
                &a.goals,
                &a.current_state,
                a.notes.as_deref(),
                domains.as_ref(),
            )?
        }
        "get_project_context" => {
            e.get_project_context(&parse::<ProjectName>(args)?.project_name)?
        }
        "list_projects" => e.list_projects(parse::<ListProjects>(args)?.domain.as_deref())?,
        "compile_project_domains" => {
            let a: CompileProject = parse(args)?;
            e.compile_project_domains(&a.project_name, a.auto_save)?
        }
        "update_project_state" => {
            let a: UpdateProjectState = parse(args)?;
            e.update_project_state(&a.project_name, &a.current_state, a.notes.as_deref())?
        }
        "delete_project" => {
            let a: BulkProject = parse(args)?;
            e.delete_project(&a.project_name, a.confirm, a.include_context)?
        }
        "deprioritise_project" => {
            let a: DeprioritiseProject = parse(args)?;
            e.deprioritise_project(
                &a.project_name,
                a.confirm,
                a.reason.as_deref(),
                a.include_context,
            )?
        }
        "reinstate_project" => {
            let a: BulkProject = parse(args)?;
            e.reinstate_project(&a.project_name, a.confirm, a.include_context)?
        }
        "compile_project_context" => {
            let a: CompileProject = parse(args)?;
            e.compile_project_context(&a.project_name, a.auto_save)?
        }
        "memory_audit" => {
            let a: MemoryAudit = parse(args)?;
            e.memory_audit(
                a.project.as_deref(),
                a.namespace.as_deref(),
                a.include_archived,
                a.limit,
                a.offset,
            )?
        }
        "why_did_you_mention" => e.why_did_you_mention(&parse::<MentionQuery>(args)?.query)?,
        "end_validity" => {
            let a: EndValidity = parse(args)?;
            e.end_validity(&a.key, a.valid_to.as_deref(), a.reason.as_deref())?
        }
        "submit_session_log" => {
            // Not the parser's own message: it quotes the value it choked
            // on, which here is session text that hasn't been through the
            // gate, and a rejected call is logged.
            let a: SubmitSessionLog = serde_json::from_value(args).map_err(|_| {
                CallError::Invalid(
                    "Invalid arguments: client is a string, and turns is a list of objects, each \
                     with a role and text and, for a tool call, tool, input, output, outcome and \
                     a whole-number exit_code"
                        .to_owned(),
                )
            })?;
            let turns: Vec<Value> = a
                .turns
                .into_iter()
                .map(|t| {
                    json!({
                        "role": t.role, "text": t.text, "tool": t.tool, "input": t.input,
                        "output": t.output, "outcome": t.outcome, "exit_code": t.exit_code,
                    })
                })
                .collect();
            e.submit_session_log(
                &a.client,
                a.session_id.as_deref(),
                a.model.as_deref(),
                a.project.as_deref(),
                &turns,
            )?
        }
        "explain_memory" => e.explain_memory(&parse::<Key>(args)?.key)?,
        "reindex" => e.reindex(parse::<Reindex>(args)?.namespace.as_deref())?,
        "set_licence" => {
            let a: SetLicence = parse(args)?;
            e.set_licence(
                &a.licence,
                a.keys.as_deref(),
                a.feed_name.as_deref(),
                a.note.as_deref(),
            )?
        }
        "set_provenance" => {
            let a: SetProvenance = parse(args)?;
            e.set_provenance(&a.provenance, &a.keys)?
        }
        "check_contradictions" => {
            let a: CheckContradictions = parse(args)?;
            match a.mode.as_deref().map(str::trim) {
                None | Some("" | "check") => {}
                // Only reached when no person is asked: `HUMAN_APPROVAL=agent`.
                Some("resolve") => {
                    return Ok(e.resolve_contradiction(&resolve_request(&a)?, "mcp")?);
                }
                Some(other) => {
                    return Err(CallError::Invalid(format!(
                        "Unknown mode '{other}'. Use 'check' (the default) or 'resolve'."
                    )));
                }
            }
            e.check_contradictions(
                a.query.as_deref(),
                &a.namespace,
                a.project_filter.as_deref(),
                a.use_api,
            )?
        }
        "briefing" => {
            let a: Briefing = parse(args)?;
            e.briefing(a.project.as_deref(), a.include_knowledge)?
        }
        "recent_knowledge" => {
            let a: RecentKnowledge = parse(args)?;
            e.recent_knowledge(
                a.days,
                a.feed_name.as_deref(),
                a.topics.as_deref(),
                a.limit,
                a.licence.as_deref(),
            )?
        }
        "compile_skill" => {
            let a: CompileSkill = parse(args)?;
            e.compile_skill(
                &a.domain,
                &a.mode,
                a.min_reinforcement,
                a.include_graveyard,
                a.export_path.as_deref(),
                a.description.as_deref(),
            )?
        }
        "find_skills" => e.find_skills(&parse::<FindSkills>(args)?.query_or_domain)?,
        "get_skill" => e.get_skill(&parse::<GetSkill>(args)?.skill_id)?,
        "bless" => e.bless(&parse::<Bless>(args)?.memory_key)?,
        "promote_knowledge" => {
            let a: PromoteKnowledge = parse(args)?;
            let rules = a
                .rules
                .map(|r| Value::Array(r.into_iter().map(Value::Object).collect()));
            e.promote_knowledge(&a.key, a.domain.as_deref(), a.demote, rules.as_ref())?
        }
        other => return Err(CallError::UnknownTool(other.to_owned())),
    })
}

/// How much of a proposed diff goes into the question. A person reads it in
/// a dialog, so the rest is summarised and left to the settings panel.
const DIFF_PREVIEW_CHARS: usize = 3_000;

/// What a person is asked when an agent wants to write a skill: the domain,
/// counts, and the start of the diff (or the draft, for a new skill).
fn skill_approval_message(review: &SkillReview) -> String {
    let mut message = format!(
        "An agent wants to {} the \"{}\" skill.\n{} line{} added, {} removed.",
        if review.new_skill { "create" } else { "change" },
        review.domain,
        review.added,
        if review.added == 1 { "" } else { "s" },
        review.removed,
    );
    if let Some(rules) = review.rules.as_object().filter(|r| !r.is_empty()) {
        let counts: Vec<String> = rules.iter().map(|(k, n)| format!("{n} {k}")).collect();
        message.push_str(&format!(" Rules: {}.", counts.join(", ")));
    }
    if !review.description.is_empty() {
        message.push_str(&format!("\nDescription: {}", review.description));
    }
    message.push_str(if review.new_skill {
        "\n\nThe draft:\n"
    } else {
        "\n\nThe diff:\n"
    });
    let total = review.shown.chars().count();
    message.push_str(
        &review
            .shown
            .chars()
            .take(DIFF_PREVIEW_CHARS)
            .collect::<String>(),
    );
    if total > DIFF_PREVIEW_CHARS {
        message.push_str(&format!(
            "\n... and {} more characters (see the Skills page in OmniMem's settings panel).",
            total - DIFF_PREVIEW_CHARS
        ));
    }
    message.push_str("\n\nAccept to write it. Decline to leave things as they are.");
    message
}

/// Run engine work on a blocking thread and flatten the join error.
async fn blocking<T: Send + 'static>(
    engine: &Arc<Engine>,
    work: impl FnOnce(&Engine) -> Result<T, EngineError> + Send + 'static,
) -> Result<T, CallError> {
    let engine = engine.clone();
    tokio::task::spawn_blocking(move || work(&engine))
        .await
        .map_err(|e| CallError::Internal(format!("tool task failed: {e}")))?
        .map_err(CallError::from)
}

/// The resolution a `check_contradictions(mode="resolve")` call proposes.
fn resolve_request(a: &CheckContradictions) -> Result<ResolveRequest, CallError> {
    fn need<'a>(name: &str, value: &'a Option<String>) -> Result<&'a str, CallError> {
        value
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| CallError::Invalid(format!("mode='resolve' needs {name}.")))
    }
    let retire = match &a.retire_loser {
        None => Retire::No,
        Some(RetireArg::Flag(true)) => Retire::Deprioritise,
        Some(RetireArg::Flag(false)) => Retire::No,
        Some(RetireArg::Mode(mode)) => Retire::parse(mode)?,
    };
    Ok(ResolveRequest::new(
        need("key_a", &a.key_a)?,
        need("key_b", &a.key_b)?,
        need("outcome", &a.outcome)?,
        a.winner.as_deref(),
        a.reason.as_deref(),
        retire,
    )?)
}

/// What the person is shown: both memories, the outcome, the winner and the
/// reason, as far as a client's dialog can take.
fn contradiction_approval_message(review: &ResolutionReview) -> String {
    const SHOWN_CHARS: usize = 400;
    let r = &review.request;
    let shown = |text: &str| {
        let mut s: String = text.chars().take(SHOWN_CHARS).collect();
        if text.chars().count() > SHOWN_CHARS {
            s.push_str("...");
        }
        s
    };
    let mut message = format!(
        "An agent wants to settle a contradiction between two memories.\n\nA ({}):\n{}\n\nB ({}):\n{}\n\nOutcome: {}",
        r.key_a,
        shown(&review.content_a),
        r.key_b,
        shown(&review.content_b),
        r.outcome.as_str(),
    );
    if let Some(winner) = &r.winner {
        let side = if *winner == r.key_a { "A" } else { "B" };
        message.push_str(&format!("\nCurrent: {side} ({winner})"));
    }
    message.push_str(&format!(
        "\nReason: {}",
        r.reason.as_deref().unwrap_or("(none given)")
    ));
    match r.retire {
        Retire::No => {}
        Retire::Deprioritise => message.push_str("\nThe out-of-date memory will be deprioritised."),
        Retire::Archive => message.push_str("\nThe out-of-date memory will be archived."),
    }
    message.push_str("\n\nAccept to record it. Decline to leave things as they are.");
    message
}

/// `check_contradictions(mode="resolve")` under `HUMAN_APPROVAL=human`: the
/// agent proposes, a person's answer is what writes. Without a person to
/// ask, the proposal waits for the settings panel (or `omnimem
/// contradictions`).
async fn resolve_with_approval(
    engine: &Arc<Engine>,
    peer: &Peer<RoleServer>,
    client: &str,
    args: Value,
) -> Result<Value, CallError> {
    let a: CheckContradictions = parse(args)?;
    let request = resolve_request(&a)?;
    let proposed = request.clone();
    let review = blocking(engine, move |e| e.review_resolution(&proposed)).await?;
    let answer = approval::ask_human(
        peer,
        &contradiction_approval_message(&review),
        APPROVAL_TIMEOUT,
    )
    .await;
    let client = client.to_owned();
    match answer {
        Answer::Accepted => {
            blocking(engine, move |e| {
                // The write is the client's, and the log says a person let it through.
                let _audit = omnimem_store::enter(omnimem_store::Actor::Mcp, &client);
                let _note = omnimem_store::op(
                    omnimem_store::Op::new("approved")
                        .reason(Some("approved by the user via elicitation")),
                );
                e.resolve_contradiction(&review.request, "mcp-elicitation")
            })
            .await
        }
        Answer::Unsupported => {
            let mut stored = blocking(engine, move |e| {
                let _audit = omnimem_store::enter(omnimem_store::Actor::Mcp, &client);
                e.propose_resolution(&request, "mcp")
            })
            .await?;
            stored["note"] = json!(
                "A person has to accept this, and this client can't ask them: it didn't declare MCP elicitation. \
                 Nothing has been written. They can accept it in OmniMem's settings panel (/admin), on the Contradictions \
                 page under Pending, or with `omnimem contradictions` on the server. Don't call resolve again."
            );
            Ok(stored)
        }
        declined_or_not => Ok(json!({
            "status": declined_or_not.status(),
            "key_a": review.request.key_a,
            "key_b": review.request.key_b,
            "note": if declined_or_not == Answer::Declined {
                "The person declined, so nothing was written. Don't ask again unless they do."
            } else {
                "The person didn't answer, so nothing was written."
            },
        })),
    }
}

/// `compile_skill(mode="write")` under `HUMAN_APPROVAL=human`: the agent's
/// call is a request, and a person's answer is the commit. Without a person
/// to ask, the proposal waits for the settings panel.
async fn write_with_approval(
    engine: &Arc<Engine>,
    peer: &Peer<RoleServer>,
    client: &str,
    args: Value,
) -> Result<Value, CallError> {
    let a: CompileSkill = parse(args)?;
    let domain = a.domain.clone();
    let review = match blocking(engine, move |e| e.review_skill_proposal(&domain)).await? {
        ProposalCheck::Ready(review) => review,
        // No proposal, a stale one, or a skill the compiler doesn't own: the
        // result is the one a plain write gives, and no one needs asking.
        ProposalCheck::Blocked(result) => return Ok(result),
    };
    let ttl = engine.config().skill_proposal_ttl;
    let answer = if approval::can_ask(peer) {
        // The stash expires on its own clock; asking past it only wastes the answer.
        let timeout = APPROVAL_TIMEOUT.min(ttl);
        approval::ask_human(peer, &skill_approval_message(&review), timeout).await
    } else {
        Answer::Unsupported
    };
    let note = match answer {
        Answer::Accepted => {
            let (domain, export, sha) = (a.domain, a.export_path, review.body_sha);
            let client = client.to_owned();
            return blocking(engine, move |e| {
                // The write is the client's, and the log says a person let it through.
                let _audit = omnimem_store::enter(omnimem_store::Actor::Mcp, &client);
                let _note = omnimem_store::op(
                    omnimem_store::Op::new("approved")
                        .reason(Some("approved by the user via elicitation")),
                );
                e.commit_approved_skill(&domain, export.as_deref(), &sha)
            })
            .await;
        }
        Answer::Unsupported => format!(
            "A person has to accept this proposal, and this client can't ask them: it didn't declare MCP elicitation. \
             Accept it in OmniMem's settings panel (/admin), on the Skills page under Pending proposals. Don't call \
             write again; the proposal waits {}s for them.",
            ttl.as_secs()
        ),
        Answer::Declined => "The person declined, so nothing was written. The proposal is still stashed until it expires, \
             and they can accept it later from OmniMem's settings panel. Don't ask again unless they do."
            .to_owned(),
        _ => "The person didn't answer, so nothing was written. The proposal is still stashed until it expires, \
             and they can accept it from OmniMem's settings panel."
            .to_owned(),
    };
    Ok(json!({
        "status": answer.status(),
        "skill_id": review.skill_id,
        "domain": review.domain,
        "note": note,
    }))
}

/// Count and time a finished call, and log it. Returns the reply text.
/// Failures to record are ignored.
fn observe(
    engine: &Engine,
    tool: &str,
    started: Instant,
    result: Result<Value, CallError>,
) -> Result<String, CallError> {
    let text = result.as_ref().ok().map(std::string::ToString::to_string);
    if !matches!(result, Err(CallError::UnknownTool(_))) {
        record_metrics(
            engine,
            tool,
            started,
            text.as_ref().map(|t| t.chars().count()),
        );
    }
    // Successful calls were invisible: the server logged writes and
    // failures, so "recall returned nothing" and "recall was never
    // called" looked identical from the outside. Deliberately no
    // arguments and no result content, because a query or a memory
    // can hold anything the user typed.
    if let Some(text) = text.as_ref() {
        info!(
            tool = %tool,
            duration_ms = started.elapsed().as_millis() as u64,
            chars = text.chars().count(),
            "tool call served"
        );
    }
    result.map(|_| text.unwrap_or_default())
}

/// Call counts, duration and response size per tool, as the 6.x telemetry
/// middleware kept them. Failures to record are ignored.
fn record_metrics(engine: &Engine, tool: &str, started: Instant, response_chars: Option<usize>) {
    let key = format!("{METRICS_PREFIX}{tool}");
    // One write per call rather than one per counter.
    let increments: Vec<(&str, i64)> = match response_chars {
        Some(chars) => vec![
            ("call_count", 1),
            ("total_duration_ms", started.elapsed().as_millis() as i64),
            ("total_response_chars", chars as i64),
        ],
        None => vec![("call_count", 1), ("error_count", 1)],
    };
    let now = omnimem_engine::pyfmt::now_str();
    let _ = engine.store().hash_incr_many(
        &key,
        &increments,
        &omnimem_store::Fields::from([("last_called_at".to_owned(), now)]),
    );
}

#[derive(Clone)]
pub struct OmniMemServer {
    engine: Arc<Engine>,
    tools: Arc<Vec<Tool>>,
}

impl OmniMemServer {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            tools: Arc::new(tools()),
        }
    }
}

impl ServerHandler for OmniMemServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("omnimem", env!("CARGO_PKG_VERSION")))
            .with_instructions(crate::INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let result = ListToolsResult::with_all_items(self.tools.as_ref().clone());
        // Protocol 2026-07-28 requires ttlMs and cacheScope on paginated results
        // (SEP-2549). rmcp models them as Option with skip_serializing_if, so
        // with_all_items alone omits them, and a strict client rejects the entire
        // tools/list response: Claude Code shows the server as connected with zero
        // tools. Gated on the negotiated version, with 0 / Public, exactly as
        // rmcp's own #[tool_handler] macro emits them.
        let supports_cache_hints = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        Ok(if supports_cache_hints {
            result.with_ttl_ms(0).with_cache_scope(CacheScope::Public)
        } else {
            result
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let client = crate::audit_client::describe(&context);
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let engine = self.engine.clone();
        let tool = name.clone();
        // A skill write is the one call the agent can't make on its own say-so
        // (unless `HUMAN_APPROVAL=agent`): it goes through a person first.
        // Settling a contradiction is the second: an agent's `resolve` is a
        // proposal until a person says yes.
        let mode = args.get("mode").and_then(Value::as_str);
        let skill_write = name == "compile_skill" && mode == Some("write");
        let resolves = name == "check_contradictions" && mode.map(str::trim) == Some("resolve");
        // Each gate has its own setting (#38), defaulting to HUMAN_APPROVAL.
        let needs_person = (skill_write
            && engine.config().skill_approval() == HumanApproval::Human)
            || (resolves && engine.config().contradiction_approval() == HumanApproval::Human);
        let outcome = if needs_person {
            let started = Instant::now();
            let result = if resolves {
                resolve_with_approval(&engine, &context.peer, &client, args).await
            } else {
                write_with_approval(&engine, &context.peer, &client, args).await
            };
            tokio::task::spawn_blocking(move || observe(&engine, &tool, started, result))
                .await
                .map_err(|e| ErrorData::internal_error(format!("tool task failed: {e}"), None))?
        } else {
            tokio::task::spawn_blocking(move || {
                // Changes this call makes are the client's, in the audit log.
                let _audit = omnimem_store::enter(omnimem_store::Actor::Mcp, &client);
                let started = Instant::now();
                let result = dispatch(&engine, &tool, args);
                observe(&engine, &tool, started, result)
            })
            .await
            .map_err(|e| ErrorData::internal_error(format!("tool task failed: {e}"), None))?
        };

        let result = match outcome {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(CallError::UnknownTool(tool)) => {
                return Err(ErrorData::invalid_params(
                    format!("Unknown tool: {tool}"),
                    None,
                ));
            }
            Err(CallError::Invalid(message)) => {
                warn!(tool = %name, %message, "tool call rejected");
                CallToolResult::error(vec![ContentBlock::text(message)])
            }
            Err(CallError::Internal(message)) => {
                error!(tool = %name, %message, "tool call failed");
                CallToolResult::error(vec![ContentBlock::text(format!(
                    "Error calling tool '{name}': {message}"
                ))])
            }
        };
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every schema object that has `properties`, the tool's own and any
    /// nested in it (a session's turns), as (where, name, schema).
    fn parameters(tool: &Tool) -> Vec<(String, Value)> {
        fn walk(at: &str, schema: &Value, out: &mut Vec<(String, Value)>) {
            match schema {
                Value::Object(object) => {
                    if let Some(Value::Object(properties)) = object.get("properties") {
                        for (name, property) in properties {
                            out.push((format!("{at}.{name}"), property.clone()));
                        }
                    }
                    for (key, value) in object {
                        walk(&format!("{at}/{key}"), value, out);
                    }
                }
                Value::Array(items) => items.iter().for_each(|item| walk(at, item, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&tool.name, &tool.schema_as_json_value(), &mut out);
        out
    }

    #[test]
    fn every_parameter_says_what_it_is() {
        let mut seen = 0;
        for tool in tools() {
            for (at, property) in parameters(&tool) {
                seen += 1;
                let text = property["description"].as_str().unwrap_or_default();
                assert!(text.len() >= 8, "{at} has no description: {text:?}");
                assert!(
                    !text.contains('\n') && !text.contains("  "),
                    "{at}'s description still has the source's line breaks: {text:?}"
                );
            }
        }
        assert!(seen > 150, "only {seen} parameters were looked at");
    }

    #[test]
    fn every_tool_says_what_it_is_for_and_when() {
        for tool in tools() {
            let text = tool.description.as_deref().unwrap_or_default();
            assert!(text.len() >= 60, "{}: {text:?}", tool.name);
        }
    }

    #[test]
    fn every_tool_carries_hints_and_only_the_deletions_are_destructive() {
        let mut destructive = Vec::new();
        let mut read_only = Vec::new();
        for tool in tools() {
            let hints = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{} has no annotations", tool.name));
            // Each says the one thing that differs from MCP's defaults: a
            // read that it reads, a write whether it can destroy.
            match (hints.read_only_hint, hints.destructive_hint) {
                (Some(true), None) => read_only.push(tool.name.to_string()),
                (None, Some(true)) => destructive.push(tool.name.to_string()),
                (None, Some(false)) => {}
                other => panic!(
                    "{} has hints that say too little or too much: {other:?}",
                    tool.name
                ),
            }
            assert_eq!(hints.open_world_hint, None, "{}", tool.name);
        }
        // Only what deletes for good. A change here is a change to what
        // every client is told it may do without asking.
        assert_eq!(destructive, ["forget", "delete_project"]);
        // Nothing that changes a memory, a project or a setting may be here.
        for writes in [
            "remember",
            "forget",
            "archive",
            "deprioritise",
            "suppress_topic",
            "set_project_context",
            "compile_skill",
            "check_contradictions",
            "briefing",
            "restore_from_file",
            "dump_to_file",
            "reindex",
        ] {
            assert!(
                !read_only.contains(&writes.to_owned()),
                "{writes} is marked read-only"
            );
        }
        assert!(read_only.contains(&"recall".to_owned()));
    }

    #[test]
    fn every_listed_tool_dispatches() {
        let names: Vec<String> = tools().iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names.len(), 50);
        for name in names {
            let schema = tools()
                .into_iter()
                .find(|t| t.name == name)
                .unwrap()
                .input_schema;
            assert_eq!(
                schema.get("type").and_then(Value::as_str),
                Some("object"),
                "{name}"
            );
        }
    }

    #[test]
    fn required_and_optional_arguments_follow_6x() {
        let recall = schema::<Recall>();
        let required: Vec<&str> = recall["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(required, ["query"]);
        assert_eq!(recall["properties"]["top_k"]["default"], 5);
        let restore = schema::<RestoreFromFile>();
        assert_eq!(restore["properties"]["dry_run"]["default"], true);
    }

    #[test]
    fn a_tool_without_arguments_still_has_an_object_schema() {
        let none = schema::<NoArgs>();
        assert_eq!(none["type"], "object");
        assert_eq!(none["properties"], json!({}));
        assert!(!none.contains_key("$schema") && !none.contains_key("title"));
    }

    fn review(new_skill: bool, shown: &str) -> SkillReview {
        SkillReview {
            domain: "python".into(),
            skill_id: "mem:skill:gen:python-local".into(),
            new_skill,
            description: String::new(),
            shown: shown.into(),
            added: 1,
            removed: 0,
            rules: json!({}),
            created_at: 0.0,
            body_sha: String::new(),
            stale: false,
        }
    }

    #[test]
    fn the_skill_question_says_what_changes_and_cuts_a_long_diff_short() {
        let short = skill_approval_message(&review(true, "- use boring queues"));
        assert_eq!(
            short,
            "An agent wants to create the \"python\" skill.\n1 line added, 0 removed.\n\n\
             The draft:\n- use boring queues\n\n\
             Accept to write it. Decline to leave things as they are."
        );

        let long = SkillReview {
            description: "Background work in Python".into(),
            added: 12,
            removed: 3,
            rules: json!({"do": 2, "dont": 1}),
            ..review(false, &"é".repeat(DIFF_PREVIEW_CHARS + 25))
        };
        let message = skill_approval_message(&long);
        assert!(
            message.starts_with(
                "An agent wants to change the \"python\" skill.\n12 lines added, 3 removed. \
                 Rules: 2 do, 1 dont.\nDescription: Background work in Python\n\nThe diff:\n"
            ),
            "{message}"
        );
        // Cut by characters, not bytes, and the rest is counted.
        assert_eq!(message.matches('é').count(), DIFF_PREVIEW_CHARS);
        assert!(
            message.contains("\n... and 25 more characters (see the Skills page"),
            "{message}"
        );
    }

    fn resolution(winner: Option<&str>, reason: Option<&str>, retire: Retire) -> ResolutionReview {
        ResolutionReview {
            request: ResolveRequest::new(
                "mem:episodic:01A",
                "mem:episodic:01B",
                if winner.is_some() {
                    "supersedes"
                } else {
                    "both_valid"
                },
                winner,
                reason,
                retire,
            )
            .unwrap(),
            content_a: "we deploy on fridays".into(),
            content_b: "é".repeat(450),
        }
    }

    #[test]
    fn the_contradiction_question_shows_both_sides_and_what_happens_to_the_loser() {
        let message = contradiction_approval_message(&resolution(
            Some("mem:episodic:01A"),
            Some("fridays are back"),
            Retire::Archive,
        ));
        assert!(
            message
                .contains("A (mem:episodic:01A):\nwe deploy on fridays\n\nB (mem:episodic:01B):\n"),
            "{message}"
        );
        // A long memory is cut at 400 characters and marked as cut.
        assert_eq!(message.matches('é').count(), 400);
        assert!(message.contains(&format!("{}...\n\nOutcome: supersedes", "é".repeat(3))));
        assert!(message.contains("\nCurrent: A (mem:episodic:01A)\nReason: fridays are back"));
        assert!(message.contains("\nThe out-of-date memory will be archived."));

        let other_side = contradiction_approval_message(&resolution(
            Some("mem:episodic:01B"),
            None,
            Retire::Deprioritise,
        ));
        assert!(other_side.contains("\nCurrent: B (mem:episodic:01B)\nReason: (none given)"));
        assert!(other_side.contains("\nThe out-of-date memory will be deprioritised."));

        let kept = contradiction_approval_message(&resolution(None, None, Retire::No));
        assert!(kept.contains("Outcome: both_valid\nReason: (none given)\n\nAccept to record it."));
        assert!(!kept.contains("Current:") && !kept.contains("out-of-date"));
    }

    fn resolve(arguments: Value) -> Result<ResolveRequest, String> {
        let parsed: CheckContradictions = serde_json::from_value(arguments).unwrap();
        resolve_request(&parsed).map_err(|e| match e {
            CallError::Invalid(message) => message,
            CallError::Internal(message) | CallError::UnknownTool(message) => {
                panic!("not the caller's mistake: {message}")
            }
        })
    }

    #[test]
    fn a_resolve_request_takes_retire_loser_as_a_flag_or_a_word() {
        let with = |retire: Value| {
            resolve(json!({
                "mode": "resolve", "key_a": " mem:episodic:01A ", "key_b": "mem:episodic:01B",
                "outcome": "supersedes", "winner": "mem:episodic:01B", "retire_loser": retire,
            }))
        };
        for (given, expected) in [
            (Value::Null, Retire::No),
            (json!(false), Retire::No),
            (json!(true), Retire::Deprioritise),
            (json!("deprioritise"), Retire::Deprioritise),
            (json!("Archive"), Retire::Archive),
        ] {
            let request = with(given.clone()).unwrap();
            assert_eq!(request.retire, expected, "{given}");
            assert_eq!(request.key_a, "mem:episodic:01A");
        }
        assert_eq!(
            with(json!("shred")).unwrap_err(),
            "Unknown retire_loser 'shred'. Use true, false, deprioritise or archive."
        );

        // Each missing piece is named, a blank one included.
        for (arguments, missing) in [
            (json!({}), "key_a"),
            (
                json!({"key_a": "  ", "key_b": "b", "outcome": "both_valid"}),
                "key_a",
            ),
            (json!({"key_a": "a", "outcome": "both_valid"}), "key_b"),
            (json!({"key_a": "a", "key_b": "b"}), "outcome"),
        ] {
            assert_eq!(
                resolve(arguments).unwrap_err(),
                format!("mode='resolve' needs {missing}.")
            );
        }
        assert!(
            resolve(json!({"key_a": "a", "key_b": "b", "outcome": "coin_toss"}))
                .unwrap_err()
                .contains("coin_toss")
        );
    }

    #[test]
    fn only_a_validation_failure_is_the_callers_to_read_as_is() {
        let invalid = CallError::from(EngineError::Invalid("Content cannot be empty".into()));
        assert!(matches!(invalid, CallError::Invalid(m) if m == "Content cannot be empty"));
        let broken = CallError::from(EngineError::Embedding("the model fell over".into()));
        assert!(
            matches!(broken, CallError::Internal(m) if m == "embedding failed: the model fell over")
        );
        let unreadable = CallError::from(EngineError::Io("disk full".into()));
        assert!(matches!(unreadable, CallError::Internal(m) if m == "disk full"));
    }
}
