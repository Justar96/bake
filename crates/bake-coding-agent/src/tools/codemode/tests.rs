//! Pi v1.3.0's codemode cases that need no session: the description
//! catalog of `test/tool-search.test.ts`, the loadout and option cases of
//! `test/suite/agent-session-codemode.test.ts`, `readCodemodeStore`, the
//! result layout, and v1.4.0's `test/codemode-worker-admission.test.ts`,
//! whose workers are Bake's script threads. Its case for a launch that
//! resumes after its result timed out has no counterpart: Bake's script
//! takes its slot before it loads the engine, and nothing settles it
//! meanwhile. The session cases are in
//! `agent_session/codemode_tests.rs`.

use std::sync::{Arc, Mutex};

use bake_agent::{AgentTool, AgentToolResult, AgentToolUpdateCallback, ToolContext};
use bake_ai::UserContentBlock;
use bake_codemode::{Failure, OutputItem, ScriptError, ToolNamespace};
use serde_json::{Value, json};

use super::execute::{
    Admission, CallView, Catalog as ExecuteCatalog, Ending, Item, Records, StatusCounts,
    execute_codemode, execute_with, format_error, format_output, join_adjacent_text, save_images,
    truncate_output,
};
use super::*;
use crate::session::SessionEntry;

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn tool(name: &str, description: &str) -> Arc<AgentTool> {
    Arc::new(AgentTool::new(
        name,
        name,
        description,
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| Box::pin(async { Ok(AgentToolResult::default()) }),
    ))
}

fn namespace(
    name: &str,
    description: Option<&str>,
    instructions: Option<&str>,
) -> CodemodeNamespace {
    CodemodeNamespace {
        namespace: ToolNamespace {
            name: name.to_owned(),
            description: description.map(str::to_owned),
            instructions: instructions.map(str::to_owned),
        },
        aliases: Vec::new(),
    }
}

/// `test/tool-search.test.ts`' catalog: a plain tool, three GitHub tools,
/// and two docs tools, one of them long.
struct Catalog {
    plain: Arc<AgentTool>,
    github: Vec<Arc<AgentTool>>,
    docs: Vec<Arc<AgentTool>>,
    namespaces: HashMap<String, CodemodeNamespace>,
}

impl Catalog {
    fn new() -> Self {
        let plain = tool("read_notes", "Read notes.");
        let github: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|suffix| {
                tool(
                    &format!("mcp__github__{suffix}"),
                    &format!("GitHub {suffix}."),
                )
            })
            .collect();
        let docs = vec![
            tool("mcp__docs__search", "Search docs."),
            tool("mcp__docs__long", &"Long ".repeat(200)),
        ];
        let mut namespaces = HashMap::new();
        for entry in &github {
            namespaces.insert(
                entry.name.clone(),
                namespace("mcp__github", Some("GitHub server"), None),
            );
        }
        for entry in &docs {
            namespaces.insert(entry.name.clone(), namespace("mcp__docs", None, None));
        }
        Self {
            plain,
            github,
            docs,
            namespaces,
        }
    }

    fn all(&self) -> Vec<Arc<AgentTool>> {
        let mut all = vec![Arc::clone(&self.plain)];
        all.extend(self.github.iter().cloned());
        all.extend(self.docs.iter().cloned());
        all
    }

    fn options(&self, inline_budget: Option<f64>) -> CodemodeDescriptionOptions {
        CodemodeDescriptionOptions {
            namespaces: self.namespaces.clone(),
            inline_budget,
            ..CodemodeDescriptionOptions::default()
        }
    }
}

#[test]
fn lists_everything_without_a_budget() {
    let catalog = Catalog::new();
    let description = create_codemode_description(&catalog.all(), &catalog.options(None));
    assert!(description.contains("Nested tools:"));
    assert!(description.contains("## mcp__github\nGitHub server"));
    assert!(description.contains("## mcp__docs\n\n### `mcp__docs"));
    assert!(description.contains("find unlisted tools, such as MCP tools"));
    assert!(description.contains("`await searchTools(query, { limit?, namespace? })`"));
    assert!(description.contains("`await describeTool(name)`"));
    assert!(description.contains("`await describeNamespace(name)`"));
}

#[test]
fn fills_the_budget_round_robin_cheapest_first_and_says_what_is_missing() {
    let catalog = Catalog::new();
    let description = create_codemode_description(&catalog.all(), &catalog.options(Some(170.0)));
    assert!(description.contains("### `read_notes`"));
    assert!(description.contains("## mcp__docs (some tools not listed)"));
    assert!(description.contains("### `mcp__docs__search`"));
    assert!(!description.contains("### `mcp__docs__long`"));
    assert!(description.contains("## mcp__github (some tools not listed)"));
    assert!(description.contains("find unlisted tools, such as MCP tools"));
    assert_eq!(
        create_codemode_description(&catalog.all(), &catalog.options(Some(170.0))),
        description
    );
}

#[test]
fn leaves_deferred_tools_and_their_namespaces_out_entirely() {
    let catalog = Catalog::new();
    let mut options = catalog.options(None);
    options.deferred = catalog
        .github
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    let description = create_codemode_description(&catalog.all(), &options);
    assert!(!description.contains("mcp__github"));
    let mut without = vec![Arc::clone(&catalog.plain)];
    without.extend(catalog.docs.iter().cloned());
    assert_eq!(
        description,
        create_codemode_description(&without, &catalog.options(None))
    );
}

#[test]
fn leaves_namespace_instructions_out() {
    let catalog = Catalog::new();
    let options = CodemodeDescriptionOptions {
        namespaces: catalog
            .github
            .iter()
            .map(|tool| {
                (
                    tool.name.clone(),
                    namespace("mcp__github", None, Some("Long usage guide.")),
                )
            })
            .collect(),
        ..CodemodeDescriptionOptions::default()
    };
    let description = create_codemode_description(&catalog.github, &options);
    assert!(description.contains("## mcp__github\n\n### `mcp__github__a`"));
    assert!(!description.contains("Long usage guide."));
}

#[test]
fn lists_only_namespaces_with_a_zero_budget() {
    let catalog = Catalog::new();
    let description = create_codemode_description(&catalog.all(), &catalog.options(Some(0.0)));
    assert!(description.contains("## mcp__docs (tools not listed)"));
    assert!(!description.contains("codemode tool declaration:"));
}

/// Without tools, the description is Pi's intro and globals with `models`
/// off, exactly, but for Bake's options line and `sleep()`.
#[test]
fn the_description_without_tools_is_pis_text() {
    let description = create_codemode_description(&[], &CodemodeDescriptionOptions::default());
    assert_eq!(
        description,
        [
            "Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level `await` and `return` work. No Node or browser APIs (no `process`, `require`, `fs`, `fetch`, or timers): reach files, commands, and the network through tools.",
            "- `await tools.<name>({ ...args })` resolves to a string, or an object if the tool's declaration says so, and rejects with an Error on failure. A tool whose declaration returns an object resolves on failure too when it returned that object; check its fields. Calls still running when the script ends are cancelled.",
            "- Optional first line: `// @options: {\"max_output_tokens\": 10000}`. Adding `\"timeout_ms\": N` ends the script and cancels its calls after N ms.",
            "",
            "Globals:",
            "- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.",
            "- `store(key, value)` and `load(key)` keep JSON values across codemode calls.",
            "- `await sleep(ms)` waits, at most 300000 ms per call.",
            "- `ALL_TOOLS`, `await searchTools(query, { limit?, namespace? })`, `await describeTool(name)`, `await describeNamespace(name)`: find unlisted tools, such as MCP tools.",
        ]
        .join("\n")
    );
    assert!(!description.contains("models"));
    let tool = create_codemode_tool(None);
    assert_eq!(tool.description, description);
    assert_eq!(tool.name, "codemode");
    assert_eq!(
        tool.parameters,
        json!({
            "type": "object",
            "required": ["code"],
            "properties": { "code": { "type": "string", "description": "Raw JavaScript source." } },
        })
    );
    assert_eq!(tool.replay, Some(bake_agent::ToolReplay::Never));
    assert!(!tool.nested_callable);
    assert!(tool.constrained_sampling.is_none());
    let prompt = codemode_tool_prompt();
    assert_eq!(
        prompt.snippet.as_deref(),
        Some("Run JavaScript that calls other tools")
    );
    assert!(prompt.guidelines.is_empty());
}

fn echo() -> Arc<AgentTool> {
    Arc::new(AgentTool::new(
        "echo",
        "Echo",
        "Echo text back.\n\nSecond paragraph.",
        json!({
            "type": "object",
            "required": ["text"],
            "properties": { "text": { "type": "string", "description": "Text to echo" } },
        }),
        |_id, _args, _signal, _update, _ctx| Box::pin(async { Ok(AgentToolResult::default()) }),
    ))
}

fn stats() -> Arc<AgentTool> {
    let mut stats = AgentTool::new(
        "stats",
        "Stats",
        "Return structured stats",
        json!({ "type": "object", "properties": {} }),
        |_id, _args, _signal, _update, _ctx| Box::pin(async { Ok(AgentToolResult::default()) }),
    );
    stats.output_schema = Some(json!({
        "type": "object",
        "required": ["files", "names"],
        "properties": {
            "files": { "type": "number" },
            "names": { "type": "array", "items": { "type": "string" } },
        },
    }));
    Arc::new(stats)
}

fn loadout(
    declared: &[Arc<AgentTool>],
    mode: CodemodeMode,
    budget: Option<f64>,
) -> ToolLoadoutChanges {
    let no_namespace = |_: &str| None;
    let guidelines = |name: &str| {
        if name == "read" {
            vec!["Follow supplied read guideline.".to_owned()]
        } else {
            Vec::new()
        }
    };
    let not_codemode_only = |_: &str| false;
    prepare_codemode_loadout(
        &ToolLoadout {
            declared,
            namespace: &no_namespace,
            guidelines: &guidelines,
            codemode_only: &not_codemode_only,
        },
        mode,
        budget,
    )
}

fn description_of<'a>(changes: &'a ToolLoadoutChanges, name: &str) -> Option<&'a str> {
    changes
        .descriptions
        .iter()
        .find(|(tool, _)| tool == name)
        .map(|(_, description)| description.as_str())
}

/// Pi's "presents callable tools per codemode.mode".
#[test]
fn presents_callable_tools_per_codemode_mode() {
    let read = tool("read", "Read a file.");
    let declared = vec![read, echo(), Arc::new(create_codemode_tool(None))];

    // on: declared tools say how scripts call them and are not listed again.
    let on = loadout(&declared, CodemodeMode::On, None);
    let echo_description = description_of(&on, "echo").expect("echo");
    assert!(echo_description.contains("Codemode: `tools.echo(args)` resolves to"));
    assert!(!echo_description.contains("codemode tool declaration:"));
    assert!(
        !description_of(&on, "codemode")
            .unwrap()
            .contains("### `echo`")
    );
    assert!(on.hidden_declarations.is_empty());
    assert_eq!(
        echo_description,
        "Echo text back.\n\nSecond paragraph.\n\nCodemode: `tools.echo(args)` resolves to a string."
    );

    // only: codemode lists the tools, which requests leave out.
    let only = loadout(&declared, CodemodeMode::Only, None);
    assert!(description_of(&only, "echo").is_none());
    let codemode = description_of(&only, "codemode").unwrap();
    assert!(codemode.contains("### `echo`"));
    assert!(codemode.contains("### `read`"));
    // Hidden tools' guidelines move to their codemode sections.
    assert!(codemode.contains("- Follow supplied read guideline."));
    assert_eq!(only.hidden_declarations, ["read", "echo"]);
}

/// Pi v1.12.0: `codemode_only` tools (explicit `exposure: "codemode"` or
/// demoted non-declarable tools) are hidden from direct declarations and
/// listed in `codemode`'s description even when `codemode.mode == On`, while
/// sessions without `codemode_only` tools keep `codemode`'s description
/// byte-for-byte unchanged.
#[test]
fn codemode_only_tools_are_hidden_and_listed_in_on_mode() {
    let read = tool("read", "Read a file.");
    let direct_mcp = tool("mcp__mongo__find", "Find documents.");
    let codemode_mcp = tool("mcp__mongo__vector_search", "Vector search.");
    let declared = vec![
        read,
        direct_mcp,
        codemode_mcp,
        Arc::new(create_codemode_tool(None)),
    ];
    let namespace = |name: &str| {
        name.starts_with("mcp__mongo__").then(|| CodemodeNamespace {
            namespace: ToolNamespace {
                name: "mcp__mongo".to_owned(),
                description: Some("MongoDB tools".to_owned()),
                instructions: None,
            },
            aliases: vec!["mongo".to_owned()],
        })
    };
    let no_guidelines = |_: &str| Vec::new();
    let none_only = |_: &str| false;
    let baseline = prepare_codemode_loadout(
        &ToolLoadout {
            declared: &declared[..2],
            namespace: &namespace,
            guidelines: &no_guidelines,
            codemode_only: &none_only,
        },
        CodemodeMode::On,
        None,
    );
    assert_eq!(
        description_of(&baseline, "codemode").unwrap(),
        create_codemode_description(&[], &CodemodeDescriptionOptions::default())
    );
    assert!(baseline.hidden_declarations.is_empty());

    let is_codemode_only = |name: &str| name == "mcp__mongo__vector_search";
    let on = prepare_codemode_loadout(
        &ToolLoadout {
            declared: &declared,
            namespace: &namespace,
            guidelines: &no_guidelines,
            codemode_only: &is_codemode_only,
        },
        CodemodeMode::On,
        None,
    );
    // Direct tools stay directly declared with `Codemode:` guidance.
    assert!(description_of(&on, "read").is_some());
    assert!(description_of(&on, "mcp__mongo__find").is_some());
    // `codemode_only` tool is not annotated as direct, is hidden from direct
    // declarations, and is listed in `codemode`'s description under its namespace.
    assert!(description_of(&on, "mcp__mongo__vector_search").is_none());
    assert_eq!(on.hidden_declarations, ["mcp__mongo__vector_search"]);
    let codemode = description_of(&on, "codemode").unwrap();
    assert!(codemode.contains("Nested tools:"));
    assert!(codemode.contains("## mcp__mongo"));
    assert!(codemode.contains("### `mcp__mongo__vector_search`"));
    assert!(!codemode.contains("### `mcp__mongo__find`"));
    assert!(!codemode.contains("### `read`"));

    // In `only` mode, all callable tools (direct + codemode-only) are hidden
    // and listed.
    let only = prepare_codemode_loadout(
        &ToolLoadout {
            declared: &declared,
            namespace: &namespace,
            guidelines: &no_guidelines,
            codemode_only: &is_codemode_only,
        },
        CodemodeMode::Only,
        None,
    );
    assert_eq!(
        only.hidden_declarations,
        ["read", "mcp__mongo__find", "mcp__mongo__vector_search"]
    );
    let codemode_only_desc = description_of(&only, "codemode").unwrap();
    assert!(codemode_only_desc.contains("### `read`"));
    assert!(codemode_only_desc.contains("### `mcp__mongo__find`"));
    assert!(codemode_only_desc.contains("### `mcp__mongo__vector_search`"));
}

/// Pi's #10343: with no budget left, `only` lists no declaration.
#[test]
fn a_zero_budget_lists_no_declaration() {
    let declared = vec![
        tool("read", "Read a file."),
        Arc::new(create_codemode_tool(None)),
    ];
    let only = loadout(&declared, CodemodeMode::Only, Some(0.0));
    assert!(
        !description_of(&only, "codemode")
            .unwrap()
            .contains("### `read`")
    );
    assert!(
        description_of(&only, "codemode")
            .unwrap()
            .contains("Nested tools:")
    );
}

/// A tool that may not be called from scripts is neither annotated,
/// listed, nor hidden.
#[test]
fn tools_scripts_cannot_call_keep_their_declarations() {
    let mut private = (*tool("private", "Private.")).clone();
    private.nested_callable = false;
    let declared = vec![Arc::new(private), Arc::new(create_codemode_tool(None))];
    let on = loadout(&declared, CodemodeMode::On, None);
    assert!(description_of(&on, "private").is_none());
    let only = loadout(&declared, CodemodeMode::Only, None);
    assert!(only.hidden_declarations.is_empty());
    assert!(
        !description_of(&only, "codemode")
            .unwrap()
            .contains("private")
    );
}

/// `visualize` draws only for a model's own call, so scripts cannot call
/// it and `only` keeps it declared.
#[test]
fn the_visualize_tool_stays_declared_in_only_mode() {
    let visualize = crate::tools::visualize::create_visualize_tool_definition().tool;
    let declared = vec![
        tool("read", "Read a file."),
        Arc::new(visualize),
        Arc::new(create_codemode_tool(None)),
    ];
    let only = loadout(&declared, CodemodeMode::Only, None);
    assert_eq!(only.hidden_declarations, ["read"]);
    assert!(
        !description_of(&only, "codemode")
            .unwrap()
            .contains("visualize")
    );
}

#[test]
fn describes_structured_results_by_their_fields() {
    assert_eq!(
        describe_script_call(&stats()),
        "Return structured stats\n\nCodemode: `tools.stats(args)` resolves to `{ files, names }`."
    );
    let mut bash = (*tool("bash", "Run a command.")).clone();
    bash.output_schema = Some(crate::tools::bash::bash_tool_output_schema());
    assert_eq!(
        describe_script_call(&bash),
        "Run a command.\n\nCodemode: `tools.bash(args)` resolves to `{ output, truncated, full_output_path?, exit_code, wall_time_seconds }`."
    );
    let mut dashed = (*tool("mcp__dev-radius__search", "Search.")).clone();
    dashed.output_schema = Some(json!({ "type": "array", "items": { "type": "string" } }));
    assert_eq!(
        describe_script_call(&dashed),
        "Search.\n\nCodemode: `tools.mcp__dev_radius__search(args)` resolves to `Array<string>`."
    );
}

#[test]
fn describes_structured_results_behind_local_refs_and_stops_at_cycles() {
    let mut top_ref = (*tool("mcp__docs__get", "Get a document.")).clone();
    top_ref.output_schema = Some(json!({
        "$ref": "#/$defs/Result~1Wrapper%20V1",
        "$defs": {
            "Result/Wrapper V1": {
                "type": "object",
                "required": ["content"],
                "properties": {
                    "content": { "type": "string" },
                    "structuredContent": { "$ref": "#/$defs/Payload" }
                }
            },
            "Payload": {
                "type": "object",
                "required": ["results"],
                "properties": {
                    "results": { "type": "array", "items": { "type": "string" } },
                    "cursor": { "type": "string" }
                }
            }
        }
    }));
    assert_eq!(
        describe_script_call(&top_ref),
        "Get a document.\n\nCodemode: `tools.mcp__docs__get(args)` resolves to `{ content, structuredContent?: { results, cursor? } }`."
    );

    // Cyclic `$ref` terminates without overflowing the stack.
    let mut cyclic = (*tool("mcp__tree__node", "Get node.")).clone();
    cyclic.output_schema = Some(json!({
        "$ref": "#/$defs/Node",
        "$defs": {
            "Node": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "parent": { "$ref": "#/$defs/Node" }
                }
            }
        }
    }));
    assert_eq!(
        describe_script_call(&cyclic),
        "Get node.\n\nCodemode: `tools.mcp__tree__node(args)` resolves to `{ id, parent?: { id, parent? } }`."
    );

    // Mutual `$ref` cycle at the root falls back cleanly.
    let mut pure_cycle = (*tool("mcp__cycle__loop", "Loop.")).clone();
    pure_cycle.output_schema = Some(json!({
        "$ref": "#/$defs/A",
        "$defs": {
            "A": { "$ref": "#/$defs/B" },
            "B": { "$ref": "#/$defs/A" }
        }
    }));
    assert_eq!(
        describe_script_call(&pure_cycle),
        "Loop.\n\nCodemode: `tools.mcp__cycle__loop(args)` resolves to `unknown`."
    );
}

#[test]
fn search_tools_omits_shared_namespace_text_when_filtering_to_one_namespace() {
    struct NamespacedHost {
        namespaces: HashMap<String, CodemodeNamespace>,
    }

    impl CodemodeHost for NamespacedHost {
        fn tool_namespace(&self, name: &str) -> Option<CodemodeNamespace> {
            self.namespaces.get(name).cloned()
        }

        fn tool_guidelines(&self, _name: &str) -> Vec<String> {
            Vec::new()
        }

        fn tool_description(&self, _name: &str) -> Option<String> {
            None
        }

        fn load_store(&self) -> BoxFuture<'static, Result<bake_codemode::StoreValues, String>> {
            Box::pin(async { Ok(bake_codemode::StoreValues::new()) })
        }

        fn append_store(
            &self,
            _data: CodemodeStoreEntryData,
        ) -> BoxFuture<'static, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn work(&self) -> Option<crate::owned_work::WorkGate> {
            None
        }
    }

    let ns = CodemodeNamespace {
        namespace: ToolNamespace {
            name: "mcp__acme".to_owned(),
            description: Some("Kubernetes orchestration platform".to_owned()),
            instructions: Some("Always pass cluster_id for production".to_owned()),
        },
        aliases: vec!["acme".to_owned()],
    };
    let tools = vec![
        tool("mcp__acme__list_pods", "List running pods."),
        tool("mcp__acme__restart_service", "Restart a service."),
        tool("mcp__other__ping", "Ping an endpoint."),
    ];
    let mut namespaces = HashMap::new();
    namespaces.insert("mcp__acme__list_pods".to_owned(), ns.clone());
    namespaces.insert("mcp__acme__restart_service".to_owned(), ns);
    let catalog = ExecuteCatalog {
        tools,
        samples: HashMap::new(),
        host: Some(Arc::new(NamespacedHost { namespaces })),
    };

    // Without a namespace filter, namespace description/instructions still match its tools.
    let cross_ns = catalog
        .answer_global("searchTools", Some(&json!(["kubernetes"])))
        .expect("cross-namespace search")
        .expect("array");
    let mut cross_names: Vec<&str> = cross_ns
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str))
        .collect();
    cross_names.sort_unstable();
    assert_eq!(
        cross_names,
        ["mcp__acme__list_pods", "mcp__acme__restart_service"]
    );

    // Within one namespace, its shared description/instructions are omitted so they do not
    // pollute every candidate in that namespace.
    let in_ns_polluted = catalog
        .answer_global(
            "searchTools",
            Some(&json!(["kubernetes", { "namespace": "acme" }])),
        )
        .expect("within-namespace search")
        .expect("array");
    assert_eq!(in_ns_polluted, json!([]));

    // Searching for a tool-specific term within that namespace still finds the right tool.
    let in_ns_specific = catalog
        .answer_global(
            "searchTools",
            Some(&json!(["pods", { "namespace": "mcp__acme" }])),
        )
        .expect("within-namespace specific search")
        .expect("array");
    let specific_names: Vec<&str> = in_ns_specific
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(specific_names, ["mcp__acme__list_pods"]);
}

fn custom(data: Value, custom_type: &str) -> SessionEntry {
    let Value::Object(raw) = json!({
        "type": "custom",
        "customType": custom_type,
        "data": data,
        "id": format!("{custom_type}-{data}"),
        "parentId": null,
        "timestamp": "1970-01-01T00:00:00.000Z",
    }) else {
        unreachable!()
    };
    SessionEntry::from_json(raw).expect("entry")
}

/// Pi's "folds store entries from the root, ignoring malformed data".
#[test]
fn folds_store_entries_from_the_root_ignoring_malformed_data() {
    let entries = [
        custom(
            json!({ "set": { "a": 1, "b": { "c": 2 } }, "delete": [] }),
            CODEMODE_STORE_ENTRY_TYPE,
        ),
        custom(
            json!({ "set": { "a": 3 }, "delete": ["b"] }),
            CODEMODE_STORE_ENTRY_TYPE,
        ),
        custom(json!({ "set": { "z": 1 } }), CODEMODE_STORE_ENTRY_TYPE),
        custom(
            json!({ "set": { "other": 1 }, "delete": [] }),
            "other-extension",
        ),
    ];
    let branch: Vec<&SessionEntry> = entries.iter().collect();
    assert_eq!(
        Value::Object(read_codemode_store(&branch)),
        json!({ "a": 3 })
    );
}

fn text(text: &str) -> OutputItem {
    OutputItem::Text {
        text: text.to_owned(),
        console: false,
    }
}

fn console(text: &str) -> OutputItem {
    OutputItem::Text {
        text: text.to_owned(),
        console: true,
    }
}

/// Pi's "marks where each text item starts and puts console lines last in
/// one text block".
#[test]
fn marks_text_items_and_puts_console_lines_last_in_one_block() {
    let items = join_adjacent_text(format_output(&[
        text("one\ntwo"),
        console("a"),
        console("b"),
        text("three\n"),
        text("4"),
    ]));
    assert_eq!(
        items,
        [Item::Text(
            "==> text 1/3 <==\none\ntwo\n==> text 2/3 <==\nthree\n==> text 3/3 <==\n4\n<console_output>\na\nb\n</console_output>".to_owned()
        )]
    );
    // One text item has no marker.
    assert_eq!(
        format_output(&[text("only")]),
        [Item::Text("only".to_owned())]
    );
}

#[test]
fn joins_text_around_images_on_their_own_lines() {
    let image = Item::Image(bake_ai::ImageContent {
        data: TINY_PNG_BASE64.to_owned(),
        mime_type: "image/png".to_owned(),
    });
    let items = join_adjacent_text(vec![
        Item::Text("a".to_owned()),
        Item::Text(String::new()),
        Item::Text("b\n".to_owned()),
        Item::Text("c".to_owned()),
        image.clone(),
        Item::Text("d".to_owned()),
    ]);
    assert_eq!(
        items,
        [
            Item::Text("a\nb\nc".to_owned()),
            image,
            Item::Text("d".to_owned())
        ]
    );
}

fn nested_call(name: &str, args: &str, status: CodemodeNestedCallStatus) -> CodemodeNestedCall {
    CodemodeNestedCall {
        id: format!("c/{name}"),
        name: name.to_owned(),
        args: args.to_owned(),
        status,
        duration_ms: Some(1.0),
        error: (status == CodemodeNestedCallStatus::Error).then(|| "no such file".to_owned()),
    }
}

fn ending(calls: Vec<CodemodeNestedCall>) -> Ending<'static> {
    Ending {
        calls: CallView {
            listed: calls,
            omitted: StatusCounts::default(),
        },
        ..Ending::default()
    }
}

fn exception(name: &str, message: &str) -> Failure {
    Failure::Exception(ScriptError {
        name: Some(name.to_owned()),
        message: message.to_owned(),
        stack: None,
    })
}

#[test]
fn formats_each_failure_kind_with_the_calls_that_ran() {
    let ok = || vec![nested_call("echo", "{}", CodemodeNestedCallStatus::Ok)];
    assert_eq!(
        format_error(
            &exception("TypeError", "x is not a function"),
            &ending(ok())
        ),
        "TypeError: x is not a function\n\nTool calls made before the failure (they are not undone): echo (ok)"
    );
    assert_eq!(
        format_error(
            &Failure::Timeout {
                message: "Execution timed out after 5 ms".to_owned()
            },
            &Ending::default()
        ),
        "Script timed out: Execution timed out after 5 ms\n\nNo tool calls were made."
    );
    assert_eq!(
        format_error(
            &Failure::Aborted {
                message: CODEMODE_ABORT_MESSAGE.to_owned()
            },
            &Ending::default()
        ),
        "Script aborted: This operation was aborted\n\nNo tool calls were made."
    );
    // The engine's busy-budget message says what to do; it is shown as is.
    assert_eq!(
        format_error(
            &Failure::Busy {
                message: "Script ran JavaScript for 30 s without waiting on a tool call (an endless loop?). Await tool calls in the loop, or set timeout_ms to allow a longer computation.".to_owned()
            },
            &ending(ok())
        ),
        "Script ran JavaScript for 30 s without waiting on a tool call (an endless loop?). Await tool calls in the loop, or set timeout_ms to allow a longer computation.\n\nTool calls made before the failure (they are not undone): echo (ok)"
    );
    assert_eq!(
        format_error(
            &Failure::Protocol {
                message: "broken".to_owned()
            },
            &Ending::default()
        ),
        "Script sandbox failed: broken\n\nNo tool calls were made."
    );
}

#[test]
fn a_timeout_names_the_calls_still_running() {
    let running = ["write".to_owned(), "bash".to_owned()];
    let ending = Ending {
        calls: CallView {
            listed: vec![
                nested_call("read", "{}", CodemodeNestedCallStatus::Ok),
                nested_call("write", "{}", CodemodeNestedCallStatus::Cancelled),
                nested_call("bash", "{}", CodemodeNestedCallStatus::Cancelled),
            ],
            omitted: StatusCounts::default(),
        },
        running: &running,
        web_fetch: false,
        idle: false,
    };
    assert_eq!(
        format_error(
            &Failure::Timeout {
                message: "Execution timed out after 5 ms".to_owned()
            },
            &ending
        ),
        "Script timed out: Execution timed out after 5 ms\nStill running when it timed out: write, bash.\n\nTool calls made before the failure (they are not undone): read (ok), write (cancelled), bash (cancelled)"
    );
}

#[test]
fn a_failed_call_is_summarized_with_its_arguments_and_the_start_of_its_error() {
    let mut failed = nested_call("read", r#"{"path":"x"}"#, CodemodeNestedCallStatus::Error);
    failed.error = Some("e".repeat(300));
    let text = format_error(&exception("Error", "boom"), &ending(vec![failed]));
    assert_eq!(
        text,
        format!(
            "Error: boom\n\nTool calls made before the failure (they are not undone): read {{\"path\":\"x\"}} (error: {}…)",
            "e".repeat(200)
        )
    );
}

#[test]
fn past_the_listed_calls_the_summary_counts_them_by_status() {
    let mut omitted = StatusCounts::default();
    for _ in 0..700 {
        omitted.add(CodemodeNestedCallStatus::Ok);
    }
    for _ in 0..44 {
        omitted.add(CodemodeNestedCallStatus::Error);
    }
    let mut listed: Vec<CodemodeNestedCall> = (0..255)
        .map(|_| nested_call("echo", "{}", CodemodeNestedCallStatus::Ok))
        .collect();
    listed.push(nested_call(
        "read",
        r#"{"path":"y"}"#,
        CodemodeNestedCallStatus::Error,
    ));
    let ending = Ending {
        calls: CallView { listed, omitted },
        ..Ending::default()
    };
    assert_eq!(
        format_error(&exception("Error", "boom"), &ending),
        "Error: boom\n\nTool calls made before the failure (they are not undone): 1000 calls (955 ok, 45 error). Failed among the last 256: read {\"path\":\"y\"} (error: no such file)"
    );
}

#[test]
fn hints_at_what_to_use_for_a_global_the_sandbox_lacks() {
    let hint = |name: &str, web_fetch: bool| {
        let text = format_error(
            &exception("ReferenceError", &format!("{name} is not defined")),
            &Ending {
                web_fetch,
                ..Ending::default()
            },
        );
        let head = text.split("\n\n").next().unwrap_or_default().to_owned();
        head.split_once('\n').map(|(_, hint)| hint.to_owned())
    };
    let timers = "There are no timers: await tool calls, or `await sleep(ms)`.";
    let node = "There are no Node APIs: use tools.read, tools.bash and the other tools.";
    let absent = "Not available in the sandbox.";
    let cases = [
        ("setTimeout", false, Some(timers)),
        ("setInterval", false, Some(timers)),
        (
            "fetch",
            false,
            Some("There is no network access from scripts."),
        ),
        (
            "fetch",
            true,
            Some("There is no fetch: use `tools.web_fetch({ url })`."),
        ),
        ("require", false, Some(node)),
        ("process", false, Some(node)),
        (
            "structuredClone",
            false,
            Some("Use JSON.parse(JSON.stringify(value))."),
        ),
        ("TextEncoder", false, Some(absent)),
        ("TextDecoder", false, Some(absent)),
        ("URL", false, Some(absent)),
        ("URLSearchParams", false, Some(absent)),
        ("crypto", false, Some(absent)),
        ("Intl", false, Some(absent)),
        ("someVariable", false, None),
    ];
    for (name, web_fetch, expected) in cases {
        assert_eq!(hint(name, web_fetch).as_deref(), expected, "{name}");
    }
    // Only a ReferenceError for a missing name gets a hint.
    let other = format_error(
        &exception("TypeError", "setTimeout is not defined"),
        &Ending::default(),
    );
    assert_eq!(
        other,
        "TypeError: setTimeout is not defined\n\nNo tool calls were made."
    );
}

fn image_item() -> Item {
    Item::Image(bake_ai::ImageContent {
        data: TINY_PNG_BASE64.to_owned(),
        mime_type: "image/png".to_owned(),
    })
}

/// The path of an `[Image saved to <path> (image/png, …)]` label, checked
/// to hold the tiny PNG.
fn saved_image_path(label: &str) -> std::path::PathBuf {
    let path = label
        .strip_prefix("[Image saved to ")
        .and_then(|rest| rest.split(" (image/png, ").next())
        .expect("a saved-image label");
    let path = std::path::PathBuf::from(path);
    assert_eq!(
        std::fs::read(&path).expect("saved image"),
        crate::mcp::tools::decode_base64(TINY_PNG_BASE64)
    );
    path
}

fn remove_output(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

/// Pi's saved images: each image follows its path, and one shown twice is
/// saved once.
#[tokio::test]
async fn saves_each_image_once_and_names_it_before_the_image() {
    let items = save_images(
        vec![Item::Text("a".to_owned()), image_item(), image_item()],
        None,
    )
    .await;
    assert_eq!(items.len(), 5);
    let (Item::Text(first), Item::Text(second)) = (&items[1], &items[3]) else {
        panic!("labels before the images: {items:?}");
    };
    assert_eq!(first, second);
    assert!(first.ends_with(" (image/png, 70B)]"), "{first}");
    assert_eq!(items[2], image_item());
    let path = saved_image_path(first);
    remove_output(&path);
}

/// Pi's "truncates output to the token budget and spills the full text".
#[tokio::test]
async fn truncates_output_to_the_token_budget_and_spills_the_full_text() {
    let output: Vec<OutputItem> = (0..100).map(|i| text(&format!("row {i}"))).collect();
    let mut items = format_output(&output);
    items.push(image_item());
    let (items, path) = truncate_output(join_adjacent_text(items), 30, None).await;
    let path = path.expect("a spill file");
    let Item::Text(text) = &items[0] else {
        panic!("text first: {items:?}");
    };
    assert!(text.starts_with("Warning: truncated output (original token count: "));
    assert!(text.contains("tokens truncated"));
    assert!(text.ends_with(&format!(
        "\n\n[Full output: {path} (read with offset/limit)]"
    )));
    assert!(!text.contains("row 50\n"));
    assert_eq!(items[1], image_item());
    assert_eq!(items.len(), 2);
    assert_eq!(
        std::fs::read_to_string(&path).expect("spill"),
        (0..100)
            .map(|i| format!("==> text {}/100 <==\nrow {i}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    );
    remove_output(std::path::Path::new(&path));

    let (small, path) =
        truncate_output(vec![Item::Text("{\"ok\":true}".to_owned())], 10, None).await;
    assert!(path.is_none());
    assert_eq!(small, [Item::Text("{\"ok\":true}".to_owned())]);
}

/// The text of each block after the header, images as `<image>`, and the
/// header checked.
fn result_text(result: &AgentToolResult) -> String {
    let (header, items) = result.content.split_first().expect("a header");
    let UserContentBlock::Text(header) = header else {
        panic!("no header");
    };
    let lines: Vec<&str> = header.text.split('\n').collect();
    assert!(
        matches!(lines.first(), Some(&("Script completed" | "Script failed"))),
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

async fn run_detached(code: &str) -> Result<AgentToolResult, String> {
    execute_with(
        "direct".to_owned(),
        json!({ "code": code }),
        None,
        AgentToolUpdateCallback::ignore(),
        ToolContext::detached(),
        None,
        Admission::process(),
    )
    .await
}

/// Pi's "runs without a session, starting from an empty store".
#[tokio::test]
async fn runs_without_a_session_starting_from_an_empty_store() {
    let result = run_detached(
        "const next = (load(\"count\") ?? 0) + 1;\nstore(\"count\", next);\nreturn next;",
    )
    .await
    .expect("result");
    assert!(!result.is_error);
    assert_eq!(result_text(&result), "1");
    assert_eq!(result.details, Some(json!({ "calls": [] })));
}

/// A host whose store cannot be written.
struct UnwritableStore;

impl CodemodeHost for UnwritableStore {
    fn tool_namespace(&self, _name: &str) -> Option<CodemodeNamespace> {
        None
    }

    fn tool_guidelines(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }

    fn tool_description(&self, _name: &str) -> Option<String> {
        None
    }

    fn load_store(&self) -> BoxFuture<'static, Result<bake_codemode::StoreValues, String>> {
        Box::pin(async { Ok(bake_codemode::StoreValues::new()) })
    }

    fn append_store(
        &self,
        _data: CodemodeStoreEntryData,
    ) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async { Err("disk full".to_owned()) })
    }

    fn work(&self) -> Option<crate::owned_work::WorkGate> {
        None
    }
}

/// A store write that fails keeps the script's result and says so after
/// its output.
#[tokio::test]
async fn a_failed_store_write_keeps_the_result() {
    let result = execute_with(
        "c".to_owned(),
        json!({ "code": "store(\"count\", 1);\ntext(\"stored\");\nreturn 1;" }),
        None,
        AgentToolUpdateCallback::ignore(),
        ToolContext::detached(),
        Some(Arc::new(UnwritableStore)),
        Admission::process(),
    )
    .await
    .expect("result");
    assert!(!result.is_error);
    assert_eq!(
        result_text(&result),
        "==> text 1/2 <==\nstored\n==> text 2/2 <==\n1\n[The codemode store could not be written: disk full]"
    );
}

/// Pi's "applies the timeout_ms option and rejects invalid options".
#[tokio::test]
async fn applies_the_timeout_option_and_rejects_invalid_options() {
    let timed_out = run_detached("// @options: {\"timeout_ms\": 200}\nwhile (true) {}")
        .await
        .expect("result");
    assert!(timed_out.is_error);
    assert!(result_text(&timed_out).contains("Script error:\nScript timed out"));

    assert_eq!(
        run_detached("// @options: {\"yield\": 1}\ntext(1)").await,
        Err("@options only supports `max_output_tokens` and `timeout_ms`; got `yield`".to_owned())
    );
    assert_eq!(
        run_detached("// count\n// @options: {\"timeout_ms\": 200}\nwhile (true) {}").await,
        Err(
            "The // @options: line must be the first line of the input; found one on line 2"
                .to_owned()
        )
    );
}

/// Pi's "limits script memory so runaway allocations fail inside the
/// script".
#[tokio::test]
async fn limits_script_memory_so_runaway_allocations_fail_inside_the_script() {
    let result = run_detached(
        "// @options: {\"timeout_ms\": 30000}\nlet a = [];\ntry { while (true) a.push(\"x\".repeat(1 << 20) + a.length); } catch (error) { const n = a.length; a = null; return { n, error: String(error) }; }",
    )
    .await
    .expect("result");
    assert!(!result.is_error, "{}", result_text(&result));
    let value: Value = serde_json::from_str(&result_text(&result)).expect("json");
    assert!(value["error"].as_str().unwrap().contains("out of memory"));
    assert!(value["n"].as_u64().unwrap() < 512);
}

/// Pi's "formats output at the item limit in linear time".
#[tokio::test]
async fn formats_output_at_the_item_limit_in_linear_time() {
    let started = std::time::Instant::now();
    let result = run_detached("for (let i = 0; i < 100000; i++) text(\"\");")
        .await
        .expect("result");
    let elapsed = started.elapsed();
    if let Some(path) = result
        .details
        .as_ref()
        .and_then(|details| details["fullOutputPath"].as_str())
    {
        remove_output(std::path::Path::new(path));
    }
    assert!(!result.is_error);
    assert!(result_text(&result).contains("==> text 100000/100000 <=="));
    assert!(elapsed < std::time::Duration::from_secs(20), "{elapsed:?}");
}

/// Pi's "reports script failures as results that keep partial output".
#[tokio::test]
async fn reports_failures_with_partial_output() {
    let result =
        run_detached("text(\"partial\");\nconsole.log(\"log\");\nthrow new Error(\"boom\");")
            .await
            .expect("result");
    assert!(result.is_error);
    let text = result_text(&result);
    assert!(
        text.starts_with(
            "partial\n<console_output>\nlog\n</console_output>\nScript error:\nError: boom\n"
        ),
        "{text}"
    );
    assert!(text.contains("codemode.js:3"), "{text}");
    assert!(text.ends_with("No tool calls were made."), "{text}");
}

/// Pi's saved images through a script: the label before each image.
#[tokio::test]
async fn image_output_is_saved_and_returned_as_image_content() {
    let result = run_detached(&format!(
        "image(\"data:image/png;base64,{TINY_PNG_BASE64}\");\ntext(\"after\");"
    ))
    .await
    .expect("result");
    let text = result_text(&result);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[1], "<image>");
    assert_eq!(lines[2], "after");
    remove_output(&saved_image_path(lines[0]));
    assert_eq!(
        result.content[2],
        UserContentBlock::Image(bake_ai::ImageContent {
            data: TINY_PNG_BASE64.to_owned(),
            mime_type: "image/png".to_owned(),
        })
    );
}

/// Without a session the discovery functions see no tools.
#[tokio::test]
async fn discovery_without_tools_finds_nothing() {
    let result = run_detached(
        "return [ALL_TOOLS.length, (await searchTools(\"read\")).length, await describeTool(\"read\") === undefined, await describeNamespace(\"x\") === undefined]",
    )
    .await
    .expect("result");
    assert_eq!(result_text(&result), "[0,0,true,true]");
    let invalid = run_detached(
        "const attempt = async (fn) => { try { await fn(); return 'ok'; } catch (error) { return error.message; } };\nreturn [await attempt(() => searchTools(1)), await attempt(() => searchTools('x', { limit: 0 })), await attempt(() => searchTools('x', { namespace: 1 })), await attempt(() => describeTool()), await attempt(() => describeNamespace(2))]",
    )
    .await
    .expect("result");
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&invalid)).unwrap(),
        json!([
            "searchTools() expects a query string",
            "searchTools() limit must be a positive integer",
            "searchTools() namespace must be a string",
            "describeTool() expects a tool name",
            "describeNamespace() expects a namespace name",
        ])
    );
}

/// The partial results publish the call records, empty before the first
/// call.
#[tokio::test]
async fn publishes_the_running_script_before_its_first_call() {
    let updates: Arc<Mutex<Vec<AgentToolResult>>> = Arc::default();
    let seen = Arc::clone(&updates);
    let result = execute_with(
        "c".to_owned(),
        json!({ "code": "return 1" }),
        None,
        AgentToolUpdateCallback::new(move |partial| seen.lock().unwrap().push(partial)),
        ToolContext::detached(),
        None,
        Admission::new(MAX_CONCURRENT_CODEMODE_SCRIPTS),
    )
    .await
    .expect("result");
    assert_eq!(result_text(&result), "1");
    let updates = updates.lock().unwrap();
    assert_eq!(updates.len(), 1);
    assert!(updates[0].content.is_empty());
    assert_eq!(updates[0].details, Some(json!({ "calls": [] })));
}

fn run_admitted(
    code: &str,
    signal: Option<bake_ai::AbortSignal>,
    admission: &Admission,
) -> impl Future<Output = Result<AgentToolResult, String>> + Send + 'static {
    run_watched(code, signal, admission, AgentToolUpdateCallback::ignore())
}

fn run_watched(
    code: &str,
    signal: Option<bake_ai::AbortSignal>,
    admission: &Admission,
    on_update: AgentToolUpdateCallback,
) -> impl Future<Output = Result<AgentToolResult, String>> + Send + 'static {
    execute_with(
        "worker-admission".to_owned(),
        json!({ "code": code }),
        signal,
        on_update,
        ToolContext::detached(),
        None,
        admission.clone(),
    )
}

/// A callback that sends each partial result to the returned receiver.
fn updates() -> (
    AgentToolUpdateCallback,
    tokio::sync::mpsc::UnboundedReceiver<AgentToolResult>,
) {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let callback = AgentToolUpdateCallback::new(move |partial| {
        let _ = sender.send(partial);
    });
    (callback, receiver)
}

const WAITING_FOR_A_WORKER: &str =
    "Waiting for a free codemode worker: all 2 are running other scripts.";

/// Waits for `count` partial results that say a script waits for a slot.
async fn waiting_for_a_worker(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<AgentToolResult>,
    count: usize,
) {
    let mut seen = 0;
    while seen < count {
        let partial = receiver.recv().await.expect("an update");
        if partial.content.first().is_some_and(|block| {
            matches!(block, UserContentBlock::Text(text) if text.text == WAITING_FOR_A_WORKER)
        }) {
            assert_eq!(
                partial.details,
                Some(json!({ "calls": [], CODEMODE_WAITING_DETAIL: true }))
            );
            seen += 1;
        }
    }
}

/// Waits until `free` slots are free, as when the scripts that held the
/// others have exited.
async fn wait_for_free_slots(admission: &Admission, free: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while admission.slots().available_permits() != free {
        assert!(
            std::time::Instant::now() < deadline,
            "{free} slots never came free"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Pi v1.4.0's `codemode-worker-admission.test.ts` "bounds surviving
/// workers", with Bake's script threads as the workers and the slots the
/// test holds as threads still exiting: at capacity a script waits instead
/// of failing (#11184), one aborted or timed out while waiting never
/// starts, and an admitted script's slot comes free again. The slot goes to
/// the script's `ExitHook`, which `bake-codemode`'s `tests/codemode/lifetime.rs`
/// shows runs when the thread exits; this test cannot tell that from the
/// result returning.
#[tokio::test]
async fn a_script_waits_for_a_slot_and_starts_when_one_comes_free() {
    let admission = Admission::new(MAX_CONCURRENT_CODEMODE_SCRIPTS);
    let held_one = Arc::clone(admission.slots())
        .try_acquire_owned()
        .expect("slot");
    let held_two = Arc::clone(admission.slots())
        .try_acquire_owned()
        .expect("slot");

    let (on_update, mut waiting_updates) = updates();
    let waiting = tokio::spawn(run_watched("return 3", None, &admission, on_update));
    waiting_for_a_worker(&mut waiting_updates, 1).await;
    let controller = bake_ai::AbortController::new();
    let (on_update, mut receiver) = updates();
    let aborted = tokio::spawn(run_watched(
        "while (true) {}",
        Some(controller.signal()),
        &admission,
        on_update,
    ));
    waiting_for_a_worker(&mut receiver, 1).await;
    controller.abort();
    let aborted = aborted.await.expect("task").expect("result");
    assert!(aborted.is_error);
    assert_eq!(aborted.details, Some(json!({ "calls": [] })));
    assert_eq!(
        result_text(&aborted),
        "Script error:\nScript aborted: This operation was aborted\n\nThe script did not start."
    );

    let timed_out = run_admitted(
        "// @options: {\"timeout_ms\": 50}\nreturn 1",
        None,
        &admission,
    )
    .await
    .expect("result");
    assert!(timed_out.is_error);
    assert_eq!(
        result_text(&timed_out),
        "Script error:\nScript timed out: Execution timed out after 50 ms while waiting for a free codemode worker. Make these tool calls directly instead of through codemode, or retry later.\n\nThe script did not start."
    );

    assert!(!waiting.is_finished());
    assert_eq!(admission.slots().available_permits(), 0);

    // Freeing one slot admits exactly the waiting script, whose slot is
    // free again once it has finished.
    drop(held_one);
    let admitted = waiting.await.expect("task").expect("result");
    assert!(!admitted.is_error);
    assert_eq!(result_text(&admitted), "3");
    // Once it has its slot, a partial result without the waiting marker
    // replaces the one that had it, though the script made no call.
    let mut after = Vec::new();
    while let Ok(partial) = waiting_updates.try_recv() {
        after.push(partial.details);
    }
    assert_eq!(after, [Some(json!({ "calls": [] }))]);
    wait_for_free_slots(&admission, 1).await;
    drop(held_two);
}

/// An already-aborted script takes no slot and reports that it did not
/// start, even with a slot free.
#[tokio::test]
async fn an_aborted_script_takes_no_slot() {
    let admission = Admission::new(MAX_CONCURRENT_CODEMODE_SCRIPTS);
    let controller = bake_ai::AbortController::new();
    controller.abort();
    let aborted = run_admitted("return 1", Some(controller.signal()), &admission)
        .await
        .expect("result");
    assert!(aborted.is_error);
    assert!(
        result_text(&aborted)
            .ends_with("Script aborted: This operation was aborted\n\nThe script did not start.")
    );
    assert_eq!(
        admission.slots().available_permits(),
        MAX_CONCURRENT_CODEMODE_SCRIPTS
    );
}

/// Pi's "queues a concurrent burst behind two workers": two scripts of a
/// burst start and the rest wait, so aborting them all stops two running
/// scripts and four that never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queues_a_concurrent_burst_behind_two_scripts() {
    let admission = Admission::new(MAX_CONCURRENT_CODEMODE_SCRIPTS);
    let controller = bake_ai::AbortController::new();
    let (on_update, mut receiver) = updates();
    let runs: Vec<_> = (0..6)
        .map(|_| {
            tokio::spawn(run_watched(
                "while (true) {}",
                Some(controller.signal()),
                &admission,
                on_update.clone(),
            ))
        })
        .collect();
    drop(on_update);
    wait_for_free_slots(&admission, 0).await;
    waiting_for_a_worker(&mut receiver, 4).await;
    assert!(runs.iter().all(|run| !run.is_finished()));
    controller.abort();
    let (mut stopped, mut never_started) = (0, 0);
    for run in runs {
        let text = result_text(&run.await.expect("task").expect("result"));
        if text.ends_with("The script did not start.") {
            never_started += 1;
        } else if text.contains("Script aborted: This operation was aborted") {
            stopped += 1;
        }
    }
    assert_eq!((stopped, never_started), (2, 4));
    wait_for_free_slots(&admission, MAX_CONCURRENT_CODEMODE_SCRIPTS).await;
}

/// A host that is, or is not, a subagent's session.
struct SessionKind {
    subagent: bool,
}

impl CodemodeHost for SessionKind {
    fn tool_namespace(&self, _name: &str) -> Option<CodemodeNamespace> {
        None
    }

    fn tool_guidelines(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }

    fn tool_description(&self, _name: &str) -> Option<String> {
        None
    }

    fn load_store(&self) -> BoxFuture<'static, Result<bake_codemode::StoreValues, String>> {
        Box::pin(async { Ok(bake_codemode::StoreValues::new()) })
    }

    fn append_store(
        &self,
        _data: CodemodeStoreEntryData,
    ) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn work(&self) -> Option<crate::owned_work::WorkGate> {
        None
    }

    fn is_subagent(&self) -> bool {
        self.subagent
    }
}

async fn run_in_session(code: &str, subagent: bool) -> AgentToolResult {
    execute_codemode(
        "pools".to_owned(),
        json!({ "code": code }),
        None,
        AgentToolUpdateCallback::ignore(),
        ToolContext::detached(),
        Some(Arc::new(SessionKind { subagent })),
    )
    .await
    .expect("result")
}

/// A subagent's script does not wait behind its parent's: subagents'
/// sessions draw from slots of their own, so with every top-level slot
/// taken a subagent's script still runs, and a top-level one waits.
#[tokio::test]
async fn subagent_scripts_draw_from_slots_of_their_own() {
    let process = Admission::process();
    let held: Vec<_> = (0..MAX_CONCURRENT_CODEMODE_SCRIPTS)
        .map(|_| {
            Arc::clone(process.slots())
                .try_acquire_owned()
                .expect("slot")
        })
        .collect();
    let child = run_in_session("return 'child'", true).await;
    assert!(!child.is_error, "{}", result_text(&child));
    assert_eq!(result_text(&child), "child");
    let parent = run_in_session("// @options: {\"timeout_ms\": 20}\nreturn 'parent'", false).await;
    assert!(parent.is_error);
    assert!(
        result_text(&parent).ends_with("while waiting for a free codemode worker. Make these tool calls directly instead of through codemode, or retry later.\n\nThe script did not start."),
        "{}",
        result_text(&parent)
    );
    drop(held);
}

/// Without `timeout_ms`, a script waits for a slot for ten minutes, not
/// one, and then says to make the calls directly.
#[tokio::test(start_paused = true)]
async fn a_script_without_a_timeout_waits_ten_minutes_for_a_slot() {
    let admission = Admission::new(MAX_CONCURRENT_CODEMODE_SCRIPTS);
    let held: Vec<_> = (0..MAX_CONCURRENT_CODEMODE_SCRIPTS)
        .map(|_| {
            Arc::clone(admission.slots())
                .try_acquire_owned()
                .expect("slot")
        })
        .collect();
    let (on_update, mut receiver) = updates();
    let started = tokio::time::Instant::now();
    let waiting = tokio::spawn(run_watched("return 1", None, &admission, on_update));
    waiting_for_a_worker(&mut receiver, 1).await;
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());
    let refused = waiting.await.expect("task").expect("result");
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(600));
    assert!(refused.is_error);
    assert_eq!(
        result_text(&refused),
        "Script error:\nNo codemode worker became free within 10 minutes: all 2 are running other scripts in this process. Make these tool calls directly instead of through codemode.\n\nThe script did not start."
    );
    drop(held);
}

/// `sleep(ms)` waits on Tokio's clock, at most five minutes a call, and
/// keeps the script from failing as one that waits on nothing; anything
/// but a non-negative number rejects.
#[tokio::test(start_paused = true)]
async fn sleep_waits_at_most_five_minutes_and_rejects_bad_durations() {
    let started = tokio::time::Instant::now();
    let slept = run_detached("await sleep(1e12);\nreturn 'woke'")
        .await
        .expect("result");
    assert!(!slept.is_error, "{}", result_text(&slept));
    assert_eq!(result_text(&slept), "woke");
    assert_eq!(
        started.elapsed(),
        std::time::Duration::from_millis(MAX_SLEEP_MS)
    );

    let rejected = run_detached(
        "const attempt = async (ms) => { try { await sleep(ms); return 'ok'; } catch (error) { return error.message; } };\nreturn [await attempt(-1), await attempt('5'), await attempt()]",
    )
    .await
    .expect("result");
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&rejected)).unwrap(),
        json!([
            "sleep(ms) expects a non-negative number of milliseconds",
            "sleep(ms) expects a non-negative number of milliseconds",
            "sleep(ms) expects a non-negative number of milliseconds",
        ])
    );
}

/// A sleep the script does not await ends with the script instead of
/// holding its result. The bound is the property: an uncancelled sleep
/// would hold it for five minutes.
#[tokio::test]
async fn an_unawaited_sleep_is_cancelled_with_the_script() {
    let started = std::time::Instant::now();
    let result = run_detached("sleep(300000);\nreturn 1")
        .await
        .expect("result");
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(result_text(&result), "1");
    assert!(started.elapsed() < std::time::Duration::from_secs(120));
}

/// Call records publish at most every 100 ms, and list at most the last
/// `MAX_LISTED_CALLS` calls with counts by status of the others.
#[tokio::test(start_paused = true)]
async fn publishes_call_records_at_most_ten_times_a_second_and_lists_the_last_256() {
    let published: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = Arc::clone(&published);
    let records = Records::new(
        "c".to_owned(),
        AgentToolUpdateCallback::new(move |partial| {
            seen.lock().unwrap().push(partial.details.expect("details"));
        }),
    );
    let tool = echo();
    for n in 0..1000 {
        let index = records.record(&tool, "{}");
        records.settle(index, |call| {
            call.status = if n % 10 == 0 {
                CodemodeNestedCallStatus::Error
            } else {
                CodemodeNestedCallStatus::Ok
            };
        });
    }
    assert_eq!(published.lock().unwrap().len(), 1);
    let due = records.flush_at().expect("a change to publish");
    tokio::time::advance(std::time::Duration::from_millis(100)).await;
    assert!(tokio::time::Instant::now() >= due);
    records.flush();
    assert_eq!(records.flush_at(), None);
    let published = published.lock().unwrap();
    assert_eq!(published.len(), 2);
    let last = &published[1];
    assert_eq!(
        last["calls"].as_array().map(Vec::len),
        Some(MAX_LISTED_CALLS)
    );
    assert_eq!(
        last["omittedCalls"],
        json!({ "running": 0, "ok": 669, "error": 75, "cancelled": 0 })
    );
    let view = records.finish();
    assert_eq!(view.counts().total(), 1000);
    assert_eq!(view.counts().error, 100);
}

/// A script without `timeout_ms` that only sleeps fails once it has gone
/// `CODEMODE_IDLE_BOUND` without a tool call, on Tokio's clock.
#[tokio::test(start_paused = true)]
async fn a_script_that_only_sleeps_ends_at_the_idle_bound() {
    let started = tokio::time::Instant::now();
    let result = run_detached("for (;;) await sleep(1000);")
        .await
        .expect("result");
    assert_eq!(started.elapsed(), CODEMODE_IDLE_BOUND);
    assert!(result.is_error);
    assert_eq!(
        result_text(&result),
        "Script error:\nScript made no tool call for 10 minutes (a loop that only sleeps?). End the script when there is nothing to call, or set timeout_ms to allow a longer wait.\n\nNo tool calls were made."
    );
    // A script's own timeout_ms replaces the bound.
    let started = tokio::time::Instant::now();
    let result = run_detached("// @options: {\"timeout_ms\": 1200000}\nfor (let i = 0; i < 4; i++) await sleep(300000);\nreturn 'slept'")
        .await
        .expect("result");
    assert_eq!(result_text(&result), "slept");
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(1200));
}

/// Waits the host answers at once, a discovery global or `sleep(0)`, end
/// at the idle bound too: each answer checks it.
#[tokio::test(start_paused = true)]
async fn a_loop_of_instant_answers_ends_at_the_idle_bound() {
    for code in [
        "for (;;) await describeTool(\"read\");",
        "for (;;) await sleep(0);",
    ] {
        let mut run = tokio::spawn(run_detached(code));
        // Virtual time moves only here; the script starts on its own thread
        // in real time, so steps go on until it has ended, within a
        // generous bound against a hang.
        let hang = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let result = loop {
            tokio::select! {
                result = &mut run => break result.expect("task").expect("result"),
                () = tokio::time::advance(std::time::Duration::from_secs(60)) => {
                    assert!(std::time::Instant::now() < hang, "{code} never ended");
                    tokio::task::yield_now().await;
                }
            }
        };
        assert!(result.is_error, "{code}");
        assert!(
            result_text(&result)
                .starts_with("Script error:\nScript made no tool call for 10 minutes"),
            "{code}: {}",
            result_text(&result)
        );
    }
}

/// Pi's "reads the limit from PI_CODEMODE_MAX_WORKERS" and "ignores an
/// invalid PI_CODEMODE_MAX_WORKERS", for Bake's spelling of the setting.
#[test]
fn reads_the_slot_limit_from_the_environment() {
    let limit = |bake: Option<&str>| {
        max_codemode_workers(|name| {
            (name == BAKE_CODEMODE_MAX_WORKERS_ENV)
                .then_some(bake)
                .flatten()
                .map(Into::into)
        })
    };
    assert_eq!(limit(None), 2);
    assert_eq!(limit(Some("3")), 3);
    assert_eq!(limit(Some(" 4 ")), 4);
    assert_eq!(limit(Some("")), 2);
    assert_eq!(limit(Some("1e1")), 10);
    for invalid in ["0", "-1", "1.5", "two", "Infinity", "NaN"] {
        assert_eq!(limit(Some(invalid)), 2, "{invalid}");
    }
    assert_eq!(limit(Some("1e300")), tokio::sync::Semaphore::MAX_PERMITS);
}
