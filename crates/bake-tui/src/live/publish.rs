//! What the driver sends the view besides a run's own rows: MCP notices,
//! background shells and subagents, the pending-input panel, and the
//! status line.

use super::*;
use bake_coding_agent::spawned::{SpawnHost, SpawnedState, read_transcript};
use bake_tui_view::crew::{CrewMember, CrewState};

/// The shortest time between two reads of a watched transcript while its
/// agent keeps writing it.
const CREW_READ_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// The spawned agent whose transcript the view shows: its session file once
/// found, the file's size and modification time at the last read, and when
/// that read was.
pub(super) struct CrewWatch {
    id: u64,
    file: Option<std::path::PathBuf>,
    seen: Option<(u64, std::time::SystemTime)>,
    read_at: Option<std::time::Instant>,
}

impl CrewWatch {
    pub(super) fn new(id: u64) -> Self {
        Self {
            id,
            file: None,
            seen: None,
            read_at: None,
        }
    }
}

/// The host's agents as the crew panel draws them.
pub(super) fn crew(host: &SpawnHost) -> Vec<CrewMember> {
    let now = bake_ai::now_ms();
    host.list()
        .into_iter()
        .map(|agent| CrewMember {
            id: agent.id,
            name: agent.name,
            state: match agent.state {
                SpawnedState::Queued => CrewState::Queued,
                SpawnedState::Starting => CrewState::Starting,
                SpawnedState::Working => CrewState::Working,
                SpawnedState::Asking => CrewState::Asking,
                SpawnedState::Idle => CrewState::Idle,
                SpawnedState::Failed(reason) => CrewState::Failed(reason),
                // An agent that ended unsuccessfully shows as failed, with
                // why; one that was stopped or finished shows as exited.
                SpawnedState::Exited(Some(reason)) => CrewState::Failed(reason),
                SpawnedState::Exited(None) => CrewState::Exited(None),
            },
            model: agent.model,
            tool: agent.tool,
            line: agent.last_line,
            task: agent.task,
            age: std::time::Duration::from_millis(
                u64::try_from(now.saturating_sub(agent.since)).unwrap_or(0),
            ),
        })
        .collect()
}

impl Driver {
    pub(super) fn publish_mcp(&mut self) {
        if let Some(mcp) = &mut self.mcp {
            let codemode_active = self
                .session
                .tool_active(bake_coding_agent::tools::codemode::CODEMODE_TOOL_NAME);
            let rows = mcp.take_rows(codemode_active);
            if !rows.is_empty() {
                self.send(RuntimeUpdate::Commit(rows));
            }
        }
    }

    /// Sends the background shells and the subagents when more than their
    /// clocks changed; a replaced session's empty lists close what the view
    /// showed.
    pub(super) fn publish_background(&mut self) {
        let now = jobs::shells(self.session.jobs(), bake_ai::now_ms());
        if jobs::changed(&self.shells, &now) {
            self.shells = now.clone();
            self.send(RuntimeUpdate::Jobs(now));
        }
        let agents = self
            .runs
            .agents(self.session.subagents(), std::time::Instant::now());
        if agents::changed(&self.agents, &agents) {
            self.agents = agents.clone();
            self.send(RuntimeUpdate::Agents(agents));
        }
        // The spawned agents, when the host changed or a replaced session
        // has none; the view ages them by its own clock.
        let version = self.session.spawned().map(SpawnHost::version);
        if version != self.crew_version {
            self.crew_version = version;
            let crew = self.session.spawned().map(crew).unwrap_or_default();
            self.send(RuntimeUpdate::Crew(crew));
        }
        self.publish_crew_log(false);
    }

    /// Sends the watched agent's transcript when its session file changed,
    /// at most every [`CREW_READ_EVERY`], or now when `force`d. The file is
    /// read without a lock ([`read_transcript`]); a watch on an agent the
    /// session no longer has ends.
    pub(super) fn publish_crew_log(&mut self, force: bool) {
        let Some(watch) = self.crew_watch.as_mut() else {
            return;
        };
        let Some(host) = self
            .session
            .spawned()
            .filter(|host| host.list().iter().any(|agent| agent.id == watch.id))
        else {
            self.crew_watch = None;
            return;
        };
        let due = force
            || watch
                .read_at
                .is_none_or(|at| at.elapsed() >= CREW_READ_EVERY);
        if !due {
            return;
        }
        if watch.file.is_none() {
            watch.file = host.session_file(watch.id);
        }
        let Some(file) = watch.file.clone() else {
            return;
        };
        let stamp = std::fs::metadata(&file)
            .ok()
            .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        if !force && stamp.is_some() && stamp == watch.seen {
            return;
        }
        watch.read_at = Some(std::time::Instant::now());
        let Ok(messages) = read_transcript(&file) else {
            return;
        };
        watch.seen = stamp;
        let id = watch.id;
        let rows = projection::replay(&messages);
        self.send(RuntimeUpdate::CrewLog { id, rows });
    }

    /// Sends the pending panel: the session's queues and the driver's own.
    pub(super) fn publish_pending(&self) {
        let queued = self.session.queued_messages();
        let waiting: Vec<String> = self
            .waiting
            .iter()
            .map(|q| q.input.draft().to_owned())
            .collect();
        let update = self
            .projector
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_waiting(waiting, &queued.steering, &queued.follow_up);
        self.send(update);
    }

    /// Sends the status line when the session's access is no longer the one
    /// it shows: an approval's answer may switch the session to full access
    /// in the middle of a turn, which no session event reports.
    pub(super) fn refresh_access(&mut self) {
        let shown = self.status.as_ref().and_then(|status| status.access);
        if read_access(&self.session) != shown {
            self.refresh_status();
        }
    }

    /// Sends the status line's model, thinking level, access, and context
    /// use, Pi's footer reading ([`AgentSession::context_usage`]), the token
    /// totals and prompt cache when `statusLine` turns them on
    /// ([`AgentSession::usage_totals`]), and the session's name for the
    /// terminal's title.
    pub(super) fn status(&mut self) {
        let status = self.read_status();
        self.status = Some(status.clone());
        self.send(RuntimeUpdate::Status(status));
    }

    /// Sends the status line during a run, when it changed since it was
    /// last sent.
    pub(super) fn refresh_status(&mut self) {
        let status = self.read_status();
        if self.status.as_ref() != Some(&status) {
            self.status = Some(status.clone());
            self.send(RuntimeUpdate::Status(status));
        }
    }

    pub(super) fn read_status(&self) -> SessionStatus {
        read_status(&self.session)
    }
}

/// What `session`'s tools may do now, its standing sandbox mode; `None`
/// without a standing permission.
pub(super) fn read_access(session: &AgentSession) -> Option<Access> {
    use bake_sandbox::SandboxMode;
    Some(match session.permission()?.standing.sandbox() {
        SandboxMode::ReadOnly => Access::ReadOnly,
        SandboxMode::WorkspaceWrite => Access::WorkspaceWrite,
        SandboxMode::DangerFullAccess => Access::Full,
    })
}

/// The status line's readings of `session`, as the driver sends them
/// ([`Driver::status`]); `/settings` sends them too when it changes what
/// the line shows.
pub(super) fn read_status(session: &AgentSession) -> SessionStatus {
    let model = session.model();
    let context = session.context_usage().map(|usage| ContextUsage {
        used: usage.tokens,
        window: usage.context_window,
    });
    let settings = session.settings();
    let line = settings.status_line;
    let totals = line.any().then(|| session.usage_totals());
    // Where automatic compaction starts for the model, as the session
    // checks it; a reserve larger than the window starts it at once.
    let auto_compact = context.and_then(|usage| {
        let compaction = settings.compaction_settings_for(model.as_ref()).ok()?;
        Some(if compaction.enabled {
            AutoCompact::At(u64::try_from(compaction.threshold(usage.window).max(0)).unwrap_or(0))
        } else {
            AutoCompact::Off
        })
    });
    SessionStatus {
        access: read_access(session),
        thinking: model
            .as_ref()
            .filter(|model| model.reasoning)
            .map(|_| session.thinking_level().as_str().to_owned()),
        model: model.map(|model| format!("{}/{}", model.provider, model.id)),
        context,
        tokens: totals.filter(|_| line.tokens).map(|totals| TokenTotals {
            input: totals.input,
            output: totals.output,
        }),
        cache: totals.filter(|_| line.cache).map(|totals| CacheReading {
            read: totals.cache_read,
            write: totals.cache_write,
            hit: totals
                .latest_cache_hit
                .map(|share| (share * 100.0).floor().clamp(0.0, 100.0) as u64),
        }),
        auto_compact,
        callsign: session.telecom().and_then(Result::ok).map(|station| {
            let name = station.callsign().to_owned();
            let pool = bake_coding_agent::telecom::names::pool(&settings.callsigns);
            Callsign {
                hue: bake_coding_agent::telecom::names::hue(&name, &pool),
                name,
            }
        }),
        name: session.session_name(),
    }
}
