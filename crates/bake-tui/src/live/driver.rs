//! The driver's loop and a prompt's life in it: what wakes it, how a
//! prompt is begun and settled, and how notices of background work open
//! a turn of their own.

use super::*;

impl Drop for Driver {
    /// A driver ends through its shutdown, which leaves nothing here; one
    /// that panicked aborts its command and startup refresh, as that
    /// shutdown does, and hands them to the port's handler to await, so a
    /// commit already started still finishes and no fetch outlives the
    /// port.
    fn drop(&mut self) {
        let mut orphans = self.orphans.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(command) = self.command.take() {
            command.abort.abort();
            let task = command.task;
            orphans.push(Box::pin(async move {
                // A replacement the command built is never used.
                if let Ok(Ok(done)) = task.await {
                    done.discard().await;
                }
            }));
        }
        if let Some((task, abort)) = self.startup.take() {
            abort.abort();
            orphans.push(Box::pin(async move {
                let _ = task.await;
            }));
        }
        if let Some(task) = self.update.take() {
            task.abort();
            orphans.push(Box::pin(async move {
                let _ = task.await;
            }));
        }
    }
}

impl Driver {
    pub(super) async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Request>) {
        let mut running: Option<Running> = None;
        self.status();
        self.publish_commands();
        self.publish_background();
        self.publish_mcp();
        // `--offline` stops the one startup network operation.
        if let Some(home) = self.home.clone().filter(|_| !self.offline) {
            let abort = AbortController::new();
            let session = Arc::clone(&self.session);
            let signal = abort.signal();
            let send = Arc::clone(&self.send);
            self.startup = Some((
                tokio::spawn(commands::startup_refresh(
                    session,
                    home,
                    signal,
                    Arc::new(move |update| send(update)),
                )),
                abort,
            ));
        }
        // Nor does `--offline` check for an update.
        if let Some(check) = self.update_check.take().filter(|_| !self.offline) {
            let send = Arc::clone(&self.send);
            self.update = Some(tokio::spawn(async move {
                if let Some(update) = check.await {
                    let notice = Notice::update(&update.latest, &update.installed);
                    send(RuntimeUpdate::UpdateAvailable(update.latest));
                    send(RuntimeUpdate::Commit(vec![Row::Notice(notice)]));
                }
            }));
        }
        // `--resume` opens the session picker before the first prompt; the
        // prompts wait in `held` until it ends, so the replacement it
        // chooses is not refused for prompts that wait. Nobody typed it, so
        // it carries no text: a cancelled picker gives nothing back to the
        // composer ([`Self::refuse`]).
        if self.resume {
            self.resume = false;
            self.command(None, String::new(), commands::RESUME, String::new());
        } else {
            self.release_held();
            if let Some(next) = self.waiting.pop_front() {
                running = Some(self.begin(next));
            }
        }
        self.publish_pending();
        let mut background = tokio::time::interval(BACKGROUND_EVERY);
        background.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !self.gone.is_set() {
            // Subscribed before the check, so a job that settles after it
            // still wakes the loop.
            let mut jobs = self.session.jobs().subscribe();
            if running.is_none() && self.command.is_none() && self.waiting.is_empty() {
                running = self.deliver_notices().await;
            }
            let idle = running.is_none() && self.command.is_none();
            let in_run = running.is_some();
            let next = {
                let settle = async {
                    match running.as_mut() {
                        Some(run) => (&mut run.task).await,
                        None => std::future::pending().await,
                    }
                };
                let commanded = async {
                    match self.command.as_mut() {
                        Some(command) => (&mut command.task).await,
                        None => std::future::pending().await,
                    }
                };
                let settled_job = async {
                    if idle && jobs.changed().await {
                        return;
                    }
                    std::future::pending::<()>().await;
                };
                let mcp_changed = async {
                    match &mut self.mcp {
                        Some(mcp) => mcp.changed().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    joined = settle => Next::Settled(joined),
                    () = settled_job => Next::Jobs,
                    done = commanded => Next::Commanded(done),
                    () = mcp_changed => Next::McpChanged,
                    _ = background.tick() => Next::Background,
                    // Between prompts, turns and commands send the status
                    // as they end; a wake left over is taken by the next run.
                    () = self.status_due.notified(), if in_run => Next::Status,
                    request = inbox.recv() => Next::Request(request),
                    () = self.gone.notify.notified() => Next::Request(None),
                }
            };
            match next {
                Next::Settled(joined) => {
                    if let Some(run) = running.take() {
                        self.settled(run, joined).await;
                    }
                    if let Some(next) = self.waiting.pop_front() {
                        running = Some(self.begin(next));
                        self.publish_pending();
                    }
                }
                // Checked at the top of the loop.
                Next::Jobs => {}
                Next::Commanded(done) => {
                    self.commanded(done, running.as_ref()).await;
                    // The startup picker ended: the command line's prompts
                    // become ordinary waiting prompts, in order.
                    if !self.held.is_empty() && self.command.is_none() {
                        self.release_held();
                        if running.is_none()
                            && let Some(next) = self.waiting.pop_front()
                        {
                            running = Some(self.begin(next));
                        }
                        self.publish_pending();
                    }
                }
                Next::McpChanged => self.publish_mcp(),
                Next::Background => {
                    self.publish_background();
                    self.refresh_access();
                }
                Next::Status => self.refresh_status(),
                Next::Request(None) => break,
                Next::Request(Some(request)) => self.request(request, &mut running).await,
            }
        }
        // A command's dialog reads as cancelled and its fetch is aborted;
        // a commit it has started runs on, and is awaited below.
        let command = self.command.take().map(|command| {
            command.abort.abort();
            drop(command.answers);
            command.task
        });
        let startup = self.startup.take().map(|(task, abort)| {
            abort.abort();
            task
        });
        let update = self.update.take().inspect(JoinHandle::abort);
        // Pi's `dispose`, awaited: the run, its writes, and its requests end
        // before the terminal is given back.
        if let Some(desk) = &self.desk {
            desk.close();
        }
        shut_down(&self.session, self.approvals.as_ref()).await;
        if let Some(subscription) = self.subscription.take() {
            subscription.unsubscribe();
        }
        if let Some(command) = command
            && let Ok(Ok(done)) = command.await
        {
            // A replacement the command built is never used.
            done.discard().await;
        }
        if let Some(startup) = startup {
            let _ = startup.await;
        }
        if let Some(update) = update {
            let _ = update.await;
        }
        if let Some(run) = running {
            let _ = run.task.await;
        }
        for abort in self.aborts.drain(..) {
            let _ = abort.await;
        }
    }

    pub(super) fn send(&self, update: RuntimeUpdate) {
        (self.send)(update);
    }

    pub(super) fn refuse(&self, id: Option<u64>, text: String, reason: String) {
        match id {
            Some(id) => {
                self.send(RuntimeUpdate::Refused { id, reason });
            }
            // A command-line prompt has no draft; its text comes back. The
            // startup picker has no text, so nothing comes back and no
            // notice shows.
            None if !text.trim().is_empty() => {
                self.send(RuntimeUpdate::Returned(vec![text]));
            }
            None => {}
        }
    }

    /// The names of the session's prompt templates, which a slash prompt
    /// may name ([`refused_command`]).
    pub(super) fn template_names(&self) -> Vec<String> {
        self.session
            .prompt_templates()
            .iter()
            .map(|template| template.name.clone())
            .collect()
    }

    /// The names of the session's loaded skills, for bare `/<name>` shorthand
    /// rewriting ([`rewrite_skill_shorthand`]).
    pub(super) fn skill_names(&self) -> Vec<String> {
        self.session
            .skills()
            .iter()
            .map(|skill| skill.name.clone())
            .collect()
    }

    /// Makes the command line's prompts waiting prompts, in order, but for
    /// those [`command_line_refusal`] refuses, checked against the session
    /// in use now, after any startup `/resume`. The refused ones never
    /// reach the session: their texts go into the draft together, in
    /// order, with the first one's reason, and the rest still run, as Pi
    /// runs each initial message after one that fails.
    pub(super) fn release_held(&mut self) {
        let templates = self.template_names();
        let skills = self.skill_names();
        let mut declined = Vec::new();
        let mut reason = None;
        for mut prompt in std::mem::take(&mut self.held) {
            if let Some(rewritten) =
                rewrite_skill_shorthand(prompt.input.draft(), &templates, &skills)
            {
                prompt.input = UserPrompt::new(rewritten);
            }
            match command_line_refusal(prompt.input.draft(), &templates) {
                Some(why) => {
                    reason.get_or_insert(why);
                    declined.push(prompt.input.into_draft());
                }
                None => self.waiting.push_back(prompt),
            }
        }
        if let Some(reason) = reason {
            self.send(RuntimeUpdate::Declined {
                texts: declined,
                reason,
            });
        }
    }

    pub(super) fn begin(&mut self, prompt: Queued) -> Running {
        self.projector
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin(prompt.id);
        self.turns += 1;
        self.send(RuntimeUpdate::TurnStarted {
            seed: format!("{}-{}", self.session.session_id(), self.turns),
        });
        let session = Arc::clone(&self.session);
        let Queued { id, input, images } = prompt;
        let text = input.draft().to_owned();
        let control = RunControl::default();
        let task = tokio::spawn({
            let control = control.clone();
            async move {
                session
                    .prompt_input_with_control(input, images, control)
                    .await
            }
        });
        Running {
            task,
            control,
            id,
            text,
            cancelled: false,
            notice: false,
        }
    }

    /// Opens a turn for the notices of background jobs that settled, and
    /// the messages and notices of subagents that arrived, while the
    /// session was idle, `tool-jobs`' `wakeup` delivery, while the
    /// wake budget lasts; past it the session keeps them for the next
    /// prompt ([`AgentSession::deliver_job_notices`]).
    pub(super) async fn deliver_notices(&mut self) -> Option<Running> {
        let jobs = self.session.jobs();
        // A settled job not yet reported, or a subagent's message or
        // settlement notice.
        if !jobs.has_undelivered() {
            return None;
        }
        if !jobs.notice_would_wake() {
            // Kept for the next prompt; no turn opens here, even if a
            // release lands meanwhile. A held message stays in the
            // registry: its release opens the turn on the next pass.
            self.session.keep_job_notices();
            return None;
        }
        self.projector
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin(None);
        self.turns += 1;
        self.send(RuntimeUpdate::TurnStarted {
            seed: format!("{}-{}", self.session.session_id(), self.turns),
        });
        let session = Arc::clone(&self.session);
        let control = RunControl::default();
        let task = tokio::spawn({
            let control = control.clone();
            async move { session.deliver_job_notices_with_control(control).await }
        });
        Some(Running {
            task,
            control,
            id: None,
            text: String::new(),
            cancelled: false,
            notice: true,
        })
    }

    pub(super) async fn settled(
        &mut self,
        run: Running,
        joined: Result<Result<RunOutcome, String>, tokio::task::JoinError>,
    ) {
        // The run's abort ends before anything else starts.
        for abort in self.aborts.drain(..) {
            let _ = abort.await;
        }
        let (admitted, displayed_error, mut updates) = {
            let mut projector = self
                .projector
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (
                projector.admitted(),
                projector.last_error().map(str::to_owned),
                projector.finish(),
            )
        };
        let (outcome, failure) = match joined {
            Ok(Ok(RunOutcome::FinishedTurn)) => (Outcome::Completed, None),
            Ok(Ok(RunOutcome::Cancelled)) => (Outcome::Interrupted, None),
            Ok(Ok(outcome @ RunOutcome::BudgetExhausted { .. })) => {
                (Outcome::Failed, Some(outcome.to_string()))
            }
            Ok(Ok(RunOutcome::Failed { message })) | Ok(Err(message)) => {
                (Outcome::Failed, Some(message))
            }
            Err(error) => (
                Outcome::Failed,
                Some(format!("The agent task failed: {error}")),
            ),
        };
        for update in updates.drain(..) {
            self.send(update);
        }
        if admitted {
            if let Some(message) =
                failure.filter(|message| Some(message) != displayed_error.as_ref())
            {
                self.send(RuntimeUpdate::Commit(vec![Row::Error(message)]));
            }
        } else if run.notice {
            // A notice turn has no draft to give back.
            if let Some(message) = failure {
                self.send(RuntimeUpdate::Commit(vec![Row::Error(message)]));
            }
        } else {
            // The agent never took the prompt: refused, such as without an
            // API key, or cancelled first. Its draft goes back.
            let reason = failure.unwrap_or_else(|| INTERRUPTED_PROMPT.into());
            self.refuse(run.id, run.text, reason);
        }
        self.send(RuntimeUpdate::TurnEnded(outcome));
        self.status();
        if run.cancelled {
            return;
        }
        // A steer that arrived as the run was ending stays queued with no
        // run to take it; it runs next, ahead of the other waiting prompts.
        if !self.session.queued_messages().is_empty() {
            for input in self.session.clear_queued_inputs().into_iter().rev() {
                self.waiting.push_front(Queued {
                    id: None,
                    input,
                    images: Vec::new(),
                });
            }
            self.publish_pending();
        }
    }

    /// Sends the session's skills and prompt templates when they changed,
    /// sanitized to single-line, control-free, bounded text for the slash
    /// menu.
    pub(super) fn publish_commands(&mut self) {
        let commands = dynamic_commands(&self.session);
        if commands != self.commands {
            self.commands = commands.clone();
            self.send(RuntimeUpdate::Commands(commands));
        }
    }
}

/// Builds the session's sanitized dynamic slash-menu entries: skills first,
/// then prompt templates, in the session's loaded order.
pub(super) fn dynamic_commands(
    session: &AgentSession,
) -> Vec<bake_tui_view::runtime::DynamicCommand> {
    use bake_tui_view::completion::{
        MAX_DYNAMIC_DESCRIPTION, MAX_DYNAMIC_HINT, MAX_DYNAMIC_NAME, sanitize_inline, sanitize_name,
    };
    use bake_tui_view::runtime::{DynamicCommand, DynamicCommandKind};

    let mut out = Vec::with_capacity(session.skills().len() + session.prompt_templates().len());
    for skill in session.skills() {
        let name = sanitize_name(&skill.name, MAX_DYNAMIC_NAME);
        if name.is_empty() {
            continue;
        }
        out.push(DynamicCommand {
            name,
            hint: None,
            description: sanitize_inline(&skill.description, MAX_DYNAMIC_DESCRIPTION),
            kind: DynamicCommandKind::Skill,
        });
    }
    for template in session.prompt_templates() {
        let name = sanitize_name(&template.name, MAX_DYNAMIC_NAME);
        if name.is_empty() {
            continue;
        }
        let hint = template
            .argument_hint
            .as_deref()
            .map(|h| sanitize_inline(h, MAX_DYNAMIC_HINT))
            .filter(|h| !h.is_empty());
        out.push(DynamicCommand {
            name,
            hint,
            description: sanitize_inline(&template.description, MAX_DYNAMIC_DESCRIPTION),
            kind: DynamicCommandKind::Template,
        });
    }
    out
}

/// How a command that ran as the session's work ended, for the bar. Only
/// the command's own cancellation is an interruption: a failure, such as a
/// compaction whose write failed before a late Esc, stays a failure.
pub(super) fn work_outcome(outcome: &commands::Outcome) -> Outcome {
    match outcome {
        Ok(_) => Outcome::Completed,
        Err(reason) if reason == commands::CANCELLED => Outcome::Interrupted,
        Err(_) => Outcome::Failed,
    }
}

/// Why a prompt a cancel stopped before the agent took it came back.
pub(super) const INTERRUPTED_PROMPT: &str =
    "Stopped before it was sent; your prompt is back in the draft.";

/// Rewrites a bare `/<name> ...` prompt to `/skill:<name> ...` when `<name>`
/// is neither a built-in command nor a prompt template and matches exactly
/// one loaded skill's name. Built-in commands and prompt templates win;
/// everything else returns `None`.
pub(super) fn rewrite_skill_shorthand(
    text: &str,
    templates: &[String],
    skills: &[String],
) -> Option<String> {
    if commands::parse(text).is_some() {
        return None;
    }
    let rest = text.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let word = &rest[..end];
    if word.is_empty() || word.starts_with("skill:") || templates.iter().any(|name| name == word) {
        return None;
    }
    if skills.iter().filter(|name| name.as_str() == word).count() != 1 {
        return None;
    }
    Some(format!("/skill:{word}{}", &rest[end..]))
}

/// Why a composer slash prompt that names none of [`commands::COMMANDS`]
/// is refused: it names a command-like word that is neither `/skill:name`
/// nor one of `templates`, so it never reaches the model.
/// Text whose first word is not command-like, such as a path, goes to the
/// model as Pi sends it. Interactive command-line prompts are checked by
/// [`command_line_refusal`]; print and RPC mode check neither.
pub(super) fn refused_command(text: &str, templates: &[String]) -> Option<String> {
    let word = text
        .trim_start()
        .strip_prefix('/')?
        .split_whitespace()
        .next()?;
    if word.starts_with("skill:") || templates.iter().any(|name| name == word) {
        return None;
    }
    let command_like = word
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    command_like.then(|| unknown_command(word))
}

/// Why an interactive command-line prompt is refused: as the composer's
/// is ([`refused_command`]), and also when it names one of
/// [`commands::COMMANDS`], which run only from the composer.
pub(super) fn command_line_refusal(text: &str, templates: &[String]) -> Option<String> {
    if let Some((name, _)) = commands::parse(text) {
        return Some(format!(
            "/{name} runs only from the composer; press Enter to run it from your draft."
        ));
    }
    refused_command(text, templates)
}

/// The refusal of a command-like word that names no command or template.
pub(super) fn unknown_command(word: &str) -> String {
    format!("/{word} is not a command or prompt template; your draft is kept.")
}
