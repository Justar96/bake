# Updates

`bake update` installs the release Bake publishes for this platform and makes it current. It needs the install the Bake installer made: a native install keeps one unpacked release per version and a pointer at the one your `bake` command runs, so an update switches that pointer and nothing else. A `bake` built from source, or unpacked by hand, has no install to update and says so.

| Command | What it does |
|---|---|
| `bake update` | Installs the published release and makes it current |
| `bake update --check` | Reports a published release and installs nothing |
| `bake update --force <version>` | Installs the published version even when it is not newer than the installed one |
| `bake update --rollback` | Makes the release the last update replaced current again |

On a terminal, `bake update` shows what it is doing on one line of standard error: checking the release channel, a bar and the megabytes received while the archive downloads, then checking that the new release runs. The line is drawn in Bake's burnt orange and golden crust colours, or plain with `NO_COLOR` set, and it is removed before the outcome prints. When standard error is redirected, or `TERM` is `dumb`, nothing is shown, so scripts read only the outcome. The installer (`install.sh`) likewise marks each step in burnt orange and shows curl's progress bar while the archive downloads, on a terminal only.

`bake update` exits 0 when it installed the release or the install is already up to date, and 1 with one line on standard error when it refused. `--check` exits 10 when a newer release is published, so a script can tell a waiting update from a failed check.

## The update notice

Every interactive session opens with a header: Bake's version, the working directory, the session in plain words (`new`, or `resumed`, its prompt count, and how long ago it was last active; `/session` shows its file), and its access as tags: a custom preset's name, the sandbox mode, the approval policy, and `offline` when the session is offline. In fullscreen, a dim `tip` row appears under the tags after a moment and turns through three tips, the scroll keys first, eight seconds each; it goes when they are done or when the first turn starts.

A session started from a native install also checks for a published release in the background, as `bake update --check` does, and when one is newer than the installed release it adds a line tagged `update` and names the release on the status line, as `update 0.4.3`, for the rest of the session:

```
 update  Bake 0.4.3 is out; you have 0.4.2. Run `bake update`, then start Bake again.
```

The check installs nothing and takes no install lock. It remembers the version it found, and when, in `update-check.json` in the Bake home, and reuses that answer for a day, so most launches make no request for it. A failed check shows nothing and is tried again at the next launch. `--offline`, `BAKE_OFFLINE=1`, or `DSH_OFFLINE=1` leaves the check out, and a `bake` built from source, which has no native install, never checks.

## Platforms

Bake publishes native releases for Linux x64 and Windows x64. Bake 0.4.6 was the last release for Linux arm64. On macOS and Linux arm64, every `bake update` run refuses with exit status 1 before it reaches the network or changes anything, including `--check`, `--force`, and `--rollback`:

```
update needs a native install, and Bake publishes native updates for linux-x64 and win32-x64 only; native updates for darwin-arm64 arrive in a later release
```

With `BAKE_NATIVE_ROOT` naming an install root, the line is the same without its first clause. The installers refuse macOS too, so there is no native install there to update.

On Windows, Bake runs without confinement: Windows sandboxing is not qualified yet, so commands under `read-only` and `workspace-write` are refused there; `danger-full-access` runs them (`bake docs permissions`).

## The 0.4.7 signing key

Bake 0.4.7 is signed with a new native release key. Bake 0.4.6 and earlier trust only the previous key, so `bake update` on those installs refuses the 0.4.7 manifest as signed by an untrusted key. Install 0.4.7 once with the installer, which carries the new key; `bake update` works from then on.

## What an update does

1. It fetches `stable.json` and its signature over HTTPS, limiting each response to 64 KiB while it streams, and refuses the manifest unless Bake's native release key signed exactly those bytes.
2. It installs only a version newer than the installed one. A manifest naming an older version is refused; `--force <version>` installs that published version anyway.
3. It streams the archive into a staging directory inside the install, hashing it as it arrives, and refuses it as soon as it is larger than, shorter than, or hashed differently from what the manifest states.
4. It unpacks the archive, refusing a member that is absolute, that leaves the release directory, that is a link or a device, or that would unpack to more than 512 MiB.
5. It runs the new release's own self-check, which must report the published version and this platform.
6. Only then does it move the pointer: first the one a rollback returns to, then the current one, each replaced by a rename, so a command that starts during an update runs the old release or the new one and never a half-installed one.
7. It keeps the current release and the one before it, and removes the rest. A release whose files are still open, as a running Windows `bake.exe` is, is left for a later update.

Anything that fails before step 6 leaves the install exactly as it was, and the next run clears what it left behind.

## While an update runs

Every install, update, and rollback holds the install's lock, so two of them never write the same files; a second one says so and exits instead of waiting. A command that was already running keeps running from the release it started: an update never replaces the files of a running release.

## Where it installs

The install root is `~/.local/share/bake-native`, or `%LOCALAPPDATA%\bake-native` on Windows; `BAKE_NATIVE_ROOT` names another one. The commands the installer links live in `~/.local/bin`, or wherever `BAKE_BIN_DIR` names, and point at the current release, so an update does not touch them.
