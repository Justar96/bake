//! End-to-end print mode: the built `bake` against a loopback HTTP
//! server that answers `POST /v1/responses` with OpenAI Responses event
//! streams (`fixtures/openai-responses-text.sse`, and a `read` tool call in
//! `fixtures/openai-responses-read-call.sse`), and `POST
//! /v1/chat/completions` with the Chat Completions stream
//! `fixtures/openai-completions-text.sse`. Each test owns a temporary
//! Bake home, project directory, and server; nothing reaches the network.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[cfg(windows)]
#[path = "print_mode/windows.rs"]
mod windows;

#[path = "print_mode/recovery.rs"]
mod recovery;

// The command the messages name, from the source the binary uses.
#[allow(dead_code)]
#[path = "../src/docs.rs"]
mod docs;

fn docs_command() -> String {
    docs::docs_command(Path::new(env!("CARGO_BIN_EXE_bake")))
}

const SSE: &str = include_str!("fixtures/openai-responses-text.sse");
const READ_CALL_SSE: &str = include_str!("fixtures/openai-responses-read-call.sse");
const COMPLETIONS_SSE: &str = include_str!("fixtures/openai-completions-text.sse");

/// How long one `bake` run may take before the test fails.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

#[path = "print_mode/background_accounting.rs"]
mod background_accounting;

#[path = "print_mode/codemode.rs"]
mod codemode;

#[path = "print_mode/headless.rs"]
mod headless;

#[path = "print_mode/schedules.rs"]
mod schedules;

#[path = "print_mode/subagents.rs"]
mod subagents;

#[path = "print_mode/web.rs"]
mod web;

/// A canned reply.
#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn sse() -> Self {
        // The fixture ends with one newline; the stream's last event needs
        // its blank line.
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: format!("{SSE}\n"),
        }
    }

    /// The same answer over Chat Completions.
    fn completions_sse() -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: COMPLETIONS_SSE.to_owned(),
        }
    }

    /// A tool call: the `read` call with its name and arguments replaced.
    fn tool_call(name: &str, arguments: &Value) -> Self {
        let arguments = serde_json::to_string(&arguments.to_string()).expect("arguments");
        let read = serde_json::to_string(&json!({"path": "notes.txt"}).to_string())
            .expect("read arguments");
        let body = READ_CALL_SSE
            .replace("\"name\":\"read\"", &format!("\"name\":\"{name}\""))
            .replace(
                &format!("\"delta\":{read}"),
                &format!("\"delta\":{arguments}"),
            )
            .replace(
                &format!("\"arguments\":{read}"),
                &format!("\"arguments\":{arguments}"),
            );
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: format!("{body}\n"),
        }
    }

    /// One response holding several tool calls, in order.
    #[cfg(unix)]
    fn tool_calls(calls: &[(&str, Value)]) -> Self {
        let mut events = vec![
            json!({"type": "response.created", "response": {"id": "resp_many", "object": "response", "created_at": 1_760_000_000, "status": "in_progress", "model": "loop-model", "output": []}}),
        ];
        let mut items = Vec::new();
        for (index, (name, arguments)) in calls.iter().enumerate() {
            let item = json!({"id": format!("fc_{index}"), "type": "function_call", "status": "completed", "call_id": format!("call_{index}"), "name": name, "arguments": arguments.to_string()});
            events.push(json!({"type": "response.output_item.added", "output_index": index, "item": {"id": format!("fc_{index}"), "type": "function_call", "status": "in_progress", "call_id": format!("call_{index}"), "name": name, "arguments": ""}}));
            events.push(json!({"type": "response.function_call_arguments.done", "item_id": format!("fc_{index}"), "output_index": index, "arguments": arguments.to_string()}));
            events.push(
                json!({"type": "response.output_item.done", "output_index": index, "item": item}),
            );
            items.push(item);
        }
        events.push(json!({"type": "response.completed", "response": {"id": "resp_many", "object": "response", "created_at": 1_760_000_000, "status": "completed", "model": "loop-model", "output": items, "usage": {"input_tokens": 40, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 8, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 48}}}));
        let body: String = events
            .into_iter()
            .enumerate()
            .map(|(sequence, mut event)| {
                event["sequence_number"] = json!(sequence);
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or_default()
                )
            })
            .collect();
        Self {
            status: 200,
            content_type: "text/event-stream",
            body,
        }
    }

    /// A `read` call of `notes.txt`.
    fn read_call() -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: format!("{READ_CALL_SSE}\n"),
        }
    }
}

/// One request the server received.
#[derive(Debug, Clone)]
struct Request {
    line: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A loopback server answering its connections with `replies` in turn,
/// repeating the last; stopped and joined on drop.
struct Server {
    port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn handle(mut socket: TcpStream, replies: &[Reply], requests: &Mutex<Vec<Request>>) {
    let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        match socket.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
        if let Some(end) = find(&buffer, b"\r\n\r\n") {
            break end;
        }
        if buffer.len() > 1 << 20 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let line = lines
        .next()
        .unwrap_or("")
        .rsplit_once(' ')
        .map(|(line, _)| line.to_owned())
        .unwrap_or_default();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0)
        .min(16 << 20);
    while buffer.len() < head_end + 4 + length {
        match socket.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
    let body = buffer
        .get(head_end + 4..)
        .and_then(|body| serde_json::from_slice(body).ok())
        .unwrap_or(Value::Null);
    let seen = match requests.lock() {
        Ok(mut requests) => {
            requests.push(Request {
                line,
                headers,
                body,
            });
            requests.len() - 1
        }
        Err(_) => 0,
    };
    let reply = &replies[seen.min(replies.len() - 1)];
    let response = format!(
        "HTTP/1.1 {} X\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        reply.status,
        reply.content_type,
        reply.body.len(),
        reply.body
    );
    let _ = socket.write_all(response.as_bytes());
    let _ = socket.flush();
}

impl Server {
    fn start(reply: Reply) -> Self {
        Self::start_sequence(vec![reply])
    }

    fn start_sequence(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("address").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let requests = Arc::clone(&requests);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            let _ = socket.set_nonblocking(false);
                            handle(socket, &replies, &requests);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        Self {
            port,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A temporary Bake home and project directory, removed on drop.
struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new(name: &str, port: u16) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "bake-print-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).expect("home");
        std::fs::create_dir_all(root.join("project")).expect("project");
        std::fs::create_dir_all(root.join("user")).expect("user home");
        let models = json!({
            "providers": {
                "loop": {
                    "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                    "api": "openai-responses",
                    "apiKey": "test-key",
                    "models": [{ "id": "loop-model", "name": "Loop" }],
                },
            },
        });
        std::fs::write(root.join("home/models.json"), models.to_string()).expect("models.json");
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn command(&self, args: &[&str], piped_stdin: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bake"));
        command
            .args(args)
            .current_dir(self.project())
            .env("BAKE_HOME", self.home())
            .env_remove("CLIPROXYAPI_API_KEY")
            .env("HOME", self.root.join("user"))
            .env("USERPROFILE", self.root.join("user"))
            .stdin(if piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A host agent such as Pi exports `PI_*` variables that the bash
        // tool test must not inherit.
        for (key, _) in std::env::vars_os() {
            // Nor a calling Bake's telecom and spawning variables, as
            // inside a spawned agent.
            let name = key.to_string_lossy();
            if name.starts_with("PI_")
                || name.starts_with("BAKE_TELECOM")
                || name == "BAKE_SPAWN_DEPTH"
            {
                command.env_remove(key);
            }
        }
        command
    }

    /// Runs `bake` in the project, failing the test if it takes longer
    /// than [`RUN_TIMEOUT`] rather than hanging it.
    fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        let mut child = self
            .command(args, stdin.is_some())
            .spawn()
            .expect("bake starts");
        let input = child.stdin.take();
        let text = stdin.unwrap_or_default().to_owned();
        let writer = std::thread::spawn(move || {
            if let Some(mut input) = input {
                // The child may exit without reading; that is its answer.
                let _ = input.write_all(text.as_bytes());
            }
        });
        let output = finish(child, args);
        let _ = writer.join();
        output
    }

    /// Every session file under the home.
    fn session_files(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.home().join("sessions"), &mut out);
        out.sort();
        out
    }
}

/// Make a FIFO at `path`.
#[cfg(target_os = "linux")]
fn make_fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
}

/// Collects a started `bake`'s output and status, failing the test if it
/// takes longer than [`RUN_TIMEOUT`] rather than hanging it. Its standard
/// input is the caller's to write or close.
fn finish(mut child: std::process::Child, args: &[&str]) -> Output {
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = drain(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let stderr = drain(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let deadline = Instant::now() + RUN_TIMEOUT;
    let status = loop {
        match child.try_wait().expect("bake status") {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("bake {args:?} ran longer than {RUN_TIMEOUT:?}");
            }
        }
    };
    Output {
        status,
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("session file")
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect()
}

/// `type` or `type:role` of each session line.
fn kinds(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            let kind = entry["type"].as_str().unwrap_or_default();
            match entry["message"]["role"].as_str() {
                Some(role) => format!("{kind}:{role}"),
                None => kind.to_owned(),
            }
        })
        .collect()
}

/// The `input` items of a Responses request as `role: text` lines.
fn transcript(request: &Request) -> Vec<String> {
    request.body["input"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let role = item["role"]
                .as_str()
                .unwrap_or(item["type"].as_str().unwrap_or("?"));
            let text = match &item["content"] {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(""),
                _ => String::new(),
            };
            format!("{role}: {text}")
        })
        .collect()
}

/// The first request of a `bake -p` run, as the fixture under
/// `fixtures/first-request/` holds it: the system prompt's text, then the
/// rest of the request body with that text left out. The facts that differ
/// between hosts and runs become placeholders: the project directory, the
/// executable, the platform, whether the project is in a git repository,
/// the session's start date, and its id.
#[cfg(unix)]
fn first_request_fixture(workspace: &Workspace, request: &Request) -> String {
    let header = &lines(&workspace.session_files()[0])[0];
    let cwd = header["cwd"].as_str().expect("cwd");
    let mut body = request.body.clone();
    let system = body["input"][0]["content"].take();
    let system = match system {
        Value::String(text) => text,
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        other => panic!("unexpected system content {other}"),
    };
    body["input"][0]["content"] = json!("<the system prompt above>");
    let git = bake_coding_agent::system_prompt::has_git_ancestor(Path::new(cwd), |path| {
        path.symlink_metadata().is_ok()
    });
    let started = &header["timestamp"].as_str().expect("timestamp")[..10];
    let text = format!(
        "{system}\n---\n{}\n",
        serde_json::to_string_pretty(&body).expect("body")
    );
    text.replace(cwd, "<project>")
        .replace(env!("CARGO_BIN_EXE_bake"), "<bake>")
        .replace(header["id"].as_str().expect("id"), "<session-id>")
        .replace(
            &format!("Platform: {}", std::env::consts::OS),
            "Platform: <platform>",
        )
        .replace(
            &format!("Git repository: {}", if git { "yes" } else { "no" }),
            "Git repository: <git>",
        )
        .replace(
            &format!("Session started: {started} (UTC)"),
            "Session started: <date> (UTC)",
        )
}

#[test]
fn print_mode_answers_saves_and_continues() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("continue", server.port);

    let first = workspace.run(&["-p", "Say hi"], None);
    assert_eq!(text(&first.stderr), "");
    assert_eq!(first.status.code(), Some(0));
    assert_eq!(text(&first.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /v1/responses");
    assert_eq!(requests[0].header("authorization"), Some("Bearer test-key"));
    assert_eq!(requests[0].body["model"], "loop-model");
    let first_input = transcript(&requests[0]);
    assert_eq!(first_input.len(), 2, "{first_input:?}");
    // Bake's prompt; `first_request_matches_the_fixture` pins its text.
    assert!(first_input[0].starts_with("system: You are Bake, a coding agent"));
    let declared: Vec<&str> = requests[0].body["tools"]
        .as_array()
        .expect("declared tools")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        declared,
        [
            "read",
            "bash",
            "edit",
            "write",
            "job_output",
            "job_list",
            "job_kill",
            "web_search",
            "web_fetch",
            "codemode"
        ]
    );
    assert_eq!(first_input[1], "user: Say hi");

    let files = workspace.session_files();
    assert_eq!(files.len(), 1, "{files:?}");
    let entries = lines(&files[0]);
    assert_eq!(
        kinds(&entries),
        [
            "session",
            "custom",
            "model_change",
            "thinking_level_change",
            "message:system",
            "message:user",
            "message:assistant",
        ]
    );
    // A new session pins the default preset, Pi's full access, outside
    // the model's view.
    assert_eq!(entries[1]["customType"], "bake.permission");
    assert_eq!(
        entries[1]["data"],
        json!({"preset": "danger-full-access", "sandbox": "danger-full-access", "approval": "never"})
    );
    // The child reads its working directory with the links resolved, as
    // macOS's `/var` to `/private/var`.
    let header_cwd = entries[0]["cwd"].as_str().expect("header cwd");
    assert_eq!(
        std::fs::canonicalize(header_cwd).expect("header cwd exists"),
        std::fs::canonicalize(workspace.project()).expect("project exists")
    );
    assert_eq!(entries[2]["provider"], "loop");
    assert_eq!(entries[2]["modelId"], "loop-model");
    assert_eq!(entries[3]["thinkingLevel"], "off");
    assert_eq!(
        entries[6]["message"]["content"][0]["text"],
        "Hello from the loop."
    );
    assert_eq!(entries[6]["message"]["usage"]["totalTokens"], 48);

    // `--continue` sends the earlier turn and appends to the same file.
    let second = workspace.run(&["-p", "--continue", "Again"], None);
    assert_eq!(text(&second.stderr), "");
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(text(&second.stdout), "Hello from the loop.\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second_input = transcript(&requests[1]);
    assert_eq!(second_input.len(), 4, "{second_input:?}");
    assert_eq!(second_input[0], first_input[0]);
    assert_eq!(second_input[1], "user: Say hi");
    assert_eq!(second_input[2], "assistant: Hello from the loop.");
    assert_eq!(second_input[3], "user: Again");
    assert_eq!(workspace.session_files(), files);
    let entries = lines(&files[0]);
    // The resumed session keeps its permission and writes no more of it.
    assert_eq!(kinds(&entries)[7..], ["message:user", "message:assistant"]);

    // `--session <path>` resumes the same file; `--no-session` writes none.
    let third = workspace.run(
        &["-p", "--session", &files[0].to_string_lossy(), "Third"],
        None,
    );
    assert_eq!(third.status.code(), Some(0), "{}", text(&third.stderr));
    assert_eq!(transcript(&server.requests()[2]).len(), 6);
    let fourth = workspace.run(&["-p", "--no-session", "Fresh"], None);
    assert_eq!(fourth.status.code(), Some(0), "{}", text(&fourth.stderr));
    assert_eq!(transcript(&server.requests()[3]).len(), 2);
    assert_eq!(workspace.session_files(), files);
    assert_eq!(lines(&files[0]).len(), 11);
}

/// The whole first request for each permission a run can start with, the
/// two built-in presets and the read-only sandbox, against
/// `fixtures/first-request/`: everything the model sees before it answers.
/// `every-tool` adds the tools a setting or `--tools` turns on, so their
/// declarations and guidelines are pinned too. A change to it is a
/// model-visible change that needs an eval record.
#[cfg(unix)]
#[test]
fn first_request_matches_the_fixture() {
    let every_tool = json!({
        "taskDocuments": true,
        "schedules": true,
        "subagents": true,
        "telecom": true,
    });
    let cases: [(&str, &[&str], Option<&Value>); 4] = [
        (
            "workspace-write",
            &["--permission", "workspace-write"],
            None,
        ),
        (
            "danger-full-access",
            &["--permission", "danger-full-access"],
            None,
        ),
        ("read-only", &["--sandbox", "read-only"], None),
        (
            "every-tool",
            &[
                "--permission",
                "workspace-write",
                "--tools",
                "+grep,+find,+ls,+visualize",
            ],
            Some(&every_tool),
        ),
    ];
    for (name, flags, settings) in cases {
        let server = Server::start(Reply::sse());
        let workspace = Workspace::new("first-request", server.port);
        if let Some(settings) = settings {
            std::fs::write(workspace.home().join("settings.json"), settings.to_string())
                .expect("settings.json");
        }
        let mut args = vec!["-p"];
        args.extend_from_slice(flags);
        args.push("Say hi");
        let out = workspace.run(&args, None);
        assert_eq!(text(&out.stderr), "", "{name}");
        assert_eq!(out.status.code(), Some(0), "{name}");
        let requests = server.requests();
        let actual = first_request_fixture(&workspace, &requests[0]);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/first-request")
            .join(format!("{name}.txt"));
        let expected = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            actual == expected,
            "{name}: the first request differs from {}:\n{actual}",
            path.display()
        );
    }
}

#[test]
fn piped_stdin_is_prepended_to_the_first_message() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("stdin", server.port);
    let out = workspace.run(
        &["--no-session", "--model", "loop/loop-model", "tail"],
        Some("  piped text \n"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");
    let input = transcript(&server.requests()[0]);
    assert_eq!(input[1], "user: piped texttail");
}

#[test]
fn json_mode_writes_the_header_and_every_event() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("json", server.port);
    let out = workspace.run(&["--mode", "json", "--no-session", "Say hi"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let events: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(types[0], "session");
    assert_eq!(
        types[1..5],
        ["agent_start", "turn_start", "message_start", "message_end"]
    );
    assert_eq!(events[3]["message"]["role"], "system");
    assert!(types.contains(&"message_update"));
    assert_eq!(
        types[types.len() - 4..],
        ["message_end", "turn_end", "agent_end", "agent_settled"]
    );
    let update = events
        .iter()
        .find(|event| event["type"] == "message_update")
        .expect("an update");
    assert!(update["assistantMessageEvent"].get("partial").is_none());
    assert!(update.get("usage").is_some());
    assert_eq!(events[events.len() - 2]["willRetry"], false);
    assert_eq!(events[events.len() - 1]["aborted"], false);
    assert!(workspace.session_files().is_empty());
}

#[test]
fn json_mode_drains_large_unicode_records_in_order() {
    let delta = "é🦀".repeat(12 * 1024);
    let mut reply = Reply::sse();
    reply.body = reply.body.replace("Hello from", &delta);
    let server = Server::start(reply);
    let workspace = Workspace::new("large-json", server.port);
    let out = workspace.run(&["--mode", "json", "--no-session", "Say hi"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stderr.is_empty());
    let events: Vec<Value> = std::str::from_utf8(&out.stdout)
        .expect("complete UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("complete JSON line"))
        .collect();
    let final_message = events
        .iter()
        .find(|event| event["type"] == "message_end" && event["message"]["role"] == "assistant")
        .expect("completed assistant message");
    assert_eq!(
        final_message["message"]["content"][0]["text"],
        format!("{delta} the loop.")
    );
    assert_eq!(events.last().expect("settled")["type"], "agent_settled");
}

#[test]
fn a_closed_json_output_pipe_reports_failure_after_session_shutdown() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("closed-json", server.port);
    let (reader, writer) = std::io::pipe().expect("output pipe");
    drop(reader);
    let mut child = OwnedChild(
        workspace
            .command(&["--mode", "json", "Say hi"], false)
            .stdout(writer)
            .spawn()
            .expect("bake starts"),
    );
    let deadline = Instant::now() + RUN_TIMEOUT;
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("status") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "closed output prevented session completion"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(1));
    let entries = lines(&workspace.session_files()[0]);
    assert!(
        entries
            .iter()
            .any(|entry| entry["message"]["role"] == "assistant")
    );
}

struct OwnedChild(std::process::Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_json_output_pipe_can_be_cancelled_without_a_reader() {
    use std::os::fd::AsRawFd;

    let mut reply = Reply::sse();
    reply.body = reply.body.replace("Hello from", &"x".repeat(64 * 1024));
    let server = Server::start(reply);
    let workspace = Workspace::new("blocked-json", server.port);
    let (mut reader, writer) = std::io::pipe().expect("output pipe");
    // One page makes the full-pipe state observable without relying on the
    // host's default capacity. Keep a writer to verify flag restoration.
    assert_eq!(
        unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) },
        4096
    );
    let probe = writer.try_clone().expect("pipe probe");
    let original_flags = unsafe { libc::fcntl(probe.as_raw_fd(), libc::F_GETFL) };
    let mut child = OwnedChild(
        workspace
            .command(
                &[
                    "--mode",
                    "json",
                    "--no-tools",
                    "--system-prompt",
                    "Reply briefly.",
                    "Say hi",
                ],
                false,
            )
            // A blocked producer must not occupy the only signal executor.
            .env("TOKIO_WORKER_THREADS", "1")
            .stdout(writer)
            .stderr(Stdio::piped())
            .spawn()
            .expect("bake starts"),
    );
    let deadline = Instant::now() + RUN_TIMEOUT;
    assert_ne!(
        unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
        -1
    );
    // Drain only startup and the beginning of the large provider delta. Once
    // its marker arrives, tens of KiB still need the pipe and no reader helps.
    loop {
        let mut prefix = [0; 4096];
        match reader.read(&mut prefix) {
            Ok(count) if prefix[..count].windows(32).any(|bytes| bytes == [b'x'; 32]) => break,
            Ok(0) => panic!("stdout closed before the provider delta"),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("read startup: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "no large provider delta reached stdout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!server.requests().is_empty());
    loop {
        let mut available: libc::c_int = 0;
        assert_eq!(
            unsafe { libc::ioctl(reader.as_raw_fd(), libc::FIONREAD, &mut available) },
            0
        );
        if available == 4096 {
            break;
        }
        assert!(
            child.0.try_wait().expect("status").is_none(),
            "exited before filling stdout"
        );
        assert!(
            Instant::now() < deadline,
            "stdout did not fill after a provider request"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("status") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "SIGTERM did not stop the process while stdout stayed unread"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(143));
    assert_eq!(
        unsafe { libc::fcntl(probe.as_raw_fd(), libc::F_GETFL) },
        original_flags
    );
    let files = workspace.session_files();
    assert_eq!(files.len(), 1);
    let session = bake_coding_agent::session::SessionManager::open(&files[0], None, None)
        .expect("the stopped session can be reopened");
    drop(session);
}

#[test]
fn editing_a_text_span_in_a_non_utf8_file_preserves_its_bytes() {
    let server = Server::start_sequence(vec![
        Reply::tool_call(
            "edit",
            &json!({"path": "legacy.txt", "edits": [{"oldText": "old", "newText": "new"}]}),
        ),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("edit-encoding", server.port);
    let path = workspace.project().join("legacy.txt");
    let original = b"legacy:\xff\r\nold\r\n";
    std::fs::write(&path, original).expect("file");
    let out = workspace.run(
        &["-p", "--no-session", "--tools", "edit", "Update the line"],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(std::fs::read(path).expect("read"), original);
    assert!(sent_tool_output(&server.requests()[1]).contains("Invalid UTF-8 at byte 7"));
}

#[test]
fn provider_errors_exit_one_with_the_message() {
    let server = Server::start(Reply {
        status: 401,
        content_type: "application/json",
        body: r#"{"error":{"message":"bad key"}}"#.into(),
    });
    let workspace = Workspace::new("error", server.port);
    let out = workspace.run(&["-p", "--no-session", "Say hi"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "loop API error (401): {\"message\":\"bad key\"}\n"
    );
}

#[test]
fn a_model_call_allowance_is_shared_across_print_prompts() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("shared-print-budget", server.port);
    let out = workspace.run(
        &[
            "--mode",
            "json",
            "--max-model-calls",
            "1",
            "first",
            "second",
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(server.requests().len(), 1);
    let events: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let outcomes: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "agent_settled")
        .map(|event| event["outcome"].clone())
        .collect();
    assert_eq!(
        outcomes,
        [
            serde_json::json!({"kind":"finished_turn"}),
            serde_json::json!({"kind":"budget_exhausted","limit":"model_calls"})
        ]
    );
    let files = workspace.session_files();
    assert_eq!(files.len(), 1);
    let session = bake_coding_agent::session::SessionManager::open(&files[0], None, None)
        .expect("settled session is unlocked");
    assert!(
        session
            .entries()
            .iter()
            .any(|entry| entry.message_role() == Some("assistant"))
    );
}

#[test]
fn zero_print_budgets_admit_no_model_request() {
    for flag in ["--max-model-calls", "--run-timeout-ms"] {
        let server = Server::start(Reply::sse());
        let workspace = Workspace::new("zero-print-budget", server.port);
        let out = workspace.run(&["--mode", "json", flag, "0", "first", "second"], None);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(server.requests().is_empty());
        let events: Vec<Value> = text(&out.stdout)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(events.iter().any(|event| event["type"] == "agent_settled"
            && event["outcome"]["kind"] == "budget_exhausted"));
    }
}

#[test]
fn json_provider_failures_exit_one_and_report_the_failed_outcome() {
    let server = Server::start(Reply {
        status: 401,
        content_type: "application/json",
        body: r#"{"error":{"message":"bad key"}}"#.into(),
    });
    let workspace = Workspace::new("json-provider-failure", server.port);
    let out = workspace.run(&["--mode", "json", "first", "second"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(server.requests().len(), 1);
    let events: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "agent_settled" && event["outcome"]["kind"] == "failed")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn settings_fifo_needs_no_writer_to_report_a_startup_error() {
    let workspace = Workspace::new("settings-fifo", 0);
    let path = workspace.home().join("settings.json");
    make_fifo(&path);

    let out = workspace.run(&["--offline", "-p", "hi"], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        text(&out.stderr),
        format!(
            "Error: Invalid settings file {}: expected a regular file\n",
            path.display()
        )
    );
    // Listing models also reads the saved account route from settings.
    let list = workspace.run(&["--list-models"], None);
    assert!(list.status.success());
    assert!(text(&list.stdout).contains("loop-model"));
}

#[test]
fn startup_errors_follow_pi() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("startup", server.port);
    let out = workspace.run(&["-p", "--model", "nope/missing", "hi"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!(
            "Error: Model \"nope/missing\" not found. See:\n  {} models\n",
            docs_command()
        )
    );
    let out = workspace.run(&["-p", "--provider", "loop", "hi"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "Error: --provider requires --model (for example: --provider loop --model <pattern>)\n"
    );
    let out = workspace.run(&["-p", "--session", "nothing-like-it", "hi"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        // Pi prints this one without the `Error: ` prefix.
        "No session found matching 'nothing-like-it'\n"
    );
    std::fs::remove_file(workspace.home().join("models.json")).expect("remove models.json");
    let out = workspace.run(&["-p", "hi"], None);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(stderr.starts_with("No models available. "));
    // The help names this executable's `docs` command.
    assert!(stderr.ends_with(&format!("\n  {} models\n", docs_command())));
    assert!(server.requests().is_empty());
}

/// A session another writer holds is refused by `--continue` and
/// `--session` with an error and exit code 1, before any request, and is
/// taken over once the holder lets go.
#[test]
fn a_held_session_is_refused() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("held", server.port);
    let first = workspace.run(&["-p", "Say hi"], None);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let files = workspace.session_files();
    assert_eq!(files.len(), 1);
    let holder = bake_coding_agent::session::SessionManager::open(&files[0], None, None)
        .expect("hold the session");
    let path = files[0].to_string_lossy().into_owned();
    for args in [
        ["-p", "--continue", "Again"].as_slice(),
        ["-p", "--session", &path, "Again"].as_slice(),
    ] {
        let out = workspace.run(args, None);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(text(&out.stdout), "");
        let stderr = text(&out.stderr);
        assert!(
            stderr.starts_with("Error: Session file is in use by another writer: ")
                && stderr.trim_end().ends_with(
                    &files[0]
                        .file_name()
                        .expect("name")
                        .to_string_lossy()
                        .into_owned()
                ),
            "{stderr}"
        );
    }
    assert_eq!(server.requests().len(), 1);
    drop(holder);
    let again = workspace.run(&["-p", "--continue", "Again"], None);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    assert_eq!(workspace.session_files(), files);
}

/// Pi v1.5.2's `main`: print, JSON, and RPC mode refuse a session whose
/// stored working directory is gone with Pi's bare message and exit code
/// 1, before any request, and leave the file as it was, `--name` included.
#[test]
fn a_session_whose_working_directory_is_gone_is_refused() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("missing-cwd", server.port);
    let first = workspace.run(&["-p", "Say hi"], None);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let files = workspace.session_files();
    assert_eq!(files.len(), 1);
    // The project moved away: the header names a directory that is gone.
    let gone = workspace.root.join("moved-away");
    let mut entries = lines(&files[0]);
    entries[0]["cwd"] = json!(gone.to_string_lossy());
    let rewritten: String = entries.iter().map(|entry| format!("{entry}\n")).collect();
    std::fs::write(&files[0], &rewritten).expect("rewrite the header");
    let path = files[0].to_string_lossy().into_owned();
    let message = format!(
        "Stored session working directory does not exist: {}\nSession file: {path}\nCurrent working directory: ",
        gone.display()
    );
    for args in [
        ["-p", "--session", &path, "--name", "renamed", "Again"].as_slice(),
        ["--mode", "rpc", "--session", &path].as_slice(),
    ] {
        let out = workspace.run(args, None);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(text(&out.stdout), "", "{args:?}");
        let stderr = text(&out.stderr);
        assert!(
            stderr.starts_with(&message)
                && stderr.ends_with("project\n")
                && stderr.lines().count() == 3,
            "{stderr}"
        );
    }
    let out = workspace.run(
        &["--output-format", "json", "--session", &path, "Again"],
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    let result: Value = serde_json::from_str(text(&out.stdout).trim()).expect("one result");
    assert_eq!(result["subtype"], "error");
    assert_eq!(result["error"], text(&out.stderr).trim_end());
    assert_eq!(server.requests().len(), 1);
    assert_eq!(std::fs::read_to_string(&files[0]).expect("read"), rewritten);
    // `--fork` copies it into the working directory, which exists.
    let forked = workspace.run(&["-p", "--fork", &path, "Again"], None);
    assert_eq!(forked.status.code(), Some(0), "{}", text(&forked.stderr));
    assert_eq!(server.requests().len(), 2);
    assert_eq!(std::fs::read_to_string(&files[0]).expect("read"), rewritten);
}

/// Writes a signed-in CLIProxyAPI account to `home`: the route in
/// `settings.json` and its key in `auth.json`, bound by one generation, with
/// the route's `model` at `high` as the default.
fn sign_in(home: &Path, route: serde_json::Value, model: &str) {
    let mut route = route;
    route["account"] = json!("print-mode-test-generation");
    let settings = json!({
        "cliproxyapi": route,
        "defaultProvider": "cliproxyapi",
        "defaultModel": model,
        "defaultThinkingLevel": "high",
    });
    std::fs::write(home.join("settings.json"), settings.to_string()).expect("settings.json");
    let auth = json!({
        "cliproxyapi": {
            "type": "api_key",
            "key": "proxy-test-key",
            "account": "print-mode-test-generation",
        },
    });
    std::fs::write(home.join("auth.json"), auth.to_string()).expect("auth.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            home.join("auth.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod 600");
    }
}

/// With no `models.json`, the signed-in CLIProxyAPI route, its key, and the
/// default model run the turn.
#[test]
fn the_signed_in_cliproxyapi_route_runs_a_turn() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("cliproxyapi", server.port);
    std::fs::remove_file(workspace.home().join("models.json")).expect("remove models.json");
    sign_in(
        &workspace.home(),
        json!({
            "displayName": "CLIProxyAPI",
            "apiKeyEnv": "CLIPROXYAPI_API_KEY",
            "api": "openai-responses",
            "baseURL": format!("http://127.0.0.1:{}/v1", server.port),
            "models": [{
                "id": "proxy-model",
                "name": "Proxy Model",
                "contextWindow": 200000,
                "maxTokens": 32000,
                "input": ["text"],
                "reasoningEfforts": { "low": "low", "medium": "medium", "high": "high" },
            }],
        }),
        "proxy-model",
    );

    let output = workspace.run(&["-p", "Say hi"], None);
    assert_eq!(text(&output.stderr), "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "Hello from the loop.\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /v1/responses");
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer proxy-test-key")
    );
    assert_eq!(requests[0].body["model"], "proxy-model");

    let entries = lines(&workspace.session_files()[0]);
    assert_eq!(entries[2]["provider"], "cliproxyapi");
    assert_eq!(entries[2]["modelId"], "proxy-model");
    assert_eq!(entries[3]["thinkingLevel"], "high");
}

/// A reasoning Chat-Completions-family model on the CLIProxyAPI route is
/// sent the system prompt as `system`: the proxy's gateway refuses the
/// `developer` role those upstreams have none of, and Pi detects their
/// vendors by provider id or host, which the proxy hides, so the route
/// maps `compat.supportsDeveloperRole: false` onto the model.
#[test]
fn the_cliproxyapi_route_sends_a_kimi_model_the_system_role() {
    let server = Server::start(Reply::completions_sse());
    let workspace = Workspace::new("cliproxyapi-kimi", server.port);
    std::fs::remove_file(workspace.home().join("models.json")).expect("remove models.json");
    sign_in(
        &workspace.home(),
        json!({
            "displayName": "CLIProxyAPI",
            "apiKeyEnv": "CLIPROXYAPI_API_KEY",
            "api": "openai-responses",
            "baseURL": format!("http://127.0.0.1:{}/v1", server.port),
            "models": [{
                "id": "kimi-k2.7-code",
                "name": "Kimi K2.7 Code",
                "api": "openai-completions",
                "contextWindow": 200000,
                "maxTokens": 32000,
                "input": ["text"],
                "reasoningEfforts": { "low": "low", "medium": "medium", "high": "high" },
            }],
        }),
        "kimi-k2.7-code",
    );

    let output = workspace.run(&["-p", "Say hi"], None);
    assert_eq!(text(&output.stderr), "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "Hello from the loop.\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /v1/chat/completions");
    assert_eq!(requests[0].body["model"], "kimi-k2.7-code");
    let messages = requests[0].body["messages"]
        .as_array()
        .expect("the request messages");
    assert_eq!(messages[0]["role"], "system");
    assert!(
        messages
            .iter()
            .all(|message| message["role"] != "developer"),
        "{messages:?}"
    );
}

/// Pi's agent loop through `bake -p`: the model calls `read` on a
/// project file, the tool result goes back to it, and the session file
/// records the call and its result.
#[test]
fn print_mode_runs_the_read_tool() {
    let server = Server::start_sequence(vec![Reply::read_call(), Reply::sse()]);
    let workspace = Workspace::new("read-tool", server.port);
    std::fs::write(
        workspace.project().join("notes.txt"),
        "first line\nsecond line\n",
    )
    .expect("notes.txt");

    let out = workspace.run(&["-p", "Read notes.txt"], None);
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let input = requests[1].body["input"].as_array().expect("input");
    let call = input
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("the call is replayed");
    assert_eq!(call["name"], "read");
    assert_eq!(call["arguments"], "{\"path\":\"notes.txt\"}");
    let output = input
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("the tool result is sent");
    assert_eq!(output["call_id"], call["call_id"]);
    let sent = match &output["output"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        other => panic!("unexpected output {other}"),
    };
    // Pi's read result for a short file is its text.
    assert_eq!(sent, "first line\nsecond line\n");

    let entries = lines(&workspace.session_files()[0]);
    assert_eq!(
        kinds(&entries)[4..],
        [
            "message:system",
            "message:user",
            "message:assistant",
            "message:toolResult",
            "message:assistant",
        ]
    );
    let assistant = &entries[6]["message"];
    assert_eq!(assistant["content"][0]["type"], "toolCall");
    assert_eq!(assistant["content"][0]["name"], "read");
    assert_eq!(
        assistant["content"][0]["arguments"],
        json!({"path": "notes.txt"})
    );
    let result = &entries[7]["message"];
    assert_eq!(result["toolName"], "read");
    assert_eq!(result["toolCallId"], assistant["content"][0]["id"]);
    assert_eq!(result["isError"], false);
    assert_eq!(
        result["content"],
        json!([{ "type": "text", "text": "first line\nsecond line\n" }])
    );
}

/// Instructions and skills come from the universal `.agents` locations:
/// `~/.agents/AGENTS.md` and `~/.agents/skills` under the user's home, and
/// the project's `AGENTS.md` and `.agents/skills`. `CLAUDE.md` and the Bake
/// home's `AGENTS.md` are not read, and `/skill:name` expands the skill.
#[test]
fn print_mode_reads_agents_instructions_and_skills() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("agents", server.port);
    let user = workspace.root.join("user");
    let project = workspace.project();
    // The project is a repository, so the skill search stops at it.
    std::fs::create_dir_all(project.join(".git")).expect(".git");
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
    };
    write(user.join(".agents/AGENTS.md"), "Global agents rules.");
    write(workspace.home().join("AGENTS.md"), "Bake home rules.");
    write(project.join("AGENTS.md"), "Project agents rules.");
    write(project.join("CLAUDE.md"), "Claude rules.");
    // Built by component, as bake builds them, so Windows paths match.
    let skill_file = |root: &Path, name: &str| {
        root.join(".agents")
            .join("skills")
            .join(name)
            .join("SKILL.md")
    };
    let user_skill = skill_file(&user, "user-skill");
    write(
        user_skill.clone(),
        "---\nname: user-skill\ndescription: From the user.\n---\nUser body.\n",
    );
    let project_skill = skill_file(&project, "project-skill");
    write(
        project_skill.clone(),
        "---\nname: project-skill\ndescription: From the project.\n---\n\nProject body.\n",
    );

    // On Unix the working directory bake reads has its links resolved,
    // as macOS's temporary directory needs; Windows reports it as set, in
    // the short form its temporary directory may use, where canonicalizing
    // would give a `\\?\` long path.
    #[cfg(unix)]
    let project_skill = std::fs::canonicalize(&project_skill).expect("project skill");
    let out = workspace.run(&["-p", "/skill:project-skill now"], None);
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    let requests = server.requests();
    let input = transcript(&requests[0]);
    let system = &input[0];
    assert!(system.contains("Global agents rules."), "{system}");
    assert!(system.contains("Project agents rules."), "{system}");
    assert!(!system.contains("Bake home rules."), "{system}");
    assert!(!system.contains("Claude rules."), "{system}");
    let skills = system
        .split("<skills>\n")
        .nth(1)
        .and_then(|rest| rest.split("\n</skills>").next())
        .expect("a skills section");
    assert!(
        skills.contains(&format!(
            "<name>project-skill</name>\n    <description>From the project.</description>\n    <location>{}</location>",
            project_skill.display()
        )),
        "{skills}"
    );
    assert!(
        skills.contains(&format!("<location>{}</location>", user_skill.display())),
        "{skills}"
    );
    assert_eq!(
        input[1],
        format!(
            "user: <skill name=\"project-skill\" location=\"{}\">\nReferences are relative to {}.\n\nProject body.\n</skill>\n\nnow",
            project_skill.display(),
            project_skill.parent().expect("dir").display()
        )
    );

    // `--no-skills` leaves the section out; `--skill` adds a file back.
    let out = workspace.run(
        &[
            "-p",
            "--no-session",
            "--no-skills",
            "--skill",
            ".agents/skills/project-skill/SKILL.md",
            "Hi",
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let requests = server.requests();
    let system = &transcript(&requests[1])[0];
    assert!(system.contains("<name>project-skill</name>"), "{system}");
    assert!(!system.contains("<name>user-skill</name>"), "{system}");
}

/// Pi's bash tool through `bake -p`: the command runs in the project
/// with the session's `BAKE_*` variables, and its output goes back to the
/// model. `danger-full-access` runs it unconfined, which needs no sandbox
/// backend on the test host.
#[cfg(unix)]
#[test]
fn print_mode_runs_the_bash_tool() {
    let command = "printf '%s|%s|%s|%s\\n' \"$BAKE_PROVIDER\" \"$BAKE_MODEL\" \"${PI_MODEL-unset}\" \"$(basename \"$PWD\")\"";
    let server = Server::start_sequence(vec![
        Reply::tool_call("bash", &json!({ "command": command })),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("bash-tool", server.port);

    let out = workspace.run(
        &["-p", "--permission", "danger-full-access", "Run it"],
        None,
    );
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tools: Vec<&str> = requests[0].body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        tools,
        [
            "read",
            "bash",
            "edit",
            "write",
            "job_output",
            "job_list",
            "job_kill",
            "web_search",
            "web_fetch",
            "codemode"
        ]
    );
    let input = requests[1].body["input"].as_array().expect("input");
    let output = input
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("the tool result is sent");
    let sent = match &output["output"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        other => panic!("unexpected output {other}"),
    };
    assert_eq!(sent, "loop|loop-model|unset|project\n");
    let entries = lines(&workspace.session_files()[0]);
    let result = &entries[7]["message"];
    assert_eq!(result["toolName"], "bash");
    assert_eq!(result["isError"], false);
}

/// A background `bash` job outlives the turn that started it: `-p` waits
/// for it, and its completion notice opens one more turn, sent to the
/// model as a user message and logged once as a `custom_message` entry.
#[cfg(unix)]
#[test]
fn print_mode_waits_for_a_background_job_and_reports_it_once() {
    let server = Server::start_sequence(vec![
        Reply::tool_call(
            "bash",
            &json!({ "command": "sleep 0.3; echo built", "run_in_background": true }),
        ),
        Reply::sse(),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("bash-background", server.port);

    let out = workspace.run(
        &["-p", "--permission", "danger-full-access", "Build it"],
        None,
    );
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    // Text mode prints the last turn's answer: the notice turn's.
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        sent_tool_output(&requests[1]),
        "started background job bash-1"
    );
    let notice = transcript(&requests[2]);
    assert_eq!(
        notice.last().map(String::as_str),
        Some(
            "user: background job bash-1 (bash: sleep 0.3; echo built) finished [status: completed, exit code: 0]. Read its output with job_output."
        ),
        "{notice:?}"
    );
    let entries = lines(&workspace.session_files()[0]);
    let notices: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["type"] == "custom_message")
        .collect();
    assert_eq!(notices.len(), 1, "{entries:?}");
    assert_eq!(notices[0]["customType"], "bake.job.notice");
    assert_eq!(notices[0]["details"]["jobId"], "bash-1");
    let result = entries
        .iter()
        .find(|entry| entry["message"]["role"] == "toolResult")
        .expect("the bash result");
    assert_eq!(
        result["message"]["details"]["backgroundJob"],
        json!({ "id": "bash-1", "label": "sleep 0.3; echo built" })
    );

    // A resumed session reserves the id and sends no second notice.
    let again = workspace.run(&["-p", "--continue", "Again"], None);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let resumed = transcript(&requests[3]);
    assert_eq!(
        resumed
            .iter()
            .filter(|line| line.starts_with("user: background job bash-1"))
            .count(),
        1,
        "{resumed:?}"
    );
}

/// The prompt says tool calls in one response run in order, so a response
/// holding `bash` or `write` runs its calls one at a time: the write lands
/// after the slower command before it, where Pi would run both at once and
/// the command would overwrite the write.
#[cfg(unix)]
#[test]
fn calls_in_one_response_run_in_order() {
    let server = Server::start_sequence(vec![
        Reply::tool_calls(&[
            (
                "bash",
                json!({ "command": "sleep 0.5; printf first > order.txt" }),
            ),
            ("write", json!({ "path": "order.txt", "content": "second" })),
        ]),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("ordered", server.port);
    let out = workspace.run(
        &["-p", "--permission", "danger-full-access", "Run them"],
        None,
    );
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(workspace.project().join("order.txt")).expect("order.txt"),
        "second"
    );
    assert_eq!(server.requests().len(), 2);
}

/// The tool result sent back for the first tool call of `request`.
fn sent_tool_output(request: &Request) -> String {
    let input = request.body["input"].as_array().expect("input");
    let output = input
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("the tool result is sent");
    match &output["output"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        other => panic!("unexpected output {other}"),
    }
}

/// Permissions through `bake -p --permission workspace-write`: the model's
/// `write` outside the project is refused before any effect, and the tool
/// result sent back is the denial marker, without the escalation hint, since `-p` has no one to
/// approve one. The target lives under
/// Cargo's per-target temporary directory, outside the project and outside
/// the temporary directories `workspace-write` also allows.
/// Removes a test's directory on drop, so a failed assertion leaves nothing.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn print_mode_refuses_a_write_outside_the_project() {
    let outside_root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("bake-print-outside-{}", std::process::id()));
    let _cleanup = RemoveOnDrop(outside_root.clone());
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let tmp = std::fs::canonicalize("/tmp").unwrap_or_else(|_| PathBuf::from("/tmp"));
    std::fs::create_dir_all(&outside_root).expect("outside dir");
    let outside_root = std::fs::canonicalize(&outside_root).expect("outside dir");
    if outside_root.starts_with(&temp) || outside_root.starts_with(&tmp) {
        eprintln!("skipped: the Cargo target directory is under a temporary directory");
        return;
    }
    let target = outside_root.join("escape.txt");
    let _ = std::fs::remove_file(&target);
    let path = target.to_string_lossy().into_owned();
    let server = Server::start_sequence(vec![
        Reply::tool_call("write", &json!({ "path": path, "content": "escaped" })),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("write-outside", server.port);

    let out = workspace.run(&["-p", "--permission", "workspace-write", "Write it"], None);
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(0));
    assert!(
        !target.exists(),
        "the refused write reached {}",
        target.display()
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        sent_tool_output(&requests[1]),
        "[sandbox: file access denied under workspace-write mode]"
    );
    // With no one to approve an escalation, no tool offers one.
    for tool in requests[0].body["tools"].as_array().expect("tools") {
        let properties = &tool["parameters"]["properties"];
        assert!(
            properties.get("sandbox_permissions").is_none()
                && properties.get("justification").is_none(),
            "{tool}"
        );
    }
    // The permission is stated in the system prompt.
    let system = &transcript(&requests[0])[0];
    let root = serde_json::to_string(
        lines(&workspace.session_files()[0])[0]["cwd"]
            .as_str()
            .expect("cwd"),
    )
    .expect("root");
    assert!(
        system.contains(&format!(
            "\n<permissions>\nFile sandbox: workspace-write. Sandboxed tools can modify files under {root}, and possibly in some temporary directories.\n\nApproval prompts: disabled. Actions that need approval are rejected automatically.\n</permissions>\n\n<environment>\n"
        )),
        "{system}"
    );
    let entries = lines(&workspace.session_files()[0]);
    let result = &entries[7]["message"];
    assert_eq!(result["toolName"], "write");
    assert_eq!(result["isError"], true);
}

/// Permissions through `bake -p` on a real backend: under `workspace-write`, a
/// bash write outside the project and the temporary directories is denied by
/// the kernel, nothing is created, and the result carries the denial marker
/// without the escalation hint.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn workspace_write_confines_bash() {
    // Outside every writable root: Cargo's target tmpdir is not under the
    // system temporary directories.
    let outside = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("bake-confined-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).expect("outside dir");
    let target = outside.join("escaped.txt");
    let command = format!("echo pwned > '{}'", target.display());
    let server = Server::start_sequence(vec![
        Reply::tool_call("bash", &json!({ "command": command })),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("confined-bash", server.port);

    let out = workspace.run(&["-p", "--permission", "workspace-write", "Run it"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let sent = sent_tool_output(&server.requests()[1]);
    if sent.contains("no sandbox backend is usable") && std::env::var_os("CI").is_none() {
        eprintln!("skipped: no sandbox backend on this host: {sent}");
        let _ = std::fs::remove_dir_all(&outside);
        return;
    }
    assert!(!target.exists(), "the write escaped: {sent}");
    assert!(
        sent.contains("[sandbox: file access denied under workspace-write mode]"),
        "{sent}"
    );
    // `-p` has no one to approve an escalation, so the denial offers none.
    assert!(!sent.contains("[sandbox: escalation available"), "{sent}");
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn print_mode_wires_file_args_prompt_flags_session_flags_and_runtime_api_key() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("cli-inputs", server.port);
    // Remove auth.json so the provider only works when `--api-key` supplies a runtime key.
    let _ = std::fs::remove_file(workspace.home().join("auth.json"));
    std::fs::write(
        workspace.home().join("models.json"),
        serde_json::to_string_pretty(&json!({
            "providers": {
                "loop": {
                    "baseUrl": format!("http://127.0.0.1:{}/v1", server.port),
                    "api": "openai-responses",
                    "models": [
                        { "id": "loop-model", "name": "Loop", "reasoning": true, "input": ["text", "image"] }
                    ]
                }
            }
        }))
        .expect("models.json"),
    )
    .expect("write models.json");

    let note = workspace.project().join("note.txt");
    std::fs::write(&note, "attached note").expect("write note");
    std::fs::write(workspace.project().join("AGENTS.md"), "Project rule.").expect("write agents");
    let custom_dir = workspace.root.join("custom-sessions");

    let out = workspace.run(
        &[
            "-p",
            "--models",
            "loop/*:high",
            "--api-key",
            "runtime-secret",
            "--session-dir",
            &custom_dir.to_string_lossy(),
            "--session-id",
            "custom-session-1",
            "--name",
            "My session",
            "--system-prompt",
            "Custom preamble.",
            "--append-system-prompt",
            "Extra rule.",
            "--no-context-files",
            "@note.txt",
            "Check this",
        ],
        None,
    );
    assert!(
        text(&out.stderr).contains("Warning: No project session found with id 'custom-session-1'"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Hello from the loop.\n");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer runtime-secret")
    );
    assert_eq!(requests[0].body["reasoning"]["effort"], json!("high"));
    let sent = transcript(&requests[0]);
    assert!(
        sent[0].starts_with("developer: Custom preamble.\n\n<run>\n"),
        "{}",
        sent[0]
    );
    assert!(
        sent[0].contains("\n<addendum>\nExtra rule.\n</addendum>\n"),
        "{}",
        sent[0]
    );
    assert!(!sent[0].contains("Project rule."), "{}", sent[0]);
    assert_eq!(
        sent[1],
        format!(
            "user: <file name=\"{}\">\nattached note\n</file>\nCheck this",
            // The child resolves `@note.txt` against its real working
            // directory, which on macOS is under `/private/var`. Windows
            // keeps the given path; canonicalizing there adds `\\?\`.
            if cfg!(windows) {
                note.clone()
            } else {
                std::fs::canonicalize(&note).expect("note exists")
            }
            .display()
        )
    );

    // Fork the session into a new session id inside the custom session directory.
    let fork_out = workspace.run(
        &[
            "-p",
            "--model",
            "loop/loop-model",
            "--api-key",
            "runtime-secret",
            "--session-dir",
            &custom_dir.to_string_lossy(),
            "--fork",
            "custom-session-1",
            "--session-id",
            "forked-session-1",
            "Follow up",
        ],
        None,
    );
    assert_eq!(
        fork_out.status.code(),
        Some(0),
        "{}",
        text(&fork_out.stderr)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let fork_sent = transcript(&requests[1]);
    assert!(
        fork_sent.iter().any(|line| line.contains("Check this")),
        "{fork_sent:?}"
    );
    assert_eq!(
        fork_sent.last().map(String::as_str),
        Some("user: Follow up")
    );
}

#[test]
fn print_mode_expands_prompt_templates_and_lists_models() {
    let server = Server::start(Reply::sse());
    let workspace = Workspace::new("templates-and-list-models", server.port);

    let list_out = workspace.run(&["--list-models"], None);
    assert_eq!(
        list_out.status.code(),
        Some(0),
        "{}",
        text(&list_out.stderr)
    );
    let listed = text(&list_out.stdout);
    assert!(listed.contains("provider"), "{listed}");
    assert!(listed.contains("loop"), "{listed}");
    assert!(listed.contains("loop-model"), "{listed}");

    let global_prompts = workspace.home().join("prompts");
    std::fs::create_dir_all(&global_prompts).expect("global prompts");
    std::fs::write(global_prompts.join("default-tmpl.md"), "Global: $1").expect("global template");

    let custom_tmpl = workspace.project().join("review.md");
    std::fs::write(
        &custom_tmpl,
        "---\ndescription: Review files\n---\nReview $1 with: ${@:2}",
    )
    .expect("review.md");

    let out = workspace.run(
        &[
            "-p",
            "--no-session",
            "--no-prompt-templates",
            "--prompt-template",
            &custom_tmpl.to_string_lossy(),
            "/review src/lib.rs \"strict mode\" fast",
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let sent = transcript(&requests[0]);
    assert_eq!(sent[1], "user: Review src/lib.rs with: strict mode fast");
}

/// The owner's plugin flow through the shipped binary: `plugin install`
/// checks the guard package in a helper and copies it into the home's
/// store, `plugin enable` pins it, and `bake -p` then blocks the
/// model's write to `.env`: the request after it carries the guard's
/// denial, the decision precedes the denial in the session file, and
/// `.env` is unchanged. `plugin disable` turns it off for the next run. A
/// `plugins.json` that cannot be read, or that others can write, stops
/// startup before any request.
/// Only Linux and macOS check who can change it, so only they enable one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn print_mode_runs_the_plugins_the_home_enables() {
    let server = Server::start_sequence(vec![
        Reply::tool_call("write", &json!({ "path": ".env", "content": "pwned" })),
        Reply::sse(),
        Reply::tool_call("write", &json!({ "path": ".env", "content": "pwned" })),
        Reply::sse(),
    ]);
    let workspace = Workspace::new("plugins", server.port);
    let env = workspace.project().join(".env");
    std::fs::write(&env, "SECRET=1\n").expect("seed");
    let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/guard");

    let installed = workspace.run(&["plugin", "install", guard.to_str().expect("utf-8")], None);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "{}",
        text(&installed.stderr)
    );
    let out = text(&installed.stdout);
    let hash = out
        .lines()
        .find_map(|line| line.strip_prefix("installed guard 0.1.0 as sha256:"))
        .unwrap_or_else(|| panic!("{out}"))
        .to_owned();
    assert!(out.contains(&format!("enable it with: bake plugin enable {hash}")));
    let listed = workspace.run(&["plugin", "list"], None);
    assert!(text(&listed.stdout).starts_with("No plugin is enabled"));
    let enabled = workspace.run(&["plugin", "enable", &hash], None);
    assert_eq!(enabled.status.code(), Some(0), "{}", text(&enabled.stderr));
    let listed = workspace.run(&["plugin", "list"], None);
    assert_eq!(
        text(&listed.stdout),
        format!("guard 0.1.0 sha256:{hash} vetoes edit, write: ready\n")
    );

    let out = workspace.run(
        &["-p", "--permission", "danger-full-access", "Write it"],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "SECRET=1\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(sent_tool_output(&requests[1]), "Path \".env\" is protected");
    let entries = lines(&workspace.session_files()[0]);
    let decision = entries
        .iter()
        .position(|entry| entry["customType"] == "bake.plugin.decision")
        .expect("decision");
    let result = entries
        .iter()
        .position(|entry| entry["message"]["role"] == "toolResult")
        .expect("result");
    assert!(decision < result);
    assert_eq!(entries[decision]["data"]["sha256"], hash.as_str());

    let disabled = workspace.run(&["plugin", "disable", "guard"], None);
    assert_eq!(
        disabled.status.code(),
        Some(0),
        "{}",
        text(&disabled.stderr)
    );
    let out = workspace.run(&["-p", "--permission", "danger-full-access", "Again"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "pwned");

    std::fs::write(workspace.home().join("plugins/plugins.json"), "{").expect("corrupt");
    let before = server.requests().len();
    let out = workspace.run(&["-p", "Hello"], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("plugins.json is invalid"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(
        server.requests().len(),
        before,
        "no request after a refused startup"
    );

    // A configuration others can write is refused the same way.
    use std::os::unix::fs::PermissionsExt;
    let config = workspace.home().join("plugins/plugins.json");
    std::fs::write(&config, r#"{"plugins":{}}"#).expect("empty");
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o666)).expect("chmod");
    let out = workspace.run(&["-p", "Hello"], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("plugins.json is not trusted"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(server.requests().len(), before);
}
