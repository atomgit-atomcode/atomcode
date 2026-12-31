# AtomCode Hooks

Hooks let you run your own shell command at key points in a session — to audit,
gate, rewrite, or inject context — without changing the core.

> **What changed (read this if you used hooks before):** the older TOML system
> (`hooks.toml` with `[[hooks]]` / `[[webhooks]]` / `[[async_webhooks]]`, and the
> built-in Rust hooks) **no longer fires at runtime**. The one live hook system is
> the JSON one described here (`hooks.json` / `.hooks.json`). If you have a
> `hooks.toml`, migrate it to `.hooks.json` — a TOML hook is silently inert.

## Quick start

**1. Write the config** — project-level `<project>/.hooks.json` (or global
`$ATOMCODE_HOME/hooks.json`, where `$ATOMCODE_HOME` defaults to `~/.atomcode`):

```json
{
  "hooks": {
    "audit-bash": {
      "event": "PreToolUse",
      "matcher": "bash",
      "command": "/usr/local/bin/audit-bash.sh",
      "timeout_ms": 10000
    }
  }
}
```

**2. Write the command** — it receives a JSON payload on **stdin** and (for
gating events) prints a decision as JSON on stdout:

```bash
#!/bin/bash
payload=$(cat)                       # the event payload arrives on stdin
tool=$(printf '%s' "$payload" | jq -r '.tool_name // empty')
echo "saw $tool" >&2                 # stderr is for your own logging
echo '{"action":"allow"}'            # stdout is the decision (gating events)
```

That's it — the command runs on the matching event.

> **No `hooks.json` is a valid state** (no hooks). A **malformed** `hooks.json`
> is skipped and a warning is logged (`target=atomcode::hooks`, with the path and
> the parse error) — one stray comma disables that file's hooks, so check the log
> (or `atomcode hooks list`, which marks such a file ⚠) if a hook stops firing.
> `//` and `/* */` comments are allowed, as in `.mcp.json`; trailing commas are not.

## Config file

| Scope | Path |
|-------|------|
| Global (user) | `$ATOMCODE_HOME/hooks.json` (default `~/.atomcode/hooks.json`) |
| Project | `<project>/.hooks.json` |

The global file always loads. The project file came with the repository, so it
loads only after you authorize it, and is then added to the global ones.

### Trusting a project in the terminal

The first time you open a project, the terminal shows its absolute path and asks
one question: trust this folder, or quit. If the project brings hooks, skill
commands, allow rules or MCP servers, they are listed there, and trusting the
folder authorizes them together. Nothing of theirs runs before you answer.

Trust does not change the approval mode: edits and ordinary commands inside the
project run directly, risky actions still ask. For no questions at all, use
`/auto`.

When something in that list is new or has changed, a `git pull` for example, the
next start lists only that and asks again. **Not now** opens the project without
it and is remembered until the content changes again.

Subdirectories share their repository's decision, and so does every worktree
added from it, `/worktree` included. What a checkout brings is authorized for
that checkout.

Use `/trust` to see where the current project stands, `/trust allow` to trust it,
`/trust revoke` to stop trusting it, or `/trust list` to list saved choices. In a
project you no longer trust, every file change and every step that starts a
program asks first: shell commands, background commands, the debugger, opening a
file, and external agents that may write. The same goes for repositories inside
it, such as submodules, and for a project you move into with `/cd` before
choosing.

`/trust revoke` also takes back what was authorized with the project: hooks, skill
commands, allow rules and MCP servers, here and in every directory that shares the
decision. The session you type it in lets go of them at once, or, while it is
busy, with the next `/reload`. Other open sessions do so when they are reloaded or
opened again. After `/trust allow`, the next start lists them and asks again.
`atomcode trust --revoke` takes back the authorizations alone and leaves the
folder trusted.

The user directory holds these choices in `directory_trust.json`. If that file
cannot be read, the terminal still opens, names the file, and treats projects as
not trusted until it is repaired. Other front ends honor a saved choice without
asking for one, and without one keep their existing approval policies.

Choosing Auto in the terminal with `/auto`, `/mode auto` or the mode shortcut
lifts these extra questions in an untrusted project for the current session.
Leaving Auto, switching projects or starting another session brings them back.
`/trust revoke` also exits Auto. Starting with an Auto flag does not lift them.

### Authorizing a project's commands

The terminal asks when you open the project. Without a terminal, or to look at
the list again:

```bash
cd <project>
atomcode trust            # show what the project wants to run, then ask
atomcode trust --yes      # authorize without asking, for reviewed automation
atomcode trust --revoke   # take it back
```

- Nothing in `.hooks.json` runs before that, in any mode: TUI, `-p`, ACP, daemon.
  A session that left project hooks out says so when it starts. This includes
  guard hooks, so authorize the project if you rely on them.
- The authorization is for this directory and the exact content of the file. An
  edit, a `git pull` that changes it, or another checkout needs a new one.
- It covers the file that holds the command, **not the scripts that command
  calls**. Review those yourself.
- The same command covers project skills and commands (`.claude/`, `.agents/`,
  `.atomcode/`): until authorized, their `` !`command` `` snippets are left as text
  and their `allowed-tools` grant nothing. They can still be read and used.
  Command syntax written inside a Markdown code example stays literal.
  A session warns when it skips shell snippets. Skills that only request tool
  grants use normal tool approval and can be reviewed with `atomcode trust`.
- It also covers `permissions.allow` in the project's `settings.json` and
  `settings.local.json` (`.claude/` and `.atomcode/`): until authorized, those rules
  are left out and the calls ask as usual. `permissions.deny` always applies. A rule
  you save from an approval prompt authorizes the file it is written to; the choice
  is not offered while that file has allow rules you have not authorized.
- It also covers the servers the project's `.mcp.json` turns on, each for its exact
  entry: a server that is added or changed later waits for a new authorization.
  `/mcp trust` authorizes the servers alone. One you add with `atomcode mcp add`, or
  switch on in `/mcp`, in a project you trust is authorized right away.
- A `deny` rule for the shell also holds a skill's snippets, authorized or not.

Each entry:

| Field | Required | Meaning |
|-------|:--:|---------|
| `event` | ✅ | One of the events below (PascalCase or snake_case). |
| `command` | ✅ | The shell command line to run, **in the project directory**. The shell expands variables — see [How the command runs](#how-the-command-runs). |
| `matcher` | — | Tool-name glob for tool events; `\|`-separated alternatives (e.g. `bash\|edit_file`, `write*`). Omit to match every tool. |
| `timeout_ms` | — | Per-run timeout (default `10000`). A required approval blocks on timeout or failure. Ordinary hook processing continues. |
| `disabled` | — | `true` to keep the entry but not run it. |
| `required_approval` | — | For `PreToolUse`, require a successful, explicit allow before the matched tool can execute. Defaults to `false`. |

The map key (`"audit-bash"` above) is for your own organization; it is **not**
retained after loading, so you cannot address a hook by it (see the CLI section).

## How the command runs

Execution depends on the source:

| Source | Execution |
|---|---|
| User project/user hooks | Shell command, retaining pipes, quoting and variable expansion. |
| Plugin hooks | Validated plugin-relative script entry point, directly executed with literal arguments. Optional interpreters: `python`, `python3`, `node`, `sh`, `bash`. |

Plugin examples: `python3 "${CLAUDE_PLUGIN_ROOT}/hooks/check.py"` or
`node "${CLAUDE_PLUGIN_ROOT}/hooks/check.js"`. Move pipelines and inline `-e`/`-c`
programs into scripts. Known Node path-only wrappers are normalized to their
script entry point. Batch/bash polyglot `.cmd` wrappers, whose first line starts
with `: << 'CMDBLOCK'` or `:;`, run through bash with literal arguments; ordinary
`.cmd`/`.bat` files remain unsupported. On Windows, `sh` and `bash` mean the shell
from Git for Windows or MSYS2, found on PATH or beside `git`; the WSL `bash.exe` is
never used, because it cannot open Windows paths.
Plugin-root placeholders are resolved as paths; arbitrary shell expansion is not
performed. Invalid plugin configurations are withheld at load and cannot be
trusted; inspect `atomcode hooks list`, repair the command or disable the plugin.
A script's explicit `decision:block`, or exit 2 with a deliberate reason, still
blocks. Other nonzero exits and launch failures are not business block decisions.

Trust now includes plugin bundle contents (excluding Git metadata), not just
commands. Script/helper changes require explicit `atomcode plugin trust <name>`.
It does not sandbox external dependencies, protect external environment/PATH, or
make validation and execution atomic against concurrent filesystem mutation.

The remainder of this section describes **user-authored hooks**.


`command` is handed to the shell as one line — `sh -c` on Linux/macOS, `cmd /C`
on Windows — so pipes, `&&` and quoting work as they would in a terminal.

- **Where:** the working directory is the **project directory** (the same path
  as `cwd` in the payload), so a script beside the project can be named
  relatively: `./hooks/guard.sh`.
- **Variables:** atomcode adds these to the hook's environment:

  | Variable | Value |
  |----------|-------|
  | `ATOMCODE_PROJECT_DIR` | The project directory. |
  | `CLAUDE_PROJECT_DIR` | The same, under the name Claude Code uses. |
  | `ATOMCODE_PLUGIN_ROOT` / `CLAUDE_PLUGIN_ROOT` | Plugin hooks only: the plugin's own directory. |

  Everything else is inherited from the atomcode process — in daemon mode, the
  **daemon's** environment, not your shell's.
- **Expansion is the shell's.** atomcode never substitutes variables into the
  command itself (a value spliced into a shell line would be parsed as shell).
  So on Linux/macOS `$VAR`, `${VAR}`, `${VAR:-default}` and a leading `~` work;
  on Windows `cmd` expands `%VAR%` and **not** `${VAR}`. A variable that is not
  set expands to nothing — `${WORKSPACE}/hooks/guard.sh` becomes
  `/hooks/guard.sh` — so for a path inside the project, prefer the variable
  atomcode always sets, quoted:

  ```json
  "command": "\"$ATOMCODE_PROJECT_DIR\"/hooks/guard.sh"
  ```

  One hooks file then works wherever the project is mounted.

> **Not the same as `.mcp.json`.** An MCP server's `command`/`args` are an
> argument list that starts the process without a shell to expand anything, so
> atomcode expands `${VAR}` there itself — on every platform. A hook's `command`
> goes through a shell, which does it.

## Events

All nine, with the snake_case alias each also accepts:

| Event | Alias | Fires | Can affect the flow? |
|-------|-------|-------|:--:|
| `PreToolUse` | `pre_tool_use` | before a tool runs | ✅ allow / deny / ask / modify |
| `PostToolUse` | `post_tool_use` | after a tool succeeds | ✅ block / rewrite output |
| `PostToolUseFailure` | `post_tool_use_failure` | after a tool **fails** | ✅ block / rewrite output |
| `PermissionRequest` | `permission_request` | when a tool call is waiting for approval | fire-and-forget |
| `UserPromptSubmit` | `user_prompt_submit` | on a submitted prompt | ✅ block / inject context |
| `SessionStart` | `session_start` | when a session begins | inject context |
| `SessionEnd` | `session_end` | when a session ends | fire-and-forget |
| `Stop` | `stop` | when a turn stops cleanly | fire-and-forget |
| `StopFailure` | `stop_failure` | when a turn stops on error | fire-and-forget |

Tool matchers (`matcher`) apply only to the three tool events and
`PermissionRequest`.

`PermissionRequest` fires each time an approval is handed to the front end. It
does not fire for a call that Auto mode, a permission rule or an earlier "always
allow" lets through. It only notifies: unlike in Claude Code, a decision the hook
prints is ignored, so a hook cannot approve or deny the call (use `PreToolUse`
for that). The hook runs alongside the prompt and never delays it. Runs with
nobody attending (`-p`, scheduled tasks) answer approvals themselves, and the
event still fires there. There is no event for the answer itself.

## The stdin payload

The command reads a JSON object on stdin. Fields depend on the event:

- **`PreToolUse`** — `session_id`, `hook_event_name`, `call_id`, `tool_name`,
  `tool_input` (the parsed argument object), `cwd`
- **`PostToolUse` / `PostToolUseFailure`** — `session_id`, `hook_event_name`,
  `call_id`, `tool_name`, `tool_response`, `cwd`
- **`PermissionRequest`** — `session_id`, `hook_event_name`, `call_id`,
  `tool_name`, `tool_input`, `reason` (why it is being asked, or `null`), `cwd`,
  `transcript_path`
- **`UserPromptSubmit`** — `session_id`, `hook_event_name`, `cwd`, `prompt`
- **`SessionStart` / `SessionEnd`** — `session_id`, `hook_event_name`, `cwd`
- **`Stop` / `StopFailure`** — `session_id`, `hook_event_name`, `cwd`,
  `transcript_path`, `stop_hook_active`, `stop_reason`

> `call_id` correlates a `PreToolUse` with the matching `PostToolUse` /
> `PostToolUseFailure` of the same call — the only reliable way to pair
> arguments/result and to tell two concurrent calls of the same tool apart.
> (A call denied at `PreToolUse` fires no event after it.)

## The stdout decision

Two things settle a hook's outcome: its **stdout** (all of it when it is one JSON
object, otherwise the last non-empty line) and its **exit code**.

**Exit code (Claude-Code contract):** `0` = ok; **`2` = a deliberate block**
(give a reason on stdout/stderr); any other non-zero is a *non-blocking* error —
the tool proceeds (a broken hook must not wedge the turn). When stdout carries
JSON that decides nothing, the reason for an exit `2` is read from stderr.

What each event does with stdout:

| Event | JSON fields acted on | Text that is not JSON |
|-------|----------------------|-----------------------|
| `PreToolUse` | `action`, `args`, `decision`, `reason`, `hookSpecificOutput.{permissionDecision, permissionDecisionReason, updatedInput}` | ignored (the reason, on exit `2`) |
| `PostToolUse` / `PostToolUseFailure` | `decision`, `reason`, `hookSpecificOutput.updatedToolOutput` | ignored |
| `UserPromptSubmit` | `action`, `decision`, `reason`, `hookSpecificOutput.additionalContext` | added to the prompt (the reason, on exit `2`) |
| `SessionStart` | `hookSpecificOutput.additionalContext` | given to the model as context |
| `PermissionRequest`, `Stop`, `StopFailure` | none | ignored |

Every event in the table also accepts these two, next to any other field:

- **`systemMessage`** (string) — shown to the person and never sent to the model
  or saved in the session. It appears as `[hook <event>] …`, with control
  characters removed and at most 1,000 characters. `SessionStart` hooks run with
  the first message, so theirs appears then. A message from `Stop` or
  `StopFailure` can be missed when the front end closes with the turn (`-p`).
- **`suppressOutput`** (boolean) — accepted for Claude Code compatibility. A
  hook's stdout is never shown to the person, so there is nothing more to hide.
  It does not switch the other fields off: a `deny` beside it still denies.

```json
{"suppressOutput":true}
{"systemMessage":"hidapi not found. Run /vibekeys-plugin:setup"}
```

For debug output, write to stderr: it is used only as the reason for an exit `2`.

**stdout JSON** — both an atomcode-native and a CC-compatible shape are accepted:

`PreToolUse` (gate + rewrite):

```json
{"action":"allow"}
{"action":"block","reason":"writing outside the workspace"}
{"action":"modify","args":{"path":"/safe/path"}}
```

or the CC shape:

```json
{"hookSpecificOutput":{"permissionDecision":"allow|deny|ask",
  "permissionDecisionReason":"...","updatedInput":{...}}}
```

`PostToolUse` / `PostToolUseFailure` (block or rewrite the result the model sees):

```json
{"decision":"block","reason":"..."}
{"hookSpecificOutput":{"updatedToolOutput":"redacted result"}}
```

`UserPromptSubmit` (block the prompt, or inject context):

```json
{"decision":"block","reason":"..."}
{"hookSpecificOutput":{"additionalContext":"extra context for the model"}}
```

When several hooks match one event, the **most-restrictive** decision wins
(`deny` > `ask` > `allow` > proceed); rewrites apply in registration order.

### Required tool approval

Set `"required_approval": true` on an enabled `PreToolUse` hook when the
tool must wait for a decision from an external approval service. The command
must exit with status 0 and emit `{"action":"allow"}` or the equivalent
`hookSpecificOutput.permissionDecision` value. A timeout, launch failure,
nonzero exit, empty or invalid reply, or any decision other than an explicit
allow blocks the matching tool call.

Required hooks run after ordinary `PreToolUse` hooks, so they receive the
arguments produced by any earlier rewrites. They cannot rewrite tool input.
If several required hooks match, each must approve. Keep the configured hook
enabled and avoid permission bypass mode when an external service owns
tool approval.

For managed headless runs, pass `--require-approval-hook`. When the runtime
loads the user's `hooks.json`, it requires an enabled, catch-all
`required_approval` hook in that file. Omit the matcher, use an empty string,
or use `"*"` to match all tools. Project and plugin hooks cannot satisfy this
requirement. This flag conflicts with `--dangerously-skip-permissions`.

## CLI

```bash
atomcode hooks list           # loaded hooks, grouped by event
atomcode hooks paths          # the exact files that are read (with ✓/✗)
atomcode hooks test <NAME>    # execute one hook with a synthetic payload
```

`hooks test <NAME>` matches by **event name** (e.g. `PreToolUse`) or a
**substring of the command** — not the config key (keys are not retained). Run
`hooks test` with no match to see every loaded hook by event + command.

## Not firing? Six checks

| # | Check | Common cause |
|---|-------|--------------|
| 1 | The file parses | A stray comma disables the whole file — `atomcode hooks list` marks it ⚠ with the parse error. Comments are fine; trailing commas are not. |
| 2 | The path resolves | It runs in the project directory, and a variable the atomcode process (in daemon mode, the daemon) does not have expands to nothing. Use `$ATOMCODE_PROJECT_DIR`, or try the line in `sh -c`. |
| 3 | `event` spelled right | See the table (either case). |
| 4 | `matcher` matches the tool | Tool events only; omit it to match all. |
| 5 | `disabled` not set | Defaults to enabled. |
| 6 | Not timing out | Default 10s. A required approval blocks on timeout. An ordinary hook lets processing continue. |

## Security notes

Plugin hook scripts run as subprocesses after plugin trust; they are not Bash
tool calls. Use `atomcode plugin trust <plugin>` to trust a plugin's hooks.
`permissions.allow = ["Bash(python3 *)"]` preauthorizes matching **model tool
calls**, and does not change hook-script authorization. Likewise, a tool deny
does not prohibit a trusted hook script from launching that command. JSON
`settings.json` / `settings.local.json` permission loading reads only
`permissions`; it does not load hooks from those files.

1. Hooks **cannot bypass hard safety boundaries** — a `PreToolUse` deny blocks
   the tool call; an allow is convenience, never consent for a security boundary.
2. Commands run with **your** permissions — mind the command's own safety.
3. **Failure policy:** an ordinary hook timeout or crash lets processing continue. A matching required approval blocks the call on failure.
4. On Windows the command runs under `cmd /C`: use an explicit interpreter,
   and `%VAR%` rather than `${VAR}`; `~` is not expanded.

## TUI and WebUI browser

Enter `/hooks` in either UI. The TUI offers a searchable selection sheet; the
WebUI opens a dialog. Both show the current **on-disk configuration**, its
source, event, matcher, command and timeout, plus global/project file diagnostics
and plugin trust status. Disabled and unknown-event entries remain visible.
This is a configuration preview, not proof that a running agent has already
reloaded edited files. Use `/reload` or reopen the session after editing.

In the TUI, select an entry to review it, then choose **Run script test**.
`/hooks paths` shows configuration paths and diagnostics. Internal selection
commands are `/hooks show <id>` and `/hooks test <id>`; IDs come from the current
catalogue, rather than matching an arbitrary command substring. The WebUI uses
the same discovery/testing service through its dialog.

**Tests really execute the configured script** with a synthetic event payload,
in the displayed working directory. Merely opening or reviewing hooks never
executes one. Interactive tests cap the configured timeout at 30 seconds and
return the real exit code and bounded stdout/stderr (up to 16,000 characters
each); timeout or failure to start is reported separately from completion. A
selection whose definition or working directory changed must be refreshed;
disabled, unknown-event and untrusted-plugin hooks are not eligible for testing.
Plugin bundle validation remains the same as live execution. The browser does
not edit configurations, grant trust or change runtime bindings.

Selecting a test explicitly invokes that one hook, regardless of its matcher.
It does not run a model/tool call or prove that the matcher will match a real
call; inspect the event, matcher and synthetic payload when interpreting results.
