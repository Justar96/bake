//! The preview's English product text, in one place.

use crate::dialog::DialogKeys;

pub const TITLE: &str = "Bake";
pub const INTRO: &[&str] = &[
    "Try the native composer and the sample tasks. Models and tools are not connected yet.",
    "",
    "Press Ctrl+G to open the sample tasks under the composer. Esc brings you back to your draft.",
];
/// The live banner's words beside the title and version.
pub const BANNER_TAGLINE: &str = "code, freshly baked";
pub const BANNER_SEP: &str = " · ";
/// The label before the tip the live banner shows for a while.
pub const BANNER_TIP: &str = "tip";
/// The tips the live banner turns through after startup ([`crate::tips`]).
/// The first, the scroll keys, always shows first; each fits one row of an
/// 80-column banner.
pub const TIPS: &[&str] = &[
    "Wheel or PgUp scrolls back \u{b7} Ctrl+\u{2191} jumps between prompts",
    "Shift+Tab cycles the thinking level",
    "Type $ for skills, @ for files, or / for commands",
    "Alt+Enter or Ctrl+J starts a new line",
    "Ctrl+V pastes an image from the clipboard",
    "While Bake works, Enter steers it and Esc interrupts",
    "/resume reopens a saved session \u{b7} /tree switches branches",
    "/compact frees context when a long session fills it",
    "/session shows this session's file, tokens, and cost",
    "Ctrl+- undoes an edit to your draft",
    "Ctrl+O shows every tool call's whole output",
    "Telecom in /settings lets /spawn <task> run agents beside you",
];
/// The idle placeholder's parts. The preview has no commands or file
/// mentions to name, so it names its editing keys instead.
pub const PLACEHOLDER: &[&str] = &["Type a draft", "Alt+Enter newline", "Ctrl+- undo"];
pub const PLACEHOLDER_SKILLS: &[&str] =
    &["Type a draft", "$ mentions a skill", "Alt+Enter newline"];
/// While a turn runs, Enter steers instead of sending.
pub const PLACEHOLDER_RUNNING: &[&str] = &["Enter steers the next step · Alt+↑ sends now"];
pub const PLACEHOLDER_APPROVAL: &[&str] = &["Approval pending"];
/// While history is compacted: Esc cancels it, and a prompt sent meanwhile
/// is refused with its draft kept or waits for the turn it interrupts.
pub const PLACEHOLDER_COMPACTING: &[&str] = &["Compacting history… Esc cancels"];
/// An inspection whose parent draft is empty.
pub const PLACEHOLDER_INSPECTING: &[&str] = &["Read-only · Esc returns to the tasks"];
/// Between a placeholder's parts.
pub const PLACEHOLDER_SEP: &str = " · ";
pub const HINT_SEND: &str = "Enter sends";
pub const HINT_INTERRUPT: &str = "Esc interrupts";
pub const HINT_APPROVAL: &str = "Esc cancel";
pub const PLACEHOLDER_DIALOG: &[&str] = &["Answer the dialog above"];
pub const HINT_DIALOG: &str = "Esc cancel";
pub const PLACEHOLDER_PREPARING: &[&str] = &["Preparing…"];
pub const HINT_PREPARING: &str = "Preparing…";
/// The keys of a list dialog, with and without its save key. Every sheet
/// and the approval panel name their keys as [`DialogKeys`] orders and
/// shortens them.
pub const DIALOG_LIST_KEYS: DialogKeys = DialogKeys {
    arrows: Some("move"),
    act: Some(("Enter", "select")),
    extra: None,
    cancel: ("Esc", "cancel"),
};
pub const DIALOG_LIST_SAVE_KEYS: DialogKeys = DialogKeys {
    extra: Some(("^S", "save as default")),
    ..DIALOG_LIST_KEYS
};
/// A question dialog's chrome and keys.
pub const DIALOG_QUESTION_TITLE: &str = "Question";
pub const DIALOG_QUESTION_PROGRESS: &str = "Question {index} of {count}";
pub const DIALOG_QUESTION_PROGRESS_SHORT: &str = "{index} of {count}";
pub const DIALOG_QUESTION_FROM: &str = "{from} asks";
pub const DIALOG_QUESTION_OTHER: &str = "Other:";
pub const DIALOG_QUESTION_OTHER_HINT: &str = "type an answer…";
pub const DIALOG_QUESTION_DONE: &str = "Done";
pub const DIALOG_QUESTION_CHOSEN: &str = "{count} chosen";
/// Esc declines the questions, which the model is told, so its key does not
/// say `cancel`.
pub const DIALOG_QUESTION_KEYS: DialogKeys = DialogKeys {
    act: Some(("Enter/1-9", "select")),
    ..DIALOG_QUESTION_TYPED_KEYS
};
pub const DIALOG_QUESTION_MULTI_KEYS: DialogKeys = DialogKeys {
    act: Some(("Enter", "submit")),
    extra: Some(("Space/1-9", "toggle")),
    ..DIALOG_QUESTION_TYPED_KEYS
};
/// The keys of a question with no options, only its `Other` row.
pub const DIALOG_QUESTION_TYPED_KEYS: DialogKeys = DialogKeys {
    cancel: ("Esc", "decline"),
    ..DIALOG_LIST_KEYS
};
/// What an empty filter row says.
pub const DIALOG_FILTER: &str = "Type to filter";
pub const DIALOG_NO_MATCH: &str = "No matching choices";
/// What `/resume`'s empty search row says; its keys and state, `{order}`
/// one of the order names and `{named}` `on` or `off`; and what it lists
/// when nothing matches.
pub const SESSION_SEARCH_FILTER: &str = "Search · re:<regex> · \"phrase\"";
pub const SESSION_SEARCH_STATE: &str = "^S sort: {order} · ^N named: {named}";
pub const SESSION_SEARCH_RECENT: &str = "Recent";
pub const SESSION_SEARCH_RELEVANCE: &str = "Relevance";
pub const SESSION_SEARCH_NO_MATCH: &str = "No matching sessions";
pub const SESSION_SEARCH_NO_NAMED: &str = "No named sessions · ^N show all";
/// Why a `re:` query matches nothing: none given, or `{reason}` the
/// pattern was refused.
pub const SESSION_SEARCH_EMPTY_REGEX: &str = "Empty regex: type a pattern after re:";
pub const SESSION_SEARCH_INVALID_REGEX: &str = "Invalid regex: {reason}";
/// The status of the item in effect now.
pub const DIALOG_CURRENT: &str = "Current";
/// After the count of rows a scrolled list hides above or below.
pub const DIALOG_MORE: &str = "more";
/// A field's keys; Enter does [`DIALOG_FIELD_ACTION`] unless the field
/// names another action.
pub const DIALOG_FIELD_KEYS: DialogKeys = DialogKeys {
    arrows: None,
    act: Some(("Enter", DIALOG_FIELD_ACTION)),
    extra: Some(("^U", "clear")),
    cancel: ("Esc", "cancel"),
};
pub const DIALOG_FIELD_ACTION: &str = "continue";
/// A field's place in a run of fields, drawn at its title's right.
pub const DIALOG_FIELD_STEP: &str = "Step {index} of {count}";
/// The keys of an information sheet, when it scrolls and when it fits.
pub const DIALOG_INFO_SCROLL_KEYS: DialogKeys = DialogKeys {
    arrows: Some("scroll"),
    ..DIALOG_INFO_KEYS
};
pub const DIALOG_INFO_KEYS: DialogKeys = DialogKeys {
    arrows: None,
    act: None,
    extra: None,
    cancel: ("Enter/Esc", "close"),
};
/// Before the only key left while an answer is worked on, unless its field
/// says what is happening, such as [`LOGIN_CHECKING_KEY`], and while a
/// sheet or an approval waits for the keyboard; and that key.
pub const DIALOG_WAITING: &str = "Working…";
pub const DIALOG_PREPARING: &str = "Preparing…";
pub const DIALOG_WAITING_KEYS: DialogKeys = DialogKeys {
    arrows: None,
    act: None,
    ..DIALOG_LIST_KEYS
};
/// The CLIProxyAPI sign-in: what its address field shows while empty,
/// `{url}` the address an empty answer uses; what its key field shows
/// while empty; what Enter does on the last step; and the key field's
/// footer while the proxy checks the key.
pub const LOGIN_URL_PLACEHOLDER: &str = "{url} · Enter to use";
pub const LOGIN_KEY_PLACEHOLDER: &str = "Paste the key";
pub const LOGIN_SIGN_IN: &str = "sign in";
pub const LOGIN_CHECKING_KEY: &str = "Checking the key with the proxy…";
pub const DRAFT_KEPT: &str = "draft kept · Esc returns";
/// Pi's branch-summary prompt after a `/tree` target is chosen
/// (`interactive-mode.ts` `showTreeSelector`): its title, its three
/// choices, and the custom-instructions editor's title, with the line
/// under it.
pub const BRANCH_SUMMARY_TITLE: &str = "Summarize branch?";
pub const BRANCH_SUMMARY_NONE: &str = "No summary";
pub const BRANCH_SUMMARY_SUMMARIZE: &str = "Summarize";
pub const BRANCH_SUMMARY_CUSTOM: &str = "Summarize with custom prompt";
pub const BRANCH_SUMMARY_INSTRUCTIONS: &str = "Custom summarization instructions";
pub const BRANCH_SUMMARY_INSTRUCTIONS_PROMPT: &str =
    "What the summary should focus on; Esc goes back to the choices";
/// The activity's phase while a branch is summarized, Pi's
/// `BranchSummaryStatusIndicator`; Esc cancels it.
pub const SUMMARIZING_BRANCH: &str = "summarizing branch";
/// The transcript row of a cancelled branch summary, Pi's status after
/// `abortBranchSummary`, before the tree reopens.
pub const BRANCH_SUMMARY_CANCELLED_ROW: &str = "Branch summarization cancelled";
/// The refusal of a prompt sent while `/tree` navigates.
pub const TREE_BEING_NAVIGATED: &str = "The session tree is being navigated; your draft is kept.";
/// A branch summary in the transcript, Pi's collapsed
/// `BranchSummaryMessageComponent` without its expand key.
pub const BRANCH_SUMMARY_ROW: &str = "[branch] Branch summary";
/// Phases a sample turn steps through, one every [`PHASE_SECONDS`].
pub const SAMPLE_PHASES: &[&str] = &[
    "thinking",
    "writing",
    "running cargo test",
    "reading transcript.rs +2",
];
/// The activity's word while history is compacted, and the phases it steps
/// through.
pub const COMPACTING: &str = "Compacting history";
/// The build a sample turn's script runs last.
pub const SAMPLE_COMMAND: &str = "bun run build";
pub const INTERRUPTED_NOTE: &str = "interrupted";
/// The titles of the cards whose tool names read poorly with only their
/// first letter raised; any other tool's card takes its name that way.
pub const TOOL_TITLES: &[(&str, &str)] = &[
    ("subagent", "Agent"),
    ("send_message", "Message"),
    ("interrupt_agent", "Interrupt"),
    ("list_agents", "Agents"),
    ("list_subagent_models", "Models"),
    ("job_output", "Job output"),
    ("job_list", "Jobs"),
    ("job_kill", "Stop job"),
    ("web_search", "Web search"),
    ("web_fetch", "Web fetch"),
    ("task_document", "Task document"),
    ("schedule_create", "Schedule"),
    ("schedule_list", "Schedules"),
    ("schedule_delete", "Unschedule"),
    ("list_mcp_resources", "MCP resources"),
    ("list_mcp_resource_templates", "MCP templates"),
    ("read_mcp_resource", "MCP resource"),
    ("spawn_agent", "Spawn"),
    ("stop_agent", "Stop agent"),
    ("ask_user", "Question"),
];
/// Between the parts of a call's status, such as `exit 1 · earlier process`.
pub const STATUS_SEP: &str = " · ";
/// After the newest card's count, such as `⋯ 26 more lines · Ctrl+O`, in
/// the full-screen view until the key is first used: what shows the rest.
pub const EXPAND_HINT: &str = "Ctrl+O";
/// Call statuses: work handed to the background; an empty list; a message
/// handed to an agent; output waited for; a subagent that ran out of
/// tokens; a job whose end was not seen; a notice about a process before
/// this one; and a stop asked of a job that had already ended.
pub const BACKGROUND: &str = "background";
pub const NONE: &str = "none";
pub const DELIVERED: &str = "delivered";
pub const WAITING: &str = "waiting";
pub const TOKEN_LIMIT: &str = "token limit";
pub const JOB_LOST: &str = "outcome unknown";
pub const EARLIER_PROCESS: &str = "earlier process";
pub const ALREADY_FINISHED: &str = "already finished";
pub const COMPACTING_PHASES: &[&str] = &["preparing", "summarizing", "saving"];
pub const PHASE_SECONDS: u64 = 4;
pub const ABOVE: &str = "above";
/// A result preview's count of the lines it leaves out: `⋯ 4 more lines`,
/// `⋯ 1 more line`.
pub const MORE_LINES: &str = "more lines";
pub const MORE_LINE_NOUNS: (&str, &str) = ("more line", MORE_LINES);
/// A diff's count of the lines between its hunks: `⋯ 40 unmodified lines`,
/// `⋯ 1 unmodified line`.
pub const UNMODIFIED: &str = "unmodified lines";
pub const UNMODIFIED_NOUNS: (&str, &str) = ("unmodified line", UNMODIFIED);
/// A call's line count when it has no summary of its own: `1 line`, `2 lines`;
/// also after the count of a call argument's rows left out: `+37 lines`.
pub const LINE: &str = "line";
pub const LINES: &str = "lines";
/// The nouns a card's status counts in, one and many: `5 matches · 2
/// files`, `13 entries`, `5 results`. A listing's count of the entries it
/// leaves out is `⋯ 21 more`, a search's `⋯ 3 more matches`.
pub const LINE_NOUNS: (&str, &str) = (LINE, LINES);
pub const MATCH_NOUNS: (&str, &str) = ("match", "matches");
pub const FILE_NOUNS: (&str, &str) = ("file", "files");
pub const DIRECTORY_NOUNS: (&str, &str) = ("directory", "directories");
pub const ENTRY_NOUNS: (&str, &str) = ("entry", "entries");
pub const RESULT_NOUNS: (&str, &str) = ("result", "results");
/// A `visualize` card's counts: `12 rows · 2 series`, `4 rows · 3
/// columns`, and the rows its preview leaves out, `⋯ 9 more rows`.
pub const ROW_NOUNS: (&str, &str) = ("row", "rows");
pub const SERIES_NOUNS: (&str, &str) = ("series", "series");
pub const COLUMN_NOUNS: (&str, &str) = ("column", "columns");
pub const MORE_ROW_NOUNS: (&str, &str) = ("more row", "more rows");
/// A `visualize` card's title, by the kind of visual it draws, and before
/// its kind has arrived.
pub const VISUAL_BAR: &str = "Bar chart";
pub const VISUAL_LINE: &str = "Line chart";
pub const VISUAL_STACKED: &str = "Stacked bar chart";
pub const VISUAL_AREA: &str = "Area chart";
pub const VISUAL_SCATTER: &str = "Scatter chart";
pub const VISUAL_PIE: &str = "Pie chart";
pub const VISUAL_HEATMAP: &str = "Heatmap";
/// The slice a pie chart gathers its smallest rows into.
pub const PIE_OTHER: &str = "other";
pub const VISUAL_TABLE: &str = "Table";
pub const VISUAL_DIAGRAM: &str = "Diagram";
pub const VISUAL_SVG: &str = "SVG image";
/// Before why an SVG image's complete source does not draw.
pub const SVG_NOT_DRAWN: &str = "Not drawn:";
pub const VISUALIZE: &str = "Visualize";
/// A `visualize` diagram's status: the family its source's first line
/// names.
pub const DIAGRAM_FLOWCHART: &str = "flowchart";
pub const DIAGRAM_SEQUENCE: &str = "sequence diagram";
pub const DIAGRAM_STATE: &str = "state diagram";
pub const DIAGRAM_CLASS: &str = "class diagram";
pub const DIAGRAM_ENTITY: &str = "ER diagram";
/// A `visualize` card's status while the model is still writing its data.
pub const STREAMING: &str = "streaming";
/// What a `visualize` card draws while arguments too large to redraw on
/// every update are still arriving.
pub const TOO_LARGE_TO_PREVIEW: &str = "too large to preview until the call ends";
/// A bar chart's mark for a value that is missing.
pub const NO_VALUE: &str = "–";
pub const MORE: &str = "more";
/// A card's status when its tool found nothing, read an empty file or
/// directory, returned only part of what it found, or stopped at its count
/// limit.
pub const NO_MATCHES: &str = "no matches";
pub const NO_PATHS_FOUND: &str = "no files";
pub const NO_RESULTS: &str = "no results";
pub const EMPTY: &str = "empty";
pub const TRUNCATED: &str = "truncated";
/// A read's status when the image it read never reached the model, and
/// when its first line was too long to read.
pub const OMITTED: &str = "omitted";
pub const LINE_TOO_LONG: &str = "line too long";
pub const LIMIT_REACHED: &str = "limit reached";
/// Between an MCP tool's server and its own name on its card:
/// `github · create_issue`.
pub const MCP_TOOL_SEP: &str = " · ";
/// Code mode: the label a `codemode` call draws under, the tool's name as
/// every call's label is, such as `bash:`; the words of its
/// head's status, `13 calls · 1 failed · 1 cancelled · took 0.4s` or
/// `13 calls · 4 running`; the count of the calls it lists no longer,
/// `⋯ 5 earlier calls`; and the file holding output it cut, Pi's
/// `Full output:`.
pub const CODEMODE: &str = "codemode";
pub const CALL: &str = "call";
pub const CALLS: &str = "calls";
pub const FAILED: &str = "failed";
pub const CANCELLED: &str = "cancelled";
pub const RUNNING: &str = "running";
pub const TOOK: &str = "took";
pub const EARLIER_CALLS: &str = "earlier calls";
pub const EARLIER_CALL_NOUNS: (&str, &str) = ("earlier call", EARLIER_CALLS);
pub const FULL_OUTPUT: &str = "Full output:";
/// While reading history, how much lies below: `12 lines below`,
/// `1 line below`.
pub const LINES_BELOW: &str = "lines below";
pub const LINES_BELOW_NOUNS: (&str, &str) = ("line below", LINES_BELOW);
/// The slash menu's words: its key on the box's edge, the count of matches
/// it leaves out, and its empty state.
pub const TAB_COMPLETES: &str = "Tab completes";
pub const MORE_MATCHES: &str = "more, keep typing to narrow";
pub const NO_SKILLS: &str = "No matching skills";
pub const NO_COMPLETIONS: &str = "No matching commands";
/// The file menu's words: each row's kind when the rows mix them, and its
/// states while discovery looks, finds nothing, or fails.
pub const FILE: &str = "File";
pub const DIRECTORY: &str = "Directory";
pub const FILES_LOADING: &str = "Finding paths…";
pub const NO_FILES: &str = "No matching paths";
pub const FILES_ERROR: &str = "File discovery failed";
/// A command submitted in the preview, which has no command service.
pub const NO_COMMANDS: &str = "Commands are not available in this preview";
/// The attachments panel's title, before the count, and its footer.
pub const ATTACHMENTS_TITLE: &str = "Staged attachments";
pub const ATTACHMENTS_HELP: &str = "Erase a placeholder to unstage its image";
/// The pending-input panel: its title, each item's target, and its footer.
pub const PENDING: &str = "Pending input";
pub const NEXT_STEP: &str = "Next step";
pub const NEXT_TURN: &str = "Next turn";
pub const PENDING_HELP: &str = "Alt+↑ sends it now";
/// Alt+↑ sent the waiting prompts, or found none.
pub const PENDING_SENT: &str = "Sent queued input now";
pub const NO_PENDING: &str = "No queued input";
/// Ctrl+V, or an empty paste, found no image on the clipboard.
pub const NO_CLIPBOARD_IMAGE: &str = "No image on the clipboard";
/// Said in the scroll indicator's row once a selection reaches the clipboard,
/// is handed to the terminal over OSC 52, or fails.
pub const COPIED: &str = "Copied";
pub const COPY_SENT: &str = "Sent to terminal";
pub const COPY_SENT_SHORT: &str = "Sent";
pub const COPY_FAILED: &str = "Copy failed";
/// The reading indicator's words: what arrived below, and the key back.
pub const NEW_OUTPUT: &str = "New output";
pub const LATEST_KEY: &str = "Ctrl+End";
pub const BELOW: &str = "below";
/// Enter while the Ctrl+T sample runs: it stands in for a turn and takes no prompt.
pub const SAMPLE_ONLY: &str =
    "The sample activity takes no prompt. Esc stops it; your draft is kept.";
/// Enter with staged images: the fixture runtime takes text alone.
pub const NO_IMAGES: &str = "Images are not sent in this preview. Your draft is kept.";
/// Enter with staged images while a live turn runs.
pub const IMAGES_WHILE_RUNNING: &str =
    "Wait for the turn to end before sending images. Your draft is kept.";
/// Ctrl+T in a live session: it starts the preview's sample activity.
pub const PREVIEW_ONLY: &str = "Sample activity is only in `bake preview`.";
/// Ctrl+G with no subagent or background shell to list.
pub const NO_TASKS: &str = "No subagents or background shells yet. With the `subagents` setting on, the model can start subagents.";
/// The runtime gave prompts back to the draft.
pub const RETURNED: &str = "Unsent prompts are back in your draft.";
/// `/tree` or `/fork` put the chosen message into the draft.
pub const RESTORED: &str = "The chosen message is in your draft; edit it and press Enter to send.";
/// The activity's word for a live turn that ended with an error.
pub const FAILED_TURN: &str = "Failed";
/// The phase a runtime turn shows until the runtime names one.
pub const FIRST_PHASE: &str = "thinking";
/// The phase while a call runs names what it does, lowercase like
/// `thinking` after the activity word: `reading transcript.rs`,
/// `running cargo test`, `searching ctx.effect`, `writing notes.md`,
/// `editing lib.rs`, `finding *.toml`, `listing src`, `fetching docs.rs`,
/// `searching the web for ratatui wrap`; an MCP call by its card's
/// `server · tool`, and any other call by its title in lowercase. `+2`
/// after it counts the other calls running.
pub const PHASE_READING: &str = "reading";
pub const PHASE_RUNNING: &str = "running";
pub const PHASE_SEARCHING: &str = "searching";
pub const PHASE_WRITING: &str = "writing";
pub const PHASE_EDITING: &str = "editing";
pub const PHASE_FINDING: &str = "finding";
pub const PHASE_LISTING: &str = "listing";
pub const PHASE_FETCHING: &str = "fetching";
pub const PHASE_SEARCHING_WEB: &str = "searching the web";
pub const PHASE_FOR: &str = "for";
pub const READ_ONLY: &str =
    "Read-only inspection: input does not reach any agent or your draft. Esc returns.";
pub const DRAFT_LIMIT: &str = "Draft limit reached; the rest of the input was not added.";
/// The tasks beside the conversation, subagents and background shells
/// ([`crate::tasks`]): the standing row's and the bar's label, live and in
/// the preview; the key that opens the tray, at the standing row's right;
/// the list's group labels and their notes; the bar's keys in the list, in
/// a shell, and in an agent's ledger.
pub const TASKS: &str = "Tasks";
pub const SAMPLE_TASKS: &str = "Sample tasks";
pub const TASKS_KEY: &str = "Ctrl+G";
pub const TASKS_AGENTS: &str = "Agents";
pub const TASKS_SHELLS: &str = "Shells";
pub const TASKS_SHELLS_NOTE: &str = "they stop when Bake exits";
pub const TASKS_SAMPLES_NOTE: &str = "samples, nothing runs";
pub const TASKS_LIST_KEYS: &str = "↑↓ select · Enter open · x stop · Esc close";
pub const TASKS_LIST_KEYS_SHORT: &str = "↑↓ · Enter · x · Esc";
pub const TASKS_SHELL_KEYS: &str = "↑↓ PgUp/PgDn scroll · x stop · Esc back";
pub const TASKS_LEDGER_KEYS: &str = "Esc back";
/// The spawned agents ([`crate::crew`]): the panel's and the bar's label,
/// the key that opens a transcript, at the panel's right, the transcript's
/// keys, what it shows before it is read and while it is empty, and Ctrl+X
/// without a spawned agent.
pub const CREW: &str = "Crew";
pub const CREW_KEY: &str = "Ctrl+X";
pub const CREW_KEYS: &str = "↑↓ PgUp/PgDn scroll · ←→ agent · Esc back";
pub const CREW_LOADING: &str = "Reading its session…";
pub const CREW_EMPTY: &str = "Nothing in its session yet.";
pub const NO_CREW: &str = "No spawned agents. With telecom on, /spawn <task> starts one.";
/// What the tasks row and the crew panel count by, beside a subagent's
/// words below ([`crate::tasks::Phase`]).
pub const TASK_RUNNING: &str = "running";
pub const TASK_ASKING: &str = "asking";
pub const TASK_QUEUED: &str = "queued";
/// Each background shell's state words.
pub const JOB_RUNNING: &str = "running";
pub const JOB_STOPPING: &str = "stopping";
pub const JOB_EXIT: &str = "exit";
pub const JOB_DONE: &str = "done";
pub const JOB_STOPPED: &str = "stopped";
pub const JOB_FAILED: &str = "failed";
/// Before the size of output a shell no longer keeps.
pub const JOB_EARLIER: &str = "earlier";
pub const JOB_NO_OUTPUT: &str = "No output yet.";
/// Shown while a first Ctrl+C is armed.
pub const QUIT: &str = "Press Ctrl-C again to quit";
/// A subagent's state words, which the tasks row and the crew panel count
/// by: how its last run ended, then whether it is resident.
pub const AGENT_STARTING: &str = "starting";
pub const AGENT_WORKING: &str = "running";
pub const AGENT_IDLE: &str = "idle";
pub const AGENT_SAVED: &str = "saved";
pub const AGENT_UNREADABLE: &str = "unreadable";
pub const AGENT_DONE: &str = "done";
pub const AGENT_FAILED: &str = "failed";
pub const AGENT_STOPPED: &str = "stopped";
/// The inspection ledger's labels.
pub const LEDGER_ID: &str = "Id";
pub const LEDGER_STATE: &str = "State";
pub const LEDGER_MODEL: &str = "Model";
pub const LEDGER_FILE: &str = "File";
pub const LEDGER_LAST: &str = "Last";
/// What the session's tools may do, on the status line: its sandbox mode in
/// a word or two.
pub const ACCESS_READ_ONLY: &str = "read-only";
pub const ACCESS_WORKSPACE_WRITE: &str = "workspace-write";
pub const ACCESS_FULL: &str = "full access";
/// The status line's model field while no model is selected, and the dim
/// label before the context reading.
pub const NO_MODEL_FIELD: &str = "no model";
pub const CONTEXT: &str = "ctx";
/// The tag of the transcript's update notice and the status line's label
/// before the waiting release; and the notice, `{latest}` the published
/// version and `{installed}` this one.
pub const UPDATE: &str = "update";
pub const UPDATE_NOTICE: &str =
    "Bake {latest} is out; you have {installed}. Run `bake update`, then start Bake again.";
/// The dim label before the status line's prompt-cache reading.
pub const CACHE: &str = "cache";
/// The dim label before the status line's automatic-compaction point, and
/// its shorter form for a narrow row.
pub const AUTO_COMPACT: &str = "auto-compact";
pub const AUTO_COMPACT_SHORT: &str = "compact";
/// The automatic-compaction reading while it is turned off.
pub const AUTO_COMPACT_OFF: &str = "off";
/// The activity's word for a turn that ran to its end, and for one Esc stopped.
pub const COMPLETED: &str = "Completed";
/// The activity's word after a compaction that was the work itself, as `/compact` is.
pub const COMPACTED: &str = "Compacted";
pub const INTERRUPTED: &str = "Interrupted";
/// The approval panel's words: its title, before the tool's name; the heading
/// over the call's arguments; its keys and those of the note `n` types; and
/// the keys that scroll a long detail. Between the tool and the access it
/// asks for: `bash wants to run outside the sandbox`.
pub const APPROVAL_WANTS: &str = "wants to";
/// After the tool, for a call a hook asked to confirm.
pub const APPROVAL_CONFIRM_TITLE: &str = "needs your confirmation";
/// Before the id of the `codemode` call whose script made the call an
/// approval is for: `from codemode call_1`.
pub const APPROVAL_FROM_CODEMODE: &str = "from codemode";
pub const APPROVAL_ARGUMENTS: &str = "Arguments:";
/// The panel's answers and the dim words after them.
pub const APPROVAL_ONCE: &str = "Allow once";
pub const APPROVAL_SESSION: &str = "Allow for this session";
pub const APPROVAL_SESSION_HINT: &str = "same tool, same access";
pub const APPROVAL_FULL_ACCESS: &str = "Switch to full access";
pub const APPROVAL_FULL_ACCESS_HINT: &str = "no sandbox, no prompts";
pub const APPROVAL_DENY: &str = "Deny";
pub const APPROVAL_DENY_HINT: &str = "add a note if you like";
/// Over the note `n` types.
pub const APPROVAL_NOTE: &str = "Deny · note to the model (optional)";
pub const APPROVAL_KEYS: DialogKeys = DIALOG_LIST_KEYS;
pub const APPROVAL_NOTE_KEYS: DialogKeys = DialogKeys {
    arrows: None,
    act: Some(("Enter", "deny")),
    extra: None,
    cancel: ("Esc", "back"),
};
pub const APPROVAL_SCROLL: &str = "PgUp/PgDn scroll";
/// Why a key or paste did not answer the waiting approval.
pub const APPROVAL_KEYS_ONLY: &str = "To answer, choose with ↑↓ or Y, A, F, or N, then press Enter, each key on its own once the request shows; Esc cancels";
/// Why Enter did not answer the waiting approval.
pub const APPROVAL_CHOOSE_FIRST: &str =
    "Choose an answer first with ↑↓ or Y, A, F, or N, then press Enter";

/// `/changelog`'s heading over the entries, Pi's `What's New`, and what it
/// says when the changelog has no released entries.
pub const CHANGELOG_TITLE: &str = "What's New";
pub const CHANGELOG_EMPTY: &str = "No changelog entries found.";

/// `/share`'s confirmation, which Pi's gist path does not have: its title,
/// what the gist holds and who can read it, and its two choices. Nothing is
/// uploaded unless the first is chosen.
pub const SHARE_CONFIRM_TITLE: &str = "Share this session as a secret GitHub gist?";
pub const SHARE_CONFIRM_NOTE: &str = "Anyone with the gist's link can read it: a secret gist is unlisted, not private. It holds this session as a web page: your messages, the model's answers, tool calls and their results (including file contents and command output read during the session), the system prompt, and the tool definitions.";
pub const SHARE_CONFIRM_YES: &str = "Yes, create the gist";
pub const SHARE_CONFIRM_NO: &str = "No";
/// Why a prompt is refused while `/share` or `/bug` (`{command}`) reads
/// the session it uploads.
pub const SESSION_BEING_READ: &str =
    "/{command} is reading the session; send this when it ends. Your draft is kept.";
/// Pi's `/share` notes and errors.
pub const SHARE_CANCELLED: &str = "Share cancelled";
pub const SHARE_GH_NOT_LOGGED_IN: &str = "GitHub CLI is not logged in. Run 'gh auth login' first.";
pub const SHARE_GH_MISSING: &str =
    "GitHub CLI (gh) is not installed. Install it from https://cli.github.com/";
pub const SHARE_EXPORT_FAILED: &str = "Failed to export session:";
pub const SHARE_GIST_FAILED: &str = "Failed to create gist:";
pub const SHARE_GIST_UNPARSED: &str = "Failed to parse gist ID from gh output";
pub const SHARE_GIST: &str = "Gist:";
pub const UNKNOWN_ERROR: &str = "Unknown error";

/// `/bug`'s first sheet: its title, what the report holds and where it
/// goes (`{repository}` names it), and the question its field answers.
/// Pi's report goes privately to its developers; Bake's is a public issue.
pub const BUG_TITLE: &str = "Report a bug";
pub const BUG_DISCLAIMER: &str = "This report becomes a public GitHub issue on {repository}. It includes your bake version, operating system, the current model and provider configuration (without API keys), settings.json with secrets redacted, and provider error diagnostics from this session.";
pub const BUG_QUESTION: &str = "What went wrong? (optional)";
/// The transcript question, Pi's, with where a transcript goes in Bake.
pub const BUG_TRANSCRIPT_TITLE: &str = "Include the session transcript?";
pub const BUG_TRANSCRIPT_NOTE: &str = "The transcript contains your messages, model output, tool calls and their results, including file contents and command output read during this session. It goes only into the zip archive on this machine, never into the public issue.";
pub const BUG_TRANSCRIPT_YES: &str = "Yes, include the transcript";
pub const BUG_TRANSCRIPT_NO: &str = "No";
/// The last sheet before anything leaves the machine: its title, choices,
/// and the summary over them.
pub const BUG_DELIVERY_TITLE: &str = "Bug report";
pub const BUG_CREATE_ISSUE: &str = "Create GitHub issue";
pub const BUG_CREATE_ISSUE_WITHOUT_TRANSCRIPT: &str =
    "Create GitHub issue (without the transcript)";
pub const BUG_EXPORT_ZIP: &str = "Export as Zip";
pub const BUG_CANCEL: &str = "Cancel";
pub const BUG_ISSUE_LINK: &str = "Show a prefilled issue link";
/// Pi's summary lines; `{repository}` names the repository.
pub const BUG_DELIVERY_ISSUE_NOTE: &str = "Create GitHub issue files a public issue on {repository} with gh. Export writes a zip archive to the current directory instead.";
/// The fallback sheet after a failed issue, Pi's `Upload failed`.
pub const BUG_UPLOAD_FAILED_TITLE: &str = "Upload failed";
pub const BUG_UPLOAD_FAILED_QUESTION: &str = "Export the report as a zip archive instead?";
/// Pi's `/bug` notes and errors.
pub const BUG_CANCELLED: &str = "Bug report cancelled";
pub const BUG_BUILD_FAILED: &str = "Failed to build bug report:";
pub const BUG_WRITE_FAILED: &str = "Failed to write bug report:";
pub const BUG_ISSUE_CREATED: &str = "Bug report filed:";
pub const BUG_EXPORTED: &str = "Bug report exported to:";
pub const BUG_REPORT_ID: &str = "Report ID:";
pub const BUG_ISSUE_UNPARSED: &str = "Failed to read the issue URL from gh output";
pub const BUG_ISSUE_FAILED: &str = "Failed to create issue:";
pub const BUG_LINK: &str = "Open this link to file the report yourself:";
pub const BUG_NOT_RECORDED: &str = "The report was filed, but recording it in the session failed:";

/// The `/model` sheet's heading over the models of no lab it knows.
pub const MODEL_OTHER: &str = "Other";
