//! The version of each file a session last saw, so `write` does not
//! replace changes it never saw.
//!
//! `read` records the file's version before it reads, and `write` and
//! `edit` record what they leave. A `write` over a file whose version has
//! changed since then is refused: a person, a formatter, a command, or
//! another session changed it, and replacing the whole file would drop that
//! change. The refusal shows a file that fits a `read` result and records
//! it as seen, so the model can write again at once; a larger file must be
//! read again. A file the session never saw is
//! written as before. `edit` needs no check, since it matches against the
//! current contents; it refreshes the record only when the file was still
//! as the session last saw it, so an edit does not hide an earlier change
//! from a later `write`.
//!
//! A version is the length and modification time of the regular file the
//! path names, links followed. It is advisory: a change that keeps both is
//! not seen, and nothing here excludes other processes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use crate::tools::file_mutation_queue::mutation_key;

/// One file's length and modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    len: u64,
    modified: Option<SystemTime>,
}

/// The version of the regular file at `path` now; `None` when there is no
/// such file.
pub(crate) fn current(path: &Path) -> Option<Version> {
    let metadata = std::fs::metadata(path).ok()?;
    metadata.is_file().then(|| Version {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

/// The versions one session's file tools last saw, shared by its `read`,
/// `write`, and `edit`. Clones share the record; each session, subagents
/// included, has its own.
#[derive(Debug, Clone, Default)]
pub struct FileVersions(Arc<Mutex<HashMap<PathBuf, Version>>>);

impl FileVersions {
    /// An empty record.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `version` as what the session saw of `path`; `None`
    /// records nothing.
    pub(crate) fn record(&self, path: &Path, version: Option<Version>) {
        let (Some(version), Ok(key)) = (version, mutation_key(path)) else {
            return;
        };
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, version);
    }

    /// Whether `path`, now at `now`, differs from the version the session
    /// last saw. A file never seen, or one that no longer exists, has not
    /// changed.
    pub(crate) fn changed(&self, path: &Path, now: Option<Version>) -> bool {
        let (Some(now), Ok(key)) = (now, mutation_key(path)) else {
            return false;
        };
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .is_some_and(|seen| *seen != now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use crate::tools::truncate::DEFAULT_MAX_BYTES;

    fn set_modified(path: &Path, seconds: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn a_file_changes_only_against_what_the_session_saw() {
        let dir = TempDir::new("file-versions");
        let path = dir.path().join("notes.txt");
        let versions = FileVersions::new();
        assert!(!versions.changed(&path, current(&path)), "no file");

        std::fs::write(&path, "one").unwrap();
        set_modified(&path, 1_000);
        assert!(!versions.changed(&path, current(&path)), "never seen");

        versions.record(&path, current(&path));
        assert!(!versions.changed(&path, current(&path)), "unchanged");

        std::fs::write(&path, "two").unwrap();
        set_modified(&path, 1_000);
        assert!(
            !versions.changed(&path, current(&path)),
            "same length and time"
        );

        std::fs::write(&path, "three").unwrap();
        assert!(versions.changed(&path, current(&path)), "longer");

        versions.record(&path, current(&path));
        set_modified(&path, 2_000);
        assert!(versions.changed(&path, current(&path)), "touched");

        std::fs::remove_file(&path).unwrap();
        assert!(!versions.changed(&path, current(&path)), "removed");
    }

    #[test]
    fn clones_share_one_record_and_new_records_do_not() {
        let dir = TempDir::new("file-versions-clones");
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "a").unwrap();
        let versions = FileVersions::new();
        versions.clone().record(&path, current(&path));
        std::fs::write(&path, "ab").unwrap();
        assert!(versions.changed(&path, current(&path)));
        assert!(!FileVersions::new().changed(&path, current(&path)));
    }

    async fn call(tool: &bake_agent::AgentTool, args: serde_json::Value) -> Result<(), String> {
        (tool.execute)(
            "call".into(),
            args,
            None,
            bake_agent::AgentToolUpdateCallback::ignore(),
            bake_agent::ToolContext::detached(),
        )
        .await
        .map(drop)
    }

    /// `read`, `write`, and `edit` built for one session, natively and in
    /// their sandboxed forms, sharing that session's record.
    fn session_tools(cwd: &Path) -> Vec<(&'static str, [bake_agent::AgentTool; 3])> {
        use crate::permissions::{
            ApprovalPolicy, NoApprover, StandingPermissions, ToolPermissions,
            owned_sandbox_file_tools,
        };
        use crate::tools::index::{ToolsOptions, create_tool_definition};
        let build = |sandboxed: bool| {
            let options = ToolsOptions::default();
            let native: Vec<_> = ["read", "write", "edit"]
                .iter()
                .map(|name| create_tool_definition(name, cwd, &options).unwrap())
                .collect();
            let definitions = if sandboxed {
                let permissions = ToolPermissions::new(
                    Arc::new(StandingPermissions::new(
                        bake_sandbox::SandboxMode::WorkspaceWrite,
                        ApprovalPolicy::Never,
                        "workspace-write",
                        cwd,
                        None,
                    )),
                    Arc::new(NoApprover),
                    Arc::new(bake_sandbox::UnavailableProvider::new(None)),
                );
                owned_sandbox_file_tools(native, cwd, &permissions, None, &options.files)
            } else {
                native
            };
            let mut tools = definitions.into_iter().map(|definition| definition.tool);
            [
                tools.next().unwrap(),
                tools.next().unwrap(),
                tools.next().unwrap(),
            ]
        };
        vec![("native", build(false)), ("sandboxed", build(true))]
    }

    #[tokio::test]
    async fn write_refuses_a_file_changed_since_the_session_saw_it() {
        let dir = TempDir::new("file-versions-tools");
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        for (label, [read, write, edit]) in session_tools(&cwd) {
            let name = format!("{label}.txt");
            let path = cwd.join(&name);
            let write_args = |content: &str| serde_json::json!({"path": name, "content": content});
            let contents = || std::fs::read_to_string(&path).unwrap();

            call(&write, write_args("a\n")).await.expect(label);
            call(&write, write_args("b\n")).await.expect(label);
            assert_eq!(contents(), "b\n", "{label}: its own writes");

            std::fs::write(&path, "b\nfrom the user\n").unwrap();
            let refused = call(&write, write_args("c\n")).await.unwrap_err();
            assert_eq!(
                refused,
                format!(
                    "Could not write file: {name}. It changed after this session last read or wrote it, and was left unchanged. Its current contents follow; to replace them, write it again.\n\nb\nfrom the user\n"
                ),
                "{label}"
            );
            assert_eq!(contents(), "b\nfrom the user\n", "{label}");
            call(&write, write_args("b\nfrom the user\nand the model\n"))
                .await
                .expect(label);

            std::fs::write(&path, "b\nfrom the user\n").unwrap();

            let edited =
                serde_json::json!({"path": name, "edits": [{"oldText": "b\n", "newText": "c\n"}]});
            call(&edit, edited).await.expect(label);
            assert_eq!(contents(), "c\nfrom the user\n", "{label}: edit applies");
            assert!(
                call(&write, write_args("d\n")).await.is_err(),
                "{label}: an edit does not hide the earlier change"
            );

            call(&read, serde_json::json!({"path": name}))
                .await
                .expect(label);
            call(&write, write_args("d\n")).await.expect(label);
            assert_eq!(contents(), "d\n", "{label}: read again");

            let edited =
                serde_json::json!({"path": name, "edits": [{"oldText": "d", "newText": "e"}]});
            call(&edit, edited).await.expect(label);
            call(&write, write_args("f\n")).await.expect(label);
            assert_eq!(contents(), "f\n", "{label}: its own edit");
        }
    }

    #[tokio::test]
    async fn a_refusal_shows_only_a_file_that_fits_a_read() {
        let dir = TempDir::new("file-versions-large");
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        let (_, [read, write, _]) = session_tools(&cwd).remove(0);
        for (name, original) in [
            ("large.txt", "x".repeat(DEFAULT_MAX_BYTES + 1).into_bytes()),
            ("binary.bin", b"\xff\xfe".to_vec()),
        ] {
            let path = cwd.join(name);
            std::fs::write(&path, b"seen").unwrap();
            call(&read, serde_json::json!({"path": name}))
                .await
                .unwrap();
            std::fs::write(&path, &original).unwrap();
            let args = serde_json::json!({"path": name, "content": "new"});
            assert_eq!(
                call(&write, args.clone()).await.unwrap_err(),
                format!(
                    "Could not write file: {name}. It changed after this session last read or wrote it, and was left unchanged. Read it again, then write or edit it."
                )
            );
            assert!(call(&write, args).await.is_err(), "{name}: still unseen");
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
    }

    #[tokio::test]
    async fn sessions_keep_separate_records() {
        let dir = TempDir::new("file-versions-sessions");
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(cwd.join("shared.txt"), "one\n").unwrap();
        let mut sessions = session_tools(&cwd).into_iter();
        let (_, [read, write, _]) = sessions.next().unwrap();
        let (_, [_, other_write, _]) = sessions.next().unwrap();
        call(&read, serde_json::json!({"path": "shared.txt"}))
            .await
            .unwrap();
        call(
            &other_write,
            serde_json::json!({"path": "shared.txt", "content": "two, longer\n"}),
        )
        .await
        .unwrap();
        assert!(
            call(
                &write,
                serde_json::json!({"path": "shared.txt", "content": "three\n"})
            )
            .await
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(cwd.join("shared.txt")).unwrap(),
            "two, longer\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_and_its_target_are_one_file() {
        let dir = TempDir::new("file-versions-link");
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, "a").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let versions = FileVersions::new();
        versions.record(&link, current(&link));
        std::fs::write(&target, "ab").unwrap();
        assert!(versions.changed(&target, current(&target)));
        assert!(versions.changed(&link, current(&link)));
    }
}
