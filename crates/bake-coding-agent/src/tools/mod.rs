//! Pi's coding tools and their building blocks (v1.1.0; see the crate's
//! `NOTICE`).
//!
//! | Module | Pi source |
//! |---|---|
//! | [`read`], [`write`](mod@write), [`edit`], [`ls`], [`find`], [`grep`] | `src/core/tools/{read,write,edit,ls,find,grep}.ts` |
//! | [`edit_diff`] | `src/core/tools/edit-diff.ts`, with jsdiff 8.0.4's line diff and patch |
//! | [`edit_closest`] | Bake's own: the closest text a failed `edit`'s error names |
//! | [`file_versions`] | Bake's own: what a session last saw of each file, so `write` does not replace a change it never saw |
//! | [`path_utils`] | `src/core/tools/path-utils.ts`, `src/utils/paths.ts` |
//! | [`definition`] | `src/core/tools/tool-definition-wrapper.ts` |
//! | [`index`] | `src/core/tools/index.ts`, and the tool selection of `settings-manager.ts`, `sdk.ts`, and `mcp-servers.ts` |
//! | [`image`] | `src/utils/{mime,exif-orientation,image-convert,image-resize-core,image-resize,image-process,tool-result-images}.ts` |
//! | [`bash`] | `src/core/tools/bash.ts`, `src/utils/{shell,child-process}.ts`; owns each command's process tree |
//! | [`truncate`], [`output_accumulator`], [`file_mutation_queue`] | `src/core/tools/{truncate,output-accumulator,file-mutation-queue}.ts` |
//! | [`codemode`] | Pi v1.3.0 `src/extensions/codemode/{tool,execute,index}.ts`, over [`bake_codemode`] |
//! | [`visualize`] | Bake's own: a render-only chart, table, diagram, and SVG image tool |
//!
//! Every tool is a [`bake_agent::AgentTool`] whose names, descriptions,
//! schemas, results, and errors are Pi's, except where Bake adds to an
//! error: the closest text of a failed `edit`, `bash`'s refusal of a
//! `timeout` of 0 or less, and `write`'s refusal to replace a file that
//! changed since the session last saw it ([`file_versions`]). Blocking file work runs on
//! Tokio's blocking pool and is awaited, aborted or not; `write` and `edit`
//! run inside the file's mutation queue. Tools built through
//! [`index::ToolsOptions::owner`] put that work under the session's
//! [`WorkGate`](crate::owned_work::WorkGate), whose close waits for it;
//! the public per-tool constructors, such as
//! [`write::create_write_tool_definition`] and
//! [`edit::create_edit_tool_definition`], leave it unowned, and an
//! embedder that uses them must await every call to its end itself. `grep` and `find` spawn `rg` and
//! `fd` from `PATH` ([`process`]) and kill and reap them on abort. Pi's `bash`
//! tool joins through [`index::ToolsOptions::bash`].

pub mod bash;
pub mod codemode;
pub mod definition;
pub mod edit;
pub mod edit_closest;
pub mod edit_diff;
pub mod file_mutation_queue;
pub mod file_versions;
pub mod find;
pub mod grep;
pub mod image;
pub mod index;
pub mod job_tools;
pub mod ls;
pub mod output_accumulator;
pub mod path_utils;
pub mod process;
pub mod read;
pub mod truncate;
pub mod visualize;
pub mod web_tools;
pub mod write;

// The recorded cases use POSIX paths, so the replay runs on Unix only.
#[cfg(all(test, unix))]
mod golden_replay;
mod head;
pub(crate) mod js;
mod jsdiff;
mod node_error;
pub(crate) mod output_files;
pub(crate) mod utf8;
