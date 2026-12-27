# Bake development

This workspace builds `bake`, Bake's terminal coding agent. Run Cargo from the repository root so the toolchain pinned in `rust-toolchain.toml` applies. The product ships as one executable with embedded user documentation and needs no Node or Bun at runtime. Bake releases Linux x86_64 and Windows x64; macOS support follows later ([direction](direction.md)).

## Run

From the repository root, build and run with Cargo:

```sh
cargo run --locked -p bake-cli --
cargo run --locked -p bake-cli -- --inline -c
cargo run --locked -p bake-cli -- preview
cargo run --locked -p bake-cli -- -p "explain this repository"
cargo run --locked -p bake-cli -- --help
cargo run --locked -p bake-cli -- docs
cargo run --locked -p bake-cli -- --self-check
```

Bake reads `BAKE_HOME`, defaulting to `~/.bake`. `bake docs models` describes CLIProxyAPI sign-in; `bake docs settings` describes settings. Interactive and print modes share the same agent session, tools, model adapters, and Pi-format session storage. `bake preview` uses a fixture runtime with the same view components. The executable's [documentation](../crates/bake-cli/docs/) owns current commands and terminal behavior.

## Crates

Each row says what a crate owns. The crate's own module documentation describes its API; keep the row to one or two sentences.

| Crate | Responsibility |
|---|---|
| [`bake-agent`](../crates/bake-agent/) | The agent loop and stateful agent, ported from Pi's `agent` package, with Bake's ordering of a response's tool calls by the effect each tool declares (`ToolEffect`) and the error a call to a tool it was not given reads, naming the tools it has (`unknown_tool_message`) |
| [`bake-ai`](../crates/bake-ai/) | Provider-neutral model streaming, ported from Pi's `ai` package |
| [`bake-cli`](../crates/bake-cli/) | The `bake` executable: launch options, embedded docs, print and RPC modes, and update commands |
| [`bake-codemode`](../crates/bake-codemode/) | Pi's codemode engine: the pinned QuickJS-NG WebAssembly binary run in process by Wasmtime, its prelude, declarations, and tool-search ranking, and the bounds that end a script: its deadline, its busy budget (`Limits::busy`), memory, and the calls it may leave waiting; no agent types |
| [`bake-coding-agent`](../crates/bake-coding-agent/) | Pi's coding-agent services for Bake: agent sessions over `bake-session`'s store (re-exported as its `session`, `home`, and `json_store` modules), compaction, models and the CLIProxyAPI route, prompts and skills (`UserPrompt::composer` opts into inline skill expansion and `AgentSession::clear_queued_inputs` preserves prepared steers and their drafts), the tools (files, bash, web, `visualize`, `ask_user`, codemode; `FileVersions`, shared through `ToolsOptions::files`, keeps `write` from replacing a file changed since the session saw it), the permission layer over `bake-sandbox`, MCP servers, plugins, hooks, opt-in subagents, reminders, telecom, and spawned agents, non-mutating prompt/tool inspection (`AgentSession::inspect_context`, `SessionContextReport`), and the opt-in context files found while working, which listeners see as `SessionEvent::NestedContext`. Its `JobRegistry` carries their notices to the model, with the wake depth that ends chains of turns and telecom's mail held past its wake budget (`JobRegistry::post_held`) |
| [`bake-eval`](../crates/bake-eval/) | The paired evaluation runner, never shipped: runs two built `bake` executables on the tasks in its `tasks/`, each sample in a home of its own. Records include process and task verdicts, observed tool failures and retries, and efficiency for pairs that passed in both arms under `docs/evaluations/` |
| [`bake-mcp`](../crates/bake-mcp/) | The Model Context Protocol client, ported from Pi's `mcp` package, over stdio and Streamable HTTP, supporting both handshake revisions and the stateless `2026-07-28` revision (`server/discover`, `Mcp-Param-*` headers, multi-round `input_required`, and `subscriptions/listen`) |
| [`bake-mermaid`](../crates/bake-mermaid/) | A bounded, total Mermaid-to-text renderer adapted from OpenAI Codex's `codex-mermaid` (Apache-2.0) |
| [`bake-plugin-sdk`](../crates/bake-plugin-sdk/) | Guest-side bindings for the `bake:plugin@0.1.0` WIT contract, for components built for `wasm32-wasip2` |
| [`bake-process`](../crates/bake-process/) | The owner of a spawned child and its whole process tree: a Unix process group or a Windows Job, and kill or detach settled to observed quiescence |
| [`bake-release`](../crates/bake-release/) | The release tool, never shipped: prepare, preflight, pack, license bundle, glibc floor, install rehearsal, manifest signing, publish, and the live check |
| [`bake-sandbox`](../crates/bake-sandbox/) | Process confinement: sandbox modes, per-call policies, escalation outcomes, and the backends behind the provider seam |
| [`bake-session`](../crates/bake-session/) | Pi's session store: Pi-format JSON Lines session trees with one writer per file, synced appends and rewrites, torn-tail recovery, listing, search, and fuzzy matching; the Bake home; and the locked JSON file store behind `settings.json` and `auth.json`. Its `testing` feature gives consumers' tests its fault injection |
| [`bake-svg`](../crates/bake-svg/) | Bounded SVG on resvg for `visualize`: size and element limits, no linked resources, text and shape reports, and rendering |
| [`bake-tui`](../crates/bake-tui/) | Terminal ownership and effects: input, clipboard, the startup terminal query, title, notifications, and program status, images, the event loop, and live and fixture runtimes, including composer skill invocation and pending draft restoration |
| [`bake-tui-view`](../crates/bake-tui-view/) | Pure editor and presentation state: key bindings, file and skill mentions in the composer, the transcript and its tool and skill invocation cards, dialogs, the status line, the crew panel and a spawned agent's transcript, `visualize` drawings, selection copy feedback (`CopyOutcome`), and layout |
| [`bake-update`](../crates/bake-update/) | Signed release verification, bounded downloads, installation locks, atomic updates with progress reports (`Progress`), and rollback |

Dependencies are pinned exactly in `Cargo.toml`, with comments stating their purpose, license, and whether they ship. Keep test-only crates in dev-dependencies. Crate NOTICE files keep Pi's MIT attribution and source revisions, and `bake-mermaid`'s the Apache-2.0 license and NOTICE of the Codex source it adapts.

## Checks

Run from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
cargo build --release --locked -p bake-cli
cargo test --locked -p bake-agent --lib
```

Cargo runs unit, integration, and documentation tests. Each crate's tests cover its own contract: the agent loop, its ordering of tool calls by effect, and cancellation (including aborted tool-batch results and recoverable-run settlement), streaming adapters against fake model servers, session storage, recovery, and durability in `bake-session`, whose crash and fault tests run on their own (`cargo test -p bake-session`), the sandbox and approval boundaries, process ownership, terminal restoration, clipboard copy routing and latest-wins ordering, skill completion within an editable draft, live and replayed skill cards, bounded action previews, and expected-output rendering under truecolor, ANSI, `NO_COLOR`, and the classic frame, the tools' limits and results, including the texts a model reads after a mistake, tool-aware system-prompt rules and `AgentSession::inspect_context` against captured provider requests, MCP, telecom, and spawned agents against scripted stand-ins and, in `bake-cli`'s tests, between real `bake` processes, the live terminal driver's inline skill expansion, steering cancellation, and turns for notices and held mail, timers and wake budgets on a paused Tokio clock, plugin isolation, and signed updates. The evaluator fixtures cover a process failing after reporting success, incomplete pairs, and recovery event counts. Property tests exercise every parser and text transform of untrusted input. Fixtures keep their Pi source revision, and fake servers keep behavioral checks keyless. `bake-release`'s tests hold every copy of the release key equal and run the shipped `install.sh` against a loopback host. `bake-eval`'s tests run it against shell stand-ins for `bake` and prove each shipped task's check with its solution, which needs `python3`; they reach no model.

For additional logic checks, install cargo-mutants, cargo-llvm-cov, and cargo-fuzz. Run `cargo mutants --package <crate>` on changed logic and `cargo llvm-cov --workspace --html` for coverage. Fuzz targets live under `fuzz/` on their separately pinned nightly: run `cargo fuzz list` or `cargo fuzz run <target> -- -max_total_time=120` from that directory. See [testing](testing.md) and [contributing](../CONTRIBUTING.md).
