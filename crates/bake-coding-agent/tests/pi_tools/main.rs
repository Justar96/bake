//! Bake's file tools against Pi v1.1.0's own output, recorded in
//! `tests/fixtures/pi-tools/golden.json`.
//!
//! Each test names the Pi test it follows; the recorded cases cover the
//! non-bash cases of Pi's `test/tools.test.ts`, `edit-tool-legacy-input`,
//! `builtin-tool-strict-mode`, `tool-result-images`, `default-tools-setting`,
//! and `path-utils` resolution through the tools. Where Pi v1.5.2 changed a
//! recorded definition or result, the test names the change and states
//! the v1.5.2 expectation from Pi's source; the recording is unchanged.
// The recorded cases use POSIX paths and modes, so most cases and their
// helpers build on Unix only.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

mod support;

use std::path::Path;
use std::sync::Arc;

use bake_agent::{AgentToolResult, AgentToolUpdateCallback, ToolEffect};
use bake_ai::{AbortController, ConstrainedSampling, ImageContent, Model, UserContentBlock};
use bake_coding_agent::system_prompt::{SystemPromptOptions, build_system_prompt_sections};
use bake_coding_agent::tools::bash::{BashToolOptions, create_bash_tool};
use bake_coding_agent::tools::definition::ToolDefinition;
use bake_coding_agent::tools::edit::prepare_edit_arguments;
use bake_coding_agent::tools::image::ImageResizeOptions;
use bake_coding_agent::tools::image::normalize_tool_result_images;
use bake_coding_agent::tools::index::{
    ALL_TOOL_NAMES, DEFAULT_TOOL_NAMES, NoTools, ToolSelectionOptions, ToolsOptions,
    apply_tool_modifiers, create_all_tool_definitions, create_coding_tool_definitions,
    create_read_only_tool_definitions, create_tool_definition, get_tool_list_error,
    resolve_default_tools, select_tools, tool_name_matcher,
};
use bake_coding_agent::tools::read::ReadToolOptions;
use base64::Engine as _;
use serde_json::{Value, json};
use support::{golden, scrub, setup, substitute};

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect()
}

fn definitions(options: &ToolsOptions) -> Vec<ToolDefinition> {
    create_all_tool_definitions(Path::new("/workspace"), options)
}

fn constrained_sampling(sampling: &Option<ConstrainedSampling>) -> Value {
    match sampling {
        None => Value::Null,
        Some(ConstrainedSampling::JsonSchema { strict }) => {
            json!({ "type": "json_schema", "strict": strict })
        }
        Some(other) => panic!("unexpected sampling {other:?}"),
    }
}

/// The grep `glob` description of Pi v1.5.2 (`grepSchema` in
/// `src/core/tools/grep.ts` at `b4afddd`, from `6bf2ab9bb`, #11895), which
/// replaced the recorded v1.1.0 text.
const GREP_GLOB_V1_5_2: &str = "Filter files by glob pattern, relative to path, e.g. '*.ts', 'src/**/*.ts' or '**/*.spec.ts'. A pattern without '/' matches file names at any depth";

/// Recorded v1.1.0 cases whose result Pi v1.5.2 changed, with the result
/// its source at `b4afddd` gives.
fn revised_in_v1_5_2(tool: &str, name: &str) -> Option<Value> {
    match (tool, name) {
        // `676af1d77` (#11747): ls takes `Math.max(1, Math.floor(limit))`,
        // so `limit: 0` lists the directory's one entry instead of
        // "(empty directory)", as Pi's "should treat limits below 1 as 1
        // and floor fractional limits" expects.
        ("ls", "limit-zero") => Some(json!({
            "content": [{ "type": "text", "text": "a" }],
            "details": null,
            "structuredContent": null,
        })),
        _ => None,
    }
}

/// Pi: `builtin-tool-strict-mode.test.ts` and the definitions every tool
/// test builds: names, labels, descriptions, schemas, output schemas,
/// sampling, prompt text, legacy-input shims, and execution modes.
#[test]
fn definitions_match_pi() {
    let recorded = golden()["definitions"].as_object().expect("definitions");
    let built = definitions(&ToolsOptions::default());
    let names: Vec<&str> = built.iter().map(|definition| definition.name()).collect();
    assert_eq!(
        names,
        ["read", "edit", "write", "grep", "find", "ls"],
        "bash and powershell are not ported"
    );
    for definition in &built {
        let tool = &definition.tool;
        let mut pi = recorded[&tool.name].clone();
        if tool.name == "grep" {
            pi["parameters"]["properties"]["glob"]["description"] = json!(GREP_GLOB_V1_5_2);
        }
        // Bake's builtin file tools contribute no prompt guidelines; their
        // tool descriptions and parameter schemas already document their use.
        if matches!(tool.name.as_str(), "read" | "edit" | "write") {
            pi["promptGuidelines"] = Value::Null;
        }
        let pi = &pi;
        let mine = json!({
            "name": tool.name,
            "label": tool.label,
            "description": tool.description,
            "parameters": tool.parameters,
            "outputSchema": tool.output_schema,
            "constrainedSampling": constrained_sampling(&tool.constrained_sampling),
            "promptSnippet": definition.prompt_snippet,
            "promptGuidelines": definition.prompt_guidelines,
            "hasPrepareArguments": tool.prepare_arguments.is_some(),
            "executionMode": tool.execution_mode.map(|mode| json!(mode)),
        });
        assert_eq!(&mine, pi, "definition of {}", tool.name);
        // Byte for byte, keys in Pi's order.
        assert_eq!(
            serde_json::to_string(&tool.parameters).expect("json"),
            serde_json::to_string(&pi["parameters"]).expect("json"),
            "parameter order of {}",
            tool.name
        );
        let contribution = &golden()["contributions"][&tool.name];
        assert_eq!(
            definition.prompt_snippet.as_deref(),
            contribution["snippet"].as_str()
        );
        let guidelines = definition.prompt_guidelines.clone().unwrap_or_default();
        assert!(guidelines.is_empty(), "{}", tool.name);
    }
}

/// Bake: the native observations declare `Read`, the file changes `Write`,
/// and `bash` `Exec`, in their own constructors; a tool built with the same
/// name declares nothing.
#[test]
fn native_tools_declare_their_effects() {
    let bash = bake_coding_agent::tools::definition::create_tool_definition_from_agent_tool(
        create_bash_tool("/workspace", BashToolOptions::default()),
    );
    let options = ToolsOptions {
        bash: Some(bash),
        ..ToolsOptions::default()
    };
    for definition in definitions(&options) {
        let expected = match definition.name() {
            "read" | "grep" | "find" | "ls" => ToolEffect::Read,
            "edit" | "write" => ToolEffect::Write,
            "bash" => ToolEffect::Exec,
            other => panic!("unexpected tool {other}"),
        };
        assert_eq!(
            definition.tool.effect,
            Some(expected),
            "{}",
            definition.name()
        );
    }
    let remote = bake_agent::AgentTool::new(
        "read",
        "read",
        "remote readOnlyHint",
        json!({}),
        |_, _, _, _, _ctx| Box::pin(async { Ok(AgentToolResult::text("remote")) }),
    );
    assert_eq!(remote.effect, None);
}

/// Pi: `index.ts`'s sets, and the bash slot.
#[test]
fn tool_sets_follow_pi_and_take_bash_from_its_slot() {
    let cwd = Path::new("/workspace");
    let names =
        |set: Vec<ToolDefinition>| set.iter().map(|d| d.name().to_owned()).collect::<Vec<_>>();
    let none = ToolsOptions::default();
    assert_eq!(
        names(create_coding_tool_definitions(cwd, &none)),
        ["read", "edit", "write"]
    );
    assert_eq!(
        names(create_read_only_tool_definitions(cwd, &none)),
        ["read", "grep", "find", "ls"]
    );
    let bash = bake_coding_agent::tools::definition::create_tool_definition_from_agent_tool(
        bake_agent::AgentTool::new(
            "bash",
            "bash",
            "stand-in",
            json!({"type": "object"}),
            |_, _, _, _, _ctx| Box::pin(async { Ok(AgentToolResult::text("")) }),
        ),
    );
    let with_bash = ToolsOptions {
        bash: Some(bash),
        ..ToolsOptions::default()
    };
    assert_eq!(
        names(create_coding_tool_definitions(cwd, &with_bash)),
        DEFAULT_TOOL_NAMES
    );
    assert_eq!(
        names(create_all_tool_definitions(cwd, &with_bash)),
        ["read", "bash", "edit", "write", "grep", "find", "ls"]
    );
    assert_eq!(ALL_TOOL_NAMES.len(), 8);
    assert!(create_tool_definition("powershell", cwd, &with_bash).is_none());
    assert!(create_tool_definition("nope", cwd, &with_bash).is_none());
}

/// Builtin tools contribute no prompt guidelines; `<rules>` holds only
/// Bake's core rules unless a tool supplies guidelines, which propagate
/// only when that tool is selected.
#[test]
fn tool_guidelines_match_pi() {
    let built = definitions(&ToolsOptions::default());
    assert!(
        built.iter().all(|definition| definition
            .prompt_guidelines
            .as_ref()
            .is_none_or(Vec::is_empty)),
        "builtin tools should not contribute prompt guidelines"
    );
    let lines = |section: &str| -> Vec<String> {
        section
            .lines()
            .filter(|line| *line != "<rules>" && *line != "</rules>")
            .map(str::to_owned)
            .collect()
    };
    for case in golden()["prompts"].as_array().expect("prompts") {
        let mut options = SystemPromptOptions::new("/work");
        options.selected_tools = strings(&case["selected"]);
        let sections = build_system_prompt_sections(&options).expect("sections");
        let rules = sections
            .iter()
            .find(|(name, _)| name == "rules")
            .map(|(_, text)| lines(text))
            .unwrap_or_default();
        let has = |name: &str| options.selected_tools.iter().any(|tool| tool == name);
        let own = if has("edit") && has("bash") { 4 } else { 3 };
        assert_eq!(rules.len(), own, "{:?}: {rules:?}", case["selected"]);

        // Supplied tool guidelines propagate only for selected tools.
        let supplied = "Follow supplied read guideline.";
        options
            .tool_guidelines
            .push(("read".to_owned(), vec![supplied.to_owned()]));
        let with_supplied = build_system_prompt_sections(&options).expect("sections");
        let rules_with_supplied = with_supplied
            .iter()
            .find(|(name, _)| name == "rules")
            .map(|(_, text)| lines(text))
            .unwrap_or_default();
        if has("read") {
            assert_eq!(rules_with_supplied.len(), own + 1, "{:?}", case["selected"]);
            assert_eq!(
                rules_with_supplied.last().map(String::as_str),
                Some("- Follow supplied read guideline.")
            );
        } else {
            assert_eq!(rules_with_supplied, rules, "{:?}", case["selected"]);
        }
    }
}

/// Pi: `edit-tool-legacy-input.test.ts`.
#[test]
fn edit_legacy_input_matches_pi() {
    for case in golden()["prepareArguments"].as_array().expect("cases") {
        assert_eq!(
            prepare_edit_arguments(case["input"].clone()),
            case["output"],
            "{}",
            case["input"]
        );
    }
    let tool = &definitions(&ToolsOptions::default())[1].tool;
    let prepare = tool
        .prepare_arguments
        .as_ref()
        .expect("edit prepares arguments");
    assert_eq!(
        prepare(json!({"path": "f", "oldText": "a", "newText": "b"})).expect("prepared"),
        json!({"path": "f", "edits": [{"oldText": "a", "newText": "b"}]})
    );
}

/// Pi: `default-tools-setting.test.ts` and `settings-manager` tool-list
/// tests: list errors, modifiers, the `defaultTools` resolution, and
/// `createToolNameMatcher`.
#[test]
fn tool_selection_rules_match_pi() {
    let selection = &golden()["toolSelection"];
    for case in selection["listErrors"].as_array().expect("cases") {
        assert_eq!(
            get_tool_list_error(&strings(&case["entries"]))
                .map(Value::String)
                .unwrap_or(Value::Null),
            case["error"]
        );
    }
    for case in selection["modifiers"].as_array().expect("cases") {
        assert_eq!(
            apply_tool_modifiers(&strings(&case["base"]), &strings(&case["entries"])),
            strings(&case["result"])
        );
    }
    for case in selection["defaults"].as_array().expect("cases") {
        assert_eq!(
            resolve_default_tools(&strings(&case["entries"])),
            strings(&case["result"])
        );
    }
    for case in selection["matchers"].as_array().expect("cases") {
        let matcher = tool_name_matcher(&strings(&case["entries"]));
        let matches: Vec<bool> = strings(&case["names"])
            .iter()
            .map(|name| matcher(name))
            .collect();
        assert_eq!(json!(matches), case["matches"]);
    }
}

/// Pi: `sdk-tools.test.ts` and `agent-session` allowlist cases, as
/// `main.ts` maps `--tools`, `--exclude-tools`, `--no-tools`, and
/// `--no-builtin-tools`.
#[test]
fn tool_selection_follows_pi_session_options() {
    let available: Vec<String> = ["read", "bash", "edit", "write", "grep", "find", "ls"]
        .map(String::from)
        .to_vec();
    let select = |options: ToolSelectionOptions| {
        select_tools(&options, None, &available).expect("selection")
    };
    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

    let default = select(ToolSelectionOptions::default());
    assert_eq!(default.active, DEFAULT_TOOL_NAMES);
    assert_eq!(default.registered, available);

    let allow = select(ToolSelectionOptions {
        tools: Some(names(&["read", "grep"])),
        ..Default::default()
    });
    assert_eq!(allow.active, ["read", "grep"]);
    assert_eq!(allow.registered, ["read", "grep"]);

    // Matching a pattern activates a tool the selection does not name.
    let pattern = select(ToolSelectionOptions {
        tools: Some(names(&["gr*", "read"])),
        ..Default::default()
    });
    assert_eq!(pattern.active, ["read", "grep"]);
    assert_eq!(pattern.registered, ["read", "grep"]);

    let modify = select(ToolSelectionOptions {
        tools: Some(names(&["+grep", "-bash"])),
        ..Default::default()
    });
    assert_eq!(modify.active, ["read", "edit", "write", "grep"]);
    assert_eq!(modify.registered, available);

    let exclude = select(ToolSelectionOptions {
        exclude_tools: Some(names(&["e*"])),
        ..Default::default()
    });
    assert_eq!(exclude.active, ["read", "bash", "write"]);
    assert!(!exclude.registered.contains(&"edit".to_owned()));

    let none = select(ToolSelectionOptions {
        no_tools: Some(NoTools::All),
        ..Default::default()
    });
    assert!(none.active.is_empty() && none.registered.is_empty());

    let builtin = select(ToolSelectionOptions {
        no_tools: Some(NoTools::Builtin),
        ..Default::default()
    });
    assert!(builtin.active.is_empty());
    assert_eq!(builtin.registered, available);

    let only = select(ToolSelectionOptions {
        no_tools: Some(NoTools::All),
        tools: Some(names(&["ls"])),
        ..Default::default()
    });
    assert_eq!(only.active, ["ls"]);

    let error = select_tools(
        &ToolSelectionOptions {
            tools: Some(names(&["read", "+grep"])),
            ..Default::default()
        },
        None,
        &available,
    );
    assert_eq!(
        error.unwrap_err(),
        "Invalid tools option: tool names cannot be mixed with +name or -name entries"
    );

    let from_setting = select_tools(
        &ToolSelectionOptions::default(),
        Some(&names(&["grep", "ls"])),
        &available,
    )
    .expect("selection");
    assert_eq!(from_setting.active, ["grep", "ls"]);
}

fn text_model() -> Model {
    serde_json::from_value(json!({
        "id": "text-only", "name": "text-only", "api": "openai-completions", "provider": "test",
        "baseUrl": "http://127.0.0.1:9", "input": ["text"], "reasoning": false,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000, "maxTokens": 100,
    }))
    .expect("model")
}

fn vision_model(resize: Value) -> Model {
    let mut model = text_model();
    model.input = serde_json::from_value(json!(["text", "image"])).expect("input");
    model.input_limits = Some(json!({ "images": { "resize": resize } }));
    model
}

/// Pi: `image-resize-callers.test.ts`: the read tool resizes with the
/// session model's `inputLimits.images.resize`, and returns text only when
/// no encoding fits.
#[tokio::test]
async fn read_uses_the_model_resize_profile() {
    let dir = support::TempDir::new("resize-profile");
    std::fs::write(
        dir.path().join("wide.png"),
        base64::engine::general_purpose::STANDARD
            .decode(png(40, 10))
            .expect("png"),
    )
    .expect("write");
    let read = |resize: Value| {
        let model = vision_model(resize);
        let options = ToolsOptions {
            read: ReadToolOptions {
                model: Some(Arc::new(move || Some(model.clone()))),
                ..ReadToolOptions::default()
            },
            ..ToolsOptions::default()
        };
        create_tool_definition("read", dir.path(), &options)
            .expect("read")
            .tool
    };
    let text = |result: &AgentToolResult| match &result.content[0] {
        UserContentBlock::Text(text) => text.text.clone(),
        other => panic!("unexpected {other:?}"),
    };
    let tool = read(json!({ "maxWidth": 20, "maxHeight": 20 }));
    let result = (tool.execute)(
        "a".into(),
        json!({"path": "wide.png"}),
        None,
        AgentToolUpdateCallback::ignore(),
        bake_agent::ToolContext::detached(),
    )
    .await
    .expect("read");
    assert_eq!(
        text(&result),
        "Read image file [image/png]\n[Image: original 40x10, displayed at 20x5. Multiply coordinates by 2.00 to map to original image.]"
    );
    assert!(
        matches!(&result.content[1], UserContentBlock::Image(image) if image.mime_type == "image/png")
    );

    let tool = read(json!({ "maxBytes": 1 }));
    let result = (tool.execute)(
        "b".into(),
        json!({"path": "wide.png"}),
        None,
        AgentToolUpdateCallback::ignore(),
        bake_agent::ToolContext::detached(),
    )
    .await
    .expect("read");
    assert_eq!(result.content.len(), 1);
    assert_eq!(
        text(&result),
        "Read image file [image/png]\n[Image omitted: could not be resized below the inline image size limit.]"
    );
}

fn result_json(result: &AgentToolResult, structured: bool) -> Value {
    let mut value = json!({
        "content": result.content,
        "details": result.details.clone().unwrap_or(Value::Null),
    });
    if structured {
        value["structuredContent"] = result.structured_content.clone().unwrap_or(Value::Null);
    }
    value
}

/// Replaces the image data the `image` crate encodes differently from
/// Photon, after checking that it is an image of its MIME type.
fn mask_image_data(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.get("type") == Some(&json!("image")) {
                // Long data was compacted; its head still shows the type.
                let data = map["data"]
                    .as_str()
                    .or_else(|| map["data"]["head"].as_str())
                    .expect("image data");
                let magic = match map["mimeType"].as_str() {
                    Some("image/png") => "iVBORw0KGgo",
                    Some("image/jpeg") => "/9j/",
                    other => panic!("unexpected mime {other:?}"),
                };
                assert!(
                    data.starts_with(magic),
                    "image data is a {:?}",
                    map["mimeType"]
                );
                map.insert("data".into(), json!("<image>"));
            }
            for item in map.values_mut() {
                mask_image_data(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_image_data),
        _ => {}
    }
}

async fn run_case(case: &Value) -> Result<(), String> {
    let name = case["name"].as_str().expect("name");
    let tool_name = case["tool"].as_str().expect("tool");
    let dir = setup(&case["files"], name);
    let dir_text = dir.text();
    let mut options = ToolsOptions::default();
    if case.get("model").is_some() {
        let model = text_model();
        options.read = ReadToolOptions {
            model: Some(Arc::new(move || Some(model.clone()))),
            ..ReadToolOptions::default()
        };
    }
    let definition = create_tool_definition(tool_name, dir.path(), &options).expect("tool");
    let args = substitute(&case["args"], &dir_text);
    let outcome = (definition.tool.execute)(
        format!("call-{name}"),
        args,
        None,
        AgentToolUpdateCallback::ignore(),
        bake_agent::ToolContext::detached(),
    )
    .await;
    let mut mine = json!({});
    match outcome {
        Ok(result) => mine["result"] = scrub(&result_json(&result, true), &dir_text),
        Err(error) => mine["error"] = scrub(&json!(error), &dir_text),
    }
    let mut expected = json!({});
    for key in ["result", "error"] {
        if let Some(value) = case.get(key) {
            expected[key] = value.clone();
        }
    }
    if let Some(revised) = revised_in_v1_5_2(tool_name, name) {
        expected = json!({ "result": revised });
    }
    let mut expected_after = &case["after"];
    if (tool_name, name) == ("edit", "invalid-utf8") {
        // Bake refuses the lossy rewrite recorded in this upstream fixture.
        expected = json!({"error": "Could not edit file: f.txt. Invalid UTF-8 at byte 1. The file was left unchanged."});
        expected_after = &case["files"][0]["base64"];
    }
    if case.get("imageDataExact") == Some(&json!(false)) {
        mask_image_data(&mut mine);
        mask_image_data(&mut expected);
    }
    if mine != expected {
        return Err(format!(
            "{tool_name}/{name}:\n  actual: {}\n  expected: {}",
            serde_json::to_string(&mine).unwrap_or_default(),
            serde_json::to_string(&expected).unwrap_or_default()
        ));
    }
    if tool_name == "write" || tool_name == "edit" {
        let path = case["args"]["path"]
            .as_str()
            .expect("path")
            .replace(support::DIR, &dir_text);
        let path = if Path::new(&path).is_absolute() {
            path.into()
        } else {
            dir.path().join(path)
        };
        let after = std::fs::read(path)
            .ok()
            .map(|bytes| {
                support::compact(&json!(
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ))
            })
            .unwrap_or(Value::Null);
        if &after != expected_after {
            return Err(format!(
                "{tool_name}/{name}: file after is {after}, expected {expected_after}"
            ));
        }
    }
    Ok(())
}

/// Pi: `tools.test.ts` (read, write, edit, ls; not bash), the edit fuzzy
/// matching, line ending, and BOM tests, `read-tool-*` and `path-utils`
/// resolution cases, recorded by running Pi's tools on the same files.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recorded_cases_match_pi() {
    let skip_modes = support::ignores_file_modes();
    let mut failures = Vec::new();
    let mut ran = 0;
    for case in golden()["cases"].as_array().expect("cases") {
        // Pi v1.1.0's `read/at-prefix` tested stripping a leading `@` from
        // `@test.txt` to read `test.txt`. Pi v1.11.0 (#12758, v1.12.0
        // `145f6b3a1f9239e82e587ad60a17290227ae1b55`) stopped stripping `@`
        // so real `@`-prefixed paths like `@types/global.d.ts` work as written.
        if case["tool"].as_str() == Some("read") && case["name"].as_str() == Some("at-prefix") {
            let dir = support::setup(&case["files"], "at-prefix-v1-12");
            let err = call("read", dir.path(), json!({ "path": "@test.txt" }))
                .await
                .expect_err("leading @ is no longer stripped");
            assert!(err.contains("@test.txt"), "{err}");
            ran += 1;
            continue;
        }
        if skip_modes
            && case["files"]
                .as_array()
                .is_some_and(|files| files.iter().any(|f| f.get("mode").is_some()))
        {
            eprintln!(
                "note: skipping {} (this user ignores file modes)",
                case["name"]
            );
            continue;
        }
        ran += 1;
        if let Err(failure) = run_case(case).await {
            failures.push(failure);
        }
    }
    assert!(ran >= 98, "ran {ran} cases");
    assert!(
        failures.is_empty(),
        "{} of {ran} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Pi v1.11.0 #12758 (v1.12.0 `145f6b3a1f9239e82e587ad60a17290227ae1b55`):
/// leading `@` paths (like `@types/global.d.ts`) and Unicode spaces (like
/// `会議　メモ.md`) work as written across write, read, edit, and ls.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_prefix_and_unicode_space_paths_work_as_written() {
    let dir = support::TempDir::new("pi-v1-12-paths");

    for (rel, initial, updated) in [
        (
            "@types/global.d.ts",
            "declare const x: number;\n",
            "declare const x: string;\n",
        ),
        ("会議\u{3000}メモ.md", "议题一\n", "议题二\n"),
    ] {
        call(
            "write",
            dir.path(),
            json!({ "path": rel, "content": initial }),
        )
        .await
        .expect("write");
        assert!(dir.path().join(rel).exists(), "{rel} must exist as written");
        let read_res = call("read", dir.path(), json!({ "path": rel }))
            .await
            .expect("read");
        assert_eq!(result_json(&read_res, false)["content"][0]["text"], initial);
        call(
            "edit",
            dir.path(),
            json!({ "path": rel, "edits": [{ "oldText": initial, "newText": updated }] }),
        )
        .await
        .expect("edit");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(rel)).unwrap(),
            updated
        );
    }

    let ls_res = call("ls", dir.path(), json!({ "path": "@types" }))
        .await
        .expect("ls @types");
    assert_eq!(
        result_json(&ls_res, false)["content"][0]["text"],
        "global.d.ts"
    );
}

fn png(width: u32, height: u32) -> String {
    // The generator's `createPng`: 8-bit grey rows of value `row % 256`.
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for row in 0..height {
        pixels.extend(std::iter::repeat_n((row % 256) as u8, width as usize));
    }
    let image = image::GrayImage::from_raw(width, height, pixels).expect("pixels");
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("png");
    base64::engine::general_purpose::STANDARD.encode(out.into_inner())
}

/// Pi: `tool-result-images.test.ts`.
#[test]
fn tool_result_images_match_pi() {
    for case in golden()["toolResultImages"].as_array().expect("cases") {
        let content: Vec<UserContentBlock> = case["content"]
            .as_array()
            .expect("content")
            .iter()
            .map(|block| {
                if block["type"] == "image" {
                    let data = match &block["data"] {
                        Value::String(data) => data.clone(),
                        size => png(
                            size["$png"][0].as_u64().expect("w") as u32,
                            size["$png"][1].as_u64().expect("h") as u32,
                        ),
                    };
                    UserContentBlock::Image(ImageContent {
                        data,
                        mime_type: block["mimeType"].as_str().expect("mime").into(),
                    })
                } else {
                    serde_json::from_value(block.clone()).expect("text block")
                }
            })
            .collect();
        let auto_resize = case["options"]["autoResizeImages"]
            .as_bool()
            .unwrap_or(true);
        let normalized =
            normalize_tool_result_images(&content, auto_resize, ImageResizeOptions::default());
        assert_eq!(
            normalized.is_none(),
            case["unchanged"].as_bool().expect("unchanged"),
            "{}",
            case["name"]
        );
        let output: Vec<Value> = normalized
            .unwrap_or(content)
            .iter()
            .map(|block| match block {
                UserContentBlock::Image(image) => {
                    json!({"type": "image", "mimeType": image.mime_type})
                }
                text => serde_json::to_value(text).expect("json"),
            })
            .collect();
        assert_eq!(json!(output), case["output"], "{}", case["name"]);
    }
}

/// Pi: `file-mutation-queue.test.ts`'s parallel-edit case through the edit
/// tool: concurrent edits of one file all land.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_edits_of_one_file_all_apply() {
    let dir = support::TempDir::new("parallel-edit");
    let file = dir.path().join("f.txt");
    let count = 24;
    let original: String = (0..count).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&file, &original).expect("write");
    let tool = create_tool_definition("edit", dir.path(), &ToolsOptions::default())
        .expect("edit")
        .tool;
    let mut tasks = Vec::new();
    for i in 0..count {
        let execute = Arc::clone(&tool.execute);
        tasks.push(tokio::spawn(async move {
            let args = json!({"path": "f.txt", "edits": [{"oldText": format!("line {i}\n"), "newText": format!("LINE {i}\n")}]});
            execute(format!("call-{i}"), args, None, AgentToolUpdateCallback::ignore(), bake_agent::ToolContext::detached()).await
        }));
    }
    for task in tasks {
        let result = task.await.expect("task").expect("edit succeeds");
        assert!(
            matches!(&result.content[0], UserContentBlock::Text(text) if text.text.starts_with("Successfully replaced 1 block(s)"))
        );
    }
    let expected: String = (0..count).map(|i| format!("LINE {i}\n")).collect();
    assert_eq!(std::fs::read_to_string(&file).expect("read"), expected);
}

/// Pi: the abort cases of `tools.test.ts`: an aborted signal rejects with
/// "Operation aborted" and leaves files alone.
#[tokio::test]
async fn aborted_calls_reject_and_change_nothing() {
    let dir = support::TempDir::new("abort");
    std::fs::write(dir.path().join("f.txt"), "hello\n").expect("write");
    let controller = AbortController::new();
    controller.abort();
    for (name, args) in [
        ("read", json!({"path": "f.txt"})),
        ("write", json!({"path": "f.txt", "content": "new"})),
        (
            "edit",
            json!({"path": "f.txt", "edits": [{"oldText": "hello", "newText": "bye"}]}),
        ),
        ("ls", json!({})),
        ("grep", json!({"pattern": "hello"})),
        ("find", json!({"pattern": "*"})),
    ] {
        let tool = create_tool_definition(name, dir.path(), &ToolsOptions::default())
            .expect("tool")
            .tool;
        let outcome = (tool.execute)(
            "call".into(),
            args,
            Some(controller.signal()),
            AgentToolUpdateCallback::ignore(),
            bake_agent::ToolContext::detached(),
        )
        .await;
        assert_eq!(
            outcome.err().as_deref(),
            Some("Operation aborted"),
            "{name}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f.txt")).expect("read"),
        "hello\n"
    );
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
}

/// Sorted lines of a result's text, for searches whose file order varies.
fn sorted_text(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(text) = value["result"]["content"][0]["text"].as_str() {
        let (body, notice) = text
            .split_once("\n\n[")
            .map_or((text, None), |(b, n)| (b, Some(n)));
        let mut lines: Vec<&str> = body.lines().collect();
        lines.sort_unstable();
        let mut sorted = lines.join("\n");
        if let Some(notice) = notice {
            sorted.push_str("\n\n[");
            sorted.push_str(notice);
        }
        value["result"]["content"][0]["text"] = json!(sorted);
    }
    value
}

/// `fd --max-results` stops at the first matches its parallel walk reaches,
/// so a limited search keeps any `limit` of the matching files, not the ones
/// Pi recorded. When `mine` names that many distinct files of the case, its
/// list is replaced by the recorded one so the rest still compares exactly.
fn settle_limited_find(case: &Value, mine: &mut Value, expected: &Value) {
    if expected["result"]["details"]["resultLimitReached"].is_null() {
        return;
    }
    let body = |value: &Value| -> Option<(String, String)> {
        let text = value["result"]["content"][0]["text"].as_str()?;
        let (body, notice) = text.split_once("\n\n[")?;
        Some((body.to_owned(), notice.to_owned()))
    };
    let (Some((mine_body, notice)), Some((pi_body, _))) = (body(mine), body(expected)) else {
        return;
    };
    let files: Vec<&str> = case["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let mut found: Vec<&str> = mine_body.lines().collect();
    found.sort_unstable();
    found.dedup();
    if found.len() == pi_body.lines().count() && found.iter().all(|line| files.contains(line)) {
        mine["result"]["content"][0]["text"] = json!(format!("{pi_body}\n\n[{notice}"));
    }
}

async fn run_external(kind: &str) {
    let binary = if kind == "grep" { "rg" } else { "fd" };
    if !on_path(binary) {
        eprintln!("note: skipping the live {kind} cases: `{binary}` is not on PATH");
        return;
    }
    let mut failures = Vec::new();
    for case in golden()[kind].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let dir = setup(&case["files"], name);
        let dir_text = dir.text();
        let tool = create_tool_definition(kind, dir.path(), &ToolsOptions::default())
            .expect("tool")
            .tool;
        let args = substitute(&case["args"], &dir_text);
        let mut mine = json!({});
        match (tool.execute)(
            format!("call-{name}"),
            args,
            None,
            AgentToolUpdateCallback::ignore(),
            bake_agent::ToolContext::detached(),
        )
        .await
        {
            Ok(result) => mine["result"] = scrub(&result_json(&result, false), &dir_text),
            Err(error) => mine["error"] = scrub(&json!(error), &dir_text),
        }
        let mut expected = json!({});
        for key in ["result", "error"] {
            if let Some(value) = case.get(key) {
                expected[key] = value.clone();
            }
        }
        if kind == "find" {
            settle_limited_find(case, &mut mine, &expected);
        }
        if sorted_text(&mine) != sorted_text(&expected) {
            failures.push(format!(
                "{kind}/{name}:\n  bake: {mine}\n  pi:   {expected}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Pi: `tools.test.ts`'s grep cases, run with the real `rg`; skipped with a
/// note when `rg` is not on `PATH`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_grep_matches_pi() {
    run_external("grep").await;
}

/// Pi: `tools.test.ts`'s find cases, run with the real `fd`; skipped with a
/// note when `fd` is not on `PATH`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_find_matches_pi() {
    run_external("find").await;
}

async fn call(kind: &str, dir: &Path, args: Value) -> Result<AgentToolResult, String> {
    let tool = create_tool_definition(kind, dir, &ToolsOptions::default())
        .expect("tool")
        .tool;
    (tool.execute)(
        format!("call-{kind}"),
        args,
        None,
        AgentToolUpdateCallback::ignore(),
        bake_agent::ToolContext::detached(),
    )
    .await
}

fn output_text(result: &AgentToolResult) -> String {
    result_json(result, false)["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_owned()
}

/// Pi v1.5.2 `tools.test.ts` "should treat limits below 1 as 1 and floor
/// fractional limits" and "should report the entry limit only when more
/// entries exist", for ls (#11747).
#[tokio::test]
async fn ls_limits_follow_pi_v1_5_2() {
    let dir = support::TempDir::new("ls-limits");
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), name).expect("write");
    }
    let path = dir.text();
    for limit in [json!(0), json!(-5), json!(0.5), json!(1.9)] {
        let result = call("ls", dir.path(), json!({ "path": path, "limit": limit }))
            .await
            .expect("ls");
        assert_eq!(
            output_text(&result),
            "a.txt\n\n[1 entries limit reached. Use limit=2 for more]",
            "{limit}"
        );
        assert_eq!(result.details, Some(json!({ "entryLimitReached": 1 })));
    }
    let exact = call("ls", dir.path(), json!({ "path": path, "limit": 3 }))
        .await
        .expect("ls");
    assert_eq!(output_text(&exact), "a.txt\nb.txt\nc.txt");
    assert_eq!(exact.details, None);
}

/// Pi v1.5.2 `tools.test.ts` "should resolve folder globs relative to
/// path" (#11807, #11895), with a plain and a symlinked `path`; skipped
/// with a note when `rg` is not on `PATH`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grep_globs_are_relative_to_path() {
    if !on_path("rg") {
        eprintln!("note: skipping the grep glob cases: `rg` is not on PATH");
        return;
    }
    let dir = support::TempDir::new("grep-glob");
    let repo = dir.path().join("repo");
    for folder in ["migrations/main", "nested/migrations/main"] {
        std::fs::create_dir_all(repo.join(folder)).expect("mkdir");
    }
    std::fs::write(repo.join("migrations/main/a.js"), "hello\n").expect("write");
    std::fs::write(repo.join("nested/migrations/main/b.js"), "hello\n").expect("write");
    // rg canonicalizes its working directory, so a symlinked path must
    // still anchor the glob.
    let link = dir.path().join("repo-link");
    std::os::unix::fs::symlink(&repo, &link).expect("symlink");

    for search in [&repo, &link] {
        let search = search.to_string_lossy();
        let grep = |glob: &str| {
            call(
                "grep",
                dir.path(),
                json!({ "pattern": "hello", "path": search, "glob": glob }),
            )
        };
        // The lookalike under nested/ stays out: the glob is anchored at path.
        let anchored = grep("migrations/main/*.js").await.expect("grep");
        assert_eq!(output_text(&anchored), "migrations/main/a.js:1: hello");

        let any_depth = grep("**/migrations/main/*.js").await.expect("grep");
        let mut lines: Vec<String> = output_text(&any_depth).lines().map(str::to_owned).collect();
        lines.sort_unstable();
        assert_eq!(
            lines,
            [
                "migrations/main/a.js:1: hello",
                "nested/migrations/main/b.js:1: hello"
            ]
        );

        // rg matches nothing for a leading "./", so the tool drops it.
        let dot_slash = grep("./migrations/main/*.js").await.expect("grep");
        assert_eq!(output_text(&dot_slash), "migrations/main/a.js:1: hello");

        let negated = grep("!./migrations/**").await.expect("grep");
        assert_eq!(
            output_text(&negated),
            "nested/migrations/main/b.js:1: hello"
        );
    }
}
