//! The commands a live session runs: `/model`, `/thinking`, `/permission`,
//! `/settings`, `/session`, `/mcp`, `/name`, `/new`, `/resume`, `/tree`,
//! `/fork`, `/clone`, `/compact`, `/login`, `/logout`, `/refresh-models`,
//! `/changelog`, `/share`, `/bug`, `/telecom`, and `/spawn`.
//!
//! `/permission [preset]` is Bake's own command: a preset named exactly
//! switches the session at once and answers `preset NAME`; an unknown name
//! is refused with the presets and the usage, on one line, since the
//! draft's notice is one row. Without a name, a list of the preset table
//! opens, as `/thinking`'s does: Enter switches this
//! session, and Ctrl+S also saves `permission.defaultPreset` for new
//! sessions ([`AgentSession::set_permission_preset`]).
//!
//! `/model`, `/thinking`, and `/settings` follow Pi v1.2.0
//! `packages/coding-agent/src/modes/interactive/interactive-mode.ts`
//! (`handleModelCommand`, `showModelSelector`, the thinking selector, and
//! `showSettingsSelector`). A model or level named exactly is set at once
//! (Pi regression 7443). Otherwise a list opens. Enter changes this
//! session; Ctrl+S also saves the default, as Pi's `app.models.save` and
//! `app.thinking.save` do. `/settings` ([`settings`]) saves what it
//! changes, as Pi's settings selector does, offers only settings the
//! running session applies at once, and groups them under the slash
//! command or the part of the screen whose work they shape.
//!
//! `/session`, `/name`, `/new`, and `/resume` follow Pi v1.2.0
//! `interactive-mode.ts` (`handleSessionCommand`, `handleNameCommand`,
//! `handleClearCommand`, `showSessionSelector`, `handleResumeSession`) and
//! `core/agent-session-runtime.ts` (`newSession`, `switchSession`), with
//! Bake's rules: a running turn refuses a replacement, an untitled session is
//! listed as such, and `/resume` lists only the working directory's sessions.
//! A replacement is staged: [`bake_coding_agent::cli::SessionFactory`] builds
//! the new session apart from the running one, and the driver swaps them only
//! while idle and not cancelled ([`Done::Replace`]). `/resume` answers with a
//! session id, which a fresh listing resolves to its file. No sheet sends a
//! model request.
//!
//! `/tree` follows Pi v1.3.0 (`71023aec1546d6d677a65669c5665c0927ce0dd0`)
//! `interactive-mode.ts` (`showTreeSelector` with its branch-summary
//! prompt) and `agent-session.ts` (`navigateTree`, `abortBranchSummary`);
//! `/fork` follows Pi v1.2.0 `interactive-mode.ts`
//! (`showUserMessageSelector`), `agent-session.ts`
//! (`getUserMessagesForForking`), and `agent-session-runtime.ts` (`fork`).
//! Both have the same busy rule as `/new`. `/tree` moves the running
//! session's leaf in place, after an optional summary of the branch it
//! leaves; `/fork` is staged like `/resume`. Both put a chosen user message
//! back into the draft and never send it. Unlike Pi, which aborts a running
//! response before navigating, `/tree` is idle only, as `/new` is.
//!
//! `/clone` follows Pi v1.3.0 (`71023aec1546d6d677a65669c5665c0927ce0dd0`)
//! `interactive-mode.ts` (`handleCloneCommand`) and
//! `agent-session-runtime.ts` (`fork` with `position: "at"`): staged like
//! `/fork`, it copies the path up to and including the current leaf.
//!
//! `/compact [instructions]` follows Pi v1.2.0 `interactive-mode.ts`
//! (`handleCompactCommand`, the `compaction_end` handler) and
//! `agent-session.ts` (`compact`) through
//! [`AgentSession::compact_when_idle`]: the instructions, trimmed, go to
//! the summary request, and on success the transcript starts over with the
//! kept history and the compaction's mark below it: the context before and
//! after, and how the summary was written (the share of its prompt a
//! cached summary read from the cache, or why the cached summary was not
//! used). While it runs, the bar names it in the compaction blue with its
//! phase, such as `reading 182.3k tokens from the cache`. Unlike Pi, which
//! aborts a running response first, it is idle only, with the busy rule of
//! `/new`: Esc stays the one key that stops a turn, and a running turn or
//! waiting prompt is never dropped by a compaction. While it runs, the bar
//! shows it as the running work, Esc cancels it, and prompts are refused
//! with their drafts kept. A cancel, a preparation error, or a failed
//! summary request writes nothing and gives the draft back, leaving the
//! session usable; a cancel that arrives after the entry was written is
//! reported as the success it is. A failed write of the entry is reported
//! as a failure, never as a cancel, and stops the session as every failed
//! session write does: nothing more is written and later prompts are
//! refused.
//!
//! `/changelog` ([`changelog`]), `/share` (`share`), and `/bug`
//! (`bug`) follow Pi v1.3.0. `/share` and `/bug` upload through the
//! GitHub CLI (`gh`) only after a sheet that says what leaves the machine
//! and where it goes, and only while the session is idle ([`IDLE`]); a
//! prompt sent while one runs is refused with its draft kept, so they read
//! a settled session from the sheet to the upload.
//!
//! `/login`, `/logout`, and `/refresh-models` keep Bake's CLIProxyAPI
//! contract: they set up or remove the route and refresh its model list,
//! and they write through
//! [`bake_coding_agent::cliproxyapi::account`].
//!
//! Each command runs as one task the driver owns. The task asks through
//! dialogs and takes their answers by id, so a stale answer is dropped.
//! Up to the commit, a cancel or shutdown ends the task with nothing
//! written: the fetch observes the abort signal, and a dialog whose answers
//! stop coming reads as cancelled. The commit and the runtime's update then
//! run on the blocking pool inside the task, which no abort stops. On
//! shutdown the driver aborts the task, shuts the session down, and then
//! awaits the task, so a commit it started has finished before the
//! terminal is given back. A driver that panics hands the task, and the
//! startup refresh, to the port's handler, which does the same.

mod bug;
pub mod changelog;
mod crew;
mod gh;
pub mod settings;
mod share;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use bake_ai::{AbortController, AbortSignal, Model, ModelThinkingLevel};
use bake_coding_agent::agent_session::{
    AgentSession, BRANCH_SUMMARY_CANCELLED, DefaultSave, ForkPosition, NAVIGATION_CANCELLED,
    SessionContextReport, TreeNavigation, TreeNavigationOptions,
};
use bake_coding_agent::cli::{Replacement, SessionFactory, SessionTarget};
use bake_coding_agent::cliproxyapi::account::{
    CliProxyAccount, RefreshOutcome, disabled_warning, refresh_account,
};
use bake_coding_agent::cliproxyapi::{
    CLIPROXYAPI_ID, ConfigureCliProxyError, LoginPrompt, LoginPromptKind, check_cli_proxy_login,
    cli_proxy_models_in_use,
};
use bake_coding_agent::mcp::{
    McpExposure, McpProtocolMode, McpServerReport, McpServerState, McpServers, OAUTH_DEFERRED,
};
use bake_coding_agent::session::SessionManager;
use bake_coding_agent::session::search::{NameFilter, QueryError, SessionSearchIndex, SortMode};
use bake_coding_agent::settings::Settings;
use bake_coding_agent::tools::codemode::CODEMODE_TOOL_NAME;
use bake_tui_view::copy;
use bake_tui_view::dialog::{
    BranchSummaryChoice, DialogAnswer, DialogKind, DialogRequest, FieldDialog, InfoDialog,
    InfoLine, ListDialog, ListItem, SearchError, SearchOrder, SearchResult, SessionFilter,
    SessionSearch, branch_summary_instructions, branch_summary_prompt,
};
use bake_tui_view::runtime::RuntimeUpdate;
use bake_tui_view::state::Outcome as TurnOutcome;
use bake_tui_view::transcript::Row;
use tokio::sync::mpsc;

/// The commands this module runs, as typed after `/`.
pub const COMMANDS: &[&str] = &[
    "model",
    "thinking",
    "permission",
    "settings",
    "login",
    "logout",
    "refresh-models",
    "session",
    "mcp",
    "name",
    "new",
    "resume",
    "tree",
    "fork",
    "clone",
    "compact",
    "changelog",
    "share",
    "bug",
    "telecom",
    "spawn",
];

/// The commands that replace the running session ([`Done::Replace`]), move
/// its leaf ([`Done::Navigated`]), or compact it ([`Done::Compacted`]).
/// Each starts only while the session is idle, and no prompt is admitted
/// while one runs.
pub const TRANSITIONS: &[&str] = &["new", "resume", "tree", "fork", "clone", "compact"];

/// The commands that start only while the session is idle, as
/// [`TRANSITIONS`] do, and refuse prompts until they end: they read the
/// settled session and upload it, so no turn may start under them.
pub const IDLE: &[&str] = &["share", "bug"];

/// The commands that open no dialog, so none is closed when they end:
/// closing one hands the keyboard over afresh and drops the keys typed
/// meanwhile.
pub const NO_DIALOG: &[&str] = &[COMPACT, "changelog", "telecom", "spawn"];

/// The command that runs as the session's work, as a turn does: the bar
/// shows it, and Esc cancels it rather than a dialog.
pub const COMPACT: &str = "compact";

/// The session picker, which `--resume` also opens before the first
/// prompt ([`crate::LiveSession::resume`]).
pub const RESUME: &str = "resume";

/// The command a prompt names, with its argument, when it names one of
/// [`COMMANDS`].
pub fn parse(text: &str) -> Option<(&'static str, String)> {
    let rest = text.trim().strip_prefix('/')?;
    let (word, argument) = match rest.split_once(char::is_whitespace) {
        Some((word, argument)) => (word, argument.trim()),
        None => (rest, ""),
    };
    let name = COMMANDS.iter().find(|name| **name == word)?;
    Some((name, argument.to_owned()))
}

/// Why a command ended without changing anything, for the draft's notice.
pub const CANCELLED: &str = "Cancelled; your draft is back.";

/// What a command works with.
pub struct Context {
    pub session: Arc<AgentSession>,
    pub home: Option<PathBuf>,
    pub send: Arc<dyn Fn(RuntimeUpdate) -> bool + Send + Sync>,
    pub answers: mpsc::UnboundedReceiver<(u64, DialogAnswer)>,
    pub signal: AbortSignal,
    /// The id of the last dialog, shared with every command, so no two
    /// dialogs share one.
    pub ids: Arc<std::sync::atomic::AtomicU64>,
    /// This command's dialog on screen, or 0 before it opens one and after
    /// it closes. It stays while the answer is worked on, so Esc there
    /// aborts this command.
    pub shown: Arc<std::sync::atomic::AtomicU64>,
    /// Builds the sessions `/new` and `/resume` replace this one with;
    /// `None` when the command line gave none.
    pub factory: Option<SessionFactory>,
    /// The cancel of the work this command runs as the session's, shown by
    /// the bar as a turn, such as `/tree`'s branch summary; Esc there
    /// fires it. `None` while none runs.
    pub work: Arc<std::sync::Mutex<Option<AbortController>>>,
    /// The GitHub CLI `/share` and `/bug` run: `gh`, found on `PATH`.
    pub gh: OsString,
    /// The asker once made, which then holds `answers`.
    shared: Option<Asker>,
    #[cfg(test)]
    commit_gate: Option<CommitGate>,
}

/// Holds `/login` once its check has passed, before its commit; `/resume`,
/// `/fork`, and `/clone` once their replacement is built and checked,
/// before the driver commits it; and `/tree` once its entry is chosen, before the
/// session moves the leaf: the command says so on `reached` and goes on
/// when `release` lets it.
#[cfg(test)]
#[derive(Clone)]
pub struct CommitGate {
    pub reached: std::sync::mpsc::Sender<()>,
    pub release: Release,
}

/// What lets a [`CommitGate`] go on.
#[cfg(test)]
#[derive(Clone)]
pub enum Release {
    /// The `Notify` is notified.
    Notified(Arc<tokio::sync::Notify>),
    /// The command's abort signal fires.
    Aborted,
    /// Each hit takes the next release in turn; an exhausted list
    /// releases at once.
    Each(Arc<std::sync::Mutex<std::collections::VecDeque<Release>>>),
}

#[cfg(test)]
impl Release {
    /// Waits for this release, `signal` being the command's abort signal.
    async fn wait(&self, signal: &AbortSignal) {
        match self {
            Release::Notified(release) => release.notified().await,
            Release::Aborted => signal.cancelled().await,
            Release::Each(each) => {
                let next = each
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front();
                if let Some(next) = next {
                    Box::pin(next.wait(signal)).await;
                }
            }
        }
    }
}

impl Context {
    /// A command's context.
    pub fn new(
        session: Arc<AgentSession>,
        home: Option<PathBuf>,
        send: Arc<dyn Fn(RuntimeUpdate) -> bool + Send + Sync>,
        answers: mpsc::UnboundedReceiver<(u64, DialogAnswer)>,
        signal: AbortSignal,
        ids: Arc<std::sync::atomic::AtomicU64>,
        shown: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        Self {
            session,
            home,
            send,
            answers,
            signal,
            ids,
            shown,
            factory: None,
            work: Arc::default(),
            gh: OsString::from("gh"),
            shared: None,
            #[cfg(test)]
            commit_gate: None,
        }
    }

    /// Runs `program` as the GitHub CLI, for tests.
    #[cfg(test)]
    pub fn with_gh(mut self, program: Option<OsString>) -> Self {
        if let Some(program) = program {
            self.gh = program;
        }
        self
    }

    /// Lets `/new` and `/resume` build replacements with `factory`.
    pub fn with_factory(mut self, factory: Option<SessionFactory>) -> Self {
        self.factory = factory;
        self
    }

    #[cfg(test)]
    pub fn with_commit_gate(mut self, gate: Option<CommitGate>) -> Self {
        self.commit_gate = gate;
        self
    }
}

/// What a command that succeeded leaves.
pub enum Done {
    /// A note for the transcript.
    Note(String),
    /// Rows for the transcript, as `/changelog`'s entries.
    Rows(Vec<Row>),
    /// Nothing more, as when an information sheet closes.
    Quiet,
    /// A session to replace the running one with, built and not yet in
    /// use, and the note that opens its transcript. The driver commits it,
    /// or shuts it down when it cannot.
    Replace {
        replacement: Box<Replacement>,
        note: String,
        /// A message to put back into the draft, as `/fork` gives back
        /// the message it forked before.
        draft: Option<String>,
    },
    /// `/tree` moved the running session's leaf: the transcript starts
    /// over with this note and the new path's replay, and `draft`, the
    /// chosen user message's text, goes back into the draft.
    Navigated { note: String, draft: Option<String> },
    /// `/compact` wrote its compaction: the transcript starts over with
    /// the kept history and this mark below it ([`Row::Compacted`]).
    Compacted { row: Row },
}

impl std::fmt::Debug for Done {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Note(note) => f.debug_tuple("Note").field(note).finish(),
            Self::Rows(rows) => f.debug_tuple("Rows").field(rows).finish(),
            Self::Quiet => f.write_str("Quiet"),
            Self::Replace { note, .. } => f.debug_struct("Replace").field("note", note).finish(),
            Self::Navigated { note, .. } => {
                f.debug_struct("Navigated").field("note", note).finish()
            }
            Self::Compacted { row } => f.debug_struct("Compacted").field("row", row).finish(),
        }
    }
}

impl Done {
    /// Shuts down a replacement that will not be used.
    pub async fn discard(self) {
        if let Self::Replace { replacement, .. } = self {
            replacement.session.shutdown().await;
        }
    }
}

/// A command's result: what it leaves, or why it changed nothing (its
/// draft then comes back).
pub type Outcome = Result<Done, String>;

/// What opens dialogs and takes their answers, for a command's prompts.
#[derive(Clone)]
struct Asker {
    send: Arc<dyn Fn(RuntimeUpdate) -> bool + Send + Sync>,
    answers: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u64, DialogAnswer)>>>,
    ids: Arc<std::sync::atomic::AtomicU64>,
    shown: Arc<std::sync::atomic::AtomicU64>,
    signal: AbortSignal,
}

/// The next dialog id. Ids only grow, so an answer for a closed dialog
/// never names a later one; at the end of the range there is none.
pub fn next_dialog_id(ids: &std::sync::atomic::AtomicU64) -> Option<u64> {
    use std::sync::atomic::Ordering;
    ids.try_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
        last.checked_add(1)
    })
    .ok()
    .and_then(|last| last.checked_add(1))
}

impl Asker {
    /// Opens `kind` and waits for its answer; answers for other dialogs
    /// are dropped. A closed channel or an aborted signal reads as
    /// [`DialogAnswer::Cancel`].
    ///
    /// With `back`, Esc on the dialog only answers it, so the command can
    /// go back a step: it is marked shown ([`Context::shown`]), which lets
    /// Esc abort the command, only once it is answered.
    async fn ask(self, kind: DialogKind, back: bool) -> DialogAnswer {
        use std::sync::atomic::Ordering;
        let Some(id) = next_dialog_id(&self.ids) else {
            return DialogAnswer::Cancel;
        };
        self.shown
            .store(if back { 0 } else { id }, Ordering::SeqCst);
        (self.send)(RuntimeUpdate::Dialog(Some(DialogRequest { id, kind })));
        let mut answers = self.answers.lock().await;
        loop {
            if self.signal.aborted() {
                return DialogAnswer::Cancel;
            }
            tokio::select! {
                () = self.signal.cancelled() => return DialogAnswer::Cancel,
                answer = answers.recv() => match answer {
                    Some((answered, answer)) if answered == id => {
                        if back && answer != DialogAnswer::Cancel {
                            self.shown.store(id, Ordering::SeqCst);
                        }
                        return answer;
                    }
                    Some(_) => {}
                    None => return DialogAnswer::Cancel,
                },
            }
        }
    }
}

impl Context {
    fn asker(&mut self) -> Asker {
        let answers = std::mem::replace(&mut self.answers, mpsc::unbounded_channel().1);
        let asker = self.shared.get_or_insert_with(|| Asker {
            send: Arc::clone(&self.send),
            answers: Arc::new(tokio::sync::Mutex::new(answers)),
            ids: Arc::clone(&self.ids),
            shown: Arc::clone(&self.shown),
            signal: self.signal.clone(),
        });
        asker.clone()
    }

    async fn ask(&mut self, kind: DialogKind) -> DialogAnswer {
        self.asker().ask(kind, false).await
    }

    /// [`Self::ask`] for a dialog Esc steps back from, rather than
    /// cancelling the command; once answered, Esc cancels as usual.
    async fn ask_back(&mut self, kind: DialogKind) -> DialogAnswer {
        self.asker().ask(kind, true).await
    }

    fn account(&self) -> Result<CliProxyAccount, String> {
        self.home
            .as_deref()
            .map(CliProxyAccount::new)
            .ok_or_else(|| "Cannot find the Bake home, so there is no account to change.".into())
    }
}

/// Why a command refuses `argument` before doing anything: `/login` and
/// `/logout` know CLIProxyAPI alone, since every other provider is
/// planned for a later release, and `/refresh-models`, `/settings`, and
/// the session commands take no argument.
pub fn refuse_argument(name: &str, argument: &str) -> Option<String> {
    match name {
        "login" | "logout"
            if !argument.is_empty() && !argument.eq_ignore_ascii_case(CLIPROXYAPI_ID) =>
        {
            Some(format!(
                "/{name} {argument} is not available in bake yet; providers other than CLIProxyAPI are planned for a later release, and your draft is kept."
            ))
        }
        "session" if !argument.is_empty() && !argument.eq_ignore_ascii_case("context") => {
            Some("Usage: /session [context]; your draft is kept.".into())
        }
        "refresh-models" | "settings" | "mcp" | "new" | "resume" | "tree" | "fork" | "clone"
        | "changelog" | "share"
            if !argument.is_empty() =>
        {
            Some(format!("/{name} takes no argument; your draft is kept."))
        }
        _ => None,
    }
}

/// Runs `name` with `argument`.
pub async fn run(name: &str, argument: String, mut context: Context) -> Outcome {
    if let Some(reason) = refuse_argument(name, &argument) {
        return Err(reason);
    }
    let outcome = match name {
        "model" => model(&mut context, &argument).await,
        "thinking" => thinking(&mut context, &argument).await,
        "permission" => permission(&mut context, &argument).await,
        "settings" => settings::settings(&mut context).await,
        "login" => login(&mut context).await,
        "logout" => logout(&context).await,
        "refresh-models" => refresh(&context).await,
        "session" => {
            if argument.is_empty() {
                session_info(&mut context).await
            } else {
                session_context(&mut context).await
            }
        }
        "mcp" => mcp_info(&mut context).await,
        "name" => name_session(&mut context, &argument).await,
        "new" => new_session(&context).await,
        "resume" => resume(&mut context).await,
        "tree" => tree(&mut context).await,
        "fork" => fork(&mut context).await,
        "clone" => clone_session(&context).await,
        "compact" => compact(&context, &argument).await,
        "changelog" => Ok(Done::Rows(changelog::rows(changelog::CHANGELOG))),
        "share" => share::share(&mut context).await,
        "bug" => bug::bug(&mut context, &argument).await,
        "telecom" => crew::telecom(&context, &argument).await,
        "spawn" => crew::spawn(&context, &argument).await,
        _ => Err(format!("/{name} is not a command.")),
    };
    context.shown.store(0, std::sync::atomic::Ordering::SeqCst);
    // These open no dialog, so there is none to close ([`NO_DIALOG`]).
    if !NO_DIALOG.contains(&name) {
        (context.send)(RuntimeUpdate::Dialog(None));
    }
    outcome
}

fn model_ref(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// A token count as the model sheet's facts write it: `200k`, `1M`.
fn tokens(count: u64) -> String {
    if count >= 1_000_000 && count.is_multiple_of(100_000) {
        let tenths = count / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else if count >= 1_000 {
        format!("{}k", count / 1_000)
    } else {
        count.to_string()
    }
}

/// The `/model` sheet's title: how
/// many models, from which providers.
fn model_title(models: &[Model]) -> String {
    let mut providers: Vec<&str> = Vec::new();
    for model in models {
        if !providers.contains(&model.provider.as_str()) {
            providers.push(&model.provider);
        }
    }
    format!(
        "Model · {} model{} from {}",
        models.len(),
        if models.len() == 1 { "" } else { "s" },
        providers.join(", ")
    )
}

/// The lab that makes a model, read from the first word of its id:
/// `Anthropic` for Claude, `OpenAI` for GPT and Codex, `Google` for Gemini,
/// and the other labs a CLIProxyAPI route lists, or `None` for a model
/// this list does not know.
fn model_lab(model: &Model) -> Option<&'static str> {
    const LABS: &[(&str, &[&str])] = &[
        ("Anthropic", &["claude"]),
        ("OpenAI", &["gpt", "chatgpt", "codex", "o1", "o3", "o4"]),
        ("Google", &["gemini", "gemma"]),
        ("xAI", &["grok"]),
        ("DeepSeek", &["deepseek"]),
        ("Moonshot AI", &["kimi", "moonshot"]),
        ("MiniMax", &["minimax"]),
        ("Zhipu AI", &["glm", "zai"]),
        ("Alibaba", &["qwen", "qwq"]),
        ("Meta", &["llama"]),
        (
            "Mistral AI",
            &["mistral", "codestral", "devstral", "magistral"],
        ),
    ];
    let id = model.id.to_ascii_lowercase();
    let first = id
        .rsplit('/')
        .next()
        .unwrap_or(&id)
        .split(['-', '_', '.', ':', ' '])
        .next()
        .unwrap_or("");
    LABS.iter()
        .find(|(_, prefixes)| {
            prefixes
                .iter()
                .any(|prefix| first == *prefix || (prefix.len() > 2 && first.starts_with(prefix)))
        })
        .map(|(lab, _)| *lab)
}

/// `a` before `b` in natural order: case aside, and runs of digits by
/// their value, so `GPT 5.10` follows `GPT 5.9` and a model's variants sit
/// together.
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |chars: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        chars.next();
                    }
                    digits
                };
                let (x, y) = (take(&mut a), take(&mut b));
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order.is_ne() {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order.is_ne() {
                    return order;
                }
                a.next();
                b.next();
            }
        }
    }
}

/// The `/model` sheet's rows: a section for each provider, in its order, and
/// in it a group for each lab that makes its models, `Anthropic`, `Google`,
/// `OpenAI`, and so on, in alphabetical order with models of no known lab
/// last under `Other`; each lab's models in natural order, so a model's
/// variants sit together. Each row is labelled with its readable name, its
/// context window, thinking, and image facts in columns, and its id as its
/// detail, and shows its exact `provider/id` route under the list while
/// selected. The route is each row's value, which typing matches.
fn model_items(models: &[Model]) -> Vec<ListItem> {
    let mut providers: Vec<&str> = Vec::new();
    for model in models {
        if !providers.contains(&model.provider.as_str()) {
            providers.push(&model.provider);
        }
    }
    let label = |model: &Model| {
        if !model.name.trim().is_empty() && model.name != model.id {
            model.name.clone()
        } else {
            model.id.clone()
        }
    };
    let mut ordered: Vec<&Model> = models.iter().collect();
    ordered.sort_by(|a, b| {
        let provider = |m: &Model| providers.iter().position(|p| *p == m.provider);
        let lab = |m: &Model| {
            let lab = model_lab(m);
            (lab.is_none(), lab.unwrap_or("").to_ascii_lowercase())
        };
        provider(a)
            .cmp(&provider(b))
            .then_with(|| lab(a).cmp(&lab(b)))
            .then_with(|| natural(&label(a), &label(b)))
            .then_with(|| natural(&a.id, &b.id))
    });
    ordered
        .into_iter()
        .map(|model| {
            let route = model_ref(model);
            ListItem {
                value: route.clone(),
                label: label(model),
                detail: Some(model.id.clone()).filter(|id| *id != label(model)),
                section: Some(model.provider.clone()),
                group: Some(model_lab(model).unwrap_or(copy::MODEL_OTHER).to_owned()),
                facts: vec![
                    if model.context_window > 0 {
                        tokens(model.context_window)
                    } else {
                        String::new()
                    },
                    if model.reasoning {
                        "think".into()
                    } else {
                        String::new()
                    },
                    if model.input.contains(&bake_ai::InputModality::Image) {
                        "image".into()
                    } else {
                        String::new()
                    },
                ],
                about: Some(route),
            }
        })
        .collect()
}

fn saved(what: &str, save: &DefaultSave) -> String {
    match save {
        DefaultSave::NotRequested => what.to_owned(),
        DefaultSave::Saved => format!("{what}, saved as the default"),
        DefaultSave::Unsynced(reason) => {
            format!("{what}, saved as the default (it may not survive a power loss: {reason})")
        }
        DefaultSave::Failed(reason) => {
            format!("{what}; the default could not be saved: {reason}")
        }
    }
}

/// Pi's `findExactModelMatch` over the models with keys: `provider/id`, or
/// an id only one provider has.
fn exact_model(models: &[Model], wanted: &str) -> Option<Model> {
    if let Some((provider, id)) = wanted.split_once('/')
        && let Some(model) = models.iter().find(|m| m.provider == provider && m.id == id)
    {
        return Some(model.clone());
    }
    let mut by_id = models.iter().filter(|m| m.id == wanted);
    match (by_id.next(), by_id.next()) {
        (Some(model), None) => Some(model.clone()),
        _ => None,
    }
}

async fn model(context: &mut Context, argument: &str) -> Outcome {
    let models = context.session.model_runtime().snapshot().available();
    if models.is_empty() {
        return Err("No model has a key yet. Run /login to sign in to CLIProxyAPI.".into());
    }
    let (chosen, save) = match exact_model(&models, argument) {
        Some(model) => (model, false),
        None => {
            let current = context.session.model();
            let items = model_items(&models);
            // The sheet's own order, which groups the models, marks the
            // current one.
            let current = current.and_then(|current| {
                let route = model_ref(&current);
                items.iter().position(|item| item.value == route)
            });
            let answer = context
                .ask(DialogKind::List(ListDialog {
                    title: model_title(&models),
                    items,
                    current,
                    selected: None,
                    filterable: true,
                    saves_default: true,
                    note: (!argument.is_empty())
                        .then(|| format!("No model is named {argument}; choose one.")),
                    search: None,
                }))
                .await;
            let DialogAnswer::Chose {
                value,
                save_default,
            } = answer
            else {
                return Err(CANCELLED.into());
            };
            let Some(model) = models.iter().find(|m| model_ref(m) == value).cloned() else {
                return Err(CANCELLED.into());
            };
            (model, save_default)
        }
    };
    let name = model_ref(&chosen);
    let result = context.session.set_model(chosen, save).await?;
    Ok(Done::Note(saved(&format!("Model: {name}"), &result)))
}

async fn thinking(context: &mut Context, argument: &str) -> Outcome {
    let levels = context.session.available_thinking_levels();
    let named = levels
        .iter()
        .copied()
        .find(|level| level.as_str() == argument);
    let (level, save) = match named {
        Some(level) => (level, false),
        None => {
            let current = context.session.thinking_level();
            let answer = context
                .ask(DialogKind::List(ListDialog {
                    title: "Thinking level".into(),
                    items: levels
                        .iter()
                        .map(|level| ListItem {
                            value: level.as_str().into(),
                            label: level.as_str().into(),
                            ..ListItem::default()
                        })
                        .collect(),
                    current: levels.iter().position(|level| *level == current),
                    selected: None,
                    filterable: false,
                    saves_default: true,
                    note: (!argument.is_empty())
                        .then(|| format!("This model has no thinking level {argument}.")),
                    search: None,
                }))
                .await;
            let DialogAnswer::Chose {
                value,
                save_default,
            } = answer
            else {
                return Err(CANCELLED.into());
            };
            let Some(level) = levels.iter().copied().find(|l| l.as_str() == value) else {
                return Err(CANCELLED.into());
            };
            (level, save_default)
        }
    };
    let result = context.session.set_thinking_level(level, save).await?;
    let applied: ModelThinkingLevel = context.session.thinking_level();
    Ok(Done::Note(saved(
        &format!("Thinking level: {}", applied.as_str()),
        &result,
    )))
}

/// `/permission [preset]`: switches the session to a preset, named or
/// chosen from the table's list. The list shows each preset's sandbox and
/// approval policy, marks the one in force, and describes the selected
/// one; Ctrl+S there also saves it as the default for new sessions.
async fn permission(context: &mut Context, argument: &str) -> Outcome {
    let Some(live) = context.session.permission().cloned() else {
        return Err("This session's permission cannot be switched.".into());
    };
    let names: Vec<String> = live.table.names().into_iter().map(str::to_owned).collect();
    let (name, save) = if argument.is_empty() {
        let current = live.standing.preset();
        let answer = context
            .ask(DialogKind::List(ListDialog {
                title: "Permission".into(),
                items: live
                    .table
                    .presets()
                    .map(|(name, spec)| ListItem {
                        value: name.to_owned(),
                        label: spec.name.clone().unwrap_or_else(|| name.to_owned()),
                        facts: vec![
                            spec.sandbox.as_str().to_owned(),
                            spec.approval.as_str().to_owned(),
                        ],
                        about: spec.description.clone(),
                        ..ListItem::default()
                    })
                    .collect(),
                current: names.iter().position(|name| *name == current),
                selected: None,
                filterable: false,
                saves_default: true,
                note: None,
                search: None,
            }))
            .await;
        let DialogAnswer::Chose {
            value,
            save_default,
        } = answer
        else {
            return Err(CANCELLED.into());
        };
        if !names.contains(&value) {
            return Err(CANCELLED.into());
        }
        (value, save_default)
    } else if names.iter().any(|name| name == argument) {
        (argument.to_owned(), false)
    } else {
        return Err(format!(
            "Unknown preset \"{argument}\" (available: {}). Usage: /permission [preset]",
            names.join(", ")
        ));
    };
    let result = context.session.set_permission_preset(&name, save).await?;
    Ok(Done::Note(saved(&format!("preset {name}"), &result)))
}

/// `/session`, Pi's `handleSessionCommand` as a read-only sheet: the
/// session's name, file, id, and working directory, its model and thinking
/// level, its message counts, and its token and cost totals, read from its
/// log. It sends nothing to a model, and closing it changes nothing.
async fn session_info(context: &mut Context) -> Outcome {
    let session = Arc::clone(&context.session);
    let stats = tokio::task::spawn_blocking(move || session.session_stats())
        .await
        .map_err(|error| error.to_string())?;
    let field = |label: &str, value: String| InfoLine::Field {
        label: label.into(),
        value,
    };
    let count = |value: u64| group_digits(value);
    let mut lines = Vec::new();
    if let Some(name) = &stats.name {
        lines.push(field("Name", name.clone()));
    }
    lines.push(field(
        "File",
        stats.session_file.as_ref().map_or_else(
            || "In memory (--no-session)".to_owned(),
            |file| file.display().to_string(),
        ),
    ));
    lines.push(field("ID", stats.session_id.clone()));
    lines.push(field("Directory", context.session.cwd()));
    lines.push(field(
        "Model",
        context
            .session
            .model()
            .map_or_else(|| "none".to_owned(), |model| model_ref(&model)),
    ));
    lines.push(field(
        "Thinking",
        context.session.thinking_level().as_str().to_owned(),
    ));
    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading("Messages".into()));
    lines.push(field("Total", stats.total_messages.to_string()));
    lines.push(field("User", stats.user_messages.to_string()));
    lines.push(field("Assistant", stats.assistant_messages.to_string()));
    lines.push(field(
        "Tools",
        format!("{} calls, {} results", stats.tool_calls, stats.tool_results),
    ));
    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading("Tokens".into()));
    let prompt = stats
        .input
        .saturating_add(stats.cache_read)
        .saturating_add(stats.cache_write);
    lines.push(field("Input", count(prompt)));
    if prompt > 0 && (stats.cache_read > 0 || stats.cache_write > 0) {
        lines.push(field(
            "Cached",
            format!(
                "{} ({:.1}%)",
                count(stats.cache_read),
                stats.cache_read as f64 * 100.0 / prompt as f64
            ),
        ));
    }
    lines.push(field("Output", count(stats.output)));
    lines.push(field("Total", count(stats.total_tokens())));
    if stats.cost > 0.0 {
        lines.push(InfoLine::Blank);
        lines.push(InfoLine::Heading("Cost".into()));
        lines.push(field("Total", format!("${:.3}", stats.cost)));
    }
    context
        .ask(DialogKind::Info(InfoDialog {
            title: "Session info".into(),
            lines,
        }))
        .await;
    Ok(Done::Quiet)
}

/// `/session context`: read-only sheet of local token estimates for the active
/// system prompt (by section, without printing prompt contents) and directly
/// declared tool schemas, plus distinct lists of active direct, codemode
/// callable, and session-registered inactive tools. Sends nothing to a model
/// and changes nothing.
async fn session_context(context: &mut Context) -> Outcome {
    let session = Arc::clone(&context.session);
    let report = tokio::task::spawn_blocking(move || session.inspect_context())
        .await
        .map_err(|error| error.to_string())??;
    context
        .ask(DialogKind::Info(session_context_dialog(&report)))
        .await;
    Ok(Done::Quiet)
}

fn session_context_dialog(report: &SessionContextReport) -> InfoDialog {
    let field = |label: &str, value: String| InfoLine::Field {
        label: label.into(),
        value,
    };
    let tok = |count: usize| format!("~{} tok", group_digits(count as u64));

    let mut lines = Vec::new();
    lines.push(InfoLine::Heading("System prompt (estimated)".into()));
    let mut prompt_total: usize = 0;
    if report.sections.is_empty() {
        lines.push(field("Sections", "none".into()));
    } else {
        for (name, tokens) in &report.sections {
            prompt_total = prompt_total.saturating_add(*tokens);
            lines.push(field(&plain_safe_name(name), tok(*tokens)));
        }
    }
    lines.push(field("Total", tok(prompt_total)));

    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading("Direct tool schemas (estimated)".into()));
    lines.push(field("Schemas", tok(report.tool_schema_tokens)));
    lines.push(field(
        "Note",
        "Local estimates only, not exact provider billing.".into(),
    ));

    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading(format!(
        "Active direct tools ({})",
        report.direct_tools.len()
    )));
    lines.push(field("Tools", format_tool_list(&report.direct_tools)));

    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading(format!(
        "Codemode callable ({})",
        report.codemode_tools.len()
    )));
    lines.push(field("Tools", format_tool_list(&report.codemode_tools)));
    lines.push(field(
        "Note",
        "Callable from codemode; may overlap active direct tools.".into(),
    ));

    lines.push(InfoLine::Blank);
    lines.push(InfoLine::Heading(format!(
        "Registered inactive ({})",
        report.inactive_tools.len()
    )));
    lines.push(field("Tools", format_tool_list(&report.inactive_tools)));
    lines.push(field(
        "Note",
        "Registered on this session only, not all optional tools.".into(),
    ));

    InfoDialog {
        title: "Session context".into(),
        lines,
    }
}

/// `/mcp`: read-only sheet of configured MCP servers, their transport,
/// protocol, exposure, published tool counts, and any non-declarable tools or
/// sanitized status notes. Never prints credentials, headers, env values, or
/// raw server stderr.
async fn mcp_info(context: &mut Context) -> Outcome {
    let reports = context
        .session
        .mcp_servers()
        .map(McpServers::reports)
        .unwrap_or_default();
    let codemode_active = if reports.is_empty() {
        false
    } else {
        let session = Arc::clone(&context.session);
        tokio::task::spawn_blocking(move || {
            session
                .inspect_context()
                .map(|report| {
                    report
                        .direct_tools
                        .iter()
                        .any(|name| name == CODEMODE_TOOL_NAME)
                })
                .unwrap_or_else(|_| session.tool_active(CODEMODE_TOOL_NAME))
        })
        .await
        .unwrap_or_else(|_| context.session.tool_active(CODEMODE_TOOL_NAME))
    };
    context
        .ask(DialogKind::Info(mcp_dialog(&reports, codemode_active)))
        .await;
    Ok(Done::Quiet)
}

fn mcp_state_summary(state: &McpServerState) -> &'static str {
    match state {
        McpServerState::Disabled => "disabled",
        McpServerState::Connecting => "connecting",
        McpServerState::Connected {
            refresh_error: Some(_),
            ..
        } => "connected (refresh failed)",
        McpServerState::Connected { .. } => "connected",
        McpServerState::Refused { .. } => "refused",
        McpServerState::Failed { .. } => "failed",
        McpServerState::Disconnected { .. } => "disconnected",
        McpServerState::Stopping { .. } => "stopping",
        McpServerState::Closed => "closed",
        _ => "unknown",
    }
}

fn mcp_protocol_summary(report: &McpServerReport) -> String {
    if matches!(report.state, McpServerState::Connected { .. })
        && let Some(version) = report.protocol_version.as_deref()
    {
        let version = plain_safe_name(version);
        return match report.configured_protocol {
            McpProtocolMode::Stateless2026_07_28 => format!("{version} (forced)"),
            McpProtocolMode::Auto => version,
        };
    }
    match report.configured_protocol {
        McpProtocolMode::Auto => "auto".to_owned(),
        McpProtocolMode::Stateless2026_07_28 => "2026-07-28".to_owned(),
    }
}

fn mcp_exposure_summary(report: &McpServerReport) -> String {
    let base = match report.exposure {
        McpExposure::Direct => "direct",
        McpExposure::Codemode => "codemode",
        McpExposure::Hidden => "hidden",
    };
    if report.trust_read_only {
        format!("{base}, trustReadOnly")
    } else {
        base.to_owned()
    }
}

fn mcp_tools_summary(direct: usize, codemode_only: usize) -> String {
    match (direct, codemode_only) {
        (0, 0) => "none".to_owned(),
        (d, 0) => format!("{d} direct"),
        (0, c) => format!("{c} codemode-only"),
        (d, c) => format!("{d} direct, {c} codemode-only"),
    }
}

fn mcp_dialog(reports: &[McpServerReport], codemode_active: bool) -> InfoDialog {
    let field = |label: &str, value: String| InfoLine::Field {
        label: label.into(),
        value,
    };

    if reports.is_empty() {
        return InfoDialog {
            title: "MCP servers".into(),
            lines: vec![
                InfoLine::Heading("No MCP servers configured".into()),
                field(
                    "Note",
                    "Configure servers in mcp.json in your Bake home (see `bake docs mcp`).".into(),
                ),
            ],
        };
    }

    let mut lines = Vec::new();
    for (index, report) in reports.iter().enumerate() {
        if index > 0 {
            lines.push(InfoLine::Blank);
        }
        lines.push(InfoLine::Heading(format!(
            "{} · {}",
            plain_safe_name(&report.name),
            mcp_state_summary(&report.state),
        )));
        lines.push(field("Transport", report.transport.to_owned()));
        lines.push(field("Protocol", mcp_protocol_summary(report)));
        lines.push(field("Exposure", mcp_exposure_summary(report)));

        if matches!(report.state, McpServerState::Connected { .. }) {
            lines.push(field(
                "Tools",
                mcp_tools_summary(report.direct_tools, report.codemode_only_tools),
            ));
            if report.has_resources {
                lines.push(field("Resources", "yes".into()));
            }
        }

        if !report.non_declarable_tools.is_empty() {
            let tools = format_tool_list(&report.non_declarable_tools);
            let routing = if codemode_active {
                "routed to codemode"
            } else {
                "omitted while codemode is off"
            };
            lines.push(field(
                "Note",
                format!("Non-declarable input schemas ({tools}); {routing}."),
            ));
        }

        match &report.state {
            McpServerState::Failed { error } | McpServerState::Disconnected { error }
                if error.ends_with(OAUTH_DEFERRED) =>
            {
                lines.push(field("Status", format!("{OAUTH_DEFERRED}.")));
            }
            McpServerState::Connected {
                refresh_error: Some(_),
                ..
            } => {
                lines.push(field(
                    "Status",
                    "Tool refresh failed; using previous tool list.".into(),
                ));
            }
            McpServerState::Refused { .. } => {
                lines.push(field(
                    "Status",
                    "Server was refused by policy or configuration check.".into(),
                ));
            }
            _ => {}
        }
    }

    InfoDialog {
        title: "MCP servers".into(),
        lines,
    }
}

fn format_tool_list(tools: &[String]) -> String {
    if tools.is_empty() {
        return "none".to_owned();
    }
    tools
        .iter()
        .map(|name| plain_safe_name(name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Renders an untrusted tool or section name as a single-line plain label:
/// escapes control, bidi, and zero-width characters via [`super::visible`],
/// collapses remaining whitespace (including tabs) to single spaces, and falls
/// back to `(unnamed)` if empty.
fn plain_safe_name(input: &str) -> String {
    let visible = super::visible(input);
    let collapsed = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "(unnamed)".to_owned()
    } else {
        collapsed
    }
}

/// `1234567` as `1,234,567`, as Pi's `toLocaleString` writes it in English.
fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `/name [name]`, Pi's `handleNameCommand`: names the session, line
/// breaks as spaces and trimmed, and says so, and that it was normalized
/// when it was. Without a name it asks for one in a field that starts with
/// the current name.
async fn name_session(context: &mut Context, argument: &str) -> Outcome {
    let wanted = if argument.is_empty() {
        let current = context.session.session_name().unwrap_or_default();
        let answer = context
            .ask(DialogKind::Field(Box::new(FieldDialog {
                title: "Session name".into(),
                prompt: "Name this session".into(),
                secret: false,
                initial: current,
                error: None,
                ..Default::default()
            })))
            .await;
        let DialogAnswer::Entered(text) = answer else {
            return Err(CANCELLED.into());
        };
        text.expose().to_owned()
    } else {
        argument.to_owned()
    };
    if wanted.trim().is_empty() {
        return Err("Usage: /name <name>; your draft is kept.".into());
    }
    let named = context.session.set_session_name(&wanted).await?;
    let shown = named.clone().unwrap_or_else(|| wanted.trim().to_owned());
    let mut note = format!("Session name set: {shown}");
    if named.as_deref() != Some(wanted.as_str()) {
        note.push_str(&format!(
            " (normalized from {})",
            serde_json::Value::String(wanted)
        ));
    }
    Ok(Done::Note(note))
}

fn factory(context: &Context) -> Result<SessionFactory, String> {
    context
        .factory
        .clone()
        .ok_or_else(|| "This session cannot be replaced here; your draft is kept.".into())
}

/// `/new`, Pi's `handleClearCommand` and `AgentSessionRuntime.newSession`:
/// a new session in the same directory, saved where this one is (or in
/// memory under `--no-session`), with this session's model and thinking
/// level. The driver commits it ([`Done::Replace`]).
async fn new_session(context: &Context) -> Outcome {
    let factory = factory(context)?;
    let replacement = factory
        .replace(&context.session, SessionTarget::New)
        .await
        .map_err(|error| format!("Could not start a new session: {error}; your draft is kept."))?;
    if context.signal.aborted() {
        replacement.session.shutdown().await;
        return Err(CANCELLED.into());
    }
    Ok(Done::Replace {
        replacement: Box::new(replacement),
        note: "New session started".into(),
        draft: None,
    })
}

/// How long ago `ms` was, from `now`, as the session picker writes ages:
/// `now`, `5m`, `3h`, `2d`.
fn age(ms: i64, now: i64) -> String {
    let minutes = (now.saturating_sub(ms) / 60_000).max(0);
    if minutes < 1 {
        "now".into()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if minutes < 60 * 24 {
        format!("{}h ago", minutes / 60)
    } else {
        format!("{}d ago", minutes / (60 * 24))
    }
}

/// The first block of eight hex digits of a session id, which tells
/// sessions apart in the picker, or the id.
fn short_id(id: &str) -> &str {
    let bytes = id.as_bytes();
    (0..bytes.len().saturating_sub(7))
        .find(|&start| bytes[start..start + 8].iter().all(u8::is_ascii_hexdigit))
        .and_then(|start| id.get(start..start + 8))
        .unwrap_or(id)
}

/// The sessions `/resume` offers: this directory's, in the running
/// session's session directory, newest first. Blocking.
fn list_sessions(
    cwd: &str,
    place: &std::path::Path,
) -> Result<Vec<bake_coding_agent::session::SessionInfo>, String> {
    let wanted = bake_coding_agent::session::paths::resolve_path_string(cwd);
    SessionManager::list(cwd, Some(place), None, None)
        .map(|sessions| {
            sessions
                .into_iter()
                .filter(|info| {
                    bake_coding_agent::session::paths::resolve_path_string(&info.cwd) == wanted
                })
                .collect()
        })
        .map_err(|error| format!("Could not list sessions: {error}"))
}

/// `/resume`'s search: Pi's session search over the listed sessions, each
/// one's text prepared once when the sheet opens. It reads nothing and
/// writes nothing.
struct ResumeSearch(SessionSearchIndex);

impl SessionFilter for ResumeSearch {
    fn search(&self, query: &str, order: SearchOrder, named_only: bool) -> SearchResult {
        let sort = match order {
            SearchOrder::Recent => SortMode::Recent,
            SearchOrder::Relevance => SortMode::Relevance,
        };
        let name = if named_only {
            NameFilter::Named
        } else {
            NameFilter::All
        };
        let found = self.0.search(query, sort, name);
        SearchResult {
            rows: found.indexes,
            error: found.error.map(|error| match error {
                QueryError::EmptyRegex => SearchError::EmptyRegex,
                QueryError::InvalidRegex(reason) => SearchError::InvalidRegex(reason),
            }),
        }
    }
}

/// `/resume`, Pi's `showSessionSelector` and `handleResumeSession`, laid
/// out as Bake's session picker: this directory's saved sessions,
/// newest first, each by its name or first message, with its age and short
/// id, and its first message under the list while selected; the running
/// session is marked current, wherever the selection is. Typing searches
/// as Pi's session selector does ([`ResumeSearch`]): fuzzy words, quoted
/// phrases, and `re:` patterns over each session's id, name, every user
/// and assistant message, and directory, with Ctrl+S switching between
/// recent and relevance order and Ctrl+N showing only named sessions. The
/// answer names a session id; its file is looked up again in a fresh
/// listing and opened only when it still holds that id, so neither a label
/// nor a stale path decides what opens. The driver commits it
/// ([`Done::Replace`]).
async fn resume(context: &mut Context) -> Outcome {
    let factory = factory(context)?;
    let (place, persisted) = context.session.session_place();
    if !persisted {
        return Err(
            "This session is not saved (--no-session), so there are no sessions to resume; your draft is kept."
                .into(),
        );
    }
    let cwd = context.session.cwd();
    let current = context.session.session_id();
    let (listed, index) = {
        let (cwd, place) = (cwd.clone(), place.clone());
        tokio::task::spawn_blocking(move || {
            list_sessions(&cwd, &place).map(|listed| {
                let index = SessionSearchIndex::new(&listed);
                (listed, index)
            })
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let others = listed.iter().filter(|info| info.id != current).count();
    if others == 0 {
        return Err("No other saved session in this directory; your draft is kept.".into());
    }
    let now = bake_ai::now_ms();
    let items: Vec<ListItem> = listed
        .iter()
        .map(|info| {
            let first = info
                .first_message
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let label = info
                .name
                .clone()
                .or_else(|| (!first.is_empty()).then(|| first.clone()))
                .unwrap_or_else(|| "Untitled session".to_owned());
            ListItem {
                value: info.id.clone(),
                label,
                detail: Some(format!(
                    "{} · {}",
                    age(info.modified_ms, now),
                    short_id(&info.id)
                )),
                group: None,
                section: None,
                facts: vec![format!(
                    "{} msg{}",
                    info.message_count,
                    if info.message_count == 1 { "" } else { "s" }
                )],
                about: Some(if info.name.is_some() {
                    first
                } else {
                    info.id.clone()
                }),
            }
        })
        .collect();
    let current_index = listed.iter().position(|info| info.id == current);
    let title = format!("Resume session · {} saved here", listed.len());
    // The index holds what the search needs; the listing's own copy of
    // every message's text is not kept while the sheet is open.
    drop(listed);
    let answer = context
        .ask(DialogKind::List(ListDialog {
            title,
            items,
            current: current_index,
            selected: None,
            filterable: true,
            saves_default: false,
            note: None,
            search: Some(SessionSearch::new(ResumeSearch(index))),
        }))
        .await;
    let DialogAnswer::Chose { value: id, .. } = answer else {
        return Err(CANCELLED.into());
    };
    if id == current {
        return Ok(Done::Note("Already in this session".into()));
    }
    let path = {
        let (cwd, place, id) = (cwd.clone(), place.clone(), id.clone());
        tokio::task::spawn_blocking(move || {
            list_sessions(&cwd, &place).map(|sessions| {
                sessions
                    .into_iter()
                    .filter(|info| info.id == id)
                    .map(|info| info.path)
                    .collect::<Vec<_>>()
            })
        })
        .await
        .map_err(|error| error.to_string())??
    };
    // An id is what was chosen, so it must name one file: two copies of a
    // session share its id, and which one opens is not for the list to say.
    let path = match <[_; 1]>::try_from(path) {
        Ok([path]) => path,
        Err(paths) if paths.is_empty() => {
            return Err(format!(
                "Session {} is no longer listed here; your draft is kept.",
                short_id(&id)
            ));
        }
        Err(paths) => {
            return Err(format!(
                "{} session files hold session {id}; resume one with --session <path>. Your draft is kept.",
                paths.len()
            ));
        }
    };
    let replacement = factory
        .replace(&context.session, SessionTarget::Open { path, id })
        .await
        .map_err(|error| format!("Could not resume the session: {error}; your draft is kept."))?;
    if context.signal.aborted() {
        replacement.session.shutdown().await;
        return Err(CANCELLED.into());
    }
    // Holds the built replacement past the check above, for tests of the
    // driver's commit boundary.
    #[cfg(test)]
    if let Some(gate) = &context.commit_gate {
        let _ = gate.reached.send(());
        gate.release.wait(&context.signal).await;
    }
    let name = replacement
        .session
        .session_name()
        .unwrap_or_else(|| short_id(&replacement.session.session_id()).to_owned());
    Ok(Done::Replace {
        replacement: Box::new(replacement),
        note: format!("Resumed session {name}"),
        draft: None,
    })
}

/// `/tree`, Pi's `showTreeSelector`: the session's tree as one sheet
/// ([`super::tree::tree_rows`]), the leaf marked current. Choosing the leaf
/// changes nothing. Choosing another entry asks Pi's "Summarize branch?"
/// ([`branch_summary_prompt`]) unless `branchSummary.skipPrompt` is set:
/// no summary, a summary, or one with custom instructions
/// ([`branch_summary_instructions`]); Esc there goes back to the sheet, and
/// Esc in the instructions back to the choices. The leaf then moves within
/// the same file ([`AgentSession::navigate_tree`]): a user message's
/// parent, with the message back in the draft to edit and send, or the
/// entry itself. Without a summary no model request is sent and the
/// branch left stays in the file unsummarized; with one, the summary runs
/// as the session's work ([`navigate`]), and a cancelled summary reopens
/// the sheet at the chosen entry, as Pi's does.
async fn tree(context: &mut Context) -> Outcome {
    let mut chosen: Option<String> = None;
    loop {
        let session = Arc::clone(&context.session);
        let (tree, leaf) = tokio::task::spawn_blocking(move || session.session_tree())
            .await
            .map_err(|error| error.to_string())?;
        if tree.nodes.is_empty() {
            return Err("No entries in session; your draft is kept.".into());
        }
        let rows = super::tree::tree_rows(&tree, leaf.as_deref());
        if rows.items.is_empty() {
            return Err("No messages to navigate to yet; your draft is kept.".into());
        }
        let shown = rows.items.len();
        // Pi's `showTreeSelector(entryId)`: back at the entry chosen before.
        let selected = chosen
            .as_deref()
            .and_then(|id| rows.items.iter().position(|item| item.value == id))
            .or(rows.selected);
        let answer = context
            .ask(DialogKind::List(ListDialog {
                title: format!("Session tree · {shown} entr{}", if shown == 1 { "y" } else { "ies" }),
                items: rows.items,
                current: rows.current,
                selected,
                filterable: true,
                saves_default: false,
                note: Some(
                    "Continue from an earlier point in this session; • marks the current path. A user message goes back into the draft."
                        .into(),
                ),
                search: None,
            }))
            .await;
        let DialogAnswer::Chose { value: id, .. } = answer else {
            return Err(CANCELLED.into());
        };
        if context.session.leaf_id().as_deref() == Some(id.as_str()) {
            return Ok(Done::Note("Already at this point".into()));
        }
        let options = if context.session.settings().branch_summary_skip_prompt {
            TreeNavigationOptions::default()
        } else {
            match summary_choice(context).await {
                Some(options) => options,
                None => {
                    chosen = Some(id);
                    continue;
                }
            }
        };
        // Holds the choice before the session's commit boundary, for tests.
        #[cfg(test)]
        if let Some(gate) = &context.commit_gate {
            let _ = gate.reached.send(());
            gate.release.wait(&context.signal).await;
        }
        let navigated = match navigate(context, &id, options).await {
            Ok(navigated) => navigated,
            Err(error) if error == BRANCH_SUMMARY_CANCELLED && !context.signal.aborted() => {
                (context.send)(RuntimeUpdate::Commit(vec![Row::branch_summary_cancelled()]));
                chosen = Some(id);
                continue;
            }
            Err(error) if error == NAVIGATION_CANCELLED || error == BRANCH_SUMMARY_CANCELLED => {
                return Err(CANCELLED.to_owned());
            }
            Err(error) => return Err(format!("{error} Your draft is kept.")),
        };
        if !navigated.moved {
            return Ok(Done::Note("Already at this point".into()));
        }
        return Ok(Done::Navigated {
            note: "Navigated to selected point".into(),
            draft: navigated.editor_text.filter(|text| !text.trim().is_empty()),
        });
    }
}

/// Pi's branch-summary prompt of `showTreeSelector`: the navigation's
/// options, or `None` when Esc goes back to the tree. Esc in the custom
/// instructions goes back to the choices. Esc on these dialogs does not
/// cancel the command ([`Context::ask_back`]).
async fn summary_choice(context: &mut Context) -> Option<TreeNavigationOptions> {
    loop {
        let answer = context
            .ask_back(DialogKind::List(branch_summary_prompt()))
            .await;
        let DialogAnswer::Chose { value, .. } = answer else {
            return None;
        };
        match BranchSummaryChoice::from_value(&value)? {
            BranchSummaryChoice::None => return Some(TreeNavigationOptions::default()),
            BranchSummaryChoice::Summarize => {
                return Some(TreeNavigationOptions {
                    summarize: true,
                    ..TreeNavigationOptions::default()
                });
            }
            BranchSummaryChoice::Custom => {
                let answer = context
                    .ask_back(DialogKind::Field(Box::new(branch_summary_instructions())))
                    .await;
                if let DialogAnswer::Entered(text) = answer {
                    return Some(TreeNavigationOptions {
                        summarize: true,
                        custom_instructions: Some(text.expose().to_owned()),
                        ..TreeNavigationOptions::default()
                    });
                }
                if context.signal.aborted() {
                    return None;
                }
            }
        }
    }
}

/// Moves the leaf to `id` with `options` ([`AgentSession::navigate_tree`]).
/// The session checks the command's signal again under its lock, right
/// before the leaf moves, so an Esc taken before then moves nothing.
///
/// A summary runs as the session's work, as Pi's
/// `BranchSummaryStatusIndicator` shows it: the dialog closes, the bar
/// shows a turn summarizing the branch, and Esc there cancels the summary
/// through [`Context::work`], as Pi's `abortBranchSummary` does; so does
/// the command's own cancel.
async fn navigate(
    context: &Context,
    id: &str,
    options: TreeNavigationOptions,
) -> Result<TreeNavigation, String> {
    if !options.summarize {
        return context
            .session
            .navigate_tree(id, options, Some(context.signal.clone()))
            .await;
    }
    (context.send)(RuntimeUpdate::Dialog(None));
    context.shown.store(0, std::sync::atomic::Ordering::SeqCst);
    let work = AbortController::new();
    // The navigation runs as its own task, which can pass its commit
    // boundary before the select below sees a cancel taken already.
    if context.signal.aborted() {
        work.abort();
    }
    *lock_work(&context.work) = Some(work.clone());
    (context.send)(RuntimeUpdate::TurnStarted {
        seed: format!("{}-tree-{id}", context.session.session_id()),
    });
    (context.send)(RuntimeUpdate::summarizing_branch());
    let navigation = context
        .session
        .navigate_tree(id, options, Some(work.signal()));
    tokio::pin!(navigation);
    let result = tokio::select! {
        biased;
        result = &mut navigation => result,
        () = context.signal.cancelled() => {
            work.abort();
            navigation.await
        }
    };
    *lock_work(&context.work) = None;
    (context.send)(RuntimeUpdate::TurnEnded(match &result {
        Ok(_) => TurnOutcome::Completed,
        Err(error) if error == BRANCH_SUMMARY_CANCELLED || error == NAVIGATION_CANCELLED => {
            TurnOutcome::Interrupted
        }
        Err(_) => TurnOutcome::Failed,
    }));
    result
}

fn lock_work(
    work: &std::sync::Mutex<Option<AbortController>>,
) -> std::sync::MutexGuard<'_, Option<AbortController>> {
    work.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `/compact [instructions]`, Pi's `handleCompactCommand` with an idle-only
/// [`AgentSession::compact_when_idle`]: the command's abort signal, which
/// Esc fires, cancels it until its entry is written. A refusal, a cancel,
/// or an error keeps the draft; only the session's own cancellation reads
/// as [`CANCELLED`], so a failed write followed by a late Esc is reported
/// as the failure. A cancel that came after the entry was written is
/// reported with the success.
async fn compact(context: &Context, argument: &str) -> Outcome {
    use bake_coding_agent::agent_session::{
        COMPACTION_CANCELLED, COMPACTION_WHILE_BUSY, COMPACTION_WHILE_STREAMING,
    };
    let instructions = (!argument.is_empty()).then_some(argument);
    match context
        .session
        .compact_when_idle(instructions, context.signal.clone())
        .await
    {
        Ok(result) => {
            let mut row = super::projection::compacted_row(
                super::projection::compaction_title(
                    bake_coding_agent::agent_session::CompactionReason::Manual,
                ),
                &result,
            );
            if context.signal.aborted()
                && let Row::Compacted(mark) = &mut row
            {
                mark.notes
                    .push("It was saved before the cancel arrived.".into());
            }
            Ok(Done::Compacted { row })
        }
        Err(error) if error == COMPACTION_CANCELLED => Err(CANCELLED.into()),
        Err(error) if error == COMPACTION_WHILE_STREAMING || error == COMPACTION_WHILE_BUSY => {
            Err(format!("{error} Your draft is kept."))
        }
        Err(error) => Err(format!("Compaction failed: {error} Your draft is kept.")),
    }
}

/// `/fork`, Pi's `showUserMessageSelector` and runtime `fork`: the
/// session's user messages ([`super::tree::fork_rows`]), the latest
/// selected. Choosing one builds a new session holding the path up to
/// that message ([`SessionFactory::fork`]), in the same session directory
/// (in memory under `--no-session`), with this session's file named as its
/// parent and left as it is; the message goes back into the draft. The
/// driver commits it ([`Done::Replace`]).
async fn fork(context: &mut Context) -> Outcome {
    let factory = factory(context)?;
    let session = Arc::clone(&context.session);
    let points = tokio::task::spawn_blocking(move || session.user_messages_for_forking())
        .await
        .map_err(|error| error.to_string())?;
    if points.is_empty() {
        return Err("No messages to fork from; your draft is kept.".into());
    }
    let items = super::tree::fork_rows(&points);
    let answer = context
        .ask(DialogKind::List(ListDialog {
            title: "Fork from message".into(),
            selected: items.len().checked_sub(1),
            items,
            current: None,
            filterable: true,
            saves_default: false,
            note: Some(
                "Copies the path up to the chosen message into a new session; the message goes back into the draft."
                    .into(),
            ),
            search: None,
        }))
        .await;
    let DialogAnswer::Chose { value: id, .. } = answer else {
        return Err(CANCELLED.into());
    };
    let (replacement, selected) =
        build_fork(context, &factory, &id, ForkPosition::Before, "fork").await?;
    Ok(Done::Replace {
        replacement: Box::new(replacement),
        note: "Forked to new session".into(),
        draft: selected.filter(|text| !text.trim().is_empty()),
    })
}

/// `/clone`, Pi's `handleCloneCommand`: a new session holding the path up
/// to and including the current leaf ([`SessionFactory::fork`] at
/// [`ForkPosition::At`]), in the same session directory (in memory under
/// `--no-session`), with this session's file named as its parent and left
/// as it is. The driver commits it ([`Done::Replace`]); with no leaf there
/// is nothing to copy.
async fn clone_session(context: &Context) -> Outcome {
    let factory = factory(context)?;
    let Some(leaf) = context.session.leaf_id() else {
        return Ok(Done::Note("Nothing to clone yet".into()));
    };
    let (replacement, _) = build_fork(context, &factory, &leaf, ForkPosition::At, "clone").await?;
    Ok(Done::Replace {
        replacement: Box::new(replacement),
        note: "Cloned to new session".into(),
        draft: None,
    })
}

/// Builds the replacement `/fork` and `/clone` commit, forked at
/// `entry_id` in `position`, and holds it at the test commit gate; a
/// cancel before or after the build leaves nothing running. `verb` names
/// the command in a failure.
async fn build_fork(
    context: &Context,
    factory: &SessionFactory,
    entry_id: &str,
    position: ForkPosition,
    verb: &str,
) -> Result<(Replacement, Option<String>), String> {
    if context.signal.aborted() {
        return Err(CANCELLED.into());
    }
    let (replacement, selected) = factory
        .fork(&context.session, entry_id, position)
        .await
        .map_err(|error| format!("Could not {verb} the session: {error}; your draft is kept."))?;
    if context.signal.aborted() {
        replacement.session.shutdown().await;
        return Err(CANCELLED.into());
    }
    #[cfg(test)]
    if let Some(gate) = &context.commit_gate {
        let _ = gate.reached.send(());
        gate.release.wait(&context.signal).await;
    }
    Ok((replacement, selected))
}

const LOGIN_KEEP_KEY_PLACEHOLDER: &str = "Enter to keep the key · or paste another";

async fn login(context: &mut Context) -> Outcome {
    let account = context.account()?;
    let (account, saved, manual) = {
        let account = account.clone();
        tokio::task::spawn_blocking(move || {
            let saved = account.saved_base_url();
            let manual = account.manual_override();
            (account, saved, manual)
        })
        .await
        .map_err(|error| error.to_string())?
    };
    if manual {
        return Err(
            "models.json configures the cliproxyapi provider; edit it there, or remove it to sign in here."
                .into(),
        );
    }
    let signal = context.signal.clone();
    let asker = context.asker();
    let checked = {
        check_cli_proxy_login(
            saved.as_deref(),
            |prompt: LoginPrompt| {
                let secret = prompt.kind == LoginPromptKind::Secret;
                let last = prompt.step.index == prompt.step.count;
                // A secret is never sent back to the view: a retried key
                // step starts empty, and when a key is already held from
                // before an address retry, Enter reuses it. The address
                // step starts with what was typed, for a retry to correct,
                // and otherwise empty, with the address an empty answer
                // uses as its placeholder.
                let initial = if secret {
                    String::new()
                } else {
                    prompt.initial.clone().unwrap_or_default()
                };
                let placeholder = if secret {
                    Some(if prompt.initial.is_some() {
                        LOGIN_KEEP_KEY_PLACEHOLDER.to_owned()
                    } else {
                        copy::LOGIN_KEY_PLACEHOLDER.to_owned()
                    })
                } else {
                    prompt
                        .fallback
                        .as_deref()
                        .map(|url| copy::LOGIN_URL_PLACEHOLDER.replace("{url}", url))
                };
                // The label above the field, its step at the title's
                // right, and the hint below it; the key field says what to
                // paste, that Enter signs in, and what its check waits on.
                let kind = DialogKind::Field(Box::new(FieldDialog {
                    title: prompt.title.clone(),
                    prompt: prompt.message.clone(),
                    secret,
                    initial,
                    error: prompt.error.clone(),
                    hint: prompt.hint.clone(),
                    step: Some((prompt.step.index, prompt.step.count)),
                    placeholder,
                    action: last.then(|| copy::LOGIN_SIGN_IN.to_owned()),
                    working: secret.then(|| copy::LOGIN_CHECKING_KEY.to_owned()),
                }));
                let asked = asker.clone().ask(kind, false);
                async move {
                    match asked.await {
                        DialogAnswer::Entered(text) => Ok(text.expose().to_owned()),
                        _ => Err(()),
                    }
                }
            },
            Some(&signal),
            |_host| {},
        )
        .await
    };
    let checked = match checked {
        Ok(checked) => checked,
        Err(ConfigureCliProxyError::Declined(()) | ConfigureCliProxyError::Aborted) => {
            return Err(CANCELLED.into());
        }
        Err(error) => return Err(format!("Sign-in failed: {}", describe(&error))),
    };
    // From here the sign-in is committed or reported, never abandoned: the
    // abort signal is not read again.
    #[cfg(test)]
    if let Some(gate) = &context.commit_gate {
        let _ = gate.reached.send(());
        gate.release.wait(&context.signal).await;
    }
    let runtime = context.session.model_runtime().clone();
    let committed = tokio::task::spawn_blocking(move || {
        let committed = account.commit_login(&checked);
        // Whatever the files now hold reaches the running session.
        let applied = runtime.try_update(|registry| account.apply_to(registry));
        (committed, applied)
    })
    .await
    .map_err(|error| error.to_string())?;
    let (committed, applied) = committed;
    let committed = committed.map_err(|error| format!("Sign-in was not saved: {error}"))?;
    let mut note = format!(
        "Signed in to CLIProxyAPI · {} model{} ready",
        committed.models,
        if committed.models == 1 { "" } else { "s" }
    );
    match applied {
        Ok(Some(warning)) | Err(warning) => note.push_str(&format!(" · {warning}")),
        Ok(None) => {}
    }
    for warning in &committed.warnings {
        note.push_str(&format!(" · {UNSYNCED}: {warning}"));
    }
    // Pi's selector keeps a usable model; without one, the route's first.
    if context.session.check_model_auth().is_err() {
        let first = context
            .session
            .model_runtime()
            .snapshot()
            .available()
            .into_iter()
            .find(|model| model.provider == CLIPROXYAPI_ID);
        if let Some(first) = first {
            let name = model_ref(&first);
            match context.session.set_model(first, false).await {
                Ok(_) => note.push_str(&format!(" · now using {name}")),
                Err(error) => note.push_str(&format!(" · could not switch to {name}: {error}")),
            }
        }
    }
    Ok(Done::Note(note))
}

/// A sign-in failure's text. It names no key: the setup's errors carry
/// none.
fn describe(error: &ConfigureCliProxyError<()>) -> String {
    match error {
        ConfigureCliProxyError::InvalidSavedUrl(error) => {
            format!("the saved address is invalid ({error:?})")
        }
        ConfigureCliProxyError::CredentialRead(reason)
        | ConfigureCliProxyError::CredentialWrite(reason)
        | ConfigureCliProxyError::SettingsWrite(reason) => reason.clone(),
        ConfigureCliProxyError::RollbackFailed {
            settings_error,
            rollback_error,
        } => format!("{settings_error}; {rollback_error}"),
        ConfigureCliProxyError::Aborted | ConfigureCliProxyError::Declined(()) => CANCELLED.into(),
    }
}

async fn logout(context: &Context) -> Outcome {
    let account = context.account()?;
    let runtime = context.session.model_runtime().clone();
    let (out, applied, manual) = tokio::task::spawn_blocking(move || {
        let out = account.logout();
        let applied = runtime.try_update(|registry| account.apply_to(registry));
        (out, applied, account.manual_override())
    })
    .await
    .map_err(|error| error.to_string())?;
    let out = out.map_err(|error| format!("Sign-out failed: {error}"))?;
    let mut note = "Signed out of CLIProxyAPI".to_owned();
    if let Some(error) = &out.key_error {
        note.push_str(&format!(
            " · the key could not be removed from auth.json ({error}), but nothing uses it"
        ));
    }
    if let Err(error) = applied {
        note.push_str(&format!(" · {error}"));
    }
    for warning in &out.warnings {
        note.push_str(&format!(" · may not survive a power loss: {warning}"));
    }
    if manual {
        note.push_str(" · models.json still configures cliproxyapi; that is yours to change");
    }
    if context
        .session
        .model()
        .is_some_and(|model| model.provider == CLIPROXYAPI_ID)
        && context.session.check_model_auth().is_err()
    {
        note.push_str(" · choose another model with /model, or sign in again with /login");
    }
    Ok(Done::Note(note))
}

/// Bake's `cliProxyModelsInUse` for this session: the current model and
/// the new-session default, which a refresh keeps even when the proxy no
/// longer lists them. `bake` has no subagent allow-list.
fn models_in_use(current: Option<&Model>, settings: &Settings) -> Vec<String> {
    in_use(
        current.map(|model| (model.provider.as_str(), model.id.as_str())),
        settings,
    )
}

fn in_use(current: Option<(&str, &str)>, settings: &Settings) -> Vec<String> {
    let default = settings
        .default_provider
        .as_deref()
        .zip(settings.default_model.as_deref());
    let mut ids = cli_proxy_models_in_use(current, default, None);
    if let Some(search_model) = settings.web_search_model.as_deref().map(str::trim)
        && !search_model.is_empty()
    {
        let id = search_model
            .strip_prefix("cliproxyapi/")
            .unwrap_or(search_model);
        if !id.is_empty() && !id.contains('/') && !ids.iter().any(|known| known == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

async fn refresh(context: &Context) -> Outcome {
    let account = context.account()?;
    let keep = models_in_use(
        context.session.model().as_ref(),
        &context.session.settings(),
    );
    let refreshed = refresh_account(
        account,
        context.session.model_runtime().clone(),
        keep,
        Some(context.signal.clone()),
    )
    .await
    .map_err(|error| {
        if context.signal.aborted() {
            CANCELLED.to_owned()
        } else {
            format!("The model list was not refreshed: {error}")
        }
    })?;
    let mut note = match refreshed.outcome {
        RefreshOutcome::NotSignedIn => {
            return Err("There is no CLIProxyAPI sign-in to refresh. Run /login first.".into());
        }
        RefreshOutcome::Disabled(reason) => return Err(disabled_warning(&reason)),
        RefreshOutcome::Unchanged => "The CLIProxyAPI model list is up to date".to_owned(),
        RefreshOutcome::Updated(count) => format!(
            "Refreshed the CLIProxyAPI model list · {count} model{}",
            if count == 1 { "" } else { "s" }
        ),
    };
    for warning in &refreshed.warnings {
        note.push_str(&format!(" · {warning}"));
    }
    for warning in &refreshed.unsynced {
        note.push_str(&format!(" · {UNSYNCED}: {warning}"));
    }
    Ok(Done::Note(note))
}

/// What a note says of a committed write whose directory flush failed.
const UNSYNCED: &str = "may not survive a power loss";

/// The once-per-launch background refresh of the CLIProxyAPI models: only
/// a signed-in account, keeping the models in use (`models_in_use`);
/// bounded by `CATALOG_TIMEOUT`'s fetch and the abort signal. It is quiet,
/// except that a route write it committed but could not flush goes to the
/// transcript through `send`.
pub async fn startup_refresh(
    session: Arc<AgentSession>,
    home: PathBuf,
    signal: AbortSignal,
    send: Arc<dyn Fn(RuntimeUpdate) -> bool + Send + Sync>,
) {
    let keep = models_in_use(session.model().as_ref(), &session.settings());
    let account = CliProxyAccount::new(&home);
    let Ok(refreshed) =
        refresh_account(account, session.model_runtime().clone(), keep, Some(signal)).await
    else {
        return;
    };
    if !refreshed.unsynced.is_empty() {
        let rows = refreshed
            .unsynced
            .iter()
            .map(|warning| {
                Row::Info(format!(
                    "The CLIProxyAPI model list was refreshed but {UNSYNCED}: {warning}"
                ))
            })
            .collect();
        send(RuntimeUpdate::Commit(rows));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bake: `/model` lists each provider as a section and, in it, each lab
    // that makes its models as a group, labs in alphabetical order with
    // unknown ones last, and models in natural order.
    #[test]
    fn model_rows_group_by_provider_then_lab_in_natural_order() {
        let model = |provider: &str, id: &str, name: &str| {
            let mut model = bake_ai::providers::faux::faux_model(id);
            model.provider = provider.into();
            model.name = name.into();
            model
        };
        let models = [
            model("proxy", "gpt-5.10", "GPT-5.10"),
            model("proxy", "claude-opus-4-6", "Claude Opus 4.6"),
            model("proxy", "mystery-1", "mystery-1"),
            model("proxy", "gpt-5.9", "GPT-5.9"),
            model("proxy", "grok-4", "Grok 4"),
            model("local", "qwen3", "Qwen 3"),
            model("proxy", "claude-haiku-4-5", "Claude Haiku 4.5"),
        ];
        let rows: Vec<(String, String, String)> = model_items(&models)
            .into_iter()
            .map(|item| (item.section.unwrap(), item.group.unwrap(), item.label))
            .collect();
        let row = |s: &str, g: &str, l: &str| (s.to_owned(), g.to_owned(), l.to_owned());
        assert_eq!(
            rows,
            [
                row("proxy", "Anthropic", "Claude Haiku 4.5"),
                row("proxy", "Anthropic", "Claude Opus 4.6"),
                row("proxy", "OpenAI", "GPT-5.9"),
                row("proxy", "OpenAI", "GPT-5.10"),
                row("proxy", "xAI", "Grok 4"),
                row("proxy", copy::MODEL_OTHER, "mystery-1"),
                row("local", "Alibaba", "Qwen 3"),
            ]
        );
        let items = model_items(&models);
        assert_eq!(items[0].detail.as_deref(), Some("claude-haiku-4-5"));
        assert_eq!(items[5].detail, None, "an unnamed model's id is its label");
        assert_eq!(items[0].about.as_deref(), Some("proxy/claude-haiku-4-5"));
    }

    #[test]
    fn only_cliproxyapi_is_signed_in_or_out() {
        assert_eq!(refuse_argument("login", ""), None);
        assert_eq!(refuse_argument("login", "CLIProxyAPI"), None);
        assert_eq!(refuse_argument("logout", "cliproxyapi"), None);
        assert_eq!(refuse_argument("logout", "CLIProxyAPI"), None);
        assert_eq!(
            refuse_argument("logout", "openai").as_deref(),
            Some(
                "/logout openai is not available in bake yet; providers other than CLIProxyAPI are planned for a later release, and your draft is kept."
            )
        );
        assert_eq!(
            refuse_argument("login", "anthropic").as_deref(),
            Some(
                "/login anthropic is not available in bake yet; providers other than CLIProxyAPI are planned for a later release, and your draft is kept."
            )
        );
        assert!(refuse_argument("refresh-models", "x").is_some());
        assert_eq!(refuse_argument("model", "faux/faux-1"), None);
    }

    // cliproxyapi.test.ts "keeps the models in use": the current model, the
    // new-session default, and `webSearch.model`, each once, CLIProxyAPI's only.
    #[test]
    fn a_refresh_keeps_the_current_and_default_models() {
        let mut settings = Settings {
            default_provider: Some(CLIPROXYAPI_ID.into()),
            default_model: Some("gpt-default".into()),
            web_search_model: Some("cliproxyapi/claude-haiku-4-5".into()),
            ..Settings::default()
        };
        assert_eq!(
            in_use(Some((CLIPROXYAPI_ID, "gpt-a")), &settings),
            ["gpt-a", "gpt-default", "claude-haiku-4-5"]
        );
        assert_eq!(
            in_use(Some(("faux", "gpt-a")), &settings),
            ["gpt-default", "claude-haiku-4-5"]
        );
        settings.default_provider = Some("faux".into());
        settings.web_search_model = None;
        assert!(in_use(None, &settings).is_empty());
    }

    #[test]
    fn dialog_ids_only_grow_and_end_rather_than_wrap() {
        let ids = std::sync::atomic::AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_dialog_id(&ids), Some(u64::MAX));
        assert_eq!(next_dialog_id(&ids), None);
        assert_eq!(next_dialog_id(&ids), None);
    }

    // Bake: the menu lists exactly the commands this module runs, so no
    // unsupported command is offered.
    #[test]
    fn the_menu_lists_exactly_the_commands_that_run() {
        let mut listed: Vec<&str> = bake_tui_view::completion::LIVE_CATALOG
            .iter()
            .map(|command| command.name)
            .collect();
        let mut run: Vec<&str> = COMMANDS.to_vec();
        listed.sort_unstable();
        run.sort_unstable();
        assert_eq!(listed, run);
    }

    #[test]
    fn helpers_format_as_the_session_picker() {
        assert_eq!(tokens(200_000), "200k");
        assert_eq!(tokens(1_000_000), "1M");
        assert_eq!(tokens(1_500_000), "1.5M");
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(group_digits(12), "12");
        assert_eq!(short_id("01a13e27-6d7f-7128"), "01a13e27");
        assert_eq!(short_id("custom.id"), "custom.id");
        assert_eq!(short_id("é"), "é");
        assert_eq!(age(0, 30_000), "now");
        assert_eq!(age(0, 5 * 60_000), "5m ago");
        assert_eq!(age(0, 3 * 3_600_000), "3h ago");
        assert_eq!(age(0, 49 * 3_600_000), "2d ago");
    }

    #[test]
    fn commands_parse_with_their_argument() {
        assert_eq!(parse("/model faux-2"), Some(("model", "faux-2".into())));
        assert_eq!(parse(" /login "), Some(("login", String::new())));
        assert_eq!(
            parse("/refresh-models"),
            Some(("refresh-models", String::new()))
        );
        assert_eq!(parse("/models"), None);
        assert_eq!(parse("model"), None);
        assert_eq!(
            parse("/bug the edit  failed "),
            Some(("bug", "the edit  failed".into()))
        );
        assert_eq!(parse("/share"), Some(("share", String::new())));
        assert_eq!(parse("/changelog"), Some(("changelog", String::new())));
    }

    // Pi v1.3.0 `slash-commands.ts`: `/share` and `/changelog` take no
    // argument and `/bug` an optional description; `/share` and `/bug` wait
    // for an idle session, and `/changelog` opens no dialog.
    #[test]
    fn share_bug_and_changelog_take_pi_s_arguments() {
        assert!(refuse_argument("share", "now").is_some());
        assert!(refuse_argument("changelog", "0.4").is_some());
        assert_eq!(refuse_argument("bug", "it broke"), None);
        assert_eq!(refuse_argument("bug", ""), None);
        assert_eq!(IDLE, ["share", "bug"]);
        assert!(NO_DIALOG.contains(&"changelog"));
        for name in ["share", "bug", "changelog"] {
            assert!(!TRANSITIONS.contains(&name));
        }
        let bug = bake_tui_view::completion::LIVE_CATALOG
            .iter()
            .find(|command| command.name == "bug")
            .expect("listed");
        assert!(!bake_tui_view::completion::requires_input(bug));
    }

    #[test]
    fn session_command_accepts_only_empty_or_context() {
        assert_eq!(refuse_argument("session", ""), None);
        assert_eq!(refuse_argument("session", "context"), None);
        assert_eq!(refuse_argument("session", "CONTEXT"), None);
        assert_eq!(
            refuse_argument("session", "other").as_deref(),
            Some("Usage: /session [context]; your draft is kept.")
        );
        assert_eq!(
            refuse_argument("session", "context extra").as_deref(),
            Some("Usage: /session [context]; your draft is kept.")
        );
        assert_eq!(
            parse("/session context"),
            Some(("session", "context".into()))
        );
    }

    #[test]
    fn session_context_dialog_formats_sections_schemas_and_distinct_tool_lists() {
        let report = SessionContextReport {
            sections: vec![
                ("base".into(), 1200),
                ("\x1b[31mproject\u{202e}ctx\u{200b}".into(), 350),
            ],
            direct_tools: vec!["bash".into(), "codemode".into(), "read\t\tfile\n".into()],
            codemode_tools: vec!["bash".into(), "read".into()],
            inactive_tools: vec![],
            tool_schema_tokens: 2400,
        };
        let dialog = session_context_dialog(&report);
        assert_eq!(dialog.title, "Session context");
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("System prompt (estimated)".into()))
        );
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "base".into(),
            value: "~1,200 tok".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "\\u{1b}[31mproject\\u{202e}ctx\\u{200b}".into(),
            value: "~350 tok".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Total".into(),
            value: "~1,550 tok".into(),
        }));
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("Direct tool schemas (estimated)".into()))
        );
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Schemas".into(),
            value: "~2,400 tok".into(),
        }));
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("Active direct tools (3)".into()))
        );
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Tools".into(),
            value: "bash, codemode, read file\\u{a}".into(),
        }));
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("Codemode callable (2)".into()))
        );
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Tools".into(),
            value: "bash, read".into(),
        }));
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("Registered inactive (0)".into()))
        );
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Tools".into(),
            value: "none".into(),
        }));
        assert!(dialog.lines.iter().any(|line| matches!(
            line,
            InfoLine::Field { value, .. } if value.contains("not exact provider billing")
        )));
        assert!(dialog.lines.iter().any(|line| matches!(
            line,
            InfoLine::Field { value, .. } if value.contains("not all optional tools")
        )));
        assert_eq!(plain_safe_name("   \t  "), "(unnamed)");
    }

    #[test]
    fn session_context_dialog_renders_and_scrolls_on_narrow_screen_with_long_lists() {
        use bake_tui_view::activity::Tones;
        use bake_tui_view::frame::FrameStyle;
        use bake_tui_view::keys::{Key, KeyInput};
        use bake_tui_view::state::{Msg, State, update};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let report = SessionContextReport {
            sections: vec![("base".into(), 1000), ("tools".into(), 400)],
            direct_tools: (0..30).map(|i| format!("mcp_tool_{i:02}")).collect(),
            codemode_tools: (0..20).map(|i| format!("nested_tool_{i:02}")).collect(),
            inactive_tools: (0..10).map(|i| format!("inactive_tool_{i:02}")).collect(),
            tool_schema_tokens: 4500,
        };
        let mut state = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut state,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 1,
                kind: DialogKind::Info(session_context_dialog(&report)),
            }))),
        );

        let mut terminal = Terminal::new(TestBackend::new(40, 16)).expect("terminal");
        terminal
            .draw(|frame| bake_tui_view::render::render(&mut state, frame))
            .expect("draw");
        if let Some(token) = state.approval_drawn() {
            update(&mut state, Msg::ApprovalArmed(token));
        }
        terminal
            .draw(|frame| bake_tui_view::render::render(&mut state, frame))
            .expect("draw armed");
        let buffer = terminal.backend().buffer().clone();
        let text: String = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Session context"), "{text}");
        assert!(text.contains("System prompt (estimated)"), "{text}");
        assert!(text.contains("~1,400 tok"), "{text}");
        assert!(
            text.contains("1-"),
            "long list on narrow screen should show scroll window:\n{text}"
        );

        let before = state.dialog.as_ref().expect("dialog").top;
        update(&mut state, Msg::Key(KeyInput::plain(Key::Down)));
        let after = state.dialog.as_ref().expect("dialog").top;
        assert!(after > before, "Down should scroll the bounded InfoDialog");
    }

    #[test]
    fn mcp_command_accepts_no_arguments() {
        assert_eq!(parse("/mcp"), Some(("mcp", String::new())));
        assert_eq!(parse(" /mcp "), Some(("mcp", String::new())));
        assert_eq!(refuse_argument("mcp", ""), None);
        assert_eq!(
            refuse_argument("mcp", "status").as_deref(),
            Some("/mcp takes no argument; your draft is kept.")
        );
    }

    #[test]
    fn mcp_dialog_shows_empty_state_with_config_pointer() {
        let dialog = mcp_dialog(&[], true);
        assert_eq!(dialog.title, "MCP servers");
        assert!(
            dialog
                .lines
                .contains(&InfoLine::Heading("No MCP servers configured".into()))
        );
        assert!(dialog.lines.iter().any(|line| matches!(
            line,
            InfoLine::Field { value, .. }
                if value.contains("mcp.json") && value.contains("bake docs mcp")
        )));
    }

    #[test]
    fn mcp_dialog_formats_servers_and_sanitizes_untrusted_fields() {
        let reports = vec![
            McpServerReport {
                name: "mongo\x1b[31m\u{202e}".into(),
                state: McpServerState::Connected {
                    tools: 5,
                    generation: 1,
                    refresh_error: None,
                },
                transport: "http",
                configured_protocol: McpProtocolMode::Auto,
                protocol_version: Some("2025-11-25".into()),
                exposure: McpExposure::Direct,
                trust_read_only: true,
                direct_tools: 3,
                codemode_only_tools: 2,
                has_resources: true,
                non_declarable_tools: vec!["$vectorSearch".into(), "bad\x07\ntool".into()],
            },
            McpServerReport {
                name: "stateless".into(),
                state: McpServerState::Connected {
                    tools: 4,
                    generation: 2,
                    refresh_error: Some("SECRET_STDERR_LINE".into()),
                },
                transport: "stdio",
                configured_protocol: McpProtocolMode::Stateless2026_07_28,
                protocol_version: Some("2026-07-28".into()),
                exposure: McpExposure::Codemode,
                trust_read_only: false,
                direct_tools: 0,
                codemode_only_tools: 4,
                has_resources: false,
                non_declarable_tools: vec![],
            },
            McpServerReport {
                name: "oauth-srv".into(),
                state: McpServerState::Failed {
                    error: format!("SECRET_HEADER_LEAK; {OAUTH_DEFERRED}"),
                },
                transport: "http",
                configured_protocol: McpProtocolMode::Auto,
                protocol_version: None,
                exposure: McpExposure::Direct,
                trust_read_only: false,
                direct_tools: 0,
                codemode_only_tools: 0,
                has_resources: false,
                non_declarable_tools: vec![],
            },
            McpServerReport {
                name: "refused-srv".into(),
                state: McpServerState::Refused {
                    reason: "PRIVATE_POLICY_DETAIL".into(),
                },
                transport: "stdio",
                configured_protocol: McpProtocolMode::Stateless2026_07_28,
                protocol_version: None,
                exposure: McpExposure::Hidden,
                trust_read_only: false,
                direct_tools: 0,
                codemode_only_tools: 0,
                has_resources: false,
                non_declarable_tools: vec![],
            },
        ];

        let dialog = mcp_dialog(&reports, true);
        assert_eq!(dialog.title, "MCP servers");
        assert!(dialog.lines.contains(&InfoLine::Heading(
            "mongo\\u{1b}[31m\\u{202e} · connected".into()
        )));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Transport".into(),
            value: "http".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Protocol".into(),
            value: "2025-11-25".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Exposure".into(),
            value: "direct, trustReadOnly".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Tools".into(),
            value: "3 direct, 2 codemode-only".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Resources".into(),
            value: "yes".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Note".into(),
            value: "Non-declarable input schemas ($vectorSearch, bad\\u{7}\\u{a}tool); routed to codemode.".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Heading(
            "stateless · connected (refresh failed)".into()
        )));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Protocol".into(),
            value: "2026-07-28 (forced)".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Tools".into(),
            value: "4 codemode-only".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Status".into(),
            value: "Tool refresh failed; using previous tool list.".into(),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Status".into(),
            value: format!("{OAUTH_DEFERRED}."),
        }));
        assert!(dialog.lines.contains(&InfoLine::Field {
            label: "Status".into(),
            value: "Server was refused by policy or configuration check.".into(),
        }));

        // Never leak raw stderr, headers, or refusal details.
        let rendered_values: String = dialog
            .lines
            .iter()
            .filter_map(|line| match line {
                InfoLine::Heading(text) => Some(text.as_str()),
                InfoLine::Field { value, .. } => Some(value.as_str()),
                InfoLine::Blank => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered_values.contains("SECRET_STDERR_LINE"));
        assert!(!rendered_values.contains("SECRET_HEADER_LEAK"));
        assert!(!rendered_values.contains("PRIVATE_POLICY_DETAIL"));

        // With codemode off, non-declarable tools note states they are omitted.
        let dialog_no_codemode = mcp_dialog(&reports[..1], false);
        assert!(dialog_no_codemode.lines.contains(&InfoLine::Field {
            label: "Note".into(),
            value: "Non-declarable input schemas ($vectorSearch, bad\\u{7}\\u{a}tool); omitted while codemode is off.".into(),
        }));
        assert_eq!(mcp_tools_summary(0, 0), "none");
        assert_eq!(mcp_tools_summary(4, 0), "4 direct");
    }

    #[test]
    fn mcp_dialog_renders_and_scrolls_on_narrow_screen() {
        use bake_tui_view::activity::Tones;
        use bake_tui_view::frame::FrameStyle;
        use bake_tui_view::keys::{Key, KeyInput};
        use bake_tui_view::state::{Msg, State, update};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let reports: Vec<McpServerReport> = (0..6)
            .map(|i| McpServerReport {
                name: format!("server-{i:02}"),
                state: McpServerState::Connected {
                    tools: 3,
                    generation: 1,
                    refresh_error: None,
                },
                transport: if i % 2 == 0 { "stdio" } else { "http" },
                configured_protocol: McpProtocolMode::Auto,
                protocol_version: Some("2026-07-28".into()),
                exposure: McpExposure::Direct,
                trust_read_only: false,
                direct_tools: 2,
                codemode_only_tools: 1,
                has_resources: true,
                non_declarable_tools: vec![format!("tool_{i:02}")],
            })
            .collect();

        let mut state = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut state,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 1,
                kind: DialogKind::Info(mcp_dialog(&reports, true)),
            }))),
        );

        let mut terminal = Terminal::new(TestBackend::new(40, 16)).expect("terminal");
        terminal
            .draw(|frame| bake_tui_view::render::render(&mut state, frame))
            .expect("draw");
        if let Some(token) = state.approval_drawn() {
            update(&mut state, Msg::ApprovalArmed(token));
        }
        terminal
            .draw(|frame| bake_tui_view::render::render(&mut state, frame))
            .expect("draw armed");
        let buffer = terminal.backend().buffer().clone();
        let text: String = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("MCP servers"), "{text}");
        assert!(text.contains("server-00"), "{text}");
        assert!(
            text.contains("1-"),
            "long server list on narrow screen should show scroll window:\n{text}"
        );

        let before = state.dialog.as_ref().expect("dialog").top;
        update(&mut state, Msg::Key(KeyInput::plain(Key::Down)));
        let after = state.dialog.as_ref().expect("dialog").top;
        assert!(after > before, "Down should scroll the bounded InfoDialog");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        #[test]
        fn plain_safe_name_escapes_controls_and_hidden_chars(raw in ".*") {
            let safe = plain_safe_name(&raw);
            let has_hidden = safe.chars().any(|c| {
                matches!(
                    c,
                    '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}'..='\u{2069}'
                        | '\u{feff}'
                )
            });
            proptest::prop_assert!(!safe.is_empty());
            proptest::prop_assert!(!safe.chars().any(char::is_control));
            proptest::prop_assert!(!has_hidden);
            proptest::prop_assert_eq!(safe.as_str(), safe.trim());
            proptest::prop_assert!(!safe.contains("  "));
        }
    }
}
