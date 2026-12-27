//! The `write` tool, ported from Pi `src/core/tools/write.ts` (v1.12.0
//! `145f6b3a1f9239e82e587ad60a17290227ae1b55`; see the crate's `NOTICE`):
//! creates parent directories, then writes the content as UTF-8, inside the
//! file's mutation queue on Tokio's blocking pool. Leading `@` and Unicode
//! spaces are kept as written (Pi 1.11.0 #12758). An abort is observed
//! between steps and never releases the queue while a step runs. Under the
//! session's owner that blocking work holds a permit, so shutdown waits for
//! a write even when its run was dropped
//! ([`crate::tools::index::ToolsOptions::owner`]). Pi's pluggable
//! `WriteOperations` are not ported; [`execute_guarded`] is Bake's seam for
//! the sandbox's containment check.
//!
//! Unlike Pi, a write over a file that changed since the session last read
//! or wrote it is refused, and the file left as it is
//! ([`crate::tools::file_versions`]). The refusal shows a file that fits a
//! `read` result, which then counts as seen.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use bake_agent::{AgentTool, AgentToolResult, ToolReplay};
use bake_ai::{AbortSignal, ConstrainedSampling, StrictPreference};
use serde_json::{Value, json};

use crate::tools::definition::{
    ABORTED, MutationGuard, MutationTarget, ToolDefinition, boxed, mutation_target, run_blocking,
    string_arg, target_error, text_result,
};
use crate::tools::file_mutation_queue::with_file_mutation_queue;
use crate::tools::file_versions::{self, FileVersions};
use crate::tools::node_error;
use crate::tools::path_utils::resolve_to_cwd;
use crate::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

/// Pi's `writeToolSystemPromptContribution` snippet.
pub const WRITE_PROMPT_SNIPPET: &str = "Create or overwrite files";
/// Bake's `write` contributes no prompt guidelines; the tool description
/// already documents creating, overwriting, and parent directory creation.
pub const WRITE_PROMPT_GUIDELINES: &[&str] = &[];

fn parameters() -> Value {
    json!({
        "type": "object",
        "required": ["path", "content"],
        "properties": {
            "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
            "content": { "type": "string", "description": "Content to write to the file" },
        },
    })
}

/// Pi's `createWriteToolDefinition`. Its blocking work has no owner: a
/// dropped call's write runs to its end unawaited.
///
/// For embedders only; `bake` builds its tools under the session's
/// [`WorkGate`](crate::owned_work::WorkGate)
/// ([`crate::tools::index::ToolsOptions::owner`]). An embedder that shuts
/// down while a call may be running must await each call's future to its
/// end before it treats the file as settled or ends the runtime: dropping
/// the future does not stop the write, and nothing waits for it.
pub fn create_write_tool_definition(cwd: &Path) -> ToolDefinition {
    owned_write_tool_definition(cwd, None, FileVersions::new())
}

/// [`create_write_tool_definition`] whose blocking work `owner` owns: its
/// close waits for a call's write, even one whose run was dropped, and a
/// call made once it is closing is refused. `files` is the session's
/// record of what it last saw of each file.
pub(crate) fn owned_write_tool_definition(
    cwd: &Path,
    owner: Option<crate::owned_work::WorkGate>,
    files: FileVersions,
) -> ToolDefinition {
    let cwd = cwd.to_path_buf();
    let mut tool = AgentTool::new(
        "write",
        "write",
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
        parameters(),
        move |_id, args, signal, _update, _ctx| {
            boxed(execute_owned(
                cwd.clone(),
                args,
                signal,
                None,
                owner.clone(),
                files.clone(),
            ))
        },
    );
    tool.replay = Some(ToolReplay::Never);
    tool.effect = Some(bake_agent::ToolEffect::Write);
    tool.constrained_sampling = Some(ConstrainedSampling::JsonSchema {
        strict: StrictPreference::Prefer,
    });
    ToolDefinition {
        tool,
        prompt_snippet: Some(WRITE_PROMPT_SNIPPET.into()),
        prompt_guidelines: None,
    }
}

/// Pi's `createWriteTool`.
pub fn create_write_tool(cwd: &Path) -> AgentTool {
    create_write_tool_definition(cwd).tool
}

/// Runs a `write` call, first passing the target to `guard` inside its
/// mutation queue, after the first abort check and before any effect; the
/// directories and the file are then made through the target the guard
/// returns. The blocking work has no owner: as for
/// [`create_write_tool_definition`], the embedder must await the future to
/// its end, since a dropped one still writes.
pub async fn execute_guarded(
    cwd: PathBuf,
    args: Value,
    signal: Option<AbortSignal>,
    guard: Option<MutationGuard>,
) -> Result<AgentToolResult, String> {
    execute_owned(cwd, args, signal, guard, None, FileVersions::new()).await
}

/// [`execute_guarded`] with the blocking work under `owner`, checked
/// against and recorded in `files`.
pub(crate) async fn execute_owned(
    cwd: PathBuf,
    args: Value,
    signal: Option<AbortSignal>,
    guard: Option<MutationGuard>,
    owner: Option<crate::owned_work::WorkGate>,
    files: FileVersions,
) -> Result<AgentToolResult, String> {
    let path = string_arg(&args, "path");
    let content = string_arg(&args, "content");
    let absolute = resolve_to_cwd(&path, &cwd)?;
    run_blocking(owner, move || {
        let check = || {
            if signal.as_ref().is_some_and(AbortSignal::aborted) {
                Err(ABORTED.to_owned())
            } else {
                Ok(())
            }
        };
        let outcome = with_file_mutation_queue(&absolute, || {
            Ok(write(
                &absolute,
                &path,
                &content,
                &check,
                guard.as_ref(),
                &files,
            ))
        })
        .map_err(|error| node_error::message(&error, "realpath", Some(&absolute)))?;
        outcome?;
        Ok(text_result(format!("Successfully wrote to {path}"), None))
    })
    .await
}

fn write(
    path: &Path,
    shown: &str,
    content: &str,
    check: &dyn Fn() -> Result<(), String>,
    guard: Option<&MutationGuard>,
    files: &FileVersions,
) -> Result<(), String> {
    check()?;
    // The guard's target carries every later step, so the call writes what
    // the guard checked.
    let target = mutation_target(guard, path)?;
    let target = target.as_ref();
    let now = file_versions::current(path);
    if files.changed(path, now) {
        return Err(refuse_stale(target, path, shown, now, files));
    }
    if let Some(dir) = path.parent() {
        target
            .create_parent_dirs()
            .map_err(|error| target_error(target, &error, "mkdir", dir))?;
    }
    check()?;
    target
        .create()
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .map_err(|error| target_error(target, &error, "open", path))?;
    files.record(path, file_versions::current(path));
    check()
}

/// The refusal of a write over a file that changed since the session saw
/// it. A file that fits a `read` result is shown, and its version recorded
/// as seen, so the model can write again without reading it first.
fn refuse_stale(
    target: &dyn MutationTarget,
    path: &Path,
    shown: &str,
    now: Option<file_versions::Version>,
    files: &FileVersions,
) -> String {
    let refusal = format!(
        "Could not write file: {shown}. It changed after this session last read or wrote it, and was left unchanged."
    );
    let mut bytes = Vec::new();
    let contents = target
        .open_read()
        .and_then(|file| {
            file.take(DEFAULT_MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .ok()
        .filter(|_| bytes.len() <= DEFAULT_MAX_BYTES)
        .and_then(|_| std::str::from_utf8(&bytes).ok())
        .filter(|text| text.lines().count() <= DEFAULT_MAX_LINES);
    match contents {
        Some(text) => {
            files.record(path, now);
            format!(
                "{refusal} Its current contents follow; to replace them, write it again.\n\n{text}"
            )
        }
        None => format!("{refusal} Read it again, then write or edit it."),
    }
}
