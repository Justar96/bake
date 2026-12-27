//! The live port against a real [`AgentSession`] over `bake-ai`'s faux
//! provider: what the composer's requests do and the updates the view
//! receives, in order. Each test owns its session (in memory) and Tokio
//! runtime; waits are on received updates, never on time alone.

use std::sync::Arc;
use std::sync::mpsc::{self as std_mpsc, Receiver};
use std::time::Duration;

use bake_agent::{AgentTool, AgentToolResult};
use bake_ai::providers::faux::{
    FauxProvider, FauxProviderOptions, FauxResponseStep, faux_assistant_blocks,
    faux_assistant_message, faux_text, faux_tool_call,
};
use bake_ai::{ApiRegistry, StopReason};
use bake_coding_agent::agent_session::AgentSessionOptions;
use bake_coding_agent::auth_storage::AuthStorage;
use bake_coding_agent::model_registry::ModelRegistry;
use bake_coding_agent::model_registry::config::ModelConfig;
use bake_coding_agent::session::{NewSessionOptions, SessionManager};
use bake_coding_agent::settings::Settings;
use bake_coding_agent::system_prompt::SystemPromptOptions;
use bake_tui_view::paste::{Image, ImageData};
use bake_tui_view::runtime::{Pending, Prompt, Submission, Target};
use bake_tui_view::transcript::{CallState, InvokedSkill};
use serde_json::json;
use tokio::sync::Notify;

use super::*;

/// How long a test waits for an update before failing.
const PATIENCE: Duration = Duration::from_secs(20);

struct Harness {
    runtime: tokio::runtime::Runtime,
    faux: Arc<FauxProvider>,
    port: Option<LivePort>,
    updates: Receiver<RuntimeUpdate>,
}

fn harness(tools: Vec<Arc<AgentTool>>, prompts: Vec<(String, Vec<ImageContent>)>) -> Harness {
    harness_with_key(tools, prompts, Some("test-key"))
}

fn harness_with_key(
    tools: Vec<Arc<AgentTool>>,
    prompts: Vec<(String, Vec<ImageContent>)>,
    key: Option<&str>,
) -> Harness {
    let (runtime, faux, live) = setup(tools, prompts, key);
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    Harness {
        runtime,
        faux,
        port: Some(port),
        updates,
    }
}

fn setup(
    tools: Vec<Arc<AgentTool>>,
    prompts: Vec<(String, Vec<ImageContent>)>,
    key: Option<&str>,
) -> (tokio::runtime::Runtime, Arc<FauxProvider>, LiveSession) {
    let manager = SessionManager::in_memory(Some("/tmp"), NewSessionOptions::default(), Vec::new())
        .expect("session");
    setup_with(manager, tools, prompts, key)
}

/// [`setup`] over `manager`.
fn setup_with(
    manager: SessionManager,
    tools: Vec<Arc<AgentTool>>,
    prompts: Vec<(String, Vec<ImageContent>)>,
    key: Option<&str>,
) -> (tokio::runtime::Runtime, Arc<FauxProvider>, LiveSession) {
    let runtime = test_runtime();
    let faux = faux(key);
    let live = live_session(&runtime, &faux, manager, tools, prompts);
    (runtime, faux.provider, live)
}

fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
}

/// A live session on `faux` over `manager`, with `prompts` from the
/// command line.
fn live_session(
    runtime: &tokio::runtime::Runtime,
    faux: &Faux,
    manager: SessionManager,
    tools: Vec<Arc<AgentTool>>,
    prompts: Vec<(String, Vec<ImageContent>)>,
) -> LiveSession {
    let session = runtime
        .block_on(faux_session(faux, manager, tools))
        .expect("agent session");
    LiveSession {
        session,
        runtime: runtime.handle().clone(),
        prompts,
        banner: None,
        notes: Vec::new(),
        update_check: None,
        approvals: None,
        home: None,
        factory: None,
        resume: false,
        offline: false,
        commit_gate: None,
        gh: None,
    }
}

/// The faux provider and the registry that routes `faux/faux-1` and
/// `faux/faux-2` to it, with `key` as the provider's API key.
#[derive(Clone)]
struct Faux {
    provider: Arc<FauxProvider>,
    apis: Arc<ApiRegistry>,
    registry: Arc<ModelRegistry>,
}

fn faux(key: Option<&str>) -> Faux {
    let provider = Arc::new(FauxProvider::new(FauxProviderOptions::default()));
    let apis = Arc::new(ApiRegistry::new());
    apis.register(provider.clone());
    let mut registry = ModelRegistry::new(
        ModelConfig::from_value(json!({}), "models.json"),
        AuthStorage::empty(),
    );
    registry
        .add_provider_config(
            "faux",
            json!({
                "baseUrl": "http://127.0.0.1:9/unused",
                "api": provider.model().api,
                "models": [
                    { "id": "faux-1", "contextWindow": 1000 },
                    { "id": "faux-2", "contextWindow": 1000, "reasoning": true },
                ],
            }),
            key.map(str::to_owned),
        )
        .expect("faux provider");
    Faux {
        provider,
        apis,
        registry: Arc::new(registry),
    }
}

/// A session on `faux/faux-1` over `manager` with `tools` active.
async fn faux_session(
    faux: &Faux,
    manager: SessionManager,
    tools: Vec<Arc<AgentTool>>,
) -> Result<AgentSession, String> {
    let active: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    AgentSession::create(AgentSessionOptions {
        session: manager,
        model: faux.registry.model("faux", "faux-1"),
        registry: Arc::clone(&faux.registry).into(),
        settings_store: None,
        selection: None,
        apis: Arc::clone(&faux.apis),
        settings: Settings::default(),
        thinking_level: None,
        tools,
        active_tool_names: active,
        tool_prompts: Vec::new(),
        system_prompt: SystemPromptOptions::new("/tmp"),
        docs_command: "bake docs".into(),
        plugins: bake_coding_agent::plugins::PluginRegistry::default(),
        work: None,
        jobs: None,
    })
    .await
    .map_err(|error| error.to_string())
}

impl Harness {
    fn port(&self) -> &LivePort {
        self.port.as_ref().expect("port")
    }

    fn submit(&self, submission: Submission) {
        self.port().request(Request::Submit(submission.into()));
    }

    fn submit_id(&self, id: u64, submission: Submission) {
        self.port().request(Request::Submit(Prompt {
            id,
            submission,
            images: Vec::new(),
        }));
    }

    /// Every update up to and including the first that `last` accepts.
    fn until(&self, last: impl Fn(&RuntimeUpdate) -> bool) -> Vec<RuntimeUpdate> {
        let mut seen = Vec::new();
        loop {
            let update = self
                .updates
                .recv_timeout(PATIENCE)
                .unwrap_or_else(|_| panic!("no matching update; saw {seen:#?}"));
            let done = last(&update);
            seen.push(update);
            if done {
                return seen;
            }
        }
    }

    /// Waits until the provider has taken `count` requests.
    fn wait_for_requests(&self, count: u64) {
        let deadline = std::time::Instant::now() + PATIENCE;
        while self.faux.call_count() < count {
            assert!(
                std::time::Instant::now() < deadline,
                "the request never started"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn until_turn_end(&self) -> Vec<RuntimeUpdate> {
        self.until(|update| matches!(update, RuntimeUpdate::TurnEnded(_)))
    }

    /// Stops the port, which shuts the session down, then checks that no
    /// update arrives afterwards.
    fn stop(mut self) {
        self.port.take().expect("port").stop().expect("stop");
        while let Ok(update) = self.updates.try_recv() {
            assert!(
                !matches!(update, RuntimeUpdate::TurnStarted { .. }),
                "a turn started during shutdown"
            );
        }
        drop(self.runtime);
    }
}

fn committed(updates: &[RuntimeUpdate]) -> Vec<Row> {
    updates
        .iter()
        .filter_map(|update| match update {
            RuntimeUpdate::Commit(rows) => Some(rows.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn echo_tool() -> Arc<AgentTool> {
    Arc::new(AgentTool::new(
        "echo",
        "Echo",
        "Echoes",
        json!({"type": "object", "properties": {}}),
        |_, _, _, _, _ctx| Box::pin(async { Ok(AgentToolResult::text("echoed\nline two")) }),
    ))
}

#[test]
fn a_prompt_streams_its_answer_commits_it_once_and_reports_the_status() {
    let h = harness(Vec::new(), Vec::new());
    let first = h.until(|update| matches!(update, RuntimeUpdate::Status(_)));
    // An empty session uses none of the window, as Pi's footer reads.
    assert_eq!(
        first,
        [RuntimeUpdate::Status(SessionStatus {
            model: Some("faux/faux-1".into()),
            thinking: None,
            context: Some(ContextUsage {
                used: Some(0),
                window: 1000,
            }),
            // The default reserve is larger than the faux model's window,
            // so automatic compaction starts at once.
            auto_compact: Some(AutoCompact::At(0)),
            name: None,
            ..SessionStatus::default()
        })]
    );
    h.faux
        .set_responses(vec![faux_assistant_message("Hello there.").into()]);
    h.submit(Submission::FollowUp("hi".into()));
    let updates = h.until_turn_end();
    assert!(matches!(
        updates
            .iter()
            .find(|u| !matches!(u, RuntimeUpdate::Pending(_))),
        Some(RuntimeUpdate::TurnStarted { .. })
    ));
    assert_eq!(
        committed(&updates),
        [Row::User("hi".into()), Row::Answer("Hello there.".into())]
    );
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Completed))
    );
    // A second prompt is a new turn in the same session.
    h.faux
        .set_responses(vec![faux_assistant_message("Again.").into()]);
    h.submit(Submission::FollowUp("more".into()));
    let updates = h.until_turn_end();
    assert_eq!(
        committed(&updates),
        [Row::User("more".into()), Row::Answer("Again.".into())]
    );
    h.stop();
}

/// The status line follows the context while a turn runs: the response
/// that asks for a tool reports its usage before the tool returns.
#[test]
fn the_status_line_reads_the_context_again_while_a_turn_runs() {
    let gate = Arc::new(Notify::new());
    let h = harness(vec![gate_tool(&gate)], Vec::new());
    h.until(|update| matches!(update, RuntimeUpdate::Status(_)));
    h.faux.set_responses(vec![
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some("call-1"))],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message("opened").into(),
    ]);
    h.submit(Submission::FollowUp("open it".into()));
    let session = h.port().test_session.upgrade().expect("live session");
    // Once the tool runs, the gate holds the turn and its context stays
    // put; the refresh may come before or after the phase.
    let mut seen = h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    let usage = session.context_usage().expect("usage");
    assert!(usage.tokens.is_some_and(|tokens| tokens > 0), "{usage:?}");
    let measured = RuntimeUpdate::Status(SessionStatus {
        model: Some("faux/faux-1".into()),
        thinking: None,
        context: Some(ContextUsage {
            used: usage.tokens,
            window: 1000,
        }),
        auto_compact: Some(AutoCompact::At(0)),
        name: None,
        ..SessionStatus::default()
    });
    if !seen.contains(&measured) {
        seen = h.until(|update| update == &measured);
    }
    assert!(
        !seen
            .iter()
            .any(|update| matches!(update, RuntimeUpdate::TurnEnded(_)))
    );
    drop(session);
    gate.notify_one();
    h.until_turn_end();
    h.stop();
}

/// A background job that settles while the session is idle opens a turn
/// of its own: the notice shows as the job's card, and the model's answer
/// follows it.
#[test]
fn an_idle_job_notice_opens_a_turn_that_shows_it() {
    let (runtime, faux, live) = setup(Vec::new(), Vec::new(), Some("test-key"));
    let jobs = live.session.jobs().clone();
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    let h = Harness {
        runtime,
        faux,
        port: Some(port),
        updates,
    };
    h.until(|update| matches!(update, RuntimeUpdate::Status(_)));
    h.faux
        .set_responses(vec![faux_assistant_message("Noted.").into()]);
    let _guard = h.runtime.enter();
    jobs.start(
        bake_coding_agent::jobs::JobSpec {
            kind: "bash",
            label: "make".into(),
            output: bake_coding_agent::jobs::OutputMode::Stream,
        },
        |_| async { bake_coding_agent::jobs::JobOutcome::completed("exit code: 0") },
    )
    .expect("admitted");
    let updates = h.until_turn_end();
    assert_eq!(
        committed(&updates),
        [
            Row::Call {
                tool: "Bash".into(),
                argument: "make".into(),
                fields: Vec::new(),
                id: Some("bash-1".into()),
                state: CallState::Done,
                summary: Some("exit 0".into()),
                output: Vec::new(),
                full_output_path: None,
            },
            Row::Answer("Noted.".into()),
        ]
    );
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Completed))
    );
    assert_eq!(h.faux.call_count(), 1);
    drop(_guard);
    h.stop();
}

#[test]
fn a_tool_call_runs_and_settles_in_the_turn_it_belongs_to() {
    let h = harness(vec![echo_tool()], Vec::new());
    h.faux.set_responses(vec![
        faux_assistant_blocks(
            vec![
                faux_text("Calling."),
                faux_tool_call("echo", json!({}), Some("call-1")),
            ],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message("Done.").into(),
    ]);
    h.submit(Submission::FollowUp("use the tool".into()));
    let updates = h.until_turn_end();
    // The call shows running while the tool runs, then settles.
    assert!(updates.iter().any(|update| matches!(
        update,
        RuntimeUpdate::Live(rows) if rows.iter().any(|row| matches!(row, Row::Call { state: CallState::Running, .. }))
    )));
    assert!(updates.contains(&RuntimeUpdate::Phase("echo".into())));
    assert_eq!(
        committed(&updates),
        [
            Row::User("use the tool".into()),
            Row::Answer("Calling.".into()),
            Row::Call {
                tool: "Echo".into(),
                argument: String::new(),
                fields: Vec::new(),
                id: None,
                state: CallState::Done,
                summary: None,
                output: vec!["echoed".into(), "line two".into()],
                full_output_path: None,
            },
            Row::Answer("Done.".into()),
        ]
    );
    h.stop();
}

#[test]
fn command_line_prompts_run_in_order_and_wait_in_the_panel() {
    let h = harness(
        Vec::new(),
        vec![("first".into(), Vec::new()), ("second".into(), Vec::new())],
    );
    h.faux.set_responses(vec![
        faux_assistant_message("one").into(),
        faux_assistant_message("two").into(),
    ]);
    let updates = h.until_turn_end();
    assert!(updates.contains(&RuntimeUpdate::Pending(vec![Pending {
        text: "second".into(),
        target: Target::NextTurn,
    }])));
    assert_eq!(
        committed(&updates),
        [Row::User("first".into()), Row::Answer("one".into())]
    );
    let updates = h.until_turn_end();
    assert_eq!(
        committed(&updates),
        [Row::User("second".into()), Row::Answer("two".into())]
    );
    h.stop();
}

/// A response that waits for `gate`, or for its request to be aborted,
/// before answering `text`.
fn gated(gate: &Arc<Notify>, text: &'static str) -> FauxResponseStep {
    let gate = Arc::clone(gate);
    FauxResponseStep::Factory(Arc::new(move |_, options, _, _| {
        let gate = Arc::clone(&gate);
        let signal = options.base.signal.clone();
        Box::pin(async move {
            match signal {
                Some(signal) => tokio::select! {
                    () = gate.notified() => {}
                    () = signal.cancelled() => {}
                },
                None => gate.notified().await,
            }
            Ok(faux_assistant_message(text))
        })
    }))
}

/// A tool that runs until `gate` opens.
fn gate_tool(gate: &Arc<Notify>) -> Arc<AgentTool> {
    let gate = Arc::clone(gate);
    Arc::new(AgentTool::new(
        "gate",
        "Gate",
        "Waits",
        json!({"type": "object", "properties": {}}),
        move |_, _, signal, _, _ctx| {
            let gate = Arc::clone(&gate);
            Box::pin(async move {
                match signal {
                    Some(signal) => tokio::select! {
                        () = gate.notified() => Ok(AgentToolResult::text("opened")),
                        () = signal.cancelled() => Err("cancelled".into()),
                    },
                    None => {
                        gate.notified().await;
                        Ok(AgentToolResult::text("opened"))
                    }
                }
            })
        },
    ))
}

#[test]
fn a_steer_joins_the_running_turn_at_its_next_step_and_leaves_the_panel() {
    let gate = Arc::new(Notify::new());
    let h = harness(vec![gate_tool(&gate)], Vec::new());
    h.faux.set_responses(vec![
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some("call-1"))],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message("steered").into(),
    ]);
    h.submit(Submission::FollowUp("start".into()));
    h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    h.submit(Submission::Steer("turn left".into()));
    h.until(|update| {
        update
            == &RuntimeUpdate::Pending(vec![Pending {
                text: "turn left".into(),
                target: Target::NextStep,
            }])
    });
    gate.notify_one();
    let updates = h.until_turn_end();
    assert!(updates.contains(&RuntimeUpdate::Pending(Vec::new())));
    let rows = committed(&updates);
    assert!(
        matches!(&rows[..], [Row::Call { state: CallState::Done, .. }, Row::User(steer), Row::Answer(answer)]
            if steer == "turn left" && answer == "steered"),
        "{rows:#?}"
    );
    h.stop();
}

#[test]
fn a_cancel_during_a_tool_returns_waiting_prompts_to_the_draft_and_interrupts_the_turn() {
    let gate = Arc::new(Notify::new());
    let h = harness(vec![gate_tool(&gate)], Vec::new());
    h.faux.set_responses(vec![
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some("call-1"))],
            StopReason::ToolUse,
        )
        .into(),
    ]);
    h.submit(Submission::FollowUp("long".into()));
    h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    h.submit(Submission::Steer("queued".into()));
    h.until(|update| matches!(update, RuntimeUpdate::Pending(items) if !items.is_empty()));
    h.port().request(Request::Cancel);
    let updates = h.until_turn_end();
    assert!(updates.contains(&RuntimeUpdate::Returned(vec!["queued".into()])));
    assert!(
        committed(&updates).iter().any(|row| matches!(
            row,
            Row::Call {
                state: CallState::Failed,
                ..
            }
        )),
        "{updates:#?}"
    );
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Interrupted))
    );
    // The dropped steer does not run afterwards.
    h.faux
        .set_responses(vec![faux_assistant_message("fresh").into()]);
    h.submit(Submission::FollowUp("next".into()));
    let updates = h.until_turn_end();
    assert_eq!(
        committed(&updates),
        [Row::User("next".into()), Row::Answer("fresh".into())]
    );
    h.stop();
}

#[test]
fn cancellation_after_a_tool_is_interrupted_without_an_aborted_assistant_message() {
    let gate = Arc::new(Notify::new());
    let h = harness(vec![gate_tool(&gate)], Vec::new());
    let session = h.port().test_session.upgrade().expect("live session");
    let weak = Arc::downgrade(&session);
    let subscription = session.subscribe(move |event| {
        if matches!(
            event,
            bake_coding_agent::agent_session::SessionEvent::Agent(
                bake_agent::AgentEvent::ToolExecutionEnd { .. }
            )
        ) {
            weak.upgrade().expect("live session").agent().abort();
        }
    });
    h.faux.set_responses(vec![
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some("call-1"))],
            StopReason::ToolUse,
        )
        .into(),
    ]);
    h.submit(Submission::FollowUp("run the tool".into()));
    h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    gate.notify_one();
    let updates = h.until_turn_end();
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Interrupted))
    );
    assert!(committed(&updates).iter().any(|row| matches!(
        row,
        Row::Call {
            state: CallState::Done,
            ..
        }
    )));
    assert_eq!(h.faux.call_count(), 1);
    assert!(session.messages().iter().all(|message| {
        message
            .as_assistant()
            .is_none_or(|assistant| assistant.stop_reason != StopReason::Aborted)
    }));
    subscription.unsubscribe();
    drop(session);
    h.stop();
}

#[test]
fn a_cancel_while_the_response_streams_interrupts_it() {
    let h = harness(Vec::new(), Vec::new());
    let gate = Arc::new(Notify::new());
    h.faux.set_responses(vec![gated(&gate, "never")]);
    h.submit(Submission::FollowUp("long".into()));
    h.until(|update| matches!(update, RuntimeUpdate::Commit(rows) if rows == &[Row::User("long".into())]));
    h.wait_for_requests(1);
    h.port().request(Request::Cancel);
    let updates = h.until_turn_end();
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Interrupted))
    );
    h.stop();
}

#[test]
fn quitting_mid_turn_shuts_the_session_down_before_stop_returns() {
    let h = harness(Vec::new(), Vec::new());
    let gate = Arc::new(Notify::new());
    h.faux.set_responses(vec![gated(&gate, "never")]);
    h.submit(Submission::FollowUp("long".into()));
    h.until(|update| matches!(update, RuntimeUpdate::Commit(rows) if rows == &[Row::User("long".into())]));
    // `stop` returns only after the session's shutdown, and no turn
    // starts or ends after it.
    h.stop();
}

#[test]
fn unknown_commands_are_refused_and_the_draft_comes_back() {
    let h = harness(Vec::new(), Vec::new());
    h.until(|update| matches!(update, RuntimeUpdate::Status(_)));
    for (id, word) in (1..).zip(["help", "clear", "frobnicate"]) {
        h.submit_id(id, Submission::FollowUp(format!("/{word} gpt")));
        let updates = h.until(|update| matches!(update, RuntimeUpdate::Refused { .. }));
        let expected = driver::unknown_command(word);
        assert!(
            matches!(
                updates.last(),
                Some(RuntimeUpdate::Refused { id: refused, reason }) if *refused == id && *reason == expected
            ),
            "{updates:#?}"
        );
        assert!(!updates.iter().any(|u| matches!(
            u,
            RuntimeUpdate::TurnStarted { .. } | RuntimeUpdate::Commit(_)
        )));
    }
    assert_eq!(h.faux.call_count(), 0);
    h.stop();
}

/// A started port over a session with the `review` prompt template, whose
/// command line gave `prompts`.
fn harness_with_review_template(prompts: &[&str]) -> Harness {
    let (runtime, faux, mut live) = setup(
        Vec::new(),
        prompts
            .iter()
            .map(|text| ((*text).to_owned(), Vec::new()))
            .collect(),
        Some("test-key"),
    );
    live.session
        .set_prompt_templates(vec![bake_coding_agent::prompt_templates::PromptTemplate {
            name: "review".into(),
            description: "Review".into(),
            argument_hint: None,
            content: "Review $1 carefully.".into(),
            source: "path".into(),
            file_path: "/tmp/review.md".into(),
        }]);
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    Harness {
        runtime,
        faux,
        port: Some(port),
        updates,
    }
}

/// On the interactive command line, unknown command-like words and a command
/// that runs only from the composer never reach the session. Their texts go
/// into the draft together, in order, with the first one's reason; the prompt
/// after them still runs.
#[test]
fn command_line_commands_are_refused_into_the_draft_and_the_rest_run() {
    let h = harness_with_review_template(&["/goal ship it", "/frobnicate now", "/model", "hello"]);
    h.faux
        .set_responses(vec![faux_assistant_message("Hi.").into()]);
    let updates = h.until_turn_end();
    let declined: Vec<&RuntimeUpdate> = updates
        .iter()
        .filter(|u| matches!(u, RuntimeUpdate::Declined { .. }))
        .collect();
    assert_eq!(
        declined,
        [&RuntimeUpdate::Declined {
            texts: vec![
                "/goal ship it".into(),
                "/frobnicate now".into(),
                "/model".into()
            ],
            reason: driver::unknown_command("goal"),
        }],
        "{updates:#?}"
    );
    // Only the plain prompt started a turn, after the refusal.
    let starts = updates
        .iter()
        .filter(|u| matches!(u, RuntimeUpdate::TurnStarted { .. }))
        .count();
    assert_eq!(starts, 1, "{updates:#?}");
    let declined_at = updates
        .iter()
        .position(|u| matches!(u, RuntimeUpdate::Declined { .. }));
    let started_at = updates
        .iter()
        .position(|u| matches!(u, RuntimeUpdate::TurnStarted { .. }));
    assert!(declined_at < started_at, "{updates:#?}");
    assert_eq!(
        committed(&updates),
        [Row::User("hello".into()), Row::Answer("Hi.".into())]
    );
    assert_eq!(h.faux.call_count(), 1);
    h.stop();
}

/// A command-line prompt that names a template or `/skill:name`, or starts
/// with a path, goes to the session as the composer's does.
#[test]
fn command_line_templates_skills_and_paths_still_run() {
    let h = harness_with_review_template(&[
        "/review src",
        "/skill:missing go",
        "/home/me/notes.txt is broken",
    ]);
    h.faux.set_responses(vec![
        faux_assistant_message("one").into(),
        faux_assistant_message("two").into(),
        faux_assistant_message("three").into(),
    ]);
    let mut updates = Vec::new();
    for _ in 0..3 {
        updates.extend(h.until_turn_end());
    }
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, RuntimeUpdate::Declined { .. })),
        "{updates:#?}"
    );
    let users: Vec<Row> = committed(&updates)
        .into_iter()
        .filter(|row| matches!(row, Row::User(_)))
        .collect();
    assert_eq!(
        users,
        [
            // The session expanded the template.
            Row::User("Review src carefully.".into()),
            Row::User("/skill:missing go".into()),
            Row::User("/home/me/notes.txt is broken".into()),
        ]
    );
    assert_eq!(h.faux.call_count(), 3);
    h.stop();
}

#[test]
fn a_command_line_command_bake_runs_is_kept_for_the_composer() {
    assert_eq!(
        driver::command_line_refusal("/model faux", &[]),
        Some("/model runs only from the composer; press Enter to run it from your draft.".into())
    );
    assert_eq!(
        driver::command_line_refusal("/help", &[]),
        Some(driver::unknown_command("help"))
    );
    let templates = ["review".to_owned()];
    assert_eq!(driver::command_line_refusal("/review x", &templates), None);
    assert_eq!(driver::command_line_refusal("plain", &templates), None);
}

#[test]
fn a_prompt_without_an_api_key_is_refused_before_the_agent_takes_it() {
    let h = harness_with_key(Vec::new(), Vec::new(), None);
    h.submit_id(9, Submission::FollowUp("hello".into()));
    let updates = h.until_turn_end();
    assert!(
        updates.iter().any(|u| matches!(
            u,
            RuntimeUpdate::Refused { id: 9, reason } if reason.starts_with("No API key found")
        )),
        "{updates:#?}"
    );
    assert!(committed(&updates).is_empty(), "{updates:#?}");
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Failed))
    );
    h.stop();
}

#[test]
fn a_prompt_sent_after_a_cancel_waits_for_its_own_turn_and_the_abort() {
    let h = harness(Vec::new(), Vec::new());
    let gate = Arc::new(Notify::new());
    h.faux.set_responses(vec![
        gated(&gate, "never"),
        faux_assistant_message("second turn").into(),
    ]);
    h.submit_id(1, Submission::FollowUp("long".into()));
    h.until(|update| update == &RuntimeUpdate::Admitted(1));
    h.wait_for_requests(1);
    h.port().request(Request::Cancel);
    // Sent before the cancelled turn ended, as a steer would be.
    h.submit_id(2, Submission::Steer("after".into()));
    let updates = h.until_turn_end();
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Interrupted))
    );
    assert!(!updates.contains(&RuntimeUpdate::Admitted(2)));
    // It runs as the next turn, which the earlier abort does not stop.
    let updates = h.until_turn_end();
    assert!(
        updates.contains(&RuntimeUpdate::Admitted(2)),
        "{updates:#?}"
    );
    assert_eq!(
        committed(&updates),
        [Row::User("after".into()), Row::Answer("second turn".into())]
    );
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Completed))
    );
    h.stop();
}

#[test]
fn a_prompt_the_session_refuses_returns_to_the_draft_with_its_error() {
    let h = harness(Vec::new(), Vec::new());
    // A provider failure is admitted: the prompt is in the transcript and
    // the turn fails with the error.
    h.faux
        .set_responses(vec![FauxResponseStep::from_fn(|_, _, _, _| {
            Err("provider exploded".into())
        })]);
    h.submit(Submission::FollowUp("boom".into()));
    let updates = h.until_turn_end();
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Failed))
    );
    assert_eq!(
        committed(&updates)
            .iter()
            .filter(
                |row| matches!(row, Row::Error(message) if message.contains("provider exploded"))
            )
            .count(),
        1,
        "{updates:#?}"
    );
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, RuntimeUpdate::Returned(_)))
    );
    h.stop();
}

#[test]
fn images_go_with_an_idle_prompt() {
    let h = harness(Vec::new(), Vec::new());
    let seen = Arc::new(std::sync::Mutex::new(0usize));
    let count = Arc::clone(&seen);
    h.faux
        .set_responses(vec![FauxResponseStep::from_fn(move |context, _, _, _| {
            let images = context
                .messages()
                .iter()
                .filter_map(|message| match message {
                    bake_ai::Message::User(user) => Some(user),
                    _ => None,
                })
                .flat_map(|user| match &user.content {
                    bake_ai::UserContent::Blocks(blocks) => blocks.clone(),
                    bake_ai::UserContent::Text(_) => Vec::new(),
                })
                .filter(|block| matches!(block, bake_ai::UserContentBlock::Image(_)))
                .count();
            *count.lock().unwrap() = images;
            Ok(faux_assistant_message("I see it."))
        })]);
    // A 1×1 PNG.
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
    )
    .expect("png");
    h.port().request(Request::Submit(Prompt {
        id: 3,
        submission: Submission::FollowUp("look [Image #1]".into()),
        images: vec![Image {
            name: "dot.png".into(),
            media_type: "image/png",
            bytes: png.len() as u64,
            size: Some((1, 1)),
            data: ImageData::new(png),
        }],
    }));
    let updates = h.until_turn_end();
    assert_eq!(*seen.lock().unwrap(), 1);
    assert_eq!(
        committed(&updates)[0],
        Row::User("look [Image #1] (+1 image)".into())
    );
    h.stop();
}

#[test]
fn a_port_that_never_began_runs_nothing_and_shuts_the_session_down() {
    let (runtime, faux, live) = setup(Vec::new(), vec![("hello".into(), Vec::new())], Some("k"));
    let (sender, updates) = std_mpsc::channel();
    let port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.stop().expect("stop");
    assert_eq!(faux.call_count(), 0);
    assert_eq!(updates.try_iter().count(), 0);
    drop(runtime);
}

#[test]
fn a_loop_that_stops_taking_updates_stops_the_driver() {
    let (runtime, faux, live) = setup(Vec::new(), Vec::new(), Some("k"));
    let gate = Arc::new(Notify::new());
    faux.set_responses(vec![gated(&gate, "never")]);
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    port.request(Request::Submit(Submission::FollowUp("long".into()).into()));
    let deadline = std::time::Instant::now() + PATIENCE;
    while faux.call_count() < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the request never started"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(updates);
    // The next update fails to send; the driver shuts the session down,
    // ending the held request, with the port still open.
    port.request(Request::Cancel);
    assert!(port.ended_within(PATIENCE), "the driver kept running");
    port.stop().expect("stop");
    drop(runtime);
}

#[test]
fn a_driver_panic_still_shuts_the_session_down_and_is_reported() {
    let (runtime, faux, live) = setup(Vec::new(), vec![("hello".into(), Vec::new())], Some("k"));
    faux.set_responses(vec![faux_assistant_message("never").into()]);
    let mut port = LivePort::start(live, |update| {
        assert!(!matches!(update, RuntimeUpdate::Status(_)), "a driver bug");
        true
    });
    port.begin();
    let error = port.stop().expect_err("the panic is reported");
    assert!(error.to_string().contains("driver failed"), "{error}");
    assert_eq!(faux.call_count(), 0);
    drop(runtime);
}

#[test]
fn commands_are_refused_but_skills_templates_and_paths_are_not() {
    let templates = ["review".to_owned()];
    assert!(refused_command("/quit", &templates).is_some_and(|r| r.contains("not a command")));
    assert!(refused_command("  /copy x", &templates).is_some());
    assert!(
        refused_command("/clear ship it", &templates).is_some_and(|r| r.contains("not a command"))
    );
    assert!(
        refused_command("/frobnicate ship it", &templates)
            .is_some_and(|r| r.contains("not a command"))
    );
    // A word with `-` or `_` after its first letter is still command-like.
    for word in ["/snake_case x", "/kebab-case x"] {
        assert!(
            refused_command(word, &templates).is_some_and(|r| r.contains("not a command")),
            "{word}"
        );
    }
    assert_eq!(refused_command("/review src", &templates), None);
    assert_eq!(refused_command("/skill:review src", &templates), None);
    assert_eq!(
        refused_command("/home/me/notes.txt is broken", &templates),
        None
    );
    assert_eq!(refused_command("plain", &templates), None);
}

// ---- Approvals ----
//
// The session's real sandboxed `write` tool under a read-only session asks
// the broker to escalate to workspace-write; what the view answers decides
// whether the file appears.

use bake_coding_agent::permissions::{
    ApprovalBroker, ApprovalPolicy, StandingPermissions, ToolPermissions,
    fs::create_sandboxed_write_tool_definition,
};
use bake_sandbox::SandboxMode;
use bake_sandbox::provider::UnavailableProvider;
use bake_tui_view::runtime::{Approval, ApprovalAnswer};

/// A project directory this test alone owns, removed when dropped.
struct Project(std::path::PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "bake-tui-approval-{name}-{}-{}",
            std::process::id(),
            bake_ai::now_ms()
        ));
        std::fs::create_dir(&dir).expect("a fresh project directory");
        Self(dir)
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A started port whose `write` tool asks `broker` under `policy`.
fn approval_harness(project: &Project, policy: ApprovalPolicy) -> (Harness, ApprovalBroker) {
    let broker = ApprovalBroker::new();
    let permissions = ToolPermissions::new(
        Arc::new(StandingPermissions::new(
            SandboxMode::ReadOnly,
            policy,
            "custom",
            &project.0,
            None,
        )),
        Arc::new(broker.clone()),
        Arc::new(UnavailableProvider::new(None)),
    );
    let write = Arc::new(create_sandboxed_write_tool_definition(&project.0, &permissions).tool);
    let (runtime, faux, mut live) = setup(vec![write], Vec::new(), Some("test-key"));
    live.approvals = Some(broker.clone());
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    let harness = Harness {
        runtime,
        faux,
        port: Some(port),
        updates,
    };
    (harness, broker)
}

/// A write of `name` that asks to escalate, as call `call_id`.
fn escalating_write(project: &Project, name: &str, call_id: &str) -> FauxResponseStep {
    faux_assistant_blocks(
        vec![faux_tool_call(
            "write",
            json!({
                "path": project.file(name).to_string_lossy(),
                "content": format!("{name} body"),
                "sandbox_permissions": "workspace-write",
                "justification": format!("create {name}"),
            }),
            Some(call_id),
        )],
        StopReason::ToolUse,
    )
    .into()
}

impl Harness {
    /// Waits for the queue to list exactly one request, and returns it.
    fn displayed(&self) -> Approval {
        let updates = self
            .until(|update| matches!(update, RuntimeUpdate::Approvals(queue) if queue.len() == 1));
        let Some(RuntimeUpdate::Approvals(queue)) = updates.last() else {
            unreachable!()
        };
        queue[0].clone()
    }

    fn answer(&self, generation: u64, answer: ApprovalAnswer) {
        self.port().request(Request::Answer { generation, answer });
    }
}

fn committed_text(updates: &[RuntimeUpdate]) -> String {
    format!("{:?}", committed(updates))
}

#[test]
fn an_approval_shows_the_call_and_allows_only_that_call_once() {
    let project = Project::new("once");
    let (h, broker) = approval_harness(&project, ApprovalPolicy::Ask);
    // Two escalating writes with the same call id, one after the other.
    h.faux.set_responses(vec![
        escalating_write(&project, "first.txt", "dup"),
        escalating_write(&project, "second.txt", "dup"),
        faux_assistant_message("Done.").into(),
    ]);
    h.submit(Submission::FollowUp("write two files".into()));
    let first = h.displayed();
    assert_eq!(
        (first.tool.as_str(), first.call_id.as_str()),
        ("write", "dup")
    );
    assert_eq!(
        first.reason,
        "escalate sandbox to workspace-write: create first.txt"
    );
    // The path shows first, the access in words; the other arguments show
    // what would run, and the escalation pair is the reason.
    assert_eq!(
        first.target,
        Some(project.file("first.txt").display().to_string())
    );
    assert_eq!(
        first.access.as_deref(),
        Some("change files in the workspace")
    );
    assert_eq!(first.arguments, "content: first.txt body");
    assert!(
        !project.file("first.txt").exists(),
        "the write ran before its answer"
    );
    // A stale or unknown generation settles nothing.
    h.answer(first.generation + 100, ApprovalAnswer::AllowOnce);
    assert_eq!(broker.pending().len(), 1);
    h.answer(first.generation, ApprovalAnswer::AllowOnce);
    let second = h.displayed();
    assert_eq!(second.call_id, "dup");
    assert_ne!(second.generation, first.generation);
    assert_eq!(
        std::fs::read_to_string(project.file("first.txt")).unwrap(),
        "first.txt body"
    );
    // The first prompt's answer, sent again, cannot approve the second.
    h.answer(first.generation, ApprovalAnswer::AllowOnce);
    assert_eq!(broker.pending()[0].generation, second.generation);
    h.answer(second.generation, ApprovalAnswer::Reject);
    let updates = h.until_turn_end();
    assert!(!project.file("second.txt").exists(), "a rejected write ran");
    assert!(
        committed_text(&updates)
            .contains("the user rejected escalating this operation to \\\"workspace-write\\\""),
        "{updates:#?}"
    );
    h.stop();
    assert!(broker.is_closed());
}

// Bake: an approval answered with full access switches the session in the
// middle of its turn, and the status line says so while the turn still runs.
#[test]
fn a_full_access_answer_shows_on_the_status_line_during_the_turn() {
    use bake_coding_agent::permissions::{LivePermission, PresetTable};
    let project = Project::new("full");
    let broker = ApprovalBroker::new();
    let standing = Arc::new(
        StandingPermissions::new(
            SandboxMode::ReadOnly,
            ApprovalPolicy::Ask,
            "custom",
            &project.0,
            None,
        )
        .with_full_access_preset(Some("danger-full-access".into())),
    );
    let permissions = ToolPermissions::new(
        Arc::clone(&standing),
        Arc::new(broker.clone()),
        Arc::new(UnavailableProvider::new(None)),
    );
    let write = Arc::new(create_sandboxed_write_tool_definition(&project.0, &permissions).tool);
    let gate = Arc::new(Notify::new());
    let (runtime, faux, mut live) =
        setup(vec![write, gate_tool(&gate)], Vec::new(), Some("test-key"));
    live.approvals = Some(broker);
    live.session.set_permission(LivePermission {
        table: PresetTable::default(),
        standing: Arc::clone(&standing),
        can_ask: true,
    });
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    let h = Harness {
        runtime,
        faux,
        port: Some(port),
        updates,
    };
    let shows = |update: &RuntimeUpdate, access| matches!(update, RuntimeUpdate::Status(status) if status.access == Some(access));
    h.until(|update| shows(update, Access::ReadOnly));
    h.faux.set_responses(vec![
        escalating_write(&project, "full.txt", "call-1"),
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some("call-2"))],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message("Done.").into(),
    ]);
    h.submit(Submission::FollowUp("write".into()));
    let shown = h.displayed();
    assert!(shown.full_access);
    h.answer(shown.generation, ApprovalAnswer::AllowFullAccess);
    // The gate holds the turn open, so its end is not what sends this.
    let seen = h.until(|update| shows(update, Access::Full));
    assert!(
        !seen
            .iter()
            .any(|update| matches!(update, RuntimeUpdate::TurnEnded(_)))
    );
    assert_eq!(standing.sandbox(), SandboxMode::DangerFullAccess);
    gate.notify_one();
    h.until_turn_end();
    h.stop();
}

#[test]
fn the_never_policy_rejects_without_showing_a_prompt() {
    let project = Project::new("never");
    let (h, _broker) = approval_harness(&project, ApprovalPolicy::Never);
    h.faux.set_responses(vec![
        escalating_write(&project, "never.txt", "call-1"),
        faux_assistant_message("Done.").into(),
    ]);
    h.submit(Submission::FollowUp("write".into()));
    let updates = h.until_turn_end();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, RuntimeUpdate::Approvals(queue) if !queue.is_empty())),
        "a prompt was shown: {updates:#?}"
    );
    assert!(!project.file("never.txt").exists());
    assert!(committed_text(&updates).contains("the user rejected escalating"));
    h.stop();
}

#[test]
fn cancelling_the_turn_withdraws_the_prompt_and_a_late_answer_does_nothing() {
    let project = Project::new("cancel");
    let (h, broker) = approval_harness(&project, ApprovalPolicy::Ask);
    h.faux
        .set_responses(vec![escalating_write(&project, "late.txt", "call-1")]);
    h.submit(Submission::FollowUp("write".into()));
    let shown = h.displayed();
    h.port().request(Request::Cancel);
    h.until(|update| update == &RuntimeUpdate::Approvals(Vec::new()));
    h.until_turn_end();
    h.answer(shown.generation, ApprovalAnswer::AllowOnce);
    assert!(broker.pending().is_empty());
    assert!(
        !project.file("late.txt").exists(),
        "a withdrawn request ran"
    );
    h.stop();
    assert!(!project.file("late.txt").exists());
}

#[test]
fn an_answer_that_withdraws_the_prompt_reports_it_cancelled() {
    let project = Project::new("esc");
    let (h, _broker) = approval_harness(&project, ApprovalPolicy::Ask);
    h.faux.set_responses(vec![
        escalating_write(&project, "esc.txt", "call-1"),
        faux_assistant_message("Done.").into(),
    ]);
    h.submit(Submission::FollowUp("write".into()));
    let shown = h.displayed();
    h.answer(shown.generation, ApprovalAnswer::Cancel);
    let updates = h.until_turn_end();
    assert!(!project.file("esc.txt").exists());
    assert!(
        committed_text(&updates)
            .contains("approval for escalating to \\\"workspace-write\\\" was cancelled"),
        "{updates:#?}"
    );
    h.stop();
}

#[test]
fn stopping_with_a_prompt_waiting_cancels_it_and_shuts_down_without_its_effect() {
    let project = Project::new("stop");
    let (h, broker) = approval_harness(&project, ApprovalPolicy::Ask);
    h.faux
        .set_responses(vec![escalating_write(&project, "stop.txt", "call-1")]);
    h.submit(Submission::FollowUp("write".into()));
    let shown = h.displayed();
    // `stop` returns only once the session has shut down.
    h.stop();
    assert!(broker.is_closed());
    assert!(!broker.answer(
        shown.generation,
        bake_coding_agent::permissions::ApprovalAnswer::AllowOnce
    ));
    assert!(
        !project.file("stop.txt").exists(),
        "the write ran after the session stopped"
    );
}

#[test]
fn arguments_show_every_character_that_would_run() {
    let text = super::approvals::arguments_text(
        &json!({
            "command": "printf 'a\\tb'\u{1b}[2J\u{202e}txt",
            "content": "one\r\ntwo",
            "sandbox_permissions": "danger-full-access",
            "justification": "why",
            "limit": 3,
        }),
        None,
    );
    assert_eq!(
        text,
        "command: printf 'a\\tb'\\u{1b}[2J\\u{202e}txt\ncontent:\n  one\\u{d}\n  two\nlimit: 3"
    );
}

// Bake: an escalated `bash` call shows its command first, the access it
// wants in words, and the justification apart; the remaining arguments
// leave out all three, and the offers pass through.
#[test]
fn an_escalated_bash_request_shows_its_command_access_and_justification_apart() {
    use bake_coding_agent::permissions::{ApprovalOffers, ApprovalPrompt};
    let shown = super::approvals::approval(ApprovalPrompt {
        generation: 4,
        tool_name: "bash".into(),
        call_id: "call_1".into(),
        parent_tool_call_id: None,
        reason: "escalate sandbox to danger-full-access: write the cache".into(),
        arguments: json!({
            "command": "touch /tmp/x\u{1b}",
            "timeout": 5,
            "sandbox_permissions": "require_escalated",
            "justification": "  write the cache  ",
        }),
        sandbox: Some(bake_sandbox::SandboxMode::DangerFullAccess),
        offers: ApprovalOffers {
            session: true,
            full_access: false,
        },
    });
    assert_eq!(shown.access.as_deref(), Some("run outside the sandbox"));
    assert_eq!(shown.target.as_deref(), Some("touch /tmp/x\u{1b}"));
    assert_eq!(shown.justification.as_deref(), Some("write the cache"));
    assert_eq!(shown.arguments, "timeout: 5");
    assert!(shown.session && !shown.full_access);

    // A hook's `ask` has no access or justification; a `write` shows its
    // path.
    let asked = super::approvals::approval(ApprovalPrompt {
        generation: 5,
        tool_name: "write".into(),
        call_id: "call_2".into(),
        parent_tool_call_id: None,
        reason: "the hook asks".into(),
        arguments: json!({ "path": "a.txt", "content": "x", "justification": "j" }),
        sandbox: None,
        offers: ApprovalOffers::default(),
    });
    assert_eq!(asked.access, None);
    assert_eq!(asked.target.as_deref(), Some("a.txt"));
    assert_eq!(asked.justification, None);
    assert_eq!(asked.arguments, "content: x");
}

// Bake: `/compact`'s bar result reads only its own cancellation as an
// interruption. A failed write that a late Esc followed is a failure: the
// command reports the write failure, not `CANCELLED`, and the bar agrees.
#[test]
fn only_the_commands_own_cancellation_interrupts_its_work() {
    assert_eq!(work_outcome(&Ok(commands::Done::Quiet)), Outcome::Completed);
    assert_eq!(
        work_outcome(&Err(commands::CANCELLED.into())),
        Outcome::Interrupted
    );
    let write_failed = "Compaction failed: The compaction could not be written to the session file (disk full), so the session stopped and takes no more prompts. Your draft is kept.";
    assert_eq!(work_outcome(&Err(write_failed.into())), Outcome::Failed);
}

// Bake: the transcript opens with the banner, then the notes; an update
// check's notice arrives once the driver begins, as a notice row.
#[test]
fn the_banner_opens_and_an_update_notice_follows() {
    let (runtime, _faux, mut live) = setup(Vec::new(), Vec::new(), Some("test-key"));
    let banner = Banner {
        version: "0.4.2".into(),
        directory: "~/app".into(),
        session: "new".into(),
        access: Vec::new(),
        tip: None,
    };
    live.banner = Some(banner.clone());
    live.notes = vec!["Note".into()];
    let update = AvailableUpdate {
        latest: "9.0.0".into(),
        installed: "0.4.2".into(),
    };
    live.update_check = Some(Box::pin(async move { Some(update) }));
    assert_eq!(
        live.initial_rows(),
        [Row::Banner(banner), Row::Info("Note".into())]
    );
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    let harness = Harness {
        runtime,
        faux: Arc::new(FauxProvider::new(FauxProviderOptions::default())),
        port: Some(port),
        updates,
    };
    let seen = harness.until(|update| matches!(update, RuntimeUpdate::Commit(_)));
    assert!(seen.contains(&RuntimeUpdate::UpdateAvailable("9.0.0".into())));
    assert_eq!(
        committed(&seen),
        [Row::Notice(Notice {
            tag: "update".into(),
            text: "Bake 9.0.0 is out; you have 0.4.2. Run `bake update`, then start Bake again."
                .into(),
        })]
    );

    harness.stop();
}

// Bake: `--offline` runs no startup network operation, so the update check
// never starts; a check still waiting when the port stops is aborted, and
// stopping does not wait for it.
#[test]
fn offline_skips_the_update_check_and_stopping_aborts_one_that_waits() {
    for offline in [true, false] {
        let (runtime, _faux, mut live) = setup(Vec::new(), Vec::new(), Some("test-key"));
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&started);
        live.offline = offline;
        live.update_check = Some(Box::pin(async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            std::future::pending::<Option<AvailableUpdate>>().await
        }));
        let (sender, updates) = std_mpsc::channel();
        let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
        port.begin();
        if !offline {
            let deadline = std::time::Instant::now() + PATIENCE;
            while !started.load(std::sync::atomic::Ordering::SeqCst) {
                assert!(std::time::Instant::now() < deadline, "the check never ran");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        port.stop().expect("stop");
        assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), !offline);
        assert!(
            !updates
                .try_iter()
                .any(|update| matches!(&update, RuntimeUpdate::Commit(rows) if rows.iter().any(|row| matches!(row, Row::Notice(_))))),
        );
        drop(runtime);
    }
}

// Bake: the banner's access tags name a custom preset only when it is not
// a sandbox mode, tint the mode by how much it allows, and add `offline`.
#[test]
fn access_pills_name_the_sandbox_approvals_and_offline() {
    use bake_coding_agent::permissions::{ApprovalPolicy, PresetTable, SessionPermission};
    use bake_sandbox::SandboxMode;
    let permission = |preset: &str, sandbox, approval| SessionPermission {
        table: PresetTable::default(),
        sandbox,
        approval,
        preset: preset.into(),
        warnings: Vec::new(),
    };
    let pills = |permission: &SessionPermission, offline| -> Vec<(String, TagTone)> {
        access_pills(permission, offline)
            .into_iter()
            .map(|pill| (pill.text, pill.tone))
            .collect()
    };
    let pill = |text: &str, tone| (text.to_owned(), tone);
    assert_eq!(
        pills(
            &permission(
                "workspace-write",
                SandboxMode::WorkspaceWrite,
                ApprovalPolicy::Ask
            ),
            false
        ),
        [
            pill("workspace-write", TagTone::Blue),
            pill("approvals ask", TagTone::Yellow),
        ]
    );
    assert_eq!(
        pills(
            &permission("read-only", SandboxMode::ReadOnly, ApprovalPolicy::Never),
            true
        ),
        [
            pill("read-only", TagTone::Green),
            pill("approvals never", TagTone::Yellow),
            pill("offline", TagTone::Pink),
        ]
    );
    assert_eq!(
        pills(
            &permission("custom", SandboxMode::DangerFullAccess, ApprovalPolicy::Ask),
            false
        ),
        [
            pill("custom", TagTone::Pink),
            pill("danger-full-access", TagTone::Red),
            pill("approvals ask", TagTone::Yellow),
        ]
    );
}

// Bake: the banner's session line is `new`, or what was resumed and how
// long ago it was last active, in plain words.
#[test]
fn the_session_summary_reads_in_plain_words() {
    use bake_ai::{Message, UserContent, UserMessage};
    let user = |timestamp: i64| {
        bake_agent::AgentMessage::Llm(Message::User(UserMessage {
            content: UserContent::Text("hi".into()),
            timestamp,
        }))
    };
    let hour = 3_600_000;
    let now = 100 * 24 * hour;
    assert_eq!(session_summary(&[], now, false), "new session");
    assert_eq!(
        session_summary(&[], now, true),
        "new session \u{b7} not saved"
    );
    assert_eq!(
        session_summary(&[user(now - 30_000)], now, false),
        "resumed \u{b7} 1 prompt \u{b7} just now"
    );
    assert_eq!(
        session_summary(&[user(now - 3 * hour), user(now - 2 * hour)], now, false),
        "resumed \u{b7} 2 prompts \u{b7} 2h ago"
    );
    assert_eq!(
        session_summary(&[user(now - 5 * 60_000)], now, false),
        "resumed \u{b7} 1 prompt \u{b7} 5m ago"
    );
    assert_eq!(
        session_summary(&[user(now - 49 * hour)], now, false),
        "resumed \u{b7} 1 prompt \u{b7} 2d ago"
    );
    // A clock behind the log reads as just now; a message without a time
    // says no age.
    assert_eq!(
        session_summary(&[user(now + hour)], now, false),
        "resumed \u{b7} 1 prompt \u{b7} just now"
    );
    assert_eq!(
        session_summary(&[user(0)], now, false),
        "resumed \u{b7} 1 prompt"
    );
    assert_eq!(ago(i64::MIN), "just now");
    assert_eq!(ago(i64::MAX), format!("{}d ago", i64::MAX / 60_000 / 1440));
}

struct SkillDir(std::path::PathBuf);

impl SkillDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "bake-tui-skills-{}",
            bake_coding_agent::session::id::uuid_v7()
        ));
        std::fs::create_dir(&dir).expect("create skill fixture directory");
        Self(dir)
    }

    fn write(&self, name: &str, description: &str, body: &str) -> bake_coding_agent::skills::Skill {
        let path = self.0.join(format!("{name}.md"));
        std::fs::write(&path, format!("---\nname: {name}\n---\n{body}")).expect("write skill");
        bake_coding_agent::skills::Skill {
            name: name.into(),
            description: description.into(),
            file_path: path.to_string_lossy().into_owned(),
            base_dir: self.0.to_string_lossy().into_owned(),
            source: "path".into(),
            disable_model_invocation: false,
        }
    }
}

impl Drop for SkillDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn skills_harness(
    skills: Vec<bake_coding_agent::skills::Skill>,
    tools: Vec<Arc<AgentTool>>,
    prompts: Vec<(String, Vec<ImageContent>)>,
    responses: Vec<FauxResponseStep>,
) -> Harness {
    use bake_coding_agent::prompt_templates::PromptTemplate;

    let runtime = test_runtime();
    let faux = faux(Some("test-key"));
    let manager = SessionManager::in_memory(Some("/tmp"), NewSessionOptions::default(), Vec::new())
        .expect("session");
    let mut system_prompt = SystemPromptOptions::new("/tmp");
    system_prompt.skills = skills;
    let active_tool_names = tools.iter().map(|tool| tool.name.clone()).collect();
    let mut session = runtime
        .block_on(AgentSession::create(AgentSessionOptions {
            session: manager,
            model: faux.registry.model("faux", "faux-1"),
            registry: Arc::clone(&faux.registry).into(),
            settings_store: None,
            selection: None,
            apis: Arc::clone(&faux.apis),
            settings: Settings::default(),
            thinking_level: None,
            tools,
            active_tool_names,
            tool_prompts: Vec::new(),
            system_prompt,
            docs_command: "bake docs".into(),
            plugins: bake_coding_agent::plugins::PluginRegistry::default(),
            work: None,
            jobs: None,
        }))
        .expect("agent session");
    session.set_prompt_templates(vec![PromptTemplate {
        name: "deploy".into(),
        description: "Deploy\tnow".into(),
        argument_hint: Some("<env>".into()),
        content: "Deploy to $1.".into(),
        source: "path".into(),
        file_path: "/tmp/deploy.md".into(),
    }]);

    let live = LiveSession {
        session,
        runtime: runtime.handle().clone(),
        prompts,
        banner: None,
        notes: Vec::new(),
        update_check: None,
        approvals: None,
        home: None,
        factory: None,
        resume: false,
        offline: false,
        commit_gate: None,
        gh: None,
    };
    faux.provider.set_responses(responses);
    let (sender, updates) = std_mpsc::channel();
    let mut port = LivePort::start(live, move |update| sender.send(update).is_ok());
    port.begin();
    Harness {
        runtime,
        faux: faux.provider,
        port: Some(port),
        updates,
    }
}

#[test]
fn live_port_publishes_skills_and_templates_and_rewrites_bare_skill_shorthand() {
    use bake_tui_view::runtime::{DynamicCommand, DynamicCommandKind};

    let dir = SkillDir::new();
    let review = dir.write(
        "review",
        "Review\n\x1b[31mcode\x07 changes",
        "Check every invariant.",
    );
    let skill = InvokedSkill {
        name: review.name.clone(),
        location: review.file_path.clone(),
        instructions: "Check every invariant.".into(),
    };
    let h = skills_harness(vec![review], Vec::new(), Vec::new(), Vec::new());

    // Startup publishes sanitized skills and templates.
    let seen = h.until(|u| matches!(u, RuntimeUpdate::Commands(_)));
    let commands = seen.iter().find_map(|u| match u {
        RuntimeUpdate::Commands(list) => Some(list),
        _ => None,
    });
    assert_eq!(
        commands,
        Some(&vec![
            DynamicCommand {
                name: "review".into(),
                hint: None,
                description: "Review [31mcode changes".into(),
                kind: DynamicCommandKind::Skill,
            },
            DynamicCommand {
                name: "deploy".into(),
                hint: Some("<env>".into()),
                description: "Deploy now".into(),
                kind: DynamicCommandKind::Template,
            },
        ])
    );

    // Submitting bare `/review src/lib.rs` rewrites to `/skill:review src/lib.rs`
    // and reaches the session, which expands the skill file.
    h.faux
        .set_responses(vec![faux_assistant_message("Looks good.").into()]);
    h.submit(Submission::FollowUp("/review src/lib.rs".into()));
    let updates = h.until_turn_end();
    assert_eq!(h.faux.call_count(), 1);
    assert_eq!(
        committed(&updates),
        [
            Row::SkillPrompt {
                prompt: "src/lib.rs".into(),
                skills: vec![skill.clone()],
                images: 0,
            },
            Row::Answer("Looks good.".into())
        ]
    );

    h.faux
        .set_responses(vec![faux_assistant_message("Ready to review.").into()]);
    h.submit(Submission::FollowUp("/skill:review".into()));
    assert_eq!(
        committed(&h.until_turn_end()),
        [
            Row::SkillPrompt {
                prompt: String::new(),
                skills: vec![skill],
                images: 0,
            },
            Row::Answer("Ready to review.".into())
        ]
    );
    h.stop();
}

#[test]
fn composer_skill_mentions_expand_once_in_order_and_preserve_prose() {
    let dir = SkillDir::new();
    let review = dir.write("review", "Review the code", "Check every invariant.");
    let audit = dir.write("audit", "Audit the changes", "Inspect the boundary.");
    let notes = dir.write("notes", "Check notes", "Read the notebook.");
    let expected_skills = vec![
        InvokedSkill {
            name: audit.name.clone(),
            location: audit.file_path.clone(),
            instructions: "Inspect the boundary.".into(),
        },
        InvokedSkill {
            name: review.name.clone(),
            location: review.file_path.clone(),
            instructions: "Check every invariant.".into(),
        },
    ];
    let (send, received) = std_mpsc::channel();
    let record_prompt = FauxResponseStep::from_fn(move |context, _, _, _| {
        let user_text = context.messages().iter().rev().find_map(|message| {
            if let bake_ai::Message::User(user) = message {
                Some(bake_ai::utils::text::user_content_text(&user.content, ""))
            } else {
                None
            }
        });
        send.send(user_text.expect("model request user prompt"))
            .expect("record model request");
        Ok(faux_assistant_message("Recorded."))
    });
    let cli = "Review this with $audit";
    let h = skills_harness(
        vec![review, audit, notes],
        Vec::new(),
        vec![(cli.into(), Vec::new())],
        vec![faux_assistant_message("Ready.").into(), record_prompt],
    );
    assert_eq!(
        committed(&h.until_turn_end()),
        [Row::User(cli.into()), Row::Answer("Ready.".into())]
    );

    let draft = "Please $audit\u{2003}@\"my $notes docs\" $review\ncheck this with $audit, $audit and $unknown.  ";
    h.submit(Submission::FollowUp(draft.into()));
    let model_text = received.recv_timeout(PATIENCE).expect("model request");
    assert!(model_text.ends_with(draft), "{model_text}");
    assert_eq!(model_text.matches("<skill name=\"audit\"").count(), 1);
    assert_eq!(model_text.matches("<skill name=\"review\"").count(), 1);
    assert!(
        !model_text.contains("<skill name=\"notes\""),
        "{model_text}"
    );
    assert!(
        model_text.starts_with("<skill name=\"audit\""),
        "{model_text}"
    );
    assert!(model_text.contains("Inspect the boundary."), "{model_text}");
    assert!(
        model_text.contains("Check every invariant."),
        "{model_text}"
    );
    let updates = h.until_turn_end();
    assert_eq!(
        committed(&updates),
        [
            Row::SkillPrompt {
                prompt: draft.into(),
                skills: expected_skills,
                images: 0,
            },
            Row::Answer("Recorded.".into())
        ]
    );
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Completed))
    );

    h.faux
        .set_responses(vec![faux_assistant_message("Deploying.").into()]);
    h.submit(Submission::FollowUp("/deploy $audit".into()));
    assert_eq!(
        committed(&h.until_turn_end()),
        [
            Row::User("Deploy to $audit.".into()),
            Row::Answer("Deploying.".into())
        ]
    );
    h.stop();
}

#[test]
fn a_steer_with_skill_mentions_returns_the_draft_on_cancel_and_expands_when_sent() {
    let dir = SkillDir::new();
    let review = dir.write("review", "Review the code", "Check every invariant.");
    let gate = Arc::new(Notify::new());
    let call_gate = |id| {
        faux_assistant_blocks(
            vec![faux_tool_call("gate", json!({}), Some(id))],
            StopReason::ToolUse,
        )
        .into()
    };
    let h = skills_harness(
        vec![review],
        vec![gate_tool(&gate)],
        Vec::new(),
        vec![call_gate("first-call")],
    );
    h.submit_id(1, Submission::FollowUp("start".into()));
    h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    let draft = "Also $review this part";
    h.submit_id(2, Submission::Steer(draft.into()));
    let updates = h.until(|update| update == &RuntimeUpdate::Admitted(2));
    assert!(updates.contains(&RuntimeUpdate::Pending(vec![Pending {
        text: draft.into(),
        target: Target::NextStep,
    }])));
    h.port().request(Request::Cancel);
    let updates = h.until_turn_end();
    assert!(updates.contains(&RuntimeUpdate::Returned(vec![draft.into()])));
    assert_eq!(
        updates.last(),
        Some(&RuntimeUpdate::TurnEnded(Outcome::Interrupted))
    );
    assert_eq!(h.faux.call_count(), 1);

    h.faux.set_responses(vec![
        call_gate("second-call"),
        faux_assistant_message("Steered.").into(),
    ]);
    h.submit_id(3, Submission::FollowUp("try again".into()));
    h.until(|update| update == &RuntimeUpdate::Phase("gate".into()));
    h.submit_id(4, Submission::Steer(draft.into()));
    h.until(|update| update == &RuntimeUpdate::Admitted(4));
    gate.notify_one();
    let updates = h.until_turn_end();
    assert!(
        committed(&updates).iter().any(|row| matches!(row,
            Row::SkillPrompt { prompt, skills, images: 0 }
                if prompt == draft && skills.len() == 1 && skills[0].name == "review"
        )),
        "{updates:#?}"
    );
    h.stop();
}

#[test]
fn bare_skill_shorthand_respects_builtin_and_template_precedence() {
    let templates = vec!["review".to_owned()];
    let skills = vec!["model".to_owned(), "review".to_owned(), "audit".to_owned()];
    // Built-in command wins over a skill with the same name.
    assert_eq!(
        driver::rewrite_skill_shorthand("/model foo", &templates, &skills),
        None
    );
    // Prompt template wins over a skill with the same name.
    assert_eq!(
        driver::rewrite_skill_shorthand("/review src", &templates, &skills),
        None
    );
    // Unique bare skill name rewrites to `/skill:<name>` preserving args.
    assert_eq!(
        driver::rewrite_skill_shorthand("/audit src/main.rs", &templates, &skills),
        Some("/skill:audit src/main.rs".into())
    );
    assert_eq!(
        driver::rewrite_skill_shorthand("/audit", &templates, &skills),
        Some("/skill:audit".into())
    );
    // Explicit `/skill:` is left alone.
    assert_eq!(
        driver::rewrite_skill_shorthand("/skill:audit src", &templates, &skills),
        None
    );
    // Ambiguous (duplicate) skill name is not rewritten.
    let dup = vec!["audit".to_owned(), "audit".to_owned()];
    assert_eq!(
        driver::rewrite_skill_shorthand("/audit src", &[], &dup),
        None
    );
}

mod agents_live;
mod commands_live;
mod mcp_live;
mod notices_live;
mod sessions_live;
mod share_live;
