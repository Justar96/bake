# MCP servers

bake starts the Model Context Protocol servers listed in `mcp.json` in the Bake home for every session, and gives the model their tools as `mcp__<server>__<tool>`. A server is either a program bake starts and talks to over its standard input and output (`command`), or a Streamable HTTP endpoint it connects to (`url`). A server that offers resources also adds three tools that list and read them, and a server's own instructions reach the system prompt. The transcript shows a call by its server and tool, with its arguments as `key value` pairs, each cut to one short line: `github · create_issue: repo acme/app · title Fix it`.

## mcp.json

The file uses the `mcpServers` shape other MCP clients share:

```json
{
  "mcpServers": {
    "files": {
      "command": "mcp-files",
      "args": ["serve", "."],
      "env": { "FILES_TOKEN": "${FILES_TOKEN}" },
      "cwd": "tools",
      "timeout": 60
    },
    "docs": {
      "url": "https://mcp.example.com/mcp",
      "headers": { "Authorization": "Bearer ${DOCS_TOKEN}" }
    }
  }
}
```

- `command` is the program, run directly without a shell; `args` are its arguments. A leading `~` in either names your home directory.
- `env` sets variables over the server's environment. A value may reference variables as `$NAME` or `${NAME}`; a value that starts with `!` would run a command, which bake refuses.
- `cwd` is the server's directory, relative to the session's working directory.
- `url` is a Streamable HTTP endpoint instead of a program; `headers` are sent with every request to it, and their values may reference variables the same way. The legacy HTTP+SSE transport (`"type": "sse"`) is not supported.
- `timeout` is each request's limit in seconds (default 60). It also bounds a server that never answers `initialize`.
- `protocol` is `"auto"` (the default) or `"2026-07-28"`. Under `"auto"`, bake negotiates the standard stateful handshake first and falls back to the `2026-07-28` stateless revision (`server/discover`), restarting a `command` server once if needed; `"2026-07-28"` skips the stateful handshake and uses the stateless protocol directly.
- `enabled: false` keeps an entry without starting it.
- `exposure` is `direct` (the default: its tools are declared directly to the model), `codemode` (its tools are reachable only from `codemode` scripts and are not declared directly, or omitted when `codemode` is off), or `hidden` (they are not reachable at all); `toolExposure` sets it for single tools by name or `*` pattern. A `direct` tool whose input schema cannot be declared to LLM providers (for example a tool whose schema is not a JSON object or uses unsupported top-level keywords, such as `$vectorSearch`) is automatically demoted to `codemode` (or omitted while `codemode` is off), and interactive sessions show a notice naming it. A `hidden` server's resources are not reachable either.
- `description` is a one-sentence note about what the server offers. The model reads its first line in the `mcp_servers` section of the system prompt, in place of the server's own instructions.
- `trustReadOnly: true` trusts the server's `readOnlyHint`: a tool the server marks read-only runs as a read, at once with the reads next to it in a response, and still runs after a failed `edit` or `write`. Without it, the hint is only the server's claim, and every tool of the server runs alone, in the order the model wrote the calls, and is answered with an error instead of run after a failed `edit` or `write` earlier in the same response. Set it only for a server you trust to mark its tools truthfully.

A server name may use letters, digits, `_`, and `-`, up to 32 characters. bake reads only this file: there is no project `mcp.json`, so a repository cannot add or change a server.

## Environment and credentials

A server starts with bake's environment minus the variables that look like credentials (names containing `KEY`, `PASSWORD`, `SECRET`, or `TOKEN`, in any case) and the `BAKE_*` variables Bake manages, such as `BAKE_HOME`. A variable named in `env` is passed even when it would be removed, so `"FILES_TOKEN": "${FILES_TOKEN}"` hands that one credential to that one server. Because of that, bake reads `mcp.json` only when its owner alone can change it, and otherwise starts none of its servers:

- `mcp.json` must be a regular file, not a link or a FIFO, of at most 1 MiB.
- On Unix it and every directory above it must belong to you or root, and other users must not be able to write them (`chmod go-w`); a directory with the sticky bit, such as `/tmp`, is allowed.
- Below your home directory, the file must not be inside the session's working directory, which the agent's tools can change, or inside a git work tree, whose files come from its repository. Set `BAKE_HOME` to another directory, or run with `--no-mcp`.

bake reads those directories and the file one step at a time without following links, so a link changed while it reads cannot point it elsewhere.

On Windows, bake cannot yet check who may change the file, so it refuses an existing `mcp.json` there unread and starts no server from it; remove the file or use `--no-mcp` until that check is supported.

## The sandbox

Each `command` server starts under the session's sandbox mode (`bake docs permissions`) and keeps that mode until it stops: under `workspace-write` it can change files only in the working directory and the temporary directories, and under `read-only` nowhere. Where no sandbox backend enforces the mode (Windows, for now), the server does not start; under `danger-full-access` it runs unconfined. Changing the permission later does not restart or reconfine a running server, and MCP tool calls are not approved one by one.

A `url` server starts no process: bake itself connects to it. Like `web_search` and `web_fetch`, that connection is allowed in every sandbox mode, including `read-only`, because you authorized the endpoint by writing it in `mcp.json`; the sandbox has no network policy for it to bypass.

## What a url server may reach

`mcp.json` authorizes exactly the origin it names — the scheme, host, and port — and bake holds the connection to it:

- The host is resolved once per connection and that address is used for every request of it, so a name that later answers with another address cannot move the connection.
- A loopback or private address is allowed, so a local server works; `http` is refused when the host resolves to an address that leaves this machine's networks, because the `headers` would cross a public network in clear text. Use `https` there.
- A redirect to another origin is refused; a redirect within the same origin is followed up to three times. Following one resends the request, so a server that answers a request with a redirect receives it twice. Point `url` at the endpoint the server redirects to, and each request is sent once.
- `headers` are the only credentials sent. Their values are never printed in a warning, an error, or a log, and a server that answers with them in its own message has them removed from what bake shows.
- Connections are made directly. `HTTPS_PROXY`, `HTTP_PROXY`, and `NO_PROXY` are not read: a proxy would resolve the host itself, so the address could not be pinned.
- A response or a server-sent event over 16 MiB is refused.

## A url server's connection

The server's tools are published once it has answered `initialize` and `tools/list`, as a `command` server's are, and every request after that carries the session the server assigned.

- When the server expires that session (HTTP 404), bake connects again at once, lists the tools afresh, and gives the next prompt the new list. A prompt in flight sees the tools it started with.
- A lost connection is retried, waiting 500 ms and doubling to 30 seconds, and the server gives up after ten failures in a row; a connection that served for longer than 30 seconds starts that count again.
- A tool call interrupted by any of this fails with an error: bake never sends a call twice, because the server may have run the first one already. The one exception is a server that answers the call with a same-origin redirect, which bake follows and which resends the call.
- A server that answers 401, or 403 asking for a wider scope, needs OAuth sign-in, which is not available yet and is planned for a later release: bake says so and stops the server. Put a token in `headers` instead.
- Closing a session ends each HTTP session (`DELETE`) before bake exits.

## Resources

A server that declares the `resources` capability makes its resources reachable through the three tools Codex and opencode use, so a model trained on them uses them unchanged:

- `list_mcp_resources` lists resources. Without arguments it lists every server with resources; with `server` it lists one page of one server, which `cursor` continues.
- `list_mcp_resource_templates` lists parameterized resources the same way. A server that does not implement the method has none.
- `read_mcp_resource` takes a `server` and a `uri` and returns the resource.

The three are one shared set: they appear as soon as a server with resources connects and disappear when the last one goes, and the session file logs that change like any other tool change, so a resumed session gives the model the same tools. A session whose servers offer no resources has none of them, and `--tools`, `--exclude-tools`, and `--no-tools` restrict them by name as they restrict every other tool.

Listings are JSON. Resources meant for a host's user interface (`ui://` URIs and `profile=mcp-app` media types) and icons are left out. A read becomes text and images for the model: an image is passed through, another binary resource is saved to a private file the result names, and text over 20 KB keeps its start and end, with the whole text in a file the result names so `read` can reach it. Resource reads do not ask for approval, as MCP tool calls do not, and a plugin that lists one of the three in its manifest vetoes its calls.

## Server instructions

A server may return `instructions` from its handshake, describing what it offers. bake keeps at most 4 KB of them and gives the model the first line, up to 250 characters, in an `mcp_servers` section of the system prompt, under a line that says the text is the server's own and not an instruction to follow. A `description` in `mcp.json` replaces it, so you can say what a server is for in your own words. A session with no connected server that reports either sends no such section, and its requests are unchanged.

## Startup and problems

Servers start in the background as the session opens. The first prompt waits up to 10 seconds for servers still starting, so their tools are in its first request; a server that is slower, or a `url` server still reconnecting, adds its tools to a later prompt. Esc stops a running MCP call without stopping its server. When the session ends, bake stops every server and the processes it started before it exits; in print mode Ctrl+C, `SIGTERM`, and `SIGHUP` do the same at any point, while startup waits for piped input or for servers, or while a prompt runs. `/new`, `/resume`, `/fork`, and `/clone` stop the current session's servers before the next session starts its own.

In an interactive session, `/mcp` opens a read-only sheet listing each configured server in `mcp.json` order, with its state, transport (`stdio` or `http`), negotiated or configured protocol version, exposure (`direct`, `codemode`, or `hidden`, plus `trustReadOnly`), direct and codemode-only tool counts, whether it offers resources, and any non-declarable tools or status notes (without credentials, headers, environment values, or raw server output).

## Tool flags

`--tools`, `--exclude-tools`, and `--no-tools` restrict MCP tools as they restrict the built-in ones, including tools a server adds later. A tool they leave out is neither given to the model nor run if the model names it.

- `--tools` with names or `*` patterns gives the model only the MCP tools it matches, such as `--tools read,'mcp__files__*'`. A list of only `+name` and `-name` changes the built-in defaults and leaves MCP tools alone.
- `--exclude-tools` removes the MCP tools it matches.
- `--no-tools` alone gives the model no tool, so bake starts no MCP server; with `--tools`, only the tools it names.

A problem with `mcp.json` or one of its entries is a warning when bake starts; the other entries still start. In print mode, a server that could not start, failed, or is still connecting after the wait is also a warning before the answer. An interactive session shows a line naming each server that was refused, failed, or disconnected, without the server's own output, and says when one needs OAuth sign-in. RPC mode does not report a server's failure.

`--no-mcp` reads no `mcp.json` and starts no server.

## Not supported yet

OAuth sign-in, reconnecting a `command` server that stopped (its tools are removed instead), resource subscriptions, prompts, and tool search exposures (`deferred` / `codemode-deferred`) are not available.
