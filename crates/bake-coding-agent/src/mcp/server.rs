//! One server's lifetime, from admission to an awaited stop, as one task
//! the session's gate owns (see the [module documentation](super)).
//!
//! Adapted from Pi v1.3.0 `src/extensions/mcp/runtime.ts`
//! (`McpServerConnection`: `connectOnce`, including its `hasResources` and
//! `instructions`, `refreshTools`,
//! `handleClientClose`, `close`) and `createDefaultTransport`, with Pi v1.12.0
//! (`145f6b3a1f9239e82e587ad60a17290227ae1b55`) `codemode`-only and
//! non-declarable tool routing recorded alongside each published generation,
//! stateless `2026-07-28` protocol mode, stdio restart-once on
//! `InitializeRejected`, and `watchToolChanges` (`subscriptions/listen`). Pi closes a
//! connection when its session's abort signal fires and lets the transport
//! end the process; here the same task that started the server stops it,
//! and its permit holds the session's shutdown until the server's process
//! and tree are gone.
//!
//! This module owns a stdio server and the part both transports share:
//! [`serve`], which initializes, lists, publishes, and watches one
//! connection. [`super::http`] owns a Streamable HTTP server's admitted
//! egress, connections, and reconnection over the same [`serve`].

use std::collections::HashSet;
use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bake_ai::AbortSignal;
use bake_mcp::{
    ClientOptions, ConnectError, Connecting, Implementation, McpClient, ProtocolMode, SpawnError,
    StartError, StdioCommand, StdioOptions, StdioProcess, SubscriptionFilter,
    scrubbed_parent_environment, spawn_stdio,
};
use bake_sandbox::SandboxProvider;
use bake_sandbox::provider::confine;

use super::config::{
    McpExposure, McpProtocolMode, McpServerEntry, McpStdioConfig, McpTransportConfig,
};
use super::tools::{Caller, ListedTool, bind_tools, plan_tools};
use super::{McpServerState, McpServers};
use crate::config_value::{
    is_command_config_value, missing_config_value_env_var_names, resolve_config_value_uncached,
};
use crate::owned_work::{TaskScope, WorkGate};
use crate::permissions::StandingPermissions;

/// The end of the server's standard error a failure quotes, Pi's
/// `STDERR_TAIL_CHARS`.
const STDERR_TAIL_CHARS: usize = 2_000;

/// The pause between incomplete shutdown attempts.
const RETRY_PAUSE: Duration = Duration::from_millis(50);

/// Bounds the stateless stdio retry's `server/discover` connect timeout,
/// matching Pi v1.12.0 `runtime.ts::open()`.
const STATELESS_RETRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Retry backoff delays for stateless `subscriptions/listen` tool-change
/// streams, matching Pi v1.12.0 `runtime.ts::watchToolChanges`.
const TOOL_SUBSCRIPTION_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

/// Retry policy for stateless `subscriptions/listen` tool-change streams.
#[derive(Clone, Copy, Debug)]
struct SubscriptionRetryPolicy {
    delays: &'static [Duration],
    reset_after: Duration,
}

const TOOL_SUBSCRIPTION_POLICY: SubscriptionRetryPolicy = SubscriptionRetryPolicy {
    delays: &TOOL_SUBSCRIPTION_RETRY_DELAYS,
    reset_after: Duration::from_secs(30),
};

/// What one server's task needs.
pub(crate) struct ServerContext {
    pub(crate) index: usize,
    pub(crate) servers: McpServers,
    pub(crate) standing: Arc<StandingPermissions>,
    pub(crate) sandbox: Arc<dyn SandboxProvider>,
    pub(crate) cwd: PathBuf,
    pub(crate) work: WorkGate,
    /// What a Streamable HTTP server connects with ([`super::http`]).
    pub(crate) http: super::McpHttpOptions,
    /// The resolver its egress admission pins addresses from.
    pub(crate) resolver: super::egress::HostResolver,
}

/// How serving ended.
pub(super) enum End {
    /// The session is shutting down.
    Cancelled,
    /// Setup failed; nothing was published.
    Failed(String),
    /// `initialize` was rejected and fallback `server/discover` failed on the
    /// same connection without timing out; a stdio server in `Auto` mode may
    /// restart once in `ProtocolMode::Stateless`.
    InitializeRejected(String),
    /// The connection closed after it was connected.
    Disconnected(String),
}

/// The connection's owner at each stage, so whichever stage is interrupted
/// is the one shut down.
pub(super) enum Connection {
    Connecting(Box<Connecting>),
    Client(Arc<McpClient>),
}

/// `future`, unless `signal` aborts first; `None` drops the future.
pub(super) async fn unless_aborted<T>(
    signal: &AbortSignal,
    future: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = signal.cancelled() => None,
        value = future => Some(value),
    }
}

/// Runs one server until the session's shutdown or its own end, then stops
/// it and waits until its process and tree are gone.
pub(crate) async fn run(context: ServerContext, scope: TaskScope) {
    let signal = scope.signal().clone();
    let Some(entry) = context.servers.entry(context.index) else {
        return;
    };
    match &entry.transport {
        McpTransportConfig::Http(config) => {
            super::http::run(&context, &entry, config, &signal).await;
        }
        McpTransportConfig::Stdio(_) => run_stdio(context, &entry, &signal).await,
    }
}

/// Spawns a stdio server or returns its terminal state on abort/failure.
async fn spawn_stdio_or_fail(
    context: &ServerContext,
    entry: &McpServerEntry,
    signal: &AbortSignal,
    command: StdioCommand,
    options: StdioOptions,
) -> Result<(StdioProcess, Connecting), McpServerState> {
    // The spawn may suspend only before the process exists, so dropping it
    // leaves nothing running.
    match unless_aborted(signal, spawn_stdio(command, options)).await {
        None => Err(McpServerState::Closed),
        Some(Ok(started)) => Ok(started),
        Some(Err(SpawnError::Started { process, error })) => {
            let error = match *error {
                StartError::Client(error) => {
                    format!(
                        "MCP server \"{}\" started, but its client did not: {error}",
                        entry.name
                    )
                }
                StartError::MissingPipe(stream) => format!(
                    "MCP server \"{}\" started without a piped {stream}",
                    entry.name
                ),
                _ => format!(
                    "MCP server \"{}\" started, but its client did not",
                    entry.name
                ),
            };
            stop_process(context, &process).await;
            Err(McpServerState::Failed {
                error: with_stderr(error, &process),
            })
        }
        Some(Err(error)) => Err(McpServerState::Failed {
            error: format!("MCP server \"{}\" failed to start: {error}", entry.name),
        }),
    }
}

/// Runs one stdio server: admission, spawn, serving, and an awaited stop.
async fn run_stdio(context: ServerContext, entry: &McpServerEntry, signal: &AbortSignal) {
    let servers = &context.servers;
    let index = context.index;
    let command = match unless_aborted(signal, admit(&context, entry)).await {
        None => return servers.set_state(index, McpServerState::Closed),
        Some(Err(refusal)) => return servers.set_state(index, refusal),
        Some(Ok(command)) => command,
    };
    let can_retry_stateless = entry.settings.protocol == McpProtocolMode::Auto;
    let options = stdio_options(entry, servers.timings());
    let (mut process, connecting) =
        match spawn_stdio_or_fail(&context, entry, signal, command.clone(), options).await {
            Ok(started) => started,
            Err(state) => return servers.set_state(index, state),
        };
    // Owned together from here, before the first suspending `initialize`.
    let mut connection = Connection::Connecting(Box::new(connecting));
    let mut generation = 0_u64;
    let mut end = serve(&context, entry, signal, &mut connection, &mut generation).await;
    let mut first_rejection: Option<String> = None;

    // Pi v1.12.0 `runtime.ts::open()`: a stateless-only stdio server may exit
    // or refuse `server/discover` after rejecting `initialize`. Restart it once
    // with `ProtocolMode::Stateless` and a bounded connect timeout.
    if can_retry_stateless
        && matches!(connection, Connection::Connecting(_))
        && let End::InitializeRejected(rejected_error) = end
    {
        stop_client(&connection).await;
        stop_process(&context, &process).await;
        let reported = with_stderr(rejected_error, &process);
        if signal.aborted() {
            return servers.set_state(index, McpServerState::Closed);
        }
        servers.set_state(index, McpServerState::Connecting);
        let mut retry_options = stdio_options(entry, servers.timings());
        retry_options.client.protocol = ProtocolMode::Stateless;
        retry_options.client.connect_timeout =
            Some(entry.settings.timeout.min(STATELESS_RETRY_CONNECT_TIMEOUT));
        match spawn_stdio_or_fail(&context, entry, signal, command, retry_options).await {
            Ok((retry_process, retry_connecting)) => {
                process = retry_process;
                connection = Connection::Connecting(Box::new(retry_connecting));
                first_rejection = Some(reported);
                end = serve(&context, entry, signal, &mut connection, &mut generation).await;
            }
            Err(McpServerState::Closed) => {
                return servers.set_state(index, McpServerState::Closed);
            }
            Err(_) => {
                return servers.set_state(index, McpServerState::Failed { error: reported });
            }
        }
    }

    // No later prompt declares the tools of a server being stopped.
    servers.withdraw(index, McpServerState::Stopping { retrying: false });
    stop_client(&connection).await;
    stop_process(&context, &process).await;
    let state = match end {
        End::Cancelled => McpServerState::Closed,
        End::Failed(error) | End::InitializeRejected(error) => {
            let error = if matches!(connection, Connection::Connecting(_)) {
                first_rejection.unwrap_or_else(|| with_stderr(error, &process))
            } else {
                with_stderr(error, &process)
            };
            McpServerState::Failed { error }
        }
        End::Disconnected(error) => McpServerState::Disconnected {
            error: with_stderr(error, &process),
        },
    };
    servers.set_state(index, state);
}

/// The client options every transport's server runs with: Bake as the
/// client, the entry's protocol mode, and the entry's `timeout` as each
/// request's deadline, which is also what bounds a stalled `initialize`.
pub(super) fn client_options(entry: &McpServerEntry) -> ClientOptions {
    let mut client = ClientOptions::new(Implementation::new("bake", env!("CARGO_PKG_VERSION")));
    client.protocol = match entry.settings.protocol {
        McpProtocolMode::Auto => ProtocolMode::Auto,
        McpProtocolMode::Stateless2026_07_28 => ProtocolMode::Stateless,
    };
    client.request_timeout = Some(entry.settings.timeout);
    client
}

/// The client and process options a stdio server runs with; checked by
/// [`super::validate`] before any server starts, and again by
/// `spawn_stdio`.
pub(crate) fn stdio_options(entry: &McpServerEntry, timings: super::McpTimings) -> StdioOptions {
    let mut options = StdioOptions::new(client_options(entry));
    options.stdin_close_grace = timings.stdin_close_grace;
    options.terminate_grace = timings.terminate_grace;
    options.kill_wait = timings.kill_wait;
    options
}

/// `error` with the end of the server's standard error, as Pi reports a
/// failed connection.
fn with_stderr(error: String, process: &StdioProcess) -> String {
    let tail = process.stderr().tail_text();
    let tail = tail.trim();
    if tail.is_empty() {
        return error;
    }
    let start = tail
        .char_indices()
        .rev()
        .nth(STDERR_TAIL_CHARS.saturating_sub(1))
        .map_or(0, |(index, _)| index);
    format!("{error}\n{}", &tail[start..])
}

/// Initializes, lists, publishes, and serves until the session's shutdown,
/// a failure, or the connection's end. `generation` counts the listings
/// this server has published, so a reconnected HTTP server's generations go
/// on from where the last connection left them.
pub(super) async fn serve(
    context: &ServerContext,
    entry: &McpServerEntry,
    signal: &AbortSignal,
    connection: &mut Connection,
    generation: &mut u64,
) -> End {
    let servers = &context.servers;
    let index = context.index;
    let name = &entry.name;
    let Connection::Connecting(connecting) = connection else {
        return End::Failed("the connection was already initialized".into());
    };
    let (client, mut events) = match unless_aborted(signal, connecting.initialize()).await {
        None => return End::Cancelled,
        Some(Err(
            error @ ConnectError::InitializeRejected {
                discover_timed_out: false,
                ..
            },
        )) => {
            return End::InitializeRejected(format!(
                "MCP server \"{name}\" failed to connect: {error}"
            ));
        }
        Some(Err(error)) => {
            return End::Failed(format!("MCP server \"{name}\" failed to connect: {error}"));
        }
        Some(Ok(connected)) => connected,
    };
    let client = Arc::new(client);
    *connection = Connection::Client(Arc::clone(&client));
    // Taken before the first listing, so a change during it is not lost.
    let mut changes = client.tool_list_changes();
    // The resource tools reach a server that declared the `resources`
    // capability, unless its exposure hides it (Pi's
    // `serversWithResources`). Fixed for the connection's life: both inputs
    // are.
    let readable_resources = client.server().capabilities.resources().is_some()
        && entry.settings.exposure != McpExposure::Hidden;
    let caller = Arc::new(Caller {
        server: name.clone(),
        client: Arc::clone(&client),
        work: context.work.clone(),
        readable_resources,
    });
    // Servers without the tools capability need not answer `tools/list`.
    let lists = client.server().capabilities.tools().is_some();
    match list(&caller, entry, signal, lists).await {
        None => return End::Cancelled,
        Some(Err(error)) => {
            return End::Failed(format!(
                "MCP server \"{name}\" failed to list its tools: {error}"
            ));
        }
        Some(Ok(listed)) => {
            let first = *generation + 1;
            servers.set_protocol_version(
                index,
                Some(client.server().protocol_version.as_str().to_owned()),
            );
            if let Err(error) = servers.publish_connection_listed(
                index,
                listed.tools,
                listed.codemode_only,
                listed.non_declarable,
                |count| McpServerState::Connected {
                    tools: count,
                    generation: first,
                    refresh_error: None,
                },
                client.server().instructions.as_deref(),
                readable_resources.then(|| Arc::clone(&caller)),
            ) {
                return End::Failed(format!(
                    "MCP server \"{name}\" offered tools that were refused: {error}"
                ));
            }
            *generation = first;
        }
    }
    // On the stateless `2026-07-28` revision, subscribe to tool-list changes
    // via `subscriptions/listen` when the server advertises `tools.listChanged`.
    // The watcher future is pinned inside `serve` so dropping it on any exit
    // closes any active subscription without leaving an unowned task behind.
    let watch_stateless_tools = client.is_stateless()
        && client
            .server()
            .capabilities
            .tools()
            .is_some_and(|tools| tools.list_changed);
    let (reopen_tx, mut reopen_rx) = tokio::sync::mpsc::channel::<()>(1);
    let mut watcher = watch_stateless_tools.then(|| {
        Box::pin(watch_tool_changes(
            Arc::clone(&client),
            reopen_tx,
            TOOL_SUBSCRIPTION_POLICY,
        ))
    });
    let mut reopen_open = watcher.is_some();
    let mut events_open = true;
    loop {
        tokio::select! {
            biased;
            () = signal.cancelled() => return End::Cancelled,
            reason = client.closed() => return End::Disconnected(
                format!("MCP server \"{name}\" disconnected: {reason}"),
            ),
            () = async {
                if let Some(watcher) = watcher.as_mut() {
                    watcher.await;
                }
            }, if watcher.is_some() => {
                watcher = None;
            }
            reopen = reopen_rx.recv(), if reopen_open => {
                match reopen {
                    Some(()) => {
                        if refresh_tools(servers, index, &caller, entry, signal, generation)
                            .await
                            .is_none()
                        {
                            return End::Cancelled;
                        }
                    }
                    None => reopen_open = false,
                }
            }
            change = changes.changed() => {
                if change.is_none() {
                    // Closed: the next pass reports it.
                    continue;
                }
                if refresh_tools(servers, index, &caller, entry, signal, generation)
                    .await
                    .is_none()
                {
                    return End::Cancelled;
                }
            }
            event = events.recv(), if events_open => {
                // Log notifications and diagnostics are not recorded yet;
                // reading them keeps the client's queue moving.
                events_open = event.is_some();
            }
        }
    }
}

/// Re-lists and publishes a new tool generation; returns `None` if `signal`
/// aborted the refresh.
async fn refresh_tools(
    servers: &McpServers,
    index: usize,
    caller: &Arc<Caller>,
    entry: &McpServerEntry,
    signal: &AbortSignal,
    generation: &mut u64,
) -> Option<()> {
    let listed = list(caller, entry, signal, true).await?;
    let published = listed.and_then(|listed| {
        let next = *generation + 1;
        servers
            .publish_listed(
                index,
                listed.tools,
                listed.codemode_only,
                listed.non_declarable,
                |count| McpServerState::Connected {
                    tools: count,
                    generation: next,
                    refresh_error: None,
                },
            )
            .map(|()| *generation = next)
    });
    if let Err(error) = published {
        keep_generation(servers, index, format!("failed to refresh tools: {error}"));
    }
    Some(())
}

/// Keeps a `subscriptions/listen` stream open on a stateless `2026-07-28`
/// server so `notifications/tools/list_changed` notifications arrive,
/// following Pi v1.12.0 `runtime.ts::watchToolChanges`.
async fn watch_tool_changes(
    client: Arc<McpClient>,
    reopen: tokio::sync::mpsc::Sender<()>,
    policy: SubscriptionRetryPolicy,
) {
    let filter = SubscriptionFilter {
        tools_list_changed: Some(true),
        ..Default::default()
    };
    let mut attempt = 0_usize;
    let mut reopened = false;
    loop {
        let subscription = match client.listen(filter.clone()).await {
            Ok(subscription) => subscription,
            Err(_) => {
                let Some(&delay) = policy.delays.get(attempt) else {
                    return;
                };
                attempt += 1;
                reopened = true;
                tokio::time::sleep(delay).await;
                continue;
            }
        };
        if subscription.notifications().tools_list_changed != Some(true) {
            subscription.close();
            return;
        }
        if reopened {
            let _ = reopen.try_send(());
        }
        let opened_at = tokio::time::Instant::now();
        let _ = subscription.closed().await;
        if opened_at.elapsed() > policy.reset_after {
            attempt = 0;
        }
        let Some(&delay) = policy.delays.get(attempt) else {
            return;
        };
        attempt += 1;
        reopened = true;
        tokio::time::sleep(delay).await;
    }
}

/// Records why a re-listing was not published; the earlier generation
/// stays.
fn keep_generation(servers: &McpServers, index: usize, error: String) {
    let state = servers
        .statuses()
        .get(index)
        .map(|status| status.state.clone());
    if let Some(McpServerState::Connected {
        tools, generation, ..
    }) = state
    {
        servers.set_state(
            index,
            McpServerState::Connected {
                tools,
                generation,
                refresh_error: Some(error),
            },
        );
    }
}

/// Bound tools of one listing, the subset reachable only from `codemode`, and
/// any `direct` tools demoted because their input schema is not declarable.
struct BoundToolList {
    tools: Vec<Arc<bake_agent::AgentTool>>,
    codemode_only: HashSet<String>,
    non_declarable: Vec<String>,
}

/// Lists and plans the server's tools; `None` when the session's shutdown
/// interrupted it.
async fn list(
    caller: &Arc<Caller>,
    entry: &McpServerEntry,
    signal: &AbortSignal,
    lists: bool,
) -> Option<Result<BoundToolList, String>> {
    let tools = if lists {
        match unless_aborted(signal, caller.client.list_tools()).await? {
            Ok(tools) => tools,
            Err(error) => return Some(Err(error.to_string())),
        }
    } else {
        Vec::new()
    };
    let listed: Vec<ListedTool<'_>> = tools.iter().map(ListedTool::from).collect();
    Some(
        plan_tools(&entry.name, &entry.settings, &listed).map(|planned| {
            let codemode_only = planned
                .tools
                .iter()
                .filter(|tool| tool.codemode_only)
                .map(|tool| tool.name.clone())
                .collect();
            BoundToolList {
                tools: bind_tools(caller, planned.tools),
                codemode_only,
                non_declarable: planned.non_declarable,
            }
        }),
    )
}

/// Shuts the connection down at whichever stage it reached, and returns
/// once its driver task has ended and dropped both transport halves.
pub(super) async fn stop_client(connection: &Connection) {
    match connection {
        Connection::Connecting(connecting) => {
            connecting.shutdown().await;
        }
        Connection::Client(client) => {
            client.shutdown().await;
        }
    }
}

/// Shuts the process down, until the server and its tree are gone. An
/// incomplete shutdown keeps everything owned and is retried: each attempt
/// waits within [`McpTimings::kill_wait`](super::McpTimings).
async fn stop_process(context: &ServerContext, process: &StdioProcess) {
    let mut retrying = false;
    while process.shutdown().await.is_err() {
        if !retrying {
            retrying = true;
            context
                .servers
                .set_state(context.index, McpServerState::Stopping { retrying });
        }
        // Each attempt already waited `kill_wait`; this only keeps a zero
        // bound from spinning.
        tokio::time::sleep(RETRY_PAUSE).await;
    }
}

/// permission admission: the command the server runs, or why it may not run. A
/// stdio server runs under the session's standing sandbox mode, wrapped by
/// the provider, and is refused when the mode confines and no backend can
/// enforce it.
async fn admit(
    context: &ServerContext,
    entry: &McpServerEntry,
) -> Result<StdioCommand, McpServerState> {
    let name = &entry.name;
    let config = match &entry.transport {
        McpTransportConfig::Stdio(config) => config,
        // `run` sends an HTTP server to `super::http` instead.
        McpTransportConfig::Http(_) => {
            return Err(McpServerState::Refused {
                reason: format!("MCP server \"{name}\" is not a stdio server"),
            });
        }
    };
    let environment =
        environment(name, config).map_err(|reason| McpServerState::Refused { reason })?;
    let program = expand_home(&config.command);
    let args: Vec<OsString> = config.args.iter().map(|arg| expand_home(arg)).collect();
    let cwd = context
        .cwd
        .join(expand_home(config.cwd.as_deref().unwrap_or(".")));
    // Read once: the server keeps this confinement for its whole life (see
    // the module documentation's lifetime boundaries).
    let policy = context.standing.policy();
    let argv: Vec<OsString> = std::iter::once(program.clone())
        .chain(args.iter().cloned())
        .collect();
    let confined = confine(
        context.sandbox.as_ref(),
        &argv,
        &policy,
        Some(&context.work),
    )
    .await
    .map_err(|unavailable| {
        // A closing owner refuses the probe: the session is shutting down,
        // so the server ends closed, as an interrupted admission does.
        if context.work.is_closing() {
            McpServerState::Closed
        } else {
            McpServerState::Refused {
                reason: format!("MCP server \"{name}\" was not started: {unavailable}"),
            }
        }
    })?;
    let command = match confined {
        // `danger-full-access`: the server's own argv.
        None => StdioCommand::new(program).args(args).envs(environment),
        // The runner's variables go on top of the server's.
        Some(confined) => StdioCommand::new(confined.program)
            .args(confined.args)
            .envs(environment)
            .envs(confined.env),
    };
    Ok(command.current_dir(cwd))
}

/// Bake's scrubbed environment with the entry's values over it; a value
/// whose variables are unset is refused, as Pi's
/// `resolveConfigValueOrThrow` throws.
fn environment(name: &str, config: &McpStdioConfig) -> Result<Vec<(OsString, OsString)>, String> {
    let mut environment = scrubbed_parent_environment();
    for (key, value) in &config.env {
        if is_command_config_value(value) {
            return Err(format!(
                "MCP server \"{name}\" env \"{key}\" runs a command, which Bake does not run"
            ));
        }
        let missing = missing_config_value_env_var_names(value, None);
        if !missing.is_empty() {
            return Err(format!(
                "MCP server \"{name}\" env \"{key}\" references unset variables: {}",
                missing.join(", ")
            ));
        }
        let resolved = resolve_config_value_uncached(value, None).unwrap_or_default();
        environment.push((key.into(), resolved.into()));
    }
    Ok(environment)
}

/// Pi's `expandHome`: `~` and `~/…` (also `~\…` on Windows) name the home
/// directory.
fn expand_home(value: &str) -> OsString {
    let home = std::env::home_dir();
    let rest = value
        .strip_prefix("~/")
        .or_else(|| cfg!(windows).then(|| value.strip_prefix("~\\")).flatten());
    match (home, value, rest) {
        (Some(home), "~", _) => home.into_os_string(),
        (Some(home), _, Some(rest)) => home.join(rest).into_os_string(),
        _ => value.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;
    use std::time::Duration;

    use bake_mcp::{
        ClientOptions, Implementation, McpClient, MessageReceiver, MessageSender, ProtocolMode,
        ReceiveError,
    };
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use super::super::{
        McpHttpOptions, McpOptions, McpProtocolMode, McpServerState, McpTimings, McpToolFilter,
        parse_mcp_config,
    };
    use super::{SubscriptionRetryPolicy, client_options, watch_tool_changes};
    use crate::owned_work::WorkGate;
    use crate::permissions::{ApprovalPolicy, StandingPermissions};

    struct ChannelReceiver(mpsc::UnboundedReceiver<Vec<u8>>);

    impl MessageReceiver for ChannelReceiver {
        async fn receive(&mut self) -> Result<Option<Vec<u8>>, ReceiveError> {
            Ok(self.0.recv().await)
        }
    }

    struct ChannelSender(Option<mpsc::UnboundedSender<Vec<u8>>>);

    impl MessageSender for ChannelSender {
        async fn send(&mut self, message: &[u8]) -> io::Result<()> {
            let Some(tx) = &self.0 else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            };
            tx.send(message.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        async fn close(&mut self) -> io::Result<()> {
            self.0 = None;
            Ok(())
        }
    }

    fn channel_pair() -> (
        ChannelReceiver,
        ChannelSender,
        mpsc::UnboundedSender<Vec<u8>>,
        mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let (to_client_tx, to_client_rx) = mpsc::unbounded_channel();
        let (to_server_tx, to_server_rx) = mpsc::unbounded_channel();
        (
            ChannelReceiver(to_client_rx),
            ChannelSender(Some(to_server_tx)),
            to_client_tx,
            to_server_rx,
        )
    }

    fn send_json(tx: &mpsc::UnboundedSender<Vec<u8>>, value: &Value) {
        tx.send(value.to_string().into_bytes())
            .expect("send json to client");
    }

    async fn next_request(rx: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> (Value, String, Value) {
        loop {
            let raw = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timed out waiting for client message")
                .expect("client closed channel");
            let msg: Value = serde_json::from_slice(&raw).expect("valid json");
            if let Some(id) = msg.get("id").cloned() {
                let method = msg["method"].as_str().unwrap_or_default().to_owned();
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                return (id, method, params);
            }
        }
    }

    async fn connect_stateless_channel() -> (
        Arc<McpClient>,
        mpsc::UnboundedSender<Vec<u8>>,
        mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let (rx, tx, to_client, mut from_client) = channel_pair();
        let mut options = ClientOptions::new(Implementation::new("bake", "0.0.0"));
        options.protocol = ProtocolMode::Stateless;
        options.request_timeout = Some(Duration::from_secs(5));
        let connect = McpClient::connect(rx, tx, options);
        let server = async {
            let (id, method, _) = next_request(&mut from_client).await;
            assert_eq!(method, "server/discover");
            send_json(
                &to_client,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {"listChanged": true}},
                    }
                }),
            );
        };
        let (connected, ()) = tokio::join!(connect, server);
        let (client, _events) = connected.expect("stateless connect");
        (Arc::new(client), to_client, from_client)
    }

    #[test]
    fn client_options_maps_protocol_mode() {
        let config = parse_mcp_config(
            &json!({
                "mcpServers": {
                    "auto_srv": { "command": "x" },
                    "stateless_srv": { "command": "x", "protocol": "2026-07-28" },
                }
            })
            .to_string(),
            std::path::Path::new("mcp.json"),
        );
        assert!(config.errors.is_empty(), "{:?}", config.errors);
        assert_eq!(config.servers[0].settings.protocol, McpProtocolMode::Auto);
        assert_eq!(
            client_options(&config.servers[0]).protocol,
            ProtocolMode::Auto
        );
        assert_eq!(
            config.servers[1].settings.protocol,
            McpProtocolMode::Stateless2026_07_28
        );
        assert_eq!(
            client_options(&config.servers[1]).protocol,
            ProtocolMode::Stateless
        );
    }

    #[tokio::test]
    async fn watch_tool_changes_reopens_refreshes_and_stops_after_three_quick_drops() {
        let (client, to_client, mut from_client) = connect_stateless_channel().await;
        let (reopen_tx, mut reopen_rx) = mpsc::channel::<()>(4);
        const POLICY: SubscriptionRetryPolicy = SubscriptionRetryPolicy {
            delays: &[
                Duration::from_millis(1),
                Duration::from_millis(2),
                Duration::from_millis(3),
            ],
            reset_after: Duration::from_secs(30),
        };
        let watcher = tokio::spawn(watch_tool_changes(Arc::clone(&client), reopen_tx, POLICY));

        // 1 initial open + 3 retries = 4 total `subscriptions/listen` attempts,
        // each dropped immediately.
        for attempt in 0..4 {
            let (id, method, params) = next_request(&mut from_client).await;
            assert_eq!(method, "subscriptions/listen");
            assert_eq!(params["notifications"]["toolsListChanged"], json!(true));
            send_json(
                &to_client,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/subscriptions/acknowledged",
                    "params": {
                        "_meta": {"io.modelcontextprotocol/subscriptionId": id},
                        "notifications": {"toolsListChanged": true},
                    }
                }),
            );
            if attempt > 0 {
                // Reopening after a drop must trigger a tool refresh.
                tokio::time::timeout(Duration::from_secs(2), reopen_rx.recv())
                    .await
                    .expect("reopen refresh signal")
                    .expect("reopen channel open");
            }
            // End the subscription immediately (quick drop).
            send_json(
                &to_client,
                &json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            );
        }

        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .expect("watcher should stop after exhausting quick-drop retries")
            .expect("watcher task ok");
        client.shutdown().await;
    }

    #[tokio::test]
    async fn watch_tool_changes_stops_when_server_declines_tools_list_changed() {
        let (client, to_client, mut from_client) = connect_stateless_channel().await;
        let (reopen_tx, mut reopen_rx) = mpsc::channel::<()>(4);
        const POLICY: SubscriptionRetryPolicy = SubscriptionRetryPolicy {
            delays: &[Duration::from_millis(1)],
            reset_after: Duration::from_secs(30),
        };
        let watcher = tokio::spawn(watch_tool_changes(Arc::clone(&client), reopen_tx, POLICY));

        let (id, method, _) = next_request(&mut from_client).await;
        assert_eq!(method, "subscriptions/listen");
        send_json(
            &to_client,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/subscriptions/acknowledged",
                "params": {
                    "_meta": {"io.modelcontextprotocol/subscriptionId": id},
                    "notifications": {},
                }
            }),
        );

        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .expect("watcher should stop immediately when declined")
            .expect("watcher task ok");
        assert!(reopen_rx.try_recv().is_err());
        client.shutdown().await;
    }

    #[tokio::test]
    async fn watch_tool_changes_resets_attempt_count_after_long_lived_subscription() {
        let (client, to_client, mut from_client) = connect_stateless_channel().await;
        let (reopen_tx, mut reopen_rx) = mpsc::channel::<()>(8);
        const POLICY: SubscriptionRetryPolicy = SubscriptionRetryPolicy {
            delays: &[Duration::from_millis(1), Duration::from_millis(1)],
            reset_after: Duration::from_millis(25),
        };
        let watcher = tokio::spawn(watch_tool_changes(Arc::clone(&client), reopen_tx, POLICY));

        // Attempt 0: quick drop (attempt -> 1).
        // Attempt 1: stays open > 25ms, then drops (attempt resets to 0 -> 1).
        // Attempt 2: quick drop (attempt -> 2).
        // Attempt 3: quick drop (exhausts 2 delays -> stops).
        for attempt in 0..4 {
            let (id, method, _) = next_request(&mut from_client).await;
            assert_eq!(method, "subscriptions/listen");
            send_json(
                &to_client,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/subscriptions/acknowledged",
                    "params": {
                        "_meta": {"io.modelcontextprotocol/subscriptionId": id},
                        "notifications": {"toolsListChanged": true},
                    }
                }),
            );
            if attempt > 0 {
                let _ = tokio::time::timeout(Duration::from_secs(2), reopen_rx.recv())
                    .await
                    .expect("reopen refresh");
            }
            if attempt == 1 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            send_json(
                &to_client,
                &json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            );
        }

        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .expect("watcher should stop after reset budget is exhausted")
            .expect("watcher task ok");
        client.shutdown().await;
    }

    #[cfg(unix)]
    async fn start_stdio_script(script: &str) -> (super::super::McpServers, WorkGate) {
        let config = parse_mcp_config(
            &json!({
                "mcpServers": {
                    "stdio": {
                        "command": "/bin/sh",
                        "args": ["-c", script],
                        "timeout": 5.0,
                    }
                }
            })
            .to_string(),
            std::path::Path::new("mcp.json"),
        );
        assert!(config.errors.is_empty(), "{:?}", config.errors);
        let options = McpOptions {
            servers: config.servers,
            standing: Arc::new(StandingPermissions::new(
                bake_sandbox::SandboxMode::DangerFullAccess,
                ApprovalPolicy::Never,
                "custom",
                std::env::temp_dir(),
                None,
            )),
            sandbox: Arc::new(bake_sandbox::provider::UnavailableProvider::new(None)),
            timings: McpTimings {
                startup_wait: Duration::from_secs(10),
                ..McpTimings::default()
            },
            tool_filter: McpToolFilter::default(),
            http: McpHttpOptions::default(),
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
        (servers, work)
    }

    #[cfg(unix)]
    async fn wait_for_state(
        servers: &super::super::McpServers,
        what: &str,
        check: impl Fn(&McpServerState) -> bool,
    ) {
        let mut changes = servers.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            changes.borrow_and_update();
            let state = servers.statuses().swap_remove(0).state;
            if check(&state) {
                return;
            }
            if tokio::time::timeout_at(deadline, changes.changed())
                .await
                .is_err()
            {
                panic!("waiting for {what}: server stayed {state:?}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_auto_restarts_once_in_stateless_mode_after_initialize_rejection() {
        // Exits immediately after rejecting `initialize` (so fallback
        // `server/discover` on the first process fails with EndOfStream), then
        // serves `server/discover` + `tools/list` + `tools/call` on the
        // stateless restart.
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"]}}}'
      exit 1
      ;;
    *'"method":"server/discover"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"stateless-stdio","version":"1.0.0"}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"ping","inputSchema":{"type":"object"}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"pong"}]}}\n' "$id"
      ;;
  esac
done
"#;
        let (servers, work) = start_stdio_script(script).await;
        wait_for_state(&servers, "stateless stdio connection", |state| {
            matches!(state, McpServerState::Connected { .. })
        })
        .await;

        let report = servers.reports().swap_remove(0);
        assert_eq!(report.transport, "stdio");
        assert_eq!(report.configured_protocol, McpProtocolMode::Auto);
        assert_eq!(report.protocol_version.as_deref(), Some("2026-07-28"));
        assert_eq!(servers.tool_names(), ["mcp__stdio__ping"]);

        let tool = servers
            .tools()
            .into_iter()
            .find(|tool| tool.name == "mcp__stdio__ping")
            .expect("ping tool published");
        let result = (tool.execute)(
            "call".into(),
            json!({}),
            None,
            bake_agent::AgentToolUpdateCallback::ignore(),
            bake_agent::ToolContext::detached(),
        )
        .await
        .expect("tool call succeeded");
        assert!(!result.is_error);
        let text: String = result
            .content
            .iter()
            .filter_map(|block| match block {
                bake_ai::UserContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "pong");

        work.close().await;
        assert_eq!(servers.statuses()[0].state, McpServerState::Closed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_auto_reports_first_rejection_when_stateless_retry_fails() {
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"first rejection reason"}}'
      exit 1
      ;;
    *'"method":"server/discover"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"second retry error"}}\n' "$id"
      exit 1
      ;;
  esac
done
"#;
        let (servers, work) = start_stdio_script(script).await;
        wait_for_state(&servers, "failed stdio connection", |state| {
            matches!(state, McpServerState::Failed { .. })
        })
        .await;

        let McpServerState::Failed { error } = servers.statuses().swap_remove(0).state else {
            unreachable!();
        };
        assert!(
            error.contains("first rejection reason"),
            "expected first rejection error, got: {error}"
        );
        assert!(
            !error.contains("second retry error"),
            "should not mask first rejection error with retry error: {error}"
        );

        work.close().await;
    }
}
