//! The `codemode` tool in a real session: Pi v1.3.0's
//! `test/suite/agent-session-codemode.test.ts` (without `models`), and
//! Bake's cases: requests without code mode stay as they are, nested calls
//! meet the session's approvals and plugins, an abort cancels and reaps a
//! nested `bash`, the store follows each branch through `/tree`, a fork,
//! and a resume, and a script cannot call `codemode` itself.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bake_agent::AgentToolResult;
use bake_ai::providers::faux::{
    FauxResponseStep, faux_assistant_blocks, faux_assistant_message, faux_tool_call,
};
use bake_ai::transcript::{get_current_system_prompt, get_current_tools};
use bake_ai::{StopReason, TranscriptContext, UsageCost};
use bake_sandbox::testing::RecordingProvider;
use bake_sandbox::{EscalationOutcome, SandboxMode, SandboxProvider};
use serde_json::{Value, json};

use super::tests::{Harness, harness, options};
use super::*;
use crate::permissions::approval::ApprovalFuture;
use crate::permissions::{
    ApprovalPolicy, ApprovalRequest, Approver, StandingPermissions, ToolPermissions,
    owned_sandbox_file_tools,
};
use crate::plugins::tests::{Scripted, block};
use crate::session::NewSessionOptions;
use crate::test_support::TempDir;
use crate::tools::bash::BashToolOptions;
use crate::tools::codemode::{
    CODEMODE_STORE_ENTRY_TYPE, CodemodeMode, MAX_CONCURRENT_NESTED_CALLS,
};
use crate::tools::definition::ToolDefinition;
use crate::tools::index::{ToolsOptions, create_all_tool_definitions, create_bash_tool_definition};

const WAIT: Duration = Duration::from_secs(60);

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn echo() -> AgentTool {
    AgentTool::new(
        "echo",
        "Echo",
        "Echo text back.\n\nSecond paragraph.",
        json!({
            "type": "object",
            "required": ["text"],
            "properties": { "text": { "type": "string", "description": "Text to echo" } },
        }),
        |_id, args, _signal, _update, _ctx| {
            Box::pin(async move {
                Ok(AgentToolResult::text(format!(
                    "echo: {}",
                    args["text"].as_str().unwrap_or_default()
                )))
            })
        },
    )
}

fn stats() -> AgentTool {
    let mut stats = AgentTool::new(
        "stats",
        "Stats",
        "Return structured stats",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| {
            Box::pin(async {
                Ok(AgentToolResult {
                    structured_content: Some(json!({ "files": 2, "names": ["a", "b"] })),
                    ..AgentToolResult::text("2 files")
                })
            })
        },
    );
    stats.output_schema = Some(json!({
        "type": "object",
        "required": ["files", "names"],
        "properties": {
            "files": { "type": "number" },
            "names": { "type": "array", "items": { "type": "string" } },
        },
    }));
    stats
}

fn screenshot() -> AgentTool {
    AgentTool::new(
        "screenshot",
        "Screenshot",
        "Return a screenshot",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| {
            Box::pin(async {
                Ok(AgentToolResult {
                    content: vec![
                        UserContentBlock::Text(bake_ai::TextContent::new("captured")),
                        UserContentBlock::Image(bake_ai::ImageContent {
                            data: TINY_PNG_BASE64.to_owned(),
                            mime_type: "image/png".to_owned(),
                        }),
                    ],
                    ..AgentToolResult::default()
                })
            })
        },
    )
}

fn billed() -> AgentTool {
    AgentTool::new(
        "billed",
        "Billed",
        "Run a model",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| {
            Box::pin(async {
                Ok(AgentToolResult {
                    usage: Some(bake_ai::Usage {
                        input: 100,
                        total_tokens: 100,
                        cost: UsageCost {
                            input: 0.25,
                            total: 0.25,
                            ..UsageCost::default()
                        },
                        ..bake_ai::Usage::default()
                    }),
                    ..AgentToolResult::text("ran")
                })
            })
        },
    )
}

type Requests = Arc<Mutex<Vec<TranscriptContext>>>;

struct Fixture {
    dir: TempDir,
    h: Harness,
    requests: Requests,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        std::fs::create_dir_all(dir.join("ws")).expect("ws");
        Self {
            dir,
            h: harness(),
            requests: Arc::default(),
        }
    }

    fn ws(&self) -> PathBuf {
        self.dir.join("ws")
    }

    /// A step that records the request and answers `message`.
    fn recording(&self, message: bake_ai::AssistantMessage) -> FauxResponseStep {
        let requests = Arc::clone(&self.requests);
        FauxResponseStep::from_fn(move |context, _, _, _| {
            requests.lock().unwrap().push(context.clone());
            Ok(message.clone())
        })
    }

    /// The model calls `codemode` with `code` as `c<turn>`, then answers
    /// "done".
    fn script(&self, code: &str, id: &str) {
        self.h.faux.append_responses(vec![
            self.recording(faux_assistant_blocks(
                vec![faux_tool_call(
                    "codemode",
                    json!({ "code": code }),
                    Some(id),
                )],
                StopReason::ToolUse,
            )),
            self.recording(faux_assistant_message("done")),
        ]);
    }

    /// A persisted session over `tools`, of which `active` are active, with
    /// `settings` and the prompts of `prompts`.
    async fn session_with(
        &self,
        tools: Vec<Arc<AgentTool>>,
        prompts: Vec<ToolPrompt>,
        active: &[&str],
        settings: Settings,
    ) -> AgentSession {
        let ws = self.ws();
        let store = SessionManager::create(
            &ws.to_string_lossy(),
            Some(&self.dir.join("sessions")),
            NewSessionOptions::default(),
        )
        .expect("store");
        self.open(store, tools, prompts, active, settings).await
    }

    async fn open(
        &self,
        store: SessionManager,
        tools: Vec<Arc<AgentTool>>,
        prompts: Vec<ToolPrompt>,
        active: &[&str],
        settings: Settings,
    ) -> AgentSession {
        let mut options = options(&self.h, store, &self.ws().to_string_lossy());
        options.tools = tools;
        options.tool_prompts = prompts;
        options.active_tool_names = active.iter().map(|name| (*name).to_owned()).collect();
        options.settings = settings;
        AgentSession::create(options).await.expect("session")
    }

    async fn session(&self, tools: Vec<AgentTool>, active: &[&str]) -> AgentSession {
        self.session_with(
            tools.into_iter().map(Arc::new).collect(),
            Vec::new(),
            active,
            Settings::default(),
        )
        .await
    }
}

async fn prompt(session: &AgentSession) {
    tokio::time::timeout(WAIT, session.prompt("go", Vec::new()))
        .await
        .expect("prompt settles")
        .expect("prompt");
}

/// The last `codemode` result.
fn codemode_result(session: &AgentSession) -> bake_ai::ToolResultMessage {
    session
        .messages()
        .iter()
        .rev()
        .find_map(|message| {
            message
                .as_tool_result()
                .filter(|result| result.tool_name == "codemode")
                .cloned()
        })
        .expect("a codemode result")
}

/// The output after the script header, which is checked on the way.
fn result_text(result: &bake_ai::ToolResultMessage) -> String {
    let (header, items) = result.content.split_first().expect("a header");
    let UserContentBlock::Text(header) = header else {
        panic!("no header");
    };
    let lines: Vec<&str> = header.text.split('\n').collect();
    assert!(
        matches!(lines[0], "Script completed" | "Script failed"),
        "{}",
        header.text
    );
    assert!(lines[1].starts_with("Wall time ") && lines[1].ends_with(" seconds"));
    assert_eq!(&lines[2..], ["Output:", ""]);
    items
        .iter()
        .map(|block| match block {
            UserContentBlock::Text(text) => text.text.clone(),
            UserContentBlock::Image(_) => "<image>".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn calls(result: &bake_ai::ToolResultMessage) -> Vec<(String, String, String)> {
    result.details.as_ref().expect("details")["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .map(|call| {
            (
                call["id"].as_str().unwrap_or_default().to_owned(),
                call["name"].as_str().unwrap_or_default().to_owned(),
                call["status"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn store_entries(session: &AgentSession) -> Vec<Value> {
    lock(&session.session)
        .branch_entries(None)
        .iter()
        .filter(|entry| {
            entry.entry_type() == "custom"
                && entry.get("customType").and_then(Value::as_str)
                    == Some(CODEMODE_STORE_ENTRY_TYPE)
        })
        .filter_map(|entry| entry.get("data").cloned())
        .collect()
}

fn read_definition(ws: &std::path::Path) -> ToolDefinition {
    create_all_tool_definitions(ws, &ToolsOptions::default())
        .into_iter()
        .find(|definition| definition.name() == "read")
        .expect("read")
}

fn declared(context: &TranscriptContext) -> Vec<bake_ai::Tool> {
    get_current_tools(context.messages())
}

const SUPPLIED_READ_GUIDELINE: &str = "Follow supplied read guideline.";

/// Without `codemode` active, the session sends what it sent before code
/// mode: the active tools' own declarations and no codemode rule, although
/// the session registers the tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_without_active_codemode_are_unchanged() {
    let fx = Fixture::new("inactive");
    let read = read_definition(&fx.ws());
    let mut read_prompt = read.prompt();
    read_prompt.guidelines = vec![SUPPLIED_READ_GUIDELINE.to_owned()];
    let tools = vec![Arc::new(read.tool.clone()), Arc::new(echo())];
    let expected: Vec<bake_ai::Tool> = tools.iter().map(|tool| tool.declaration()).collect();
    let session = fx
        .session_with(
            tools,
            vec![read_prompt],
            &["read", "echo"],
            Settings::default(),
        )
        .await;
    assert!(session.tools.iter().any(|tool| tool.name == "codemode"));
    fx.h.faux
        .append_responses(vec![fx.recording(faux_assistant_message("ok"))]);
    prompt(&session).await;
    let requests = fx.requests.lock().unwrap().clone();
    session.shutdown().await;
    assert_eq!(declared(&requests[0]), expected);
    let prompt = get_current_system_prompt(requests[0].messages());
    assert!(!prompt.contains("Use codemode"), "{prompt}");
    assert!(!prompt.contains("Codemode:"), "{prompt}");
    assert!(prompt.contains(SUPPLIED_READ_GUIDELINE));
}

/// The loadout's hidden tools add to the ones the caller's prompt options
/// hide, whose rules stay out of the system prompt with code mode active.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_loadout_keeps_the_callers_hidden_tools() {
    for active in [&["read", "echo"][..], &["read", "echo", "codemode"]] {
        let fx = Fixture::new("codemode-hidden-tools");
        let read = read_definition(&fx.ws());
        let mut read_prompt = read.prompt();
        read_prompt.guidelines = vec![SUPPLIED_READ_GUIDELINE.to_owned()];
        let store = SessionManager::create(
            &fx.ws().to_string_lossy(),
            Some(&fx.dir.join("sessions")),
            NewSessionOptions::default(),
        )
        .expect("store");
        let mut options = options(&fx.h, store, &fx.ws().to_string_lossy());
        options.tools = vec![Arc::new(read.tool.clone()), Arc::new(echo())];
        options.tool_prompts = vec![read_prompt];
        options.active_tool_names = active.iter().map(|name| (*name).to_owned()).collect();
        options.system_prompt.hidden_tools = vec!["read".to_owned()];
        let session = AgentSession::create(options).await.expect("session");
        fx.h.faux
            .append_responses(vec![fx.recording(faux_assistant_message("ok"))]);
        prompt(&session).await;
        let requests = fx.requests.lock().unwrap().clone();
        session.shutdown().await;
        let system = get_current_system_prompt(requests[0].messages());
        assert!(
            !system.contains(SUPPLIED_READ_GUIDELINE),
            "{active:?}: {system}"
        );
    }
}

/// Pi's "presents callable tools per codemode.mode", through the session:
/// with `on` declared tools say how scripts call them; with `only` they are
/// listed in `codemode` and left out of requests and the rules, while the
/// transcript still declares them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn presents_callable_tools_per_codemode_mode() {
    for mode in [CodemodeMode::On, CodemodeMode::Only] {
        let fx = Fixture::new("codemode-mode");
        let read = read_definition(&fx.ws());
        let mut read_prompt = read.prompt();
        read_prompt.guidelines = vec![SUPPLIED_READ_GUIDELINE.to_owned()];
        let settings = Settings {
            codemode_mode: mode,
            ..Settings::default()
        };
        let session = fx
            .session_with(
                vec![Arc::new(read.tool.clone()), Arc::new(echo())],
                vec![read_prompt],
                &["read", "echo", "codemode"],
                settings,
            )
            .await;
        fx.h.faux
            .append_responses(vec![fx.recording(faux_assistant_message("ok"))]);
        prompt(&session).await;
        let requests = fx.requests.lock().unwrap().clone();
        let recorded: Vec<bake_ai::Tool> = {
            let messages: Vec<bake_ai::Message> = session
                .messages()
                .iter()
                .filter_map(|message| message.as_system().cloned().map(bake_ai::Message::System))
                .collect();
            get_current_tools(&messages)
        };
        let transcript: Vec<String> = recorded.iter().map(|tool| tool.name.clone()).collect();
        session.shutdown().await;
        let tools = declared(&requests[0]);
        let description = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .map(|tool| tool.description.clone())
        };
        let system = get_current_system_prompt(requests[0].messages());
        assert_eq!(transcript, ["read", "echo", "codemode"]);
        // The hidden set is not logged; the log reconstructs it. `only` is in
        // effect exactly when the recorded codemode declaration lists
        // `Nested tools:`, and then every other declared tool is hidden.
        let lists_nested_tools = recorded
            .iter()
            .find(|tool| tool.name == "codemode")
            .expect("codemode")
            .description
            .contains("Nested tools:");
        assert_eq!(lists_nested_tools, mode == CodemodeMode::Only);
        let reconstructed: Vec<&str> = transcript
            .iter()
            .map(String::as_str)
            .filter(|name| !lists_nested_tools || *name == "codemode")
            .collect();
        assert_eq!(
            reconstructed,
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>()
        );
        match mode {
            CodemodeMode::On => {
                let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
                assert_eq!(names, ["read", "echo", "codemode"]);
                assert_eq!(
                    description("echo").unwrap(),
                    "Echo text back.\n\nSecond paragraph.\n\nCodemode: `tools.echo(args)` resolves to a string."
                );
                assert!(
                    description("read")
                        .unwrap()
                        .contains("Codemode: `tools.read(args)` resolves to")
                );
                assert!(!description("codemode").unwrap().contains("Nested tools:"));
                assert!(system.contains(SUPPLIED_READ_GUIDELINE));
                assert!(!system.contains("Use codemode"));
            }
            CodemodeMode::Only => {
                let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
                assert_eq!(names, ["codemode"]);
                let codemode = description("codemode").unwrap();
                assert!(codemode.contains("### `echo`"));
                assert!(codemode.contains("### `read`"));
                assert!(codemode.contains(&format!("- {SUPPLIED_READ_GUIDELINE}")));
                // Hidden tools' guidelines move to their codemode sections.
                assert!(!system.contains(SUPPLIED_READ_GUIDELINE));
                assert!(!system.contains("Use codemode"));
            }
        }
    }
}

/// With `on`, the request declares each tool with a `Codemode:` paragraph,
/// but scripts see the tool's own description in `ALL_TOOLS`,
/// `describeTool()`, and `searchTools()`, as Pi's `ctx.tools` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripts_see_each_tools_own_description_in_on_mode() {
    let fx = Fixture::new("codemode-own-description");
    let session = fx
        .session_with(
            vec![Arc::new(echo())],
            Vec::new(),
            &["echo", "codemode"],
            Settings {
                codemode_mode: CodemodeMode::On,
                ..Settings::default()
            },
        )
        .await;
    fx.script(
        "return [await describeTool(\"echo\"), ALL_TOOLS.find((tool) => tool.name === \"echo\").description, (await searchTools(\"echo\"))[0].description];",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    let requests = fx.requests.lock().unwrap().clone();
    session.shutdown().await;
    let declared_echo = declared(&requests[0])
        .into_iter()
        .find(|tool| tool.name == "echo")
        .expect("echo")
        .description;
    assert!(declared_echo.contains("Codemode:"), "{declared_echo}");
    let seen: Vec<String> = serde_json::from_str(&result_text(&result)).expect("strings");
    assert_eq!(seen.len(), 3);
    for description in &seen {
        assert!(
            description
                .starts_with("Echo text back.\n\nSecond paragraph.\n\ncodemode tool declaration:"),
            "{description}"
        );
        assert!(!description.contains("Codemode:"), "{description}");
    }
}

/// Pi's "runs nested calls in parallel and returns only the script result".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_nested_calls_in_parallel_and_returns_only_the_script_result() {
    let fx = Fixture::new("codemode-parallel");
    let session = fx
        .session(
            vec![echo(), stats(), screenshot()],
            &["echo", "stats", "screenshot", "codemode"],
        )
        .await;
    fx.script(
        r#"
            const [a, b, stats] = await Promise.all([
                tools.echo({ text: "one" }),
                tools.echo({ text: "two" }),
                tools.stats({}),
            ]);
            console.log("files", stats.files);
            text(ALL_TOOLS.map((tool) => tool.name).join(","));
            return { a, b, names: stats.names };
        "#,
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    let tool_results = session
        .messages()
        .iter()
        .filter(|message| message.as_tool_result().is_some())
        .count();
    session.shutdown().await;
    assert!(!result.is_error);
    assert_eq!(
        result_text(&result),
        "==> text 1/2 <==\necho,stats,screenshot\n==> text 2/2 <==\n{\"a\":\"echo: one\",\"b\":\"echo: two\",\"names\":[\"a\",\"b\"]}\n<console_output>\nfiles 2\n</console_output>"
    );
    let calls = calls(&result);
    assert_eq!(
        calls
            .iter()
            .map(|(_, name, status)| (name.as_str(), status.as_str()))
            .collect::<Vec<_>>(),
        [("echo", "ok"), ("echo", "ok"), ("stats", "ok")]
    );
    assert!(calls.iter().all(|(id, _, _)| id.starts_with("c1/")));
    // Nested calls never become transcript tool results.
    assert_eq!(tool_results, 1);
    // The loop's own record of the nested calls is on the result too.
    assert_eq!(
        result
            .nested_calls
            .as_ref()
            .map(|nested| nested.calls.len()),
        Some(3)
    );
}

fn slow() -> AgentTool {
    AgentTool::new(
        "slow",
        "Slow",
        "Answer after a while",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(AgentToolResult::text("slow"))
            })
        },
    )
}

/// Nested ids, the result's `nested_calls`, and the details follow the
/// order the script made its calls, although the later call finishes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_calls_are_numbered_in_the_order_the_script_makes_them() {
    let fx = Fixture::new("codemode-order");
    let session = fx
        .session(vec![slow(), echo()], &["slow", "echo", "codemode"])
        .await;
    fx.script(
        "return await Promise.all([tools.slow({}), tools.echo({ text: \"fast\" })]);",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert_eq!(result_text(&result), "[\"slow\",\"echo: fast\"]");
    assert_eq!(
        calls(&result),
        [
            ("c1/1".to_owned(), "slow".to_owned(), "ok".to_owned()),
            ("c1/2".to_owned(), "echo".to_owned(), "ok".to_owned()),
        ]
    );
    let recorded: Vec<(String, String)> = result
        .nested_calls
        .expect("nested calls")
        .calls
        .into_iter()
        .map(|record| (record.id, record.name))
        .collect();
    assert_eq!(
        recorded,
        [
            ("c1/1".to_owned(), "slow".to_owned()),
            ("c1/2".to_owned(), "echo".to_owned()),
        ]
    );
}

/// Pi's "routes nested calls through extension hooks", with a plugin veto.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routes_nested_calls_through_plugin_vetoes() {
    let fx = Fixture::new("codemode-veto");
    let guard = Arc::new(Scripted::new("guard", &["echo"], block("echo is blocked")));
    let mut plugins = PluginRegistry::new();
    plugins
        .register(Arc::clone(&guard) as Arc<dyn crate::plugins::Plugin>, 0)
        .expect("register");
    let store = SessionManager::create(
        &fx.ws().to_string_lossy(),
        Some(&fx.dir.join("sessions")),
        NewSessionOptions::default(),
    )
    .expect("store");
    let mut options = options(&fx.h, store, &fx.ws().to_string_lossy());
    options.tools = vec![Arc::new(echo()), Arc::new(stats())];
    options.active_tool_names = ["echo", "stats", "codemode"].map(str::to_owned).to_vec();
    options.plugins = plugins;
    let session = AgentSession::create(options).await.expect("session");
    fx.script(
        r#"
            let blocked;
            try {
                await tools.echo({ text: "forbidden" });
            } catch (error) {
                blocked = error.message;
            }
            const stats = await tools.stats({});
            return { blocked, stats };
        "#,
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert_eq!(guard.calls(), ["echo:c1/1"]);
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&result)).unwrap(),
        json!({ "blocked": "echo is blocked", "stats": { "files": 2, "names": ["a", "b"] } })
    );
    assert_eq!(
        calls(&result)
            .iter()
            .map(|(_, _, status)| status.as_str())
            .collect::<Vec<_>>(),
        ["error", "ok"]
    );
}

/// Pi's "adds the usage of nested results to the codemode result".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adds_the_usage_of_nested_results_to_the_codemode_result() {
    let fx = Fixture::new("codemode-usage");
    let session = fx
        .session(vec![billed(), echo()], &["billed", "echo", "codemode"])
        .await;
    fx.script(
        "await tools.billed({}); await tools.billed({}); await tools.echo({ text: \"x\" });",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    let usage = result.usage.expect("usage");
    assert_eq!((usage.input, usage.total_tokens), (200, 200));
    assert!((usage.cost.total - 0.5).abs() < 1e-9);
}

/// Pi's "attaches only the images the script passes to image()".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaches_only_the_images_the_script_passes_to_image() {
    let fx = Fixture::new("codemode-images");
    let session = fx
        .session(vec![screenshot()], &["screenshot", "codemode"])
        .await;
    fx.script(
        &format!(
            "const shot = await tools.screenshot({{}});\ntext(shot);\nimage(\"data:image/png;base64,{TINY_PNG_BASE64}\");\nimage(\"data:image/png;base64,{TINY_PNG_BASE64}\");\ntext(\"after\");"
        ),
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    let text = result_text(&result);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(
        lines,
        [
            "==> text 1/2 <==",
            "captured",
            lines[2],
            "<image>",
            lines[2],
            "<image>",
            "==> text 2/2 <==",
            "after"
        ]
    );
    let path = lines[2]
        .strip_prefix("[Image saved to ")
        .and_then(|rest| rest.split(" (image/png, ").next())
        .expect("a saved-image label");
    assert_eq!(
        std::fs::read(path).expect("saved"),
        crate::mcp::tools::decode_base64(TINY_PNG_BASE64)
    );
    let path = std::path::Path::new(path);
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir(path.parent().expect("parent"));
}

/// Pi's "resolves bash calls to structured results" and "resolves read calls
/// to text for text files and to image blocks that image() shows".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_bash_and_read_calls_as_pi_documents() {
    let fx = Fixture::new("codemode-bash-read");
    std::fs::write(fx.ws().join("notes.txt"), "hello").expect("notes");
    std::fs::write(
        fx.ws().join("pixel.png"),
        crate::mcp::tools::decode_base64(TINY_PNG_BASE64),
    )
    .expect("pixel");
    let bash = create_bash_tool_definition(
        &fx.ws(),
        BashToolOptions {
            spill_directory: Some(fx.dir.path().to_path_buf()),
            ..BashToolOptions::default()
        },
    );
    let read = read_definition(&fx.ws());
    let session = fx
        .session_with(
            vec![Arc::new(bash.tool.clone()), Arc::new(read.tool.clone())],
            vec![bash.prompt(), read.prompt()],
            &["bash", "read", "codemode"],
            Settings::default(),
        )
        .await;
    fx.script(
        "const r = await tools.bash({ command: \"echo out; exit 3\" });\ntext(JSON.stringify([r.output, r.exit_code, typeof r.wall_time_seconds]));\ntext(await tools.read({ path: \"notes.txt\" }));\nconst shot = await tools.read({ path: \"pixel.png\" });\ntext(shot.note);\nimage(shot);",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(!result.is_error, "{}", result_text(&result));
    let text = result_text(&result);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(
        &lines[..6],
        [
            "==> text 1/3 <==",
            "[\"out\\n\",3,\"number\"]",
            "==> text 2/3 <==",
            "hello",
            "==> text 3/3 <==",
            "Read image file [image/png]",
        ]
    );
    assert!(lines[6].starts_with("[Image saved to "), "{text}");
    assert_eq!(lines[7], "<image>");
    let path = lines[6]
        .strip_prefix("[Image saved to ")
        .and_then(|rest| rest.split(" (image/png, ").next())
        .expect("a saved-image label");
    let path = std::path::Path::new(path);
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir(path.parent().expect("parent"));
}

/// Pi's "reports script failures as results that keep partial output and
/// the calls that ran".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_failures_with_partial_output_and_the_calls_that_ran() {
    let fx = Fixture::new("codemode-failure");
    let session = fx.session(vec![echo()], &["echo", "codemode"]).await;
    fx.script(
        "text(\"partial\");\nconsole.log(\"log\");\nawait tools.echo({ text: \"x\" });\nthrow new Error(\"boom\");",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(result.is_error);
    let text = result_text(&result);
    assert!(
        text.starts_with(
            "partial\n<console_output>\nlog\n</console_output>\nScript error:\nError: boom\n"
        ),
        "{text}"
    );
    assert!(text.contains("codemode.js:4"), "{text}");
    assert!(text.contains("Tool calls made before the failure (they are not undone): echo (ok)"));
}

/// A script cannot reach `codemode` itself: it is not on `tools`, not in
/// `ALL_TOOLS`, and the nested executor does not run it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codemode_is_not_callable_from_a_script() {
    let fx = Fixture::new("codemode-self");
    let session = fx.session(vec![echo()], &["echo", "codemode"]).await;
    fx.script(
        "let missing;\ntry { tools.codemode; } catch (error) { missing = error.message.split(\". \")[0]; }\nreturn [missing, ALL_TOOLS.map((tool) => tool.name), await describeTool(\"codemode\") === undefined];",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert_eq!(
        result_text(&result),
        "[\"tools.codemode does not exist\",[\"echo\"],true]"
    );
}

const INCREMENT: &str =
    "const next = (load(\"count\") ?? 0) + 1;\nstore(\"count\", next);\nreturn next;";

/// Pi's "persists store() writes as custom entries for later calls" and
/// "appends nothing for failed scripts or scripts without writes".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persists_store_writes_as_custom_entries() {
    let fx = Fixture::new("codemode-store");
    let session = fx.session(Vec::new(), &["codemode"]).await;
    fx.script("store(\"count\", 5);\nthrow new Error(\"boom\");", "c0");
    prompt(&session).await;
    assert!(codemode_result(&session).is_error);
    fx.script("return load(\"count\") ?? \"missing\";", "c00");
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "missing");
    assert!(store_entries(&session).is_empty());

    fx.script(INCREMENT, "c1");
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "1");
    fx.script(INCREMENT, "c2");
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "2");
    assert_eq!(
        store_entries(&session),
        [
            json!({ "set": { "count": 1 }, "delete": [] }),
            json!({ "set": { "count": 2 }, "delete": [] }),
        ]
    );
    fx.script(
        "store(\"count\", undefined);\nreturn load(\"count\") === undefined;",
        "c3",
    );
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "true");
    assert_eq!(
        store_entries(&session).last(),
        Some(&json!({ "set": {}, "delete": ["count"] }))
    );
    // The entries are in the file, so a resumed session reads them.
    let file = session.session_file().expect("file");
    session.shutdown().await;
    let resumed = fx
        .open(
            SessionManager::open(&file, None, None).expect("open"),
            Vec::new(),
            Vec::new(),
            &["codemode"],
            Settings::default(),
        )
        .await;
    fx.script("return load(\"count\") ?? \"deleted\";", "c4");
    prompt(&resumed).await;
    assert_eq!(result_text(&codemode_result(&resumed)), "deleted");
    resumed.shutdown().await;
}

/// Pi's "loads the values written on the current branch", through `/tree`
/// and a fork.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loads_the_values_written_on_the_current_branch() {
    let fx = Fixture::new("codemode-branch");
    let session = fx.session(Vec::new(), &["codemode"]).await;
    fx.script(INCREMENT, "c1");
    prompt(&session).await;
    let first_prompt = lock(&session.session)
        .branch_entries(None)
        .iter()
        .find(|entry| {
            entry.entry_type() == "message"
                && entry.get("message").and_then(|message| message.get("role"))
                    == Some(&json!("user"))
        })
        .map(|entry| entry.id().to_owned())
        .expect("first prompt");
    fx.script(INCREMENT, "c2");
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "2");

    // A fork at the second result keeps both writes on its path.
    let leaf = session.leaf_id().expect("leaf");
    let forked = session
        .fork_session_manager(&leaf, navigation::ForkPosition::At)
        .await
        .expect("fork");
    assert_eq!(
        Value::Object(crate::tools::codemode::read_codemode_store(
            &forked.session.branch_entries(None)
        )),
        json!({ "count": 2 })
    );

    // `/tree` back to the first prompt: the writes after it are on another
    // path.
    session
        .navigate_tree(&first_prompt, TreeNavigationOptions::default(), None)
        .await
        .expect("navigate");
    fx.script(INCREMENT, "c3");
    prompt(&session).await;
    assert_eq!(result_text(&codemode_result(&session)), "1");
    session.shutdown().await;
}

/// How the fixture's answerer answers.
struct Answerer {
    outcome: EscalationOutcome,
    asked: Arc<Mutex<Vec<ApprovalRequest>>>,
}

impl Approver for Answerer {
    fn request(&self, request: ApprovalRequest, _cancel: Option<AbortSignal>) -> ApprovalFuture {
        self.asked.lock().unwrap().push(request);
        Box::pin(std::future::ready(self.outcome))
    }
}

/// A nested `write` from a script meets the session's preset: under
/// `read-only` with `ask`, the escalation is asked for the nested call by
/// its own id, naming the script's call, and the answer decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_calls_meet_the_preset_and_its_approvals() {
    for (outcome, written) in [
        (EscalationOutcome::AllowedOnce, true),
        (EscalationOutcome::Rejected, false),
    ] {
        let fx = Fixture::new("codemode-approval");
        let ws = fx.ws();
        let asked: Arc<Mutex<Vec<ApprovalRequest>>> = Arc::default();
        let standing = StandingPermissions::new(
            SandboxMode::ReadOnly,
            ApprovalPolicy::Ask,
            "test",
            &ws,
            None,
        );
        let permissions = ToolPermissions::new(
            Arc::new(standing),
            Arc::new(Answerer {
                outcome,
                asked: Arc::clone(&asked),
            }),
            Arc::new(RecordingProvider::default()) as Arc<dyn SandboxProvider>,
        );
        let work = crate::owned_work::WorkGate::default();
        let tools: Vec<Arc<AgentTool>> = owned_sandbox_file_tools(
            create_all_tool_definitions(&ws, &ToolsOptions::default())
                .into_iter()
                .filter(|definition| definition.name() == "write")
                .collect(),
            &ws,
            &permissions,
            Some(work.clone()),
            &Default::default(),
        )
        .into_iter()
        .map(|definition| Arc::new(definition.tool))
        .collect();
        let store = SessionManager::create(
            &ws.to_string_lossy(),
            Some(&fx.dir.join("sessions")),
            NewSessionOptions::default(),
        )
        .expect("store");
        let mut options = options(&fx.h, store, &ws.to_string_lossy());
        options.tools = tools;
        options.active_tool_names = ["write", "codemode"].map(str::to_owned).to_vec();
        options.work = Some(work);
        let session = AgentSession::create(options).await.expect("session");
        session
            .record_approvals(permissions.engine.recorder_slot())
            .expect("record approvals");
        fx.script(
            "try { return await tools.write({ path: \"a.txt\", content: \"x\", sandbox_permissions: \"workspace-write\", justification: \"the script writes its output\" }); } catch (error) { return \"refused: \" + error.message; }",
            "c1",
        );
        prompt(&session).await;
        let result = codemode_result(&session);
        session.shutdown().await;
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "{outcome:?}");
        assert_eq!(asked[0].call_id, "c1/1");
        assert_eq!(asked[0].parent_tool_call_id.as_deref(), Some("c1"));
        assert_eq!(ws.join("a.txt").exists(), written, "{outcome:?}");
        let text = result_text(&result);
        assert_eq!(text.starts_with("refused: "), !written, "{text}");
    }
}

/// Esc during a script cancels its nested `bash`, whose process tree is
/// gone once the result is written; the result says the script was
/// aborted.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abort_mid_script_cancels_and_reaps_a_nested_bash() {
    let fx = Fixture::new("codemode-abort");
    let pid_file = fx.ws().join("pid");
    let work = crate::owned_work::WorkGate::default();
    let bash = create_bash_tool_definition(
        &fx.ws(),
        BashToolOptions {
            spill_directory: Some(fx.dir.path().to_path_buf()),
            owner: Some(work.clone()),
            ..BashToolOptions::default()
        },
    );
    let store = SessionManager::create(
        &fx.ws().to_string_lossy(),
        Some(&fx.dir.join("sessions")),
        NewSessionOptions::default(),
    )
    .expect("store");
    let mut options = options(&fx.h, store, &fx.ws().to_string_lossy());
    options.tools = vec![Arc::new(bash.tool)];
    options.active_tool_names = ["bash", "codemode"].map(str::to_owned).to_vec();
    options.work = Some(work);
    let session = Arc::new(AgentSession::create(options).await.expect("session"));
    fx.script(
        "await tools.bash({ command: \"echo $$ > pid; sleep 30; echo late > late\" });\nreturn \"finished\";",
        "c1",
    );
    let running = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.prompt("go", Vec::new()).await }
    });
    let deadline = std::time::Instant::now() + WAIT;
    let pid: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        assert!(std::time::Instant::now() < deadline, "bash never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let started = std::time::Instant::now();
    session.abort().await;
    let _ = tokio::time::timeout(WAIT, running)
        .await
        .expect("prompt settles");
    assert!(started.elapsed() < Duration::from_secs(20));
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(result.is_error);
    let text = result_text(&result);
    assert!(
        text.contains("Script error:\nScript aborted: This operation was aborted"),
        "{text}"
    );
    assert_eq!(
        calls(&result)
            .iter()
            .map(|(id, name, status)| (id.as_str(), name.as_str(), status.as_str()))
            .collect::<Vec<_>>(),
        [("c1/1", "bash", "cancelled")]
    );
    let alive = process_exists(pid);
    assert!(!alive, "the nested bash {pid} survived the abort");
    assert!(!fx.ws().join("late").exists());
}

/// A tool that counts its starts and waits for its signal, then fails as
/// aborted at once. It opts in to running beside other calls, so a script's
/// calls of it run together.
fn waiting(started: &Arc<AtomicUsize>) -> AgentTool {
    let started = Arc::clone(started);
    let mut tool = AgentTool::new(
        "wait",
        "Wait",
        "Wait until aborted",
        json!({ "type": "object", "properties": {} }),
        move |_id, _args, signal, _update, _ctx| {
            let started = Arc::clone(&started);
            Box::pin(async move {
                started.fetch_add(1, Ordering::SeqCst);
                if let Some(signal) = signal {
                    signal.cancelled().await;
                }
                Err("Operation aborted".to_owned())
            })
        },
    );
    tool.execution_mode = Some(bake_agent::ToolExecutionMode::Parallel);
    tool
}

/// Runs the prompt, aborts it once `count` waiting calls have started, and
/// returns the codemode result.
async fn abort_after_starts(
    session: Arc<AgentSession>,
    started: &AtomicUsize,
    count: usize,
) -> bake_ai::ToolResultMessage {
    let running = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.prompt("go", Vec::new()).await }
    });
    let deadline = std::time::Instant::now() + WAIT;
    while started.load(Ordering::SeqCst) < count {
        assert!(
            std::time::Instant::now() < deadline,
            "the calls never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.abort().await;
    let _ = tokio::time::timeout(WAIT, running)
        .await
        .expect("prompt settles");
    let result = codemode_result(&session);
    session.shutdown().await;
    result
}

/// Esc cancels every running nested call at once, so a call that ends on
/// the abort before the script does is reported `cancelled`, not `error`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abort_reports_running_nested_calls_cancelled() {
    let fx = Fixture::new("codemode-abort-cancelled");
    let started = Arc::new(AtomicUsize::new(0));
    let session = Arc::new(
        fx.session(vec![waiting(&started)], &["wait", "codemode"])
            .await,
    );
    fx.script(
        "await Promise.all([tools.wait({}), tools.wait({}), tools.wait({})]);",
        "c1",
    );
    let result = abort_after_starts(session, &started, 3).await;
    let text = result_text(&result);
    assert!(
        text.ends_with(
            "Tool calls made before the failure (they are not undone): wait (cancelled), wait (cancelled), wait (cancelled)"
        ),
        "{text}"
    );
    assert_eq!(
        calls(&result),
        ["c1/1", "c1/2", "c1/3"].map(|id| (
            id.to_owned(),
            "wait".to_owned(),
            "cancelled".to_owned()
        ))
    );
}

/// Calls beyond the running limit are recorded when the script makes
/// them: after an abort, those that never started are listed as cancelled
/// in the details and the failure summary, as Pi lists them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abort_lists_the_calls_that_never_started() {
    let fx = Fixture::new("codemode-abort-queued");
    let started = Arc::new(AtomicUsize::new(0));
    let session = Arc::new(
        fx.session(vec![waiting(&started)], &["wait", "codemode"])
            .await,
    );
    let total = MAX_CONCURRENT_NESTED_CALLS + 4;
    fx.script(
        &format!("await Promise.all(Array.from({{ length: {total} }}, () => tools.wait({{}})));"),
        "c1",
    );
    let result = abort_after_starts(session, &started, MAX_CONCURRENT_NESTED_CALLS).await;
    assert_eq!(started.load(Ordering::SeqCst), MAX_CONCURRENT_NESTED_CALLS);
    let expected: Vec<(String, String, String)> = (1..=MAX_CONCURRENT_NESTED_CALLS)
        .map(|n| format!("c1/{n}"))
        .chain(std::iter::repeat_n("c1/?".to_owned(), 4))
        .map(|id| (id, "wait".to_owned(), "cancelled".to_owned()))
        .collect();
    assert_eq!(calls(&result), expected);
    let text = result_text(&result);
    let summary = vec!["wait (cancelled)"; total].join(", ");
    assert!(
        text.ends_with(&format!(
            "Tool calls made before the failure (they are not undone): {summary}"
        )),
        "{text}"
    );
}

/// Whether process `pid` exists, through `kill -0`.
#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// An event's kind and tool, its parent call, and its partial details.
type SeenEvent = (String, Option<String>, Option<Value>);

/// While a script runs, its partial results reach the session's events with
/// the nested calls so far, and the nested calls' own events carry the
/// script's id as their parent, which the terminal skips.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_results_carry_the_nested_calls() {
    let fx = Fixture::new("codemode-updates");
    let session = fx.session(vec![echo()], &["echo", "codemode"]).await;
    let events: Arc<Mutex<Vec<SeenEvent>>> = Arc::default();
    let seen = Arc::clone(&events);
    let subscription = session.subscribe(move |event| {
        if let SessionEvent::Agent(event) = event {
            match event {
                AgentEvent::ToolExecutionUpdate {
                    tool_name,
                    partial_result,
                    parent_tool_call_id,
                    ..
                } => seen.lock().unwrap().push((
                    format!("update:{tool_name}"),
                    parent_tool_call_id.clone(),
                    partial_result.details.clone(),
                )),
                AgentEvent::ToolExecutionStart {
                    tool_name,
                    parent_tool_call_id,
                    ..
                } => seen.lock().unwrap().push((
                    format!("start:{tool_name}"),
                    parent_tool_call_id.clone(),
                    None,
                )),
                _ => {}
            }
        }
    });
    fx.script("return await tools.echo({ text: \"x\" });", "c1");
    prompt(&session).await;
    subscription.unsubscribe();
    session.shutdown().await;
    let events = events.lock().unwrap().clone();
    assert!(events.contains(&("start:echo".to_owned(), Some("c1".to_owned()), None)));
    let updates: Vec<&Value> = events
        .iter()
        .filter(|(kind, parent, _)| kind == "update:codemode" && parent.is_none())
        .filter_map(|(_, _, details)| details.as_ref())
        .collect();
    assert_eq!(updates.first(), Some(&&json!({ "calls": [] })));
    let last = updates.last().expect("updates");
    assert_eq!(last["calls"][0]["name"], "echo");
    assert_eq!(last["calls"][0]["status"], "ok");
    assert_eq!(last["calls"][0]["id"], "c1/1");
}

/// `timeout: 0`, which models send to mean no timeout, is refused with the
/// rule and how to run without one, the same for the model's own `bash`
/// call and a script's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_timeout_reads_the_same_from_a_call_and_a_script() {
    const REFUSED: &str = "Invalid timeout: must be greater than 0 seconds. Leave timeout out to run the command without one.";
    let fx = Fixture::new("codemode-zero-timeout");
    let bash = create_bash_tool_definition(
        &fx.ws(),
        BashToolOptions {
            spill_directory: Some(fx.dir.path().to_path_buf()),
            ..BashToolOptions::default()
        },
    );
    let session = fx
        .session_with(
            vec![Arc::new(bash.tool.clone())],
            vec![bash.prompt()],
            &["bash", "codemode"],
            Settings::default(),
        )
        .await;
    fx.h.faux.append_responses(vec![
        fx.recording(faux_assistant_blocks(
            vec![faux_tool_call(
                "bash",
                json!({ "command": "echo hi", "timeout": 0 }),
                Some("b1"),
            )],
            StopReason::ToolUse,
        )),
        fx.recording(faux_assistant_message("done")),
    ]);
    prompt(&session).await;
    let direct = session
        .messages()
        .iter()
        .find_map(|message| {
            message
                .as_tool_result()
                .filter(|result| result.tool_name == "bash")
                .cloned()
        })
        .expect("a bash result");
    assert!(direct.is_error);
    let UserContentBlock::Text(direct_text) = &direct.content[0] else {
        panic!("text");
    };
    assert_eq!(direct_text.text, REFUSED);
    fx.script(
        "try { await tools.bash({ command: \"echo hi\", timeout: 0 }); return \"ran\"; } catch (error) { return error.message; }",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert_eq!(result_text(&result), REFUSED);
}

/// A tool that fails with `no such file`.
fn failing() -> AgentTool {
    AgentTool::new(
        "fail",
        "Fail",
        "Always fail",
        json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        |_id, _args, _signal, _update, _ctx| Box::pin(async { Err("no such file".to_owned()) }),
    )
}

/// A rejected call's Error keeps the tool's text as its message and names
/// the tool and its arguments; an uncaught one's summary shows both with
/// the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_call_names_its_tool_and_arguments() {
    let fx = Fixture::new("codemode-rejected");
    let session = fx.session(vec![failing()], &["fail", "codemode"]).await;
    fx.script(
        "try { await tools.fail({ path: \"x\" }); } catch (error) { return [error.message, error.tool, error.args, error instanceof Error]; }",
        "c1",
    );
    prompt(&session).await;
    let caught = codemode_result(&session);
    assert!(!caught.is_error);
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&caught)).expect("json"),
        json!(["no such file", "fail", "{\"path\":\"x\"}", true])
    );
    fx.script("await tools.fail({ path: \"x\" });", "c2");
    prompt(&session).await;
    let failed = codemode_result(&session);
    session.shutdown().await;
    assert!(failed.is_error);
    let text = result_text(&failed);
    assert!(
        text.ends_with(
            "Tool calls made before the failure (they are not undone): fail {\"path\":\"x\"} (error: no such file)"
        ),
        "{text}"
    );
}

/// A script that ends while calls it made still run completes, and its
/// output ends by naming the calls it cancelled; the call it awaited is
/// not named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_script_names_the_calls_it_left_running() {
    let fx = Fixture::new("codemode-left-running");
    let started = Arc::new(AtomicUsize::new(0));
    let session = fx
        .session(
            vec![echo(), waiting(&started)],
            &["echo", "wait", "codemode"],
        )
        .await;
    fx.script(
        "await tools.echo({ text: \"a\" });\ntools.wait({});\ntools.wait({});\nreturn \"done\";",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(!result.is_error);
    assert_eq!(
        result_text(&result),
        "done\n[2 tool calls were still running when the script ended and were cancelled: wait, wait. Await calls (Promise.all) before the script ends.]"
    );
    assert_eq!(
        calls(&result)
            .iter()
            .map(|(_, name, status)| (name.as_str(), status.as_str()))
            .collect::<Vec<_>>(),
        [("echo", "ok"), ("wait", "cancelled"), ("wait", "cancelled")]
    );
}

/// A script's `timeout_ms` cancels its calls, and the failure names the
/// ones still running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_script_names_the_calls_still_running() {
    let fx = Fixture::new("codemode-timed-out");
    let started = Arc::new(AtomicUsize::new(0));
    let session = fx
        .session(vec![waiting(&started)], &["wait", "codemode"])
        .await;
    fx.script(
        "// @options: {\"timeout_ms\": 2000}\nawait tools.wait({});",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(result.is_error);
    let text = result_text(&result);
    assert!(
        text.contains("Script error:\nScript timed out: Execution timed out after 2000 ms\nStill running when it timed out: wait.\n\nTool calls made before the failure (they are not undone): wait (cancelled)"),
        "{text}"
    );
}

/// A tool that records when it starts and ends, giving way to other tasks
/// in between, so calls that ran side by side would interleave.
fn step(
    name: &str,
    effect: Option<bake_agent::ToolEffect>,
    log: &Arc<Mutex<Vec<String>>>,
) -> AgentTool {
    let log = Arc::clone(log);
    let mut tool = AgentTool::new(
        name,
        name,
        "Record a step",
        json!({ "type": "object", "properties": { "n": { "type": "number" } } }),
        move |_id, args, _signal, _update, _ctx| {
            let log = Arc::clone(&log);
            Box::pin(async move {
                let n = args["n"].as_u64().unwrap_or_default();
                log.lock().unwrap().push(format!("start {n}"));
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                log.lock().unwrap().push(format!("end {n}"));
                Ok(AgentToolResult::text(n.to_string()))
            })
        },
    );
    tool.effect = effect;
    tool
}

/// A tool that only reads and waits at `barrier`, which opens only when
/// another call reaches it too.
fn meet(barrier: &Arc<tokio::sync::Barrier>) -> AgentTool {
    let barrier = Arc::clone(barrier);
    let mut tool = AgentTool::new(
        "meet",
        "Meet",
        "Wait for another call",
        json!({ "type": "object", "properties": {} }),
        move |_id, _args, _signal, _update, _ctx| {
            let barrier = Arc::clone(&barrier);
            Box::pin(async move {
                barrier.wait().await;
                Ok(AgentToolResult::text("met"))
            })
        },
    );
    tool.effect = Some(bake_agent::ToolEffect::Read);
    tool
}

/// As the user docs say: a script's calls of tools that may change
/// something run one at a time, in the order the script made them, even
/// inside `Promise.all()`, while calls of tools that only read run side
/// by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_calls_run_one_at_a_time_and_reads_side_by_side() {
    let fx = Fixture::new("codemode-serial");
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let session = fx
        .session(
            vec![
                step("change", None, &log),
                step("edit_file", Some(bake_agent::ToolEffect::Write), &log),
                meet(&barrier),
            ],
            &["change", "edit_file", "meet", "codemode"],
        )
        .await;
    fx.script(
        "const done = await Promise.all([tools.change({ n: 1 }), tools.edit_file({ n: 2 }), tools.change({ n: 3 })]);\nconst met = await Promise.all([tools.meet({}), tools.meet({})]);\nreturn [done, met];",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(
        result_text(&result),
        "[[\"1\",\"2\",\"3\"],[\"met\",\"met\"]]"
    );
    // Each call ends before the next starts, in the order the script made
    // the calls.
    let log = log.lock().unwrap();
    let ran: Vec<&str> = log
        .chunks(2)
        .map(|pair| {
            let started = pair[0].strip_prefix("start ").expect("a start");
            assert_eq!(pair.get(1), Some(&format!("end {started}")), "{log:?}");
            started
        })
        .collect();
    assert_eq!(ran, ["1", "2", "3"], "{log:?}");
}

/// A subagent's session, whose store starts with its child entry, draws
/// script slots from the subagents' set; a top-level session does not.
#[test]
fn a_subagent_session_is_known_by_its_child_entry() {
    let dir = TempDir::new("codemode-subagent-session");
    let cwd = dir.join("ws").to_string_lossy().into_owned();
    let child = crate::subagents::new_child_store(
        &cwd,
        &dir.join("sessions"),
        false,
        "parent",
        None,
        "child",
        "worker",
    )
    .expect("child store");
    assert!(super::codemode::is_subagent_session(&child));
    let top = SessionManager::in_memory(Some(&cwd), NewSessionOptions::default(), Vec::new())
        .expect("store");
    assert!(!super::codemode::is_subagent_session(&top));
}

/// Calls the engine held back past its window when the script ended never
/// ran: the note, the details, and their counts include them, so they
/// count every call the script made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_held_back_when_the_script_ends_are_counted_cancelled() {
    let fx = Fixture::new("codemode-held");
    let started = Arc::new(AtomicUsize::new(0));
    let session = fx
        .session(
            vec![echo(), waiting(&started)],
            &["echo", "wait", "codemode"],
        )
        .await;
    fx.script(
        "await tools.echo({ text: \"a\" });\nfor (let i = 0; i < 2000; i++) tools.wait({});\nreturn \"done\";",
        "c1",
    );
    prompt(&session).await;
    let result = codemode_result(&session);
    session.shutdown().await;
    assert!(!result.is_error);
    assert_eq!(
        result_text(&result),
        format!(
            "done\n[2000 tool calls were still running when the script ended and were cancelled: {}, and 1990 more. Await calls (Promise.all) before the script ends.]",
            ["wait"; 10].join(", ")
        )
    );
    let details = result.details.expect("details");
    assert_eq!(details["calls"].as_array().map(Vec::len), Some(256));
    assert_eq!(
        details["omittedCalls"],
        json!({ "running": 0, "ok": 1, "error": 0, "cancelled": 1744 })
    );
}

/// A session over `tools` on a paused clock, prompted without a timeout
/// of its own: the clock jumps to each timer while the runtime idles.
async fn prompt_unbounded(
    fx: &Fixture,
    tools: Vec<AgentTool>,
    active: &[&str],
) -> bake_ai::ToolResultMessage {
    let session = fx.session(tools, active).await;
    session.prompt("go", Vec::new()).await.expect("prompt");
    let result = codemode_result(&session);
    session.shutdown().await;
    result
}

/// A tool that answers after half an hour on Tokio's clock.
fn dozing() -> AgentTool {
    let mut tool = AgentTool::new(
        "doze",
        "Doze",
        "Answer after half an hour",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(1800)).await;
                Ok(AgentToolResult::text("awake"))
            })
        },
    );
    tool.effect = Some(bake_agent::ToolEffect::Read);
    tool
}

/// The idle bound never runs while a tool call is in flight: a script
/// awaiting a call past it completes.
#[tokio::test(start_paused = true)]
async fn a_script_awaiting_a_slow_tool_outlives_the_idle_bound() {
    let fx = Fixture::new("codemode-slow-tool");
    fx.script("return await tools.doze({});", "c1");
    let started = tokio::time::Instant::now();
    let result = prompt_unbounded(&fx, vec![dozing()], &["doze", "codemode"]).await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(result_text(&result), "awake");
    assert!(started.elapsed() >= Duration::from_secs(1800));
}

/// Each tool call restarts the idle bound: a script that sleeps nine
/// minutes between calls runs past ten minutes in all.
#[tokio::test(start_paused = true)]
async fn a_script_calling_a_tool_every_nine_minutes_is_not_idle() {
    let fx = Fixture::new("codemode-nine-minutes");
    fx.script(
        "for (let i = 0; i < 3; i++) {\n  await sleep(270000);\n  await sleep(270000);\n  await tools.echo({ text: String(i) });\n}\nreturn \"done\";",
        "c1",
    );
    let started = tokio::time::Instant::now();
    let result = prompt_unbounded(&fx, vec![echo()], &["echo", "codemode"]).await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(result_text(&result), "done");
    // Nine minutes three times, and the throttled publications after each
    // call.
    assert!(started.elapsed() >= Duration::from_secs(3 * 540));
}

fn mongo_mcp_servers() -> crate::mcp::McpServers {
    use std::collections::HashSet;

    use crate::mcp::{McpServerState, McpServers, McpTimings, McpToolFilter, parse_mcp_config};

    let config = parse_mcp_config(
        &json!({
            "mcpServers": {
                "mongo": {
                    "command": "mongo-mcp",
                    "description": "MongoDB tools",
                    "toolExposure": { "bulk": "codemode" }
                }
            }
        })
        .to_string(),
        std::path::Path::new("mcp.json"),
    );
    assert!(config.errors.is_empty(), "{:?}", config.errors);
    let servers = McpServers::new(
        &config.servers,
        Vec::new(),
        McpTimings::default(),
        McpToolFilter::default(),
        crate::owned_work::WorkGate::default(),
    );
    let find = Arc::new(AgentTool::new(
        "mcp__mongo__find",
        "mongo/find",
        "Find documents.",
        json!({ "type": "object", "properties": { "collection": { "type": "string" } } }),
        |_id, _args, _signal, _update, _ctx| Box::pin(async { Ok(AgentToolResult::text("found")) }),
    ));
    let vector_search = Arc::new(AgentTool::new(
        "mcp__mongo__vector_search",
        "mongo/vector_search",
        "Run a vector search.",
        json!({ "type": "object", "properties": { "$vectorSearch": { "type": "object" } } }),
        |_id, args, _signal, _update, _ctx| {
            Box::pin(async move {
                Ok(AgentToolResult::text(format!(
                    "vector:{}",
                    args["$vectorSearch"]["query"].as_str().unwrap_or_default()
                )))
            })
        },
    ));
    let bulk = Arc::new(AgentTool::new(
        "mcp__mongo__bulk",
        "mongo/bulk",
        "Run a bulk operation.",
        json!({ "type": "object", "properties": { "n": { "type": "number" } } }),
        |_id, args, _signal, _update, _ctx| {
            Box::pin(async move { Ok(AgentToolResult::text(format!("bulk:{}", args["n"]))) })
        },
    ));
    servers
        .publish_connection_listed(
            0,
            vec![find, vector_search, bulk],
            HashSet::from([
                "mcp__mongo__vector_search".to_owned(),
                "mcp__mongo__bulk".to_owned(),
            ]),
            vec!["vector_search".to_owned()],
            |count| McpServerState::Connected {
                tools: count,
                generation: 1,
                refresh_error: None,
            },
            None,
            None,
        )
        .expect("publish");
    servers
}

/// Pi v1.12.0: non-declarable `Direct` MCP tools (`$vectorSearch`) and
/// explicit `exposure: "codemode"` MCP tools stay callable from `codemode`
/// scripts, are listed in `codemode`'s description, and are withheld from
/// direct LLM tool declarations when `codemode` is active.
#[tokio::test]
async fn codemode_only_and_non_declarable_mcp_tools_run_in_codemode_without_direct_declaration() {
    let fx = Fixture::new("codemode-mcp-routing");
    fx.script(
        "const a = await tools.mcp__mongo__vector_search({ \"$vectorSearch\": { query: \"hi\" } });\n\
         const b = await tools.mcp__mongo__bulk({ n: 3 });\n\
         return `${a} ${b}`;",
        "c1",
    );
    let session = fx.session(vec![echo()], &["echo", "codemode"]).await;
    session.mcp.set(mongo_mcp_servers()).expect("set mcp");

    let report = session.inspect_context().expect("inspect");
    assert_eq!(
        report.direct_tools,
        ["echo", "codemode", "mcp__mongo__find"]
    );
    assert_eq!(
        report.codemode_tools,
        [
            "echo",
            "mcp__mongo__find",
            "mcp__mongo__vector_search",
            "mcp__mongo__bulk",
        ]
    );

    session.prompt("go", Vec::new()).await.expect("prompt");
    let result = codemode_result(&session);
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(result_text(&result), "vector:hi bulk:3");

    {
        let requests = fx.requests.lock().unwrap();
        let tools = get_current_tools(requests[0].messages());
        let declared_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(declared_names, ["echo", "codemode", "mcp__mongo__find"]);
        let codemode_desc = &tools
            .iter()
            .find(|t| t.name == "codemode")
            .expect("codemode")
            .description;
        assert!(codemode_desc.contains("## mcp__mongo"), "{codemode_desc}");
        assert!(
            codemode_desc.contains("### `mcp__mongo__vector_search`"),
            "{codemode_desc}"
        );
        assert!(
            codemode_desc.contains("### `mcp__mongo__bulk`"),
            "{codemode_desc}"
        );
        assert!(
            !codemode_desc.contains("### `mcp__mongo__find`"),
            "{codemode_desc}"
        );
    }
    session.shutdown().await;
}

/// When `codemode` is inactive, `codemode`-only and non-declarable MCP tools
/// are omitted completely so they can never be declared directly to strict
/// LLM APIs.
#[tokio::test]
async fn codemode_only_and_non_declarable_mcp_tools_are_omitted_when_codemode_is_inactive() {
    let fx = Fixture::new("codemode-mcp-inactive");
    fx.h.faux
        .append_responses(vec![fx.recording(faux_assistant_message("done"))]);
    let session = fx.session(vec![echo()], &["echo"]).await;
    session.mcp.set(mongo_mcp_servers()).expect("set mcp");

    let report = session.inspect_context().expect("inspect");
    assert_eq!(report.direct_tools, ["echo", "mcp__mongo__find"]);
    assert!(report.codemode_tools.is_empty());

    session.prompt("go", Vec::new()).await.expect("prompt");
    {
        let requests = fx.requests.lock().unwrap();
        let declared_names: Vec<String> = get_current_tools(requests[0].messages())
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(declared_names, ["echo", "mcp__mongo__find"]);
    }
    session.shutdown().await;
}
