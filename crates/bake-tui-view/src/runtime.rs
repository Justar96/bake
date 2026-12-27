//! What the view and an agent runtime say to each other. The view sends a
//! [`Submission`] or a cancel as an [`crate::state::Effect`]; the runtime
//! answers with [`RuntimeUpdate`]s, which arrive as
//! [`crate::state::Msg::Runtime`] in the order it sent them.
//!
//! The runtime owns the transcript's content: a submitted prompt reaches the
//! transcript only when the runtime commits it, and a turn starts and ends
//! only when the runtime says so. It also owns the approval queue: the view
//! shows the requests [`RuntimeUpdate::Approvals`] lists and answers the
//! displayed one with [`crate::state::Effect::Answer`].

use crate::dialog::DialogRequest;
use crate::jobs::BackgroundJob;
use crate::paste::Image;
use crate::state::Outcome;
use crate::status::{Access, AutoCompact, CacheReading, Callsign, ContextUsage, TokenTotals};
use crate::transcript::Row;

/// A prompt the user sent, and how it reaches the agent: chosen from the
/// composer's mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submission {
    /// Starts a turn while the agent is idle.
    FollowUp(String),
    /// Joins the running turn at its next step.
    Steer(String),
}

impl Submission {
    /// The prompt's text, its placeholders expanded.
    pub fn text(&self) -> &str {
        match self {
            Self::FollowUp(text) | Self::Steer(text) => text,
        }
    }
}

/// A submission with the images staged with it, in placeholder order.
/// Only a live session's idle composer sends images. A live runtime
/// answers each by its `id` with [`RuntimeUpdate::Admitted`] or
/// [`RuntimeUpdate::Refused`]; until then the view keeps the draft it came
/// from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub id: u64,
    pub submission: Submission,
    pub images: Vec<Image>,
}

impl From<Submission> for Prompt {
    fn from(submission: Submission) -> Self {
        Self {
            id: 0,
            submission,
            images: Vec::new(),
        }
    }
}

/// What the status line reports about the session: its model as
/// `provider/id`, its thinking level, what its tools may do, and how much of
/// the model's context the last response used; the token totals and prompt
/// cache, when the user turned them on; and its display name, which the
/// terminal's title shows rather than the status line. `None` leaves a field
/// out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionStatus {
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// The standing sandbox mode, which a permission switch changes.
    pub access: Option<Access>,
    pub context: Option<ContextUsage>,
    pub tokens: Option<TokenTotals>,
    pub cache: Option<CacheReading>,
    /// Where automatic compaction starts; `None` while unknown.
    pub auto_compact: Option<AutoCompact>,
    /// The session's telecom callsign while it is in a team.
    pub callsign: Option<Callsign>,
    pub name: Option<String>,
}

/// When a waiting prompt is admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// At the running turn's next step.
    NextStep,
    /// When the next turn starts.
    NextTurn,
}

/// A prompt the runtime holds but has not admitted yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub text: String,
    pub target: Target,
}

/// One approval request the runtime is waiting on a person to answer: a
/// tool call that asks for more access than the session's sandbox gives,
/// or one a hook asked to confirm.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approval {
    /// The request's identity. An answer names it, so an answer meant for
    /// one request never settles another, even for the same call id.
    pub generation: u64,
    /// The tool that asks.
    pub tool: String,
    /// The exact tool call the request is for.
    pub call_id: String,
    /// The `codemode` call whose script made this call, when a script made
    /// it.
    pub parent_call_id: Option<String>,
    /// Why the tool asks, such as `escalate sandbox to …: <justification>`.
    pub reason: String,
    /// The call's arguments as the runtime words them, one line each, so
    /// the person sees what would run; without [`Self::target`] and the
    /// escalation's own pair.
    pub arguments: String,
    /// The wider access the call asks for, in plain words that follow
    /// "wants to", such as `run outside the sandbox`; `None` for a hook's
    /// `ask`, which [`Self::reason`] explains.
    pub access: Option<String>,
    /// What the call would run or change, shown first: `bash`'s command,
    /// or the path `write` or `edit` changes.
    pub target: Option<String>,
    /// The model's one-sentence justification for the wider access.
    pub justification: Option<String>,
    /// Whether the request takes "allow for this session".
    pub session: bool,
    /// Whether the request takes "switch the session to full access".
    pub full_access: bool,
}

/// A person's answer to the displayed approval request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalAnswer {
    /// The one call runs with the access it asked for.
    AllowOnce,
    /// This call, and later requests of the same tool for the same access
    /// in this session.
    AllowSession,
    /// This call, and the session switches to full access.
    AllowFullAccess,
    /// The call is refused.
    Reject,
    /// The call is refused, with a note for the model.
    RejectWithNote(String),
    /// The request is withdrawn without a decision, which also refuses it.
    Cancel,
}

/// What kind of session-defined command a [`DynamicCommand`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynamicCommandKind {
    /// A loaded skill, listed as `/skill:<name>` or as an inline `$name` mention.
    Skill,
    /// A loaded prompt template, listed in the slash menu as `/<name>`.
    Template,
}

/// One session-defined command (a skill or prompt template) that the slash
/// menu lists after the built-in commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicCommand {
    /// The skill or template name without the leading `/` (for a skill, just
    /// `<name>`; the slash menu prefixes `skill:`).
    pub name: String,
    /// Optional argument placeholder, such as a template's `argument-hint`.
    pub hint: Option<String>,
    /// One-line description shown in the slash menu.
    pub description: String,
    pub kind: DynamicCommandKind,
}

/// One change the runtime reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeUpdate {
    /// The startup check found this newer release: the status line names it
    /// for the rest of the session.
    UpdateAvailable(String),
    /// A turn started. The seed fixes the activity's word for the whole turn.
    TurnStarted { seed: String },
    /// What the running turn is doing now, such as `thinking` or
    /// `running cargo test`, for the activity line.
    Phase(String),
    /// History compaction started: the activity names it in the compaction blue,
    /// with its own clock, and the composer says Esc cancels it. With
    /// `interrupts`, it runs between the running turn's steps, and the
    /// turn shows again on [`RuntimeUpdate::CompactionEnded`]; without, it
    /// is the work itself, as `/compact` is, and
    /// [`RuntimeUpdate::TurnEnded`] ends it.
    CompactionStarted { interrupts: bool },
    /// The compaction a [`RuntimeUpdate::CompactionStarted`] with
    /// `interrupts` began ended; the turn it interrupted shows again.
    CompactionEnded,
    /// The rows still being written, which replace the previous live rows.
    /// They are drawn after every committed row.
    Live(Vec<Row>),
    /// Rows settled for good. They replace the live rows, so a streamed row
    /// appears once, whether still live or committed.
    Commit(Vec<Row>),
    /// The running turn ended; anything still live was committed first.
    TurnEnded(Outcome),
    /// Every prompt still waiting, in the order it will be admitted. Sent
    /// whenever the list changes; an empty list clears the panel.
    Pending(Vec<Pending>),
    /// The prompt with this id reached the agent, or its queue, so the view
    /// forgets the draft it came from.
    Admitted(u64),
    /// The prompt with this id will not run, and why. The view puts back
    /// the draft it came from, placeholders and staged images included,
    /// ahead of anything typed since.
    Refused { id: u64, reason: String },
    /// Queued prompts a cancel dropped, as text, oldest first. They go back
    /// into the draft ahead of what it holds, as Pi's
    /// `restoreQueuedMessagesToEditor` does, so no submission is lost.
    Returned(Vec<String>),
    /// Command-line prompts the runtime will not run, as text, oldest
    /// first, and why. They had no draft, so they go into the draft ahead
    /// of what it holds, as [`RuntimeUpdate::Returned`] prompts do, and
    /// the reason shows as a [`RuntimeUpdate::Refused`] prompt's does.
    Declined { texts: Vec<String>, reason: String },
    /// A message to edit and send again, as `/tree` and `/fork` give back
    /// the user message they move before, Pi's `editorText` and
    /// `selectedText`. It goes into the draft ahead of what the draft
    /// holds, so nothing typed is lost, and is never sent by itself.
    Restored(String),
    /// The session's model, thinking level, and context use changed.
    Status(SessionStatus),
    /// How answers draw Mermaid fences changed, as `/settings` changes
    /// `markdown.mermaid`; every answer draws again with it.
    Mermaid(crate::mermaid::Mermaid),
    /// Every approval request still waiting, oldest first; the first is
    /// the one displayed. Sent whenever the list changes; an empty list
    /// gives the keyboard back to the composer.
    Approvals(Vec<Approval>),
    /// A question the model asked (`ask_user`) waits for the person's
    /// answer (`true`), or no longer does (`false`). The question itself
    /// shows as a [`RuntimeUpdate::Dialog`]; this tells status
    /// integrations the session is blocked on the person, which a dialog a
    /// command opened never is.
    Asking(bool),
    /// The session was replaced, as `/new`, `/resume`, and `/fork` replace
    /// it, or its leaf moved, as `/tree` moves it: the
    /// transcript starts over with these rows, which the new session's
    /// notes and its replayed log make. A normal-screen terminal keeps what
    /// it already wrote to scrollback and writes the new rows after it
    /// ([`crate::state::State::transcript_epoch`]).
    Replaced(Vec<Row>),
    /// Opens a dialog over the composer ([`crate::dialog`]), replacing
    /// any open one, or closes it (`None`). A waiting approval request
    /// still takes the keyboard first.
    Dialog(Option<DialogRequest>),
    /// Every background shell the session keeps, in start order, with its
    /// newest output ([`crate::jobs`]). Sent whenever the list or an output
    /// changes; an empty list hides the row under the composer.
    Jobs(Vec<BackgroundJob>),
    /// Every subagent the session started, in start order
    /// ([`crate::agents`]). Sent whenever one changes; an empty list, as
    /// for a session without subagents, hides them.
    Agents(Vec<crate::agents::Agent>),
    /// The headless agents the session spawned, in start order, each with
    /// its age when sent ([`crate::crew`]); an empty list hides the panel.
    Crew(Vec<crate::crew::CrewMember>),
    /// The transcript of the spawned agent `id` the view asked to watch
    /// ([`crate::state::Effect::WatchCrew`]), whole, each time it changes.
    CrewLog {
        id: u64,
        rows: Vec<crate::transcript::Row>,
    },
    /// The session's skills and prompt templates, listed in the slash menu
    /// after the built-in commands. Sent at startup and whenever the session
    /// is replaced.
    Commands(Vec<DynamicCommand>),
}

/// The refusal of a prompt sent while `/tree` navigates, its draft kept.
pub const TREE_BEING_NAVIGATED: &str = crate::copy::TREE_BEING_NAVIGATED;

impl RuntimeUpdate {
    /// The activity's phase while `/tree` summarizes the branch it leaves, Pi's
    /// `BranchSummaryStatusIndicator`.
    pub fn summarizing_branch() -> Self {
        Self::Phase(crate::copy::SUMMARIZING_BRANCH.to_owned())
    }
}
