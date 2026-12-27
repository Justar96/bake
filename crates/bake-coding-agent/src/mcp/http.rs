//! One Streamable HTTP server's lifetime: admitted egress, a connection,
//! re-initialization after an expired HTTP session, and bounded
//! reconnection, as one task the session's gate owns (see the [module
//! documentation](super)).
//!
//! Each connection is a whole generation of its own: [`super::egress`]
//! admits it, resolving and pinning its host again, `bake-mcp`'s
//! [`HttpTransport`] and [`McpClient`] run it, and
//! [`serve`](super::server::serve) initializes, lists, and publishes its
//! tools as [`super::server`] does for a stdio server. When it ends, the
//! client is retired before anything replaces it: its tools are withdrawn,
//! so no later prompt declares them, the client is shut down and drained,
//! and the transport's shutdown sends the session `DELETE` with the
//! configured headers only, obtaining and refreshing no credential, and
//! returns once every HTTP exchange has ended. Only then may a new
//! connection start, so two clients never serve at once and nothing is
//! published after the task's end.
//!
//! # Reconnection
//!
//! Pi v1.3.0 keeps the transport's own stream resumption (`Last-Event-ID`
//! with bounded backoff) and reconnects its GET stream, but drops a
//! connection whose session the server expired: its
//! `packages/coding-agent/src/extensions/mcp/runtime.ts` closes the
//! connection and unregisters the tools. Bake reconnects, with one attempt
//! budget per outage: this module runs that policy over Pi's transport.
//!
//! - A failed attempt or a lost connection waits
//!   [`McpHttpOptions::reconnect_initial_delay`], doubling per consecutive
//!   failure up to [`McpHttpOptions::reconnect_max_delay`], and gives up
//!   after [`McpHttpOptions::max_reconnect_attempts`] consecutive failures.
//! - A connection that served tools for longer than that ceiling ends the
//!   outage, so the next disconnect starts a fresh budget while a server
//!   that keeps dropping still exhausts it.
//! - An HTTP 404 for a request that carried the session ID means the server
//!   expired the session (`HttpError::SessionExpired`). An established
//!   connection re-initializes at once, as the specification asks and Pi's
//!   transport documents, and the new listing is published as one new
//!   generation; the attempt still counts, so a server that answers 404
//!   forever stops within the same budget.
//! - A server that answers 401, or 403 with an `insufficient_scope`
//!   challenge, needs OAuth, which `bake` does not support yet: the
//!   server fails with that message and is not retried.
//! - A tool call in flight when a connection ends fails with the
//!   transport's error. It is never retried and never sent again, on this
//!   connection or the next: the server may have run it already
//!   (`bake-mcp`'s HTTP transport posts a request once). The one exception
//!   is a server that answers the call's POST with a same-origin redirect,
//!   which [`super::egress`]' policy follows: `reqwest` resends the body on
//!   the hop, so that server sees the call twice. The [egress
//!   documentation](super::egress) states why the policy cannot admit
//!   `initialize` alone.
//! - A refusal of the configuration itself — an unusable URL, a header that
//!   runs a command or names an unset variable, plain `http` to a public
//!   address — is final, since no later attempt would decide otherwise.

use std::time::Duration;

use bake_ai::AbortSignal;
use bake_mcp::{HttpError, HttpTransport, McpClient};
use tokio::time::Instant;

use super::config::{McpHttpConfig, McpServerEntry};
use super::egress::{self, AdmissionError};
use super::server::{
    Connection, End, ServerContext, client_options, serve, stop_client, unless_aborted,
};
use super::{McpHttpOptions, McpServerState, OAUTH_DEFERRED};

/// How one connection attempt ended.
enum Attempt {
    /// The session is shutting down.
    Cancelled,
    /// The configuration is not admissible; nothing is retried.
    Refused(String),
    /// The attempt failed; a later one may succeed.
    Failed(String),
    /// It served and then the connection ended.
    Disconnected(String),
    /// The server expired the HTTP session (HTTP 404).
    Expired(String),
    /// The server requires authorization, which needs OAuth.
    Unauthorized(String),
}

/// Runs one Streamable HTTP server until the session's shutdown, a final
/// refusal, or an exhausted reconnect budget.
pub(super) async fn run(
    context: &ServerContext,
    entry: &McpServerEntry,
    config: &McpHttpConfig,
    signal: &AbortSignal,
) {
    let servers = &context.servers;
    let index = context.index;
    let settings = context.http;
    let mut attempts = 0_u32;
    let mut generation = 0_u64;
    let mut ever_served = false;
    loop {
        let before = generation;
        let started = Instant::now();
        let attempt = connect(context, entry, config, signal, &mut generation).await;
        let served = generation > before;
        ever_served |= served;
        let (error, immediate) = match attempt {
            Attempt::Cancelled => return servers.set_state(index, McpServerState::Closed),
            Attempt::Refused(reason) => {
                return servers.set_state(index, McpServerState::Refused { reason });
            }
            Attempt::Unauthorized(error) => {
                return servers.set_state(index, ended(ever_served, error));
            }
            Attempt::Failed(error) | Attempt::Disconnected(error) => (error, false),
            // An established session the server expired re-initializes at
            // once, as Pi's transport documents.
            Attempt::Expired(error) => (error, served),
        };
        // The stability window: an attempt that served tools and lasted
        // longer than the backoff ceiling closes the outage and starts a
        // fresh budget.
        if served && started.elapsed() > settings.reconnect_max_delay {
            attempts = 0;
        }
        if attempts >= settings.max_reconnect_attempts {
            let error = format!(
                "{error}; bake gave up after {attempts} reconnect attempts for MCP server \"{}\"",
                entry.name
            );
            return servers.set_state(index, ended(ever_served, error));
        }
        let delay = if immediate {
            Duration::ZERO
        } else {
            backoff(settings, attempts)
        };
        attempts += 1;
        servers.set_state(index, McpServerState::Connecting);
        if unless_aborted(signal, tokio::time::sleep(delay))
            .await
            .is_none()
        {
            return servers.set_state(index, McpServerState::Closed);
        }
    }
}

/// The final state of a server that is not retried: `Disconnected` once it
/// served tools, else `Failed`.
fn ended(ever_served: bool, error: String) -> McpServerState {
    if ever_served {
        McpServerState::Disconnected { error }
    } else {
        McpServerState::Failed { error }
    }
}

/// Bounded exponential backoff: the initial delay doubled per
/// consecutive failed attempt, capped at the ceiling.
fn backoff(settings: McpHttpOptions, attempts: u32) -> Duration {
    let factor = 1_u32.checked_shl(attempts).unwrap_or(u32::MAX);
    settings
        .reconnect_initial_delay
        .saturating_mul(factor)
        .min(settings.reconnect_max_delay)
}

/// One connection, from admission to an awaited stop. Whatever happens, the
/// client and the transport are shut down before this returns, and the
/// server's tools are withdrawn.
async fn connect(
    context: &ServerContext,
    entry: &McpServerEntry,
    config: &McpHttpConfig,
    signal: &AbortSignal,
    generation: &mut u64,
) -> Attempt {
    let name = &entry.name;
    let index = context.index;
    let admission = egress::admit(
        name,
        config,
        &context.http,
        &context.resolver,
        &context.work,
    );
    let admitted = match unless_aborted(signal, admission).await {
        None => return Attempt::Cancelled,
        Some(Err(AdmissionError::Refused(reason))) => return Attempt::Refused(reason),
        Some(Err(AdmissionError::Unresolved(error))) => return Attempt::Failed(error),
        Some(Ok(admitted)) => admitted,
    };
    let (transport, receiver, sender) =
        match HttpTransport::start_with_client(admitted.options, admitted.client) {
            Ok(started) => started,
            Err(error) => {
                return Attempt::Refused(format!(
                    "MCP server \"{name}\" could not start its HTTP transport: {error}"
                ));
            }
        };
    // Owned from here: every path below shuts the transport down, so no
    // exchange outlives this attempt.
    let connecting = match McpClient::start(receiver, sender, client_options(entry)) {
        Ok(connecting) => connecting,
        Err(error) => {
            transport.shutdown().await;
            return Attempt::Failed(format!(
                "MCP server \"{name}\" started, but its client did not: {error}"
            ));
        }
    };
    let mut connection = Connection::Connecting(Box::new(connecting));
    let end = serve(context, entry, signal, &mut connection, generation).await;
    // No later prompt declares the tools of a client being retired.
    context
        .servers
        .withdraw(index, McpServerState::Stopping { retrying: false });
    stop_client(&connection).await;
    transport.shutdown().await;
    classify(name, end, transport.failure())
}

/// Why the attempt ended: a fatal HTTP failure the transport recorded names
/// it; otherwise the connection's own end does.
fn classify(name: &str, end: End, failure: Option<HttpError>) -> Attempt {
    if matches!(end, End::Cancelled) {
        return Attempt::Cancelled;
    }
    match failure {
        Some(HttpError::AuthorizationRequired { status, .. }) => Attempt::Unauthorized(format!(
            "MCP server \"{name}\" requires authorization (HTTP {status}); {OAUTH_DEFERRED}"
        )),
        Some(HttpError::SessionExpired { .. }) => Attempt::Expired(format!(
            "MCP server \"{name}\" ended: the server expired its HTTP session"
        )),
        _ => match end {
            // Reported above; kept exhaustive.
            End::Cancelled => Attempt::Cancelled,
            End::Failed(error) | End::InitializeRejected(error) => Attempt::Failed(error),
            End::Disconnected(error) => Attempt::Disconnected(error),
        },
    }
}

/// The resolver a session's servers use: its own, else the system's.
pub(super) fn resolver(options: &super::McpOptions) -> egress::HostResolver {
    options
        .resolver
        .clone()
        .unwrap_or_else(egress::system_resolver)
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;

#[cfg(test)]
mod stateless_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use bake_agent::{AgentToolUpdateCallback, ToolContext};
    use bake_ai::UserContentBlock;
    use serde_json::{Value, json};

    use super::super::http_test_server::{
        Request, Server, Step, event, event_stream_head, json_reply, reply, status, tool_result,
    };
    use super::super::{
        McpHttpOptions, McpOptions, McpProtocolMode, McpServerState, McpServers, McpTimings,
        McpToolFilter, parse_mcp_config,
    };
    use crate::owned_work::WorkGate;
    use crate::permissions::{ApprovalPolicy, StandingPermissions};

    const BOUND: Duration = Duration::from_secs(10);

    struct Started {
        servers: McpServers,
        work: WorkGate,
    }

    impl Started {
        async fn shutdown(&self) {
            self.work.close().await;
        }

        fn state(&self) -> McpServerState {
            self.servers.statuses().swap_remove(0).state
        }

        async fn call(&self, name: &str) -> Result<String, String> {
            let tool = self
                .servers
                .tools()
                .into_iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| {
                    panic!("{name} is not published: {:?}", self.servers.tool_names())
                });
            let result = (tool.execute)(
                "call".into(),
                json!({}),
                None,
                AgentToolUpdateCallback::ignore(),
                ToolContext::detached(),
            )
            .await?;
            let text: String = result
                .content
                .iter()
                .filter_map(|block| match block {
                    UserContentBlock::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect();
            if result.is_error { Err(text) } else { Ok(text) }
        }

        async fn wait_for(&self, what: &str, check: impl Fn(&McpServerState) -> bool) {
            let mut changes = self.servers.subscribe();
            let deadline = tokio::time::Instant::now() + BOUND;
            loop {
                changes.borrow_and_update();
                let state = self.state();
                if check(&state) {
                    return;
                }
                if tokio::time::timeout_at(deadline, changes.changed())
                    .await
                    .is_err()
                {
                    panic!("waiting for {what}: the server stayed {state:?}");
                }
            }
        }
    }

    fn start_remote(entry: Value) -> Started {
        let config = parse_mcp_config(
            &json!({ "mcpServers": { "remote": entry } }).to_string(),
            std::path::Path::new("mcp.json"),
        );
        assert!(config.errors.is_empty(), "{:?}", config.errors);
        let options = McpOptions {
            servers: config.servers,
            standing: Arc::new(StandingPermissions::new(
                bake_sandbox::SandboxMode::ReadOnly,
                ApprovalPolicy::Never,
                "custom",
                std::env::temp_dir(),
                None,
            )),
            sandbox: Arc::new(bake_sandbox::provider::UnavailableProvider::new(Some(
                "no backend in this test".into(),
            ))),
            timings: McpTimings {
                startup_wait: BOUND,
                ..McpTimings::default()
            },
            tool_filter: McpToolFilter::default(),
            http: McpHttpOptions {
                reconnect_initial_delay: Duration::from_millis(1),
                reconnect_max_delay: Duration::from_millis(20),
                ..McpHttpOptions::default()
            },
            resolver: None,
        };
        super::super::validate(&options).expect("valid options");
        let work = WorkGate::default();
        let (servers, refused) = super::super::start(
            options,
            std::env::temp_dir(),
            vec!["read".to_owned()],
            &work,
        );
        assert_eq!(refused, None);
        Started { servers, work }
    }

    fn stateless_handler(
        tools: Arc<Mutex<Vec<String>>>,
        list_changed: bool,
        push_change_on_listen: Arc<AtomicBool>,
    ) -> super::super::http_test_server::Handler {
        Arc::new(move |request: &Request| {
            match request.method.as_str() {
                "GET" => return status(405),
                "DELETE" => return status(200),
                _ => {}
            }
            let message = request.json();
            let Some(id) = message.get("id").cloned() else {
                return status(202);
            };
            match message.get("method").and_then(Value::as_str) {
                Some("initialize") => {
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32022,
                            "message": "Unsupported protocol version",
                            "data": {"supported": ["2026-07-28"]},
                        }
                    });
                    reply(
                        400,
                        &[("content-type", "application/json")],
                        body.to_string().as_bytes(),
                    )
                }
                Some("server/discover") => json_reply(
                    &[],
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {
                                "tools": {"listChanged": list_changed},
                            },
                            "_meta": {
                                "io.modelcontextprotocol/serverInfo": {
                                    "name": "stateless-http",
                                    "version": "1.0.0",
                                }
                            }
                        }
                    }),
                ),
                Some("tools/list") => {
                    let names = tools.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let list: Vec<Value> = names
                        .into_iter()
                        .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
                        .collect();
                    json_reply(
                        &[],
                        &json!({"jsonrpc": "2.0", "id": id, "result": {"tools": list}}),
                    )
                }
                Some("tools/call") => json_reply(&[], &tool_result(&id, "pong")),
                Some("subscriptions/listen") => {
                    let meta = json!({"io.modelcontextprotocol/subscriptionId": id});
                    let ack = json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/subscriptions/acknowledged",
                        "params": {
                            "_meta": meta,
                            "notifications": {"toolsListChanged": true},
                        }
                    });
                    let mut steps = vec![event_stream_head(), event(&ack)];
                    if push_change_on_listen.swap(false, Ordering::SeqCst) {
                        tools
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push("beta".to_owned());
                        let changed = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed",
                            "params": {"_meta": meta},
                        });
                        steps.push(Step::Sleep(Duration::from_millis(20)));
                        steps.push(event(&changed));
                    }
                    // Keep the SSE stream open until shutdown aborts it.
                    steps.push(Step::Sleep(Duration::from_secs(30)));
                    steps
                }
                _ => json_reply(
                    &[],
                    &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "no such method"}}),
                ),
            }
        })
    }

    #[tokio::test]
    async fn stateless_http_server_auto_fallback_reports_version_and_calls_tools() {
        let tools = Arc::new(Mutex::new(vec!["ping".to_owned()]));
        let server = Server::start(stateless_handler(
            tools,
            false,
            Arc::new(AtomicBool::new(false)),
        ))
        .await;
        let started = start_remote(json!({ "url": server.url, "timeout": 2.0 }));
        started
            .wait_for("stateless connection", |state| {
                matches!(state, McpServerState::Connected { .. })
            })
            .await;

        let report = started.servers.reports().swap_remove(0);
        assert_eq!(report.configured_protocol, McpProtocolMode::Auto);
        assert_eq!(report.protocol_version.as_deref(), Some("2026-07-28"));
        assert_eq!(started.servers.tool_names(), ["mcp__remote__ping"]);
        assert_eq!(started.call("mcp__remote__ping").await, Ok("pong".into()));
        assert_eq!(server.rpc("initialize").len(), 1);
        assert_eq!(server.rpc("server/discover").len(), 1);

        started.shutdown().await;
        assert_eq!(started.state(), McpServerState::Closed);
        assert_eq!(started.servers.reports()[0].protocol_version, None);
        server.stop().await;
    }

    #[tokio::test]
    async fn stateless_http_server_explicit_protocol_skips_initialize() {
        let tools = Arc::new(Mutex::new(vec!["ping".to_owned()]));
        let server = Server::start(stateless_handler(
            tools,
            false,
            Arc::new(AtomicBool::new(false)),
        ))
        .await;
        let started = start_remote(json!({
            "url": server.url,
            "timeout": 2.0,
            "protocol": "2026-07-28",
        }));
        started
            .wait_for("explicit stateless connection", |state| {
                matches!(state, McpServerState::Connected { .. })
            })
            .await;

        let report = started.servers.reports().swap_remove(0);
        assert_eq!(
            report.configured_protocol,
            McpProtocolMode::Stateless2026_07_28
        );
        assert_eq!(report.protocol_version.as_deref(), Some("2026-07-28"));
        assert_eq!(started.call("mcp__remote__ping").await, Ok("pong".into()));
        assert!(server.rpc("initialize").is_empty());
        assert_eq!(server.rpc("server/discover").len(), 1);

        started.shutdown().await;
        assert_eq!(started.state(), McpServerState::Closed);
        server.stop().await;
    }

    #[tokio::test]
    async fn stateless_http_subscription_refreshes_tools_on_list_changed() {
        let tools = Arc::new(Mutex::new(vec!["alpha".to_owned()]));
        let server = Server::start(stateless_handler(
            tools,
            true,
            Arc::new(AtomicBool::new(true)),
        ))
        .await;
        let started = start_remote(json!({
            "url": server.url,
            "timeout": 2.0,
            "protocol": "2026-07-28",
        }));
        started
            .wait_for("generation 2 after tools/list_changed", |state| {
                matches!(state, McpServerState::Connected { generation: 2, .. })
            })
            .await;

        assert_eq!(
            started.servers.tool_names(),
            ["mcp__remote__alpha", "mcp__remote__beta"]
        );
        assert_eq!(
            started.servers.reports()[0].protocol_version.as_deref(),
            Some("2026-07-28")
        );
        let listens = server.rpc("subscriptions/listen");
        assert_eq!(listens.len(), 1);
        assert_eq!(
            listens[0].json()["params"]["notifications"]["toolsListChanged"],
            json!(true)
        );

        started.shutdown().await;
        assert_eq!(started.state(), McpServerState::Closed);
        server.stop().await;
    }
}
