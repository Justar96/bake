//! `codemode` through the built binary: it is a default tool, the model's
//! script calls `read` and `bash` in parallel, the result the model
//! receives is the script's output, and the session file keeps one tool
//! result with the nested calls in its details. With `codemode.mode`
//! `only`, the callable tools leave the request, and a selection without
//! `codemode` sends the request a session sent before it became a default.

use super::*;

const SCRIPT: &str = r#"const [notes, listing] = await Promise.all([
    tools.read({ path: "notes.txt" }),
    tools.bash({ command: "wc -l < notes.txt" }),
]);
console.log("read", notes.split("\n").length - 1);
return { lines: Number(listing.output.trim()), exit: listing.exit_code };"#;

fn declared(request: &Request) -> Vec<String> {
    request.body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

fn description<'a>(request: &'a Request, name: &str) -> &'a str {
    request.body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == name)
        .and_then(|tool| tool["description"].as_str())
        .expect("declared")
}

fn workspace(name: &str, port: u16) -> Workspace {
    let workspace = Workspace::new(name, port);
    std::fs::write(workspace.project().join("notes.txt"), "one\ntwo\nthree\n").expect("notes.txt");
    workspace
}

#[test]
fn docs_command_guidance_matches_the_callable_shell() {
    let server = Server::start(Reply::sse());
    let workspace = workspace("docs-capability", server.port);
    std::fs::write(
        workspace.home().join("settings.json"),
        r#"{"codemode":{"mode":"only"}}"#,
    )
    .expect("settings");
    for (tools, declarations, shell) in [
        ("read,bash", vec!["read", "bash"], true),
        ("read", vec!["read"], false),
        ("read,bash,codemode", vec!["codemode"], true),
        ("read,codemode", vec!["codemode"], false),
    ] {
        let out = workspace.run(&["-p", "--no-session", "--tools", tools, "Hello"], None);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let requests = server.requests();
        let request = requests.last().expect("provider request");
        assert_eq!(declared(request), declarations);
        assert_eq!(
            request.body.to_string().contains("to list the topics"),
            shell,
            "{tools}"
        );
    }
}

#[test]
fn print_mode_runs_a_codemode_script_over_read_and_bash() {
    let server = Server::start_sequence(vec![
        Reply::tool_call("codemode", &json!({ "code": SCRIPT })),
        Reply::sse(),
    ]);
    let workspace = workspace("codemode", server.port);
    let out = workspace.run(
        &[
            "-p",
            "--permission",
            "danger-full-access",
            "--tools",
            "read,bash,codemode",
            "Count the lines",
        ],
        None,
    );
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(declared(&requests[0]), ["read", "bash", "codemode"]);
    assert!(
        description(&requests[0], "bash").ends_with(
            "\n\nCodemode: `tools.bash(args)` resolves to `{ output, truncated, full_output_path?, exit_code, wall_time_seconds }`."
        ),
        "{}",
        description(&requests[0], "bash")
    );
    assert!(description(&requests[0], "codemode").starts_with("Run JavaScript"));
    let sent = sent_tool_output(&requests[1]);
    let (header, output) = sent.split_once("Output:\n\n").expect("a script header");
    assert!(header.starts_with("Script completed\nWall time "), "{sent}");
    assert_eq!(
        output,
        "{\"lines\":3,\"exit\":0}\n<console_output>\nread 3\n</console_output>"
    );

    let entries = lines(&workspace.session_files()[0]);
    let results: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["message"]["role"] == "toolResult")
        .map(|entry| &entry["message"])
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["toolName"], "codemode");
    assert_eq!(results[0]["isError"], false);
    let calls: Vec<(&str, &str)> = results[0]["details"]["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .map(|call| {
            (
                call["name"].as_str().unwrap_or_default(),
                call["status"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(calls, [("read", "ok"), ("bash", "ok")]);
}

#[test]
fn codemode_only_leaves_the_callable_tools_out_of_the_request() {
    let server = Server::start(Reply::sse());
    let workspace = workspace("codemode-only", server.port);
    std::fs::write(
        workspace.home().join("settings.json"),
        json!({ "codemode": { "mode": "only" } }).to_string(),
    )
    .expect("settings.json");
    let out = workspace.run(
        &[
            "-p",
            "--no-session",
            "--tools",
            "read,bash,codemode",
            "Count the lines",
        ],
        None,
    );
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    let requests = server.requests();
    assert_eq!(declared(&requests[0]), ["codemode"]);
    let codemode = description(&requests[0], "codemode");
    assert!(codemode.contains("### `read`"), "{codemode}");
    assert!(codemode.contains("### `bash`"), "{codemode}");
}

/// Code mode is on by default (the owner's decision of 2026-10-20), so a
/// run that turns it off must send exactly the request it sent before:
/// `--tools read,bash` and a `defaultTools` setting of those two tools,
/// which leaves `codemode` registered but inactive, give byte-identical
/// first requests that name code mode nowhere.
#[test]
fn a_selection_without_codemode_sends_the_request_of_a_session_without_it() {
    let server = Server::start(Reply::sse());
    // No workspace path may carry the tool's name, which the body must not.
    let workspace = workspace("scripts-off", server.port);
    let selected = workspace.run(
        &[
            "-p",
            "--no-session",
            "--tools",
            "read,bash",
            "Count the lines",
        ],
        None,
    );
    assert_eq!(text(&selected.stderr), "");
    assert_eq!(selected.status.code(), Some(0));
    std::fs::write(
        workspace.home().join("settings.json"),
        json!({ "defaultTools": ["read", "bash"] }).to_string(),
    )
    .expect("settings.json");
    let configured = workspace.run(&["-p", "--no-session", "Count the lines"], None);
    assert_eq!(text(&configured.stderr), "");
    assert_eq!(configured.status.code(), Some(0));

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(declared(&requests[0]), ["read", "bash"]);
    // Every byte but the cache key, which carries the session's own id.
    let body = |request: &Request| {
        let mut body = request.body.clone();
        body["prompt_cache_key"] = json!("<session-id>");
        serde_json::to_string(&body).expect("body")
    };
    let from_flag = body(&requests[0]);
    assert_eq!(from_flag, body(&requests[1]));
    // Code mode is named nowhere but in paths, which a checkout or a
    // temporary directory may name so.
    let without_paths = from_flag
        .replace(env!("CARGO_BIN_EXE_bake"), "<bake>")
        .replace(&workspace.root.to_string_lossy().into_owned(), "<root>");
    assert!(
        !without_paths.to_lowercase().contains("codemode"),
        "{without_paths}"
    );
}

/// A `defaultTools` setting of only `+name` and `-name` entries changes
/// Bake's defaults rather than Pi's four tools, so adding a tool keeps
/// `codemode` and the other Bake defaults active.
#[test]
fn a_default_tools_modifier_keeps_codemode_on() {
    let server = Server::start(Reply::sse());
    let workspace = workspace("modifier-defaults", server.port);
    let plain = workspace.run(&["-p", "--no-session", "Count the lines"], None);
    assert_eq!(text(&plain.stderr), "");
    assert_eq!(plain.status.code(), Some(0));
    std::fs::write(
        workspace.home().join("settings.json"),
        json!({ "defaultTools": ["+ls", "-write"] }).to_string(),
    )
    .expect("settings.json");
    let modified = workspace.run(&["-p", "--no-session", "Count the lines"], None);
    assert_eq!(text(&modified.stderr), "");
    assert_eq!(modified.status.code(), Some(0));

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let defaults = declared(&requests[0]);
    assert!(
        defaults.iter().any(|name| name == "codemode"),
        "{defaults:?}"
    );
    let mut expected: Vec<String> = defaults
        .into_iter()
        .filter(|name| name != "write")
        .collect();
    expected.push("ls".into());
    assert_eq!(declared(&requests[1]), expected);
}
