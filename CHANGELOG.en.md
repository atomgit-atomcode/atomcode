# AtomCode Changelog

<!--
For whoever edits this file; this block is never shown.

- The English twin of `CHANGELOG.md`: one section per release, same version
  numbers. The English UI reads this file; a release with no section here is
  shown from the Chinese file instead.
- Each section starts `## vX.Y.Z`, optionally followed by a same-source version
  and a date: `## v5.2.2（v5.2.0） (2026-10-10)`. Newest first (order is by
  version number anyway).
- A section has three parts under these subheadings (tabs in `/changelog`):
  - `### Overview`: a paragraph or two on what the release is about, shown at
    the top of the Overview tab.
  - `### Changes`: the list of features and fixes, shown under the overview.
    Other subheadings inside it (`### Fixes`) count as changes too.
  - Issues are written once, in `CHANGELOG.md`, under their original titles; the
    English UI shows them from there. Leave them out of this file (an `### Issues`
    part written here would take their place).
  - Without any of the three, the whole section is changes.
- The one-line notice after an upgrade names the **bold lead** of the first
  three top-level items under Changes, so lead with what matters most:
  `- **Providers on the web page**: ...`
- Compiled into the binary; rebuild to see a change.
-->

## v5.3.2

### Changes

- **Ask a side question while a task runs**. In the terminal, use `/btw <question>` or `/side <question>` to ask about recent conversation and tool results. Esc dismisses the panel or cancels the question. This uses a separate model request without tools and saves neither the question nor the answer to the conversation. (#1934)
- **A project's allow rules need authorization**: `permissions.allow` in a project's `settings.json` and `settings.local.json` (`.claude/` and `.atomcode/`) no longer takes effect on its own, so opening someone else's repository cannot waive approvals for you. Run `atomcode trust` in the project to review and authorize it, then start a new session; any edit to the file needs a new authorization. `deny` rules always apply, and rules in your user directory and `config.toml` are unaffected. Rules you saved to a project from an approval prompt before this version need authorizing once; new ones are authorized as they are saved. (#1861)
- **Choose whether to trust a project when you first open it**: the terminal asks once per project. A trusted project works as before; in restricted mode every command, debugging session and file change needs its own approval, which neither Auto mode nor an earlier "always allow" can give. The choice is remembered: see or change it with `/trust`, and the status row shows it. Worktrees made with `/worktree` follow their repository, and submodules inside a restricted project are restricted too. Editors, the web page and `-p` do not ask, but respect a project you have restricted.
- **Disk use no longer keeps growing**: when the snapshots behind rewind went over their limit and tidying them up was cut short, a temporary file as large as the snapshots was left behind, one more with every turn, up to tens of GB. It is now removed, and old ones are removed when that session is opened again. If the snapshots are still over the limit after tidying, the session stops taking new ones and says so once; large amounts of untracked data are no longer taken in. Working in a Git worktree or a submodule no longer copies the whole project for every session. The full tool outputs kept in the project's `.atomcode/artifacts` are cleaned up by age and total size; today's are always kept. Images you send are no longer saved a second time.
- **A brief sign-in service outage no longer ends the request**: when a token is close to expiry and refreshing it hits a network or server failure, the still-valid token is used; if it has already expired, the refresh is retried with backoff instead of failing the turn at once. (#1920)
- **Sessions left by old recovery tools are visible again**: when such a session's metadata had no source digest or an unknown import kind, the whole session disappeared from `/resume`; it is now listed and resumes with its conversation intact. (#1343)
- **A command goes on in the background after its timeout**: a command still running at its limit (60 seconds by default) used to be stopped, its work lost, and the model often ran it again from the start. Now it goes on as a background job: its output so far is kept, the model is told when it ends, and it is stopped after 30 minutes without output, or by you in `/work`. Quitting AtomCode or closing the terminal window now stops the commands still running, background jobs included, instead of leaving them behind. To get the old behavior back, set "When a command times out" to kill in `/config`, or `[coding] bash_timeout_action = "kill"` in `config.toml`. `-p` and quality mode still stop it at the limit. (#1692)
- **Editing providers and settings no longer loses inline configuration**: when `config.toml` uses the one-line form, such as `a = { api_key = "..." }`, adding or editing an account used to drop other accounts, keys and hand-written fields, and deleting did nothing; all of these now change the entry in place. When two places change the configuration at once, an account just deleted is no longer written back. Adding a model an account already has from the terminal now says so, and moving an old-format account to Ollama removes its former key. (#1879)
- **Recall across sessions works again in projects with a long history**: once a project's sessions added up to more than 512 MB, every attempt to recall another session failed. The search now starts from the most recent sessions and reads up to 2 GB at a time; if that is not everything, it says how many sessions were left out, and it can be narrowed by time or session. Memory use no longer grows with the history. (#1915)
- **The terminal opens sooner**: a local terminal no longer waits out the whole colour query before the first screen, and switches to the right colours if the answer comes late; on macOS, startup no longer inspects every process one by one.
- **Rewinding far back and compacting are faster in long sessions**: the wait used to grow steeply with the number of turns, and could reach several seconds in a session of a hundred turns and tens of MB. It now grows little beyond the size of the session, and the result is the same as before. (#1915)
- **Rewinding files is more reliable**: rewinding past a turn that changed `.gitignore` no longer deletes or overwrites your own files; a folder that was replaced by a file or a link is restored, and so are turns that changed thousands of files; line endings stay as they are when the repository sets `core.autocrlf`. Rewinding to before a stopped turn also restores the files changed by the turns before it. Code can be rewound from a turn that changed nothing itself when later turns did. Turns already undone are no longer offered as conversation to go back to.
- **Rewind lists your manual edits before restoring files**. The list includes files changed between turns by you or a background task, and changes that missing snapshots leave unaccounted for. The panel defaults to keeping your work and asks you to enlarge the window if the choices do not fit. You can also type `/rewind <turn> code` to see the full list, then add `confirm` to undo those edits. Confirmation applies only to that session, turn and scope. Review the changes again after a new turn or a change to the list.
- **Undo takes the task list back too**: after undoing the turn that wrote a plan, the plan used to stay in the task list and the model was still told it was current; it now goes with the turn.
- **The interface keeps to one language**: the English interface no longer mixes in Chinese messages, for example in model service errors, `/goal`, `/loop`, `/worktree`, `/git-auth`, `/grape`, session recovery and the web service. In Chinese, `atomcode --help` now explains every subcommand and flag, its headings and what it says about a wrong argument are Chinese too, and `atomcode webui --help` has English. Errors and command output that existed in English only (signing in, updating, scheduled tasks, plugins, MCP configuration, Git, session recovery, quality checks, the web service and more) now follow the interface language, and so do the slash command descriptions, replies, approval choices and tool titles an editor gets over ACP. Punctuation, quotes and spacing are now the same throughout the Chinese text. Text that the VS Code and JetBrains extensions had in one language only now follows the language of the IDE.
- **`/compact` and undo in the web UI are more accurate**: compacting a session that is not running used to mark its earlier turns as undone, and a second compaction dropped the first summary; now only the older content is compacted, as in the terminal. What the compaction and undone turns cost still counts in `/cost`.
- **Very large pictures no longer stop a session**: a picture that could not be made smaller, or too many in one message, could not be written to the session, which then stopped; pictures that do not fit are now left out, and the message says so. Sessions from earlier versions that hold such pictures open again.
- **A failed switch leaves no copy behind**: opening a session that another window is using opens a copy of it, and when the switch did not succeed that copy stayed in the history; it is now removed, and so are old copies nobody used. `/worklog` no longer counts the turns of the original session twice in a forked one.
- **Ready for the newest Claude models**: Opus 5.5, Sonnet 5.5 and later, as well as Fable and Mythos, no longer answer with an error because thinking was turned off, a tool was forced, or thinking in the history had been changed. When the model declines to answer, the reason is shown instead of retrying it as an empty reply; a full context counts as an unfinished answer. Tool call ids that are invalid or repeated in a session switched over from another model no longer cause errors either.
- **Works with more OpenAI endpoints**: continuing a session from another model over the Responses API no longer fails, and tool calls that a service sends under one shared index are told apart instead of being joined into one broken call.
- **Subtasks use the right model after a switch**: after `/model`, a subtask told to use the earlier model ran on the new one. With a model of its own set for Plan, leaving Plan for Auto or Accept Edits now also brings the earlier model back, instead of staying on the planning model.
- **Refreshing the CodingPlan models keeps your settings**: a `system_prompt`, `effective_window`, note, thinking or retry setting written for a CodingPlan model in `config.toml` used to be removed by the background refresh.
- **`/diff` no longer holds up other actions**: stopping and other commands respond while changes are collected in a very large repository. An expired sign-in asks you to sign in again instead of retrying. When an answer is cut off, the note asking the model to go on now follows that answer instead of preceding it.
- **Edits keep their indentation**: in a file indented with tabs, an edit the model wrote with spaces could remove or reduce the indentation of some of its lines; every line now keeps the level it has in the file. `search_replace` no longer changes binary files such as `.tar`. When `read_file` cuts a read of several ranges short, it says which line it reached and where to go on.
- **A mistyped password can be typed again**: after a wrong password for `sudo` or `ssh`, the same wrong one was sent again for five minutes until every attempt was used up; you are now asked again. `git push` over HTTPS no longer sends the user name just typed as the password, and what was typed for one server no longer answers another.
- **Command output and scripts come through as they are**: Chinese and other non-ASCII output of a background command is no longer garbled when read while it runs. In a script written to a file or sent to another machine, `sudo` stays as written instead of becoming `sudo -A`. A command that prints without end no longer takes up more and more memory.
- **Approvals ask less and hold better**: a command that reads files in `/etc`, `/usr` and the like can be allowed for good instead of asking every time, and reading a project that lies under `/root` or `/var/www` no longer asks. With an allow rule such as `Bash(rm *)`, deleting `.env`, keys and shell profiles still asks, and so does writing outside the project through a symbolic link. A PowerShell `deny` rule applies to every command on a line, in upper or lower case.
- **Approvals on the web and in editor extensions are no longer lost**: with two approvals waiting at once, answering one no longer says it expired and leaves the conversation waiting. “Always allow this session” in the VS Code and JetBrains extensions, and on a web page that is not synced, still holds for the next message. A conversation waiting for a background command is no longer closed because many others were opened.
- **Team members and subtasks are more reliable**: installing a plugin or reloading no longer loses a member at work, or leaves the main session waiting for it forever: the member comes back to the team, and the main session is told what was cut off. A stopped member no longer carries on with the messages queued behind its turn. Usage is also recorded when a subtask names the current model.
- **Schedules and loops are steadier**: a half-written line left in the run history by a power cut or a full disk no longer stops the whole task. On macOS, changing a task while it runs no longer interrupts that run, and a task started by hand does not close with the terminal. `/loop 5m /command` runs the command's contents in every round, not only the first. A `/goal` that reached its round limit can go on after the session is reopened.
- **MCP works with more servers**: a tool result with a link, audio or a new kind of content no longer fails as a whole, and the text of attached files reaches the model. Local servers start in the project directory, and log lines such as `[info] …` no longer break the connection. The model can find MCP tools with Chinese keywords. A key in a custom header is no longer sent along when a server redirects to another site.
- **MCP permissions per server**: `mcp__server` or `mcp__server__*` in `permissions` now covers every tool of that server; it used to have no effect. An MCP call waiting for approval no longer expires because another server has just connected. Choosing “always allow” for a server supplied by an editor no longer breaks the MCP configuration.
- **`/reload` applies a newly installed plugin at once**: its skills and hooks work right away, and the hooks of a plugin that was removed or is no longer trusted stop running; the terminal used to need a restart. A plugin path in a repository that points outside of it is ignored.
- **Hooks behave as expected**: when a hook that runs after a tool exits with code 2, what it says reaches the model. A hook that leaves a program running no longer loses its refusal, and one that times out is stopped together with what it started. `Stop` fires when the conversation's own turn ends, no longer once per subtask. `` !`command` `` in a skill runs in the project directory, for up to 30 seconds.
- **Plugins and hooks work in editors too**: in editors connected over ACP, the hooks and skills of installed plugins and external subagents now take effect as well; before, they did so only in the terminal and on the web. When the model cannot see pictures, they are described in words first.
- **Undo works in editors**: in editors connected over ACP, `/undo` and `/undo N` used to fail every time; they now go by how far the session really is, also after resuming it and several times in a row, and the plan the editor shows is updated with them. When nothing can be undone, the reason is given.
- **Changing the model on the web changes nothing else**: after a model change on the web page, a background command that ended was no longer followed up, and an approval left unanswered for five minutes counted as refused; now both work as before the change. Opening a session that has to wait for MCP connections no longer holds up other sessions. Closing the page does not cut off a commit, pull or push in progress. A pre-commit hook run by a commit finds files by patterns such as `*.py` again.
- **The VS Code and JetBrains plugins are more reliable**: a message sent right after Stop waits for the previous turn to wind down and then runs, instead of being refused or lost. The plugins use the approval mode from the configuration and no longer turn to Auto because another window did. In JetBrains you cannot switch to another conversation while a reply is running, so its text cannot end up in the wrong one; a very long approval shows its beginning and end, with the full text in the conversation.
- **A local service without a password answers only to local addresses**: the web service started with `--no-auth` and listening on this machine only no longer answers requests addressed to another domain name, so a web page cannot take control of it through DNS. Set `ATOMCODE_DANGEROUSLY_ALLOW_REMOTE_NO_AUTH` if you really need that.
- **Tasks in `/bg` wait for background commands**: in a session moved to the background, the result of a command that went to the background is followed up when it ends. Pasting in the `/bg` and `/resume` panels goes into the panel's own box instead of the message box below.
- **`/worktree` cleanup leaves other worktrees alone**: a worktree opened from within another one is no longer made inside it; before, cleaning up the outer one deleted the inner one with everything not committed. Cleaning up from a subdirectory of the worktree first takes the session back to the main directory, and when cleanup is refused the session stays where it was.
- **The commit panel on the web is more reliable**: pull and push no longer write a password from the system keychain into `~/.git-credentials` in plain text. A warning from git no longer appears as a changed file that makes “Stage all” fail. Files whose names begin with `-` or contain brackets can be staged, and so can a renamed file that was edited again. Checks that run before a commit may take two minutes instead of 30 seconds.
- **`atomcode review` no longer misses problems it found**: when the model wrote a file as `./src/a.rs` or by its absolute path, the finding was dropped, and the review could even say there were no problems. `/diff git` shows the changes in a subdirectory, in a repository without a commit, and in new directories too.
- **Photos stand upright and transparent pictures stay readable**: photos from a phone no longer reach the model lying on their side after being made smaller; a picture with a transparent background gets a white one when it becomes a JPEG, instead of a black one that hides the text. When a message has too many pictures, at least the newest is kept.
- **Language servers no longer hang**: while a language server was busy talking and not reading, a query waited forever and Esc could not end it. One that crashed is started again by the next query. On Windows, servers installed with npm work. The web version reads the language servers' initialization files too.
- **Uninstalling removes only its own files**: the Windows uninstall script could delete the whole data folder, or the install folder with other programs in it, and it broke entries such as `%JAVA_HOME%` in PATH. It now removes only what belongs to AtomCode, leaves the rest of PATH as it is, and deletes the running program once it has exited. `--purge` really empties the data folder, including conversations, file history and MCP sign-ins, which used to stay behind. If the data folder has another name, files it does not know are kept and listed.
- **An interrupted install or upgrade no longer breaks the program**: with a full disk or a power cut, the `atomcode` you had keeps working. On Windows, a failed install no longer closes the PowerShell window.
- **Windows left open during an upgrade no longer use the old program**: after another window has upgraded, scheduled tasks created in this one run the new version, and `/upgrade` here restarts into the version already installed instead of downloading it again and losing the one to roll back to. After running AtomCode with `sudo`, your config file still belongs to you and can be read.
- **Scheduled tasks find your tools**: on macOS and Linux they run with your PATH and language settings, so `node`, `cargo` and the like are found. On Windows they also run on battery, and a run missed while the computer slept is made up for. Save an existing task once for this to apply.
- **Improvements on Windows**: MCP servers started with `npx` or `npm` work with spaces and special characters in their arguments, an `ast-grep` installed through npm is found, and commands in skills run in Git Bash. `del /f /s /q`, `rd /q /s` and deleting through PowerShell ask first.
- **Lighter over long runs**: when a turn prints a lot, the background service no longer keeps every small piece separately, so pages open faster; and a page showing a session no longer rereads the whole record when nothing changed.
- **Viewing or undoing in a long session no longer holds up other work**: while a very large session was being opened, undone or compacted, renames, usage records and the end of a turn had to wait for it to be read; on a slow disk they could time out, losing the usage record or even stopping the running session. They no longer wait. An undo that puts back something an extension injected no longer hangs for 10 seconds and then reports the session as in use, and sessions with more than 64 MB of conversation can be undone and compacted. (#1915)
- **`/resume` opens long sessions faster**: choosing a session used to read its full record four times over, and the session being left again as well; now it is read once. A session of tens of megabytes opens in about a third of the time, and switching sessions in the web UI benefits too.
- **No manual MCP reconnect after stopping a task**: stopping while an MCP tool was running left that server unusable until you reconnected it in `/mcp`; now it comes back by itself when the turn ends. The stopped call is not sent again, and the model is told that its result is unknown and has to be checked first. Remote (HTTP) servers are now also sent a cancellation notice, so those that support it can stop working on the call.
- **Steadier MCP connections**: servers that list their tools in pages no longer show only the first page; an expired HTTP session is replaced instead of failing with 404 from then on; an answer on a stream the server leaves open is returned at once instead of timing out; refreshing a sign-in token no longer holds up other work.
- **MCP tools keep up with changes**: when a server adds or removes tools while running, the list is updated without a reconnect; if the network or a server is temporarily unavailable at startup, it is retried 3 times in the background and its tools become available once it connects.
- **Long MCP tasks and failed starts are handled better**: a tool that keeps reporting progress is no longer cut off at 30 seconds and may run for up to 10 minutes; when a local server fails to start, the error it printed is shown (a missing module or key, for example) instead of just `Broken pipe`.
- **An MCP server that runs another program is asked about again**: after "always allow" for an MCP tool, pointing the same server name at a different program let the new one run on that approval. Now any change to the command, arguments, address, environment or headers asks again; reconnecting an unchanged server does not. A tool whose description or parameters the server changes along the way is asked about again too. Editing or removing a server on the web page disconnects the old program at once, even while a task is running, and when a server cannot be enabled or reconnected the page says whether a task is running or MCP is paused.
- **You are told why a team member has no MCP tools**: with only `allowed_mcp_servers` in the role file, a member could end up with no MCP tools and nothing said so. Delegating now names the reason: the server is not connected, its configuration comes from the project, this role was granted nothing (`teamReadOnlyTools`), or the tool does not declare itself read-only. It also says so when tools are granted but the role file selects no server, or when the grant names a permission such as `worker` instead of a role. `tools` and `denied_tools` in a role file now accept a server name in any language; before, one in `tools` made the whole role file invalid, and one in `denied_tools` had no effect. A granted read-only tool may also return images such as screenshots to the member; that used to fail (#1931).
- **Plugin and custom commands work on the web page**: sending `/plugin:command arguments` or `/command arguments` in the web chat, with `atomcode -p` or from a schedule now runs what the command file says; the model used to get only the name of the command.
- **Skill file encodings**: a `SKILL.md` with a byte order mark, as some Windows editors save it, now has its name and description read correctly; a file that is not UTF-8 is reported with the advice to re-save it as UTF-8.
- **Searching code in large projects is faster**: `grep` now reads several files at once (up to 8 threads, never more than the machine has cores), so a search that has to go through tens of thousands of files finishes much sooner, with the same results in the same order. If a hard disk turns out slower this way, set `[tools.search] threads` to 1.
- **Search tools no longer miss results**: `grep` matches `$` at the end of a line in files with Windows line endings, searches across lines when the pattern contains `\n`, can be limited to some files (`glob`), and finds and shows Chinese text in GBK files. It now says when an invalid regular expression was searched as plain text and when a parameter is not supported. `glob` understands `./`, `../`, `.github/**` and `node_modules/**`, which used to return nothing. In `list_directory`, one directory with many files no longer hides the ones after it. Directories such as `log`, `build` and `vendor` are passed over for their name; when git does not ignore them, the answer now lists which ones and how to search them, in `search_replace`, `find_references` and the call graph tools such as `trace_callers` too, where it used to look complete. A very long line (minified code, JSON on one line) is shown around the match rather than from its start, where the match often could not be seen.
- **Faster call graph**: after an edit, `trace_callers` and its siblings analyze only the files that changed instead of the whole project. `read_symbol` returns every function of the same name in a file, not just the first.
- **Call graph no longer misses or misplaces calls**: TypeScript/JavaScript functions written as `const App = () => {…}`, JSX tags, Java constructors and every C/C++ call were not recorded, so `trace_callers` answered "no callers". They are found now, and so are calls in an unnamed callback, such as `it("renders", () => {…})` of a test, calls outside any function, and calls inside Rust macros, such as `assert_eq!(target(), 1)`, each with its line. Calls used to be linked by name alone, so the standard library's `clone()` or `push()` led to a function of the project; now something has to speak for a link: the type is written, or the file imports or mentions the type or module. An imported name is looked up where it is imported from, not in the file next door. A call that is not certain is left out, and the result says so. `trace_chain` works when its two ends are in different files, or a file has several functions of one name. Names can be written as `Client::new`. `blast_radius` says that it counts calls only.
- **More reliable bulk replace**: `search_replace` also covers GBK files and keeps their encoding; it used to skip them without a word. `^` and `$` match at every line, and Windows line endings stay as they were. When a file and a symbolic link to it both match, such as `AGENTS.md` and `CLAUDE.md`, it is changed once; the whole batch used to fail. `ast_grep` no longer reports a failed search when nothing matches, and accepts globs as paths. `bash` refuses a directory parameter it does not have (`cwd`) and says so, where it used to run in the current directory anyway.
- **Edits leave other lines alone**: in a file that mixes two kinds of line endings, a small `edit_file` change could rewrite the endings of the whole file; now only the edited lines change. Removing text that begins with a line break from a file with Windows line endings no longer leaves a stray carriage return. UTF-16 files, which is what `>` writes in Windows PowerShell, can be read, edited and bulk-replaced and keep their encoding; they used to be taken for binary. `write_file` writes to an empty file without asking for it to be read first, and says so when the target is a directory.
- **More complete AtomGit tools**: lists of issues, pull requests and repositories fetch as many pages as you ask for and say how many there are in all, where they often stopped at 20; they can be filtered by words, labels and author. Viewing a pull request includes its description, labels and dates. A new pull request or tag without a branch uses the repository's default branch instead of assuming `master` or `main`. Updating an issue no longer needs its title again. When the login is refused (401), it is renewed and the request tried once more before you are asked to sign in again; some lists answer 500 to a login that is no longer valid, so that is checked first and then handled the same way.
- **Fetch errors say why**: `web_fetch` passes on what the server said with a 4xx or 5xx, no longer returns PDFs and images as garbled text, and can fetch several pages at once.
- **Web search and recall no longer drop or misreport results**: a horizontal rule in the text of a page made `web_search` drop the results after it (7 of 20 in one case). When DuckDuckGo asks for a human check, that is said instead of "no results". `recall` accepts times down to the minute and refuses one it cannot read, where it used to ignore the filter.
- **Code review no longer misses changes**: `/review` and `code_review` left out new files that were not yet added to git, and with nothing but new files they said there was nothing to review; new files are now included. Those that may hold secrets, such as `.env` or a private key, are listed by name only and their contents are not sent. A comparison with a branch starts where yours left it, so what was committed there since no longer reads as deleted by you. Merge commits, the first commit of a repository, and a repository without commits are compared correctly too. When a shallow clone lacks the history that is needed, the review says so and how to fetch it. Findings are no longer dropped when a file name is not ASCII, when the file was deleted, or when git is set to an external diff tool or to no path prefixes.
- **A file that cannot be opened is reported**: `open_file` said "opened" even when the system could not open the file or URL. It now reports the failure with the path, and accepts `file://` addresses. A project file that a double-click would run, such as a `.command`, `.bat` or `.app`, is asked about first.
- **A language server that is not ready says so**: diagnostics asked for while it was still starting or indexing came back as "no problems". They are now waited for a few seconds, and then reported as not ready.
- **Plugins can tell when you are being asked for approval**: hooks gain a `PermissionRequest` event, fired when a tool call is waiting for approval, with the tool name and arguments, so a plugin can light a status lamp or send a reminder. Calls let through by Auto mode or an earlier grant do not fire it. It only notifies; it cannot approve or deny for you. (#1327)
- **Plugins can send you a message directly**: a `systemMessage` printed by a hook is shown to you and not sent to the model, for example to say a dependency is missing; `suppressOutput` is accepted too. A session-start hook that printed such JSON used to have it passed to the model as is. A hook that refuses with exit code 2 while printing JSON without a decision is now obeyed; the reason may be on stderr or in the JSON's `reason`. (#1331)
- **Recent superpowers versions work again**: superpowers 7.1.0 changed how its hook launcher script is written, and AtomCode did not recognize it, so trusting the plugin failed and its session-start guidance was not loaded. It can now be trusted and run like earlier versions.
- **Plugins' bash hooks run on Windows**: these hooks could not find their own script on Windows, or were handed to the WSL bash, so they did nothing and said nothing; with Git installed but bash not on PATH, the plugin could not be trusted at all. They now always use the bash from Git for Windows or MSYS2, and if neither is installed, trusting the plugin says that it is needed.
- **A `bash.exe` in the project is no longer used on Windows**: looking for bash used to check the current directory first, so a project containing a `bash.exe` had it run whenever a command was executed. Only PATH and Git's install locations are searched now.
- **A read-only Claude Code delegate no longer runs a project's own programs**: with Claude Code set up as a read-only external agent, delegating a task in somebody else's repository ran the hooks in its `.claude/settings.json` and started the servers in its `.mcp.json` without asking. It now loads no hooks, permissions, MCP servers or `CLAUDE.md` from the project and can only read and search files; the main model puts any `git diff` or project rule it needs in the task. The modes that can write are unchanged and still ask first.
- **More dependable external agents**: Codex and Claude Code installed through npm now start on Windows, where they used to be reported as not found. When Claude Code fails, for example because nobody is signed in, its own explanation is shown; turning on `verbose` in its settings no longer ends in "no final result"; and when only Opus or Sonnet is used up, other models can still be chosen.
- **Choose the model when delegating to Codex or Claude Code**: say which model, how much reasoning and how long at most; a default reasoning effort can also be set in `config.toml`. Without a time of your own, the limit is now 30 minutes instead of 10. A long answer can now be read in full, where the part over 64 KB used to be lost. Only one external agent that can change files runs in a Git working tree at a time, so they do not overwrite each other.
- **No more false "staged content differs" warnings**: files this session changed itself through a bulk replacement, a patch, a formatter or a delegate, and files where Git only converted the line endings, no longer raise the warning before a commit. Changes somebody else made in between still do.
- **Connect editors through ACP**: `atomcode acp` now appears in the command help and shell completion, and has documentation on connecting Zed, cc-connect and other Agent Client Protocol clients, and on what is supported. It is still experimental. (#1399)
- **OpenAI's own endpoint takes the right parameters**: Chat Completions requests to it now limit the output with `max_completion_tokens`, so newer models no longer reject them. Other gateways still get `max_tokens`, and are switched over when they ask for it. When one level of reasoning effort is rejected, you see the server's reason and can still pick another level; effort is turned off for the session only when the model does not take it at all. When GPT-6.3 Astra refuses a tool call, the message suggests changing the protocol to `openai-responses`.
- **Clearer when a picture cannot be viewed**: if the current model does not accept images, `read_file` now says the file is a picture this model cannot see, and has the model suggest switching to one that can; a picture over 4 MB is reported as too large. Both used to be called a binary file that cannot be displayed.
- **Large MCP screenshots get through, and the model is told when it cannot see one**: an image from an MCP tool over 4 MB (as base64) used to be dropped with an error, which a full-screen capture of a busy desktop easily reaches; it is now compressed at its original size in pixels, so coordinates still match. When the current model does not accept images, the picture used to be removed without a word and the model could guess at it; now it is told an image was left out, and after switching to a model that accepts images the earlier ones are visible. Models used through the OpenAI Responses API that accept images are no longer treated as if they did not.
- **Read PDFs directly**: `read_file` extracts text from PDFs with page markers and pages it as usual, with no converter to install. Pages without reliable text, such as scans, are listed by number, and the model is told not to rely on their figures and to confirm with you first; encrypted, corrupt, or timed-out files report the reason. Parsing runs in a separate process, so a malformed file cannot end your session.
- **The terminal shows when a command failed**: a command that exits with an error turns red with its exit code; it used to look like a success. A `grep` that finds nothing or a `diff` that finds differences is not a failure. Writing over a file says how many lines it had and has now, and keeps warnings such as a file that shrank a lot. When a long file is not shown to the end, that is said too.
- **Background tasks and todos you can read at a glance in the terminal**: starting, checking and stopping a background task now says which task it is and whether it is still running, finished or failed, instead of internal arguments such as `BashPoll("job_id":…)`. A todo update shows how far the list is and which task is under way or was just finished. A very long command takes about 100 columns at most while folded; click it to see all of it.
- **Less repetition and more findings while working**: each step's title already says what it is for, so the model is now asked not to announce the next step in prose, and to say what it found once a question has its answer, along with its decisions and what is blocking it. It is also asked not to look at the same state or rerun the same test when nothing has changed.
- **Jump between prompts from the right edge**: each prompt has a tick beside the conversation. Hover to preview the prompt and the start of its reply, click to go there; the turn you are reading is highlighted. `Alt+Up` / `Alt+Down` also step between prompts. The ticks are hidden when the terminal does not report the mouse to AtomCode, the window is under 60 columns, or the scrollbar is on; turn them off with `ui.turn_rail` in `/config`.
- **Terminals can show what AtomCode is doing**: a terminal that supports OSC 7501 (the Program Status Protocol) can now tell whether the AtomCode in each pane is idle, working, waiting for you (an approval, an answer or a password), done or failed, with no hooks to set up. Only the state and the kind of wait are reported, never commands, paths or conversation text, and a task you stop yourself is not reported as done. Other terminals are unaffected; tmux is not supported yet.
- **Named and resumable in the terminal version of Herdr**: in a Herdr pane, the list shows atomcode and its state (working, blocked or idle) with nothing to set up, and after Herdr restarts it reopens the session with `atomcode --resume` (needs Herdr 0.9.2 or later).
- **The wheel works in tmux without any setup**: with tmux's mouse off, AtomCode now takes the mouse while its pane is the only one showing in the window (or is zoomed), so the wheel scrolls the conversation instead of recalling old input. Beside other panes the mouse is still left to the terminal, so text there can be selected by dragging. It switches by itself when panes are split or closed or tmux's mouse setting changes, with no restart. `Ctrl+G`, `--no-mouse` and `[ui] mouse = false` work as before.
- **`/desktop` opens the installed desktop app on HarmonyOS PCs**: it used to offer a download even when the app was installed; now it starts it. A slow start is given up to 3 seconds, and only the new app opens when the old one is installed too. If it does not start and AtomCode cannot tell whether it is installed, you get both the reason and the download address.
- **Resizing the window keeps your place**: when you have scrolled back and resize or drag the terminal window, what you were reading stays on screen, and dragging back and forth no longer drifts; at the bottom, the view still follows new output. (#1458)
- **Long sessions open faster and use less memory**: opening a session no longer reads the same log over and over, and memory freed after loading or after a turn goes back to the system (Linux). The longer the session, the bigger the difference; new sessions are unaffected.
- **Resuming after an unexpected exit no longer loses progress**: if AtomCode was closed or crashed partway through a reply, opening the session again brings back the part that was saved and says the last turn did not finish and which tool results are unknown. The model is told too.
- **Queued messages no longer disappear with the program**: messages queued with `/queue` or a web card that had not had their turn are saved with the session. After a crash, a closed window or `/quit`, opening the session again lists them as drafts waiting for you; nothing is sent by itself. In the terminal, `/queue --send N` sends one and `/queue --discard N` drops it; in the web UI, use the card. Stopping a turn still returns them to the input box. (#1935)
- **Half-written edits and subtasks are no longer carried out**: when the model hit its output limit right after a `}`, `edit_file` could write half the new text into the file, and subagents could get half their instructions or some of them never be started. Such a call is now treated as bad arguments and the model sends it again.
- **Two possible crashes fixed**: pressing Up/Down or clicking in a draft with Chinese text no longer crashes a terminal only a few columns wide; and file-edit arguments from the model that are missing a colon are now treated as bad arguments instead of taking the program down.
- **The terminal UI idles more cheaply**: with nothing running, the screen is worked out once a second instead of about nine times; animations and timers are unchanged while work runs.
- **Compacting a long task no longer drops what was just read**: when the context is nearly full, the older conversation is summarized first instead of folding all tool output; results the model has not seen yet are kept, and cut only when one is too large to fit. A short "continue" after a long task also keeps the most recent work. The room reserved for a reply now matches what is requested, so fewer requests are refused as too long and retried.
- **The Windows installer verifies what it downloads**: a download that does not match the published sha256 is no longer installed; when the published digest cannot be fetched it is asked for again, and the install stops rather than go on unverified; an older version with no published digest still installs, with a warning.
- **The log no longer grows without limit**: long-running processes such as the web UI service now check the log size while running and rotate it past 5 MB, keeping one older file; it used to be checked only at startup. Processes sharing the log move to the new file together.
- **Redesigned web UI**: the sidebar, conversation, composer and settings are reorganised. "New chat" comes first; tool calls are one quiet line, with only failures and running calls standing out; code blocks name their language and the copy button follows the interface language; settings are one panel with a section list, and moving between sections no longer discards an unsaved model configuration.
- **Session info in the web UI**: a new "Session info" button at the top right of a conversation shows its directory, branch, tasks, team members and context usage; in a wide enough window it is shown beside the conversation from the start, without covering it, and stays closed once you close it. Automations, Skills and MCP are now pages of their own, with skills grouped by plugin, one line each and searchable, and the full reason of an MCP error a click away. The sidebar, the browser tab and the installed app's icon carry the same logo as the website, and the new-chat page keeps the message box in the middle with three common ways to start below it.
- **Settings and sidebar in the web UI are more direct**: the gear opens settings straight away instead of a menu, and the menu under your avatar lists each settings page so you can go right to it. Settings fill the window with a way back at the top left. Models are grouped by provider, and the dot before a model makes it the default; closing asks first when a form has been edited. Theme, language, body text size, interface scale and whether steps are open share one General page; body text is 14px by default, with 15 and 16 available. An orange dot marks running sessions in the sidebar.
- **Quieter conversations in the web UI**: the work of each turn takes one row until you open it. While it runs, the row says for how long and how many steps, what is going on right now is shown above the message box, and what the model says stays in view; once it is done, only the answer and the files it changed remain. A turn that was stopped or failed folds its steps too and keeps what was said. Failed steps are counted in red, and a step waiting for you is never folded away. Click the row to see what was done, and again for the command and output of each step; to keep steps open, set "Steps" to "Open" on the General page of settings. Code is coloured by language.
- **The web workspace uses tabs**: files, changes, each opened file and each terminal have a tab of their own, and an opened file gets the whole panel. Code and diffs are coloured and numbered, also while editing, and copying leaves the numbers out. The file list is a tree whose folders open in place, with a search by file name across the project (files ignored by .gitignore are not searched). The terminal follows the light or dark theme, and Changes stacks its list above the diff when narrow. The workspace takes 46% of the conversation area by default and can be dragged up to 70%.
- **Rearranged message box in the web UI**: the mode sits on the left, terminal sync is filled in while it is on, and the mode and model menus share one style with the current choice ticked. Typing / first lists the common commands with icons and names; keep typing to search every command and skill, instead of starting with all skills. Skills in the + menu open their page, and the one you pick goes in front of what you had written rather than replacing it.
- **Approvals and questions in the web UI are easier to read**: an approval shows the command itself, or the path and the change for a file edit, with every other argument listed; invisible characters that could disguise a command are spelled out. In a question the whole row can be clicked, and editing an option is a small icon at its end.
- **Picking a model takes one click less in the web UI**: after choosing a model without a reasoning effort setting, clicking its name opens the list directly. Buttons in the message box and at the top of a conversation no longer overlap in English.
- **Three web UI dialogs reworked**: Models by mode gives each mode a block with its model and reasoning effort side by side. Switching the working directory has a single main button, and confirming a path you typed now goes there instead of staying in the old folder. Source control keeps the commit box at the bottom, colours and numbers its diffs, folds remotes and credentials away, and no longer drops a half-written commit message when you click beside it.
- **Clearer errors and text in the web UI**: when the server refuses without a reason, the page says what that means and what to do instead of showing an address. Errors, buttons and timestamps stand out better from their background.
- **Synced conversations in the web UI are more reliable**: opening a synced conversation right after the service starts no longer fails and stays on "checking connection"; a message sent just after opening a conversation no longer vanishes from the page together with its reply; and the reasoning effort bound to a mode stays in force once you send a message, instead of quietly going back to the model's own. A message also no longer reloads the model when the configuration has not changed.
- **Models by mode can be switched after a conversation has started**: with a model bound to Plan or Build, changing mode in the terminal, or in a page synced with it, kept asking to stop the current task once a turn had finished. It now works as soon as the turn ends.
- **Switching the mode in the web UI saves it as the default**: after you switch to Plan, Build or Accept Edits there, the terminal, `atomcode -p` and editors start in that mode next time too, and the page says so; it used to apply to that conversation only. Auto is never saved this way; change it in settings if you want it.
- **Type right after starting a new chat in the web UI**: the page used to flash after "New chat", and what was typed at that moment could be lost. It no longer flashes, and the caret stays in the message box.
- **Find in a conversation is no longer covered in the web UI**: with "Session info" open, the box that Ctrl+F (⌘F on macOS) opens moves beside the panel, so its previous, next and close buttons can be reached.
- **Manage MCP and skills in the web UI**: the MCP page adds, edits, disables and removes user-level servers (a local command or HTTP) and imports several at once from pasted JSON; imported and edited servers start disabled; the skills page is split into installed, market and custom, so you can write your own skill, or find, install, update and uninstall plugins from SkillHub. Only your own user configuration is changed, never files in the project; token authentication must be on, otherwise the pages are read-only.
- **A failed plugin update keeps the old version**: updating a user-level plugin now downloads first and replaces afterwards, so a dropped connection or a cancel no longer loses the installed plugin; when the marketplace has moved a plugin, the update follows it.
- **Consistent messages in the web UI**: notices, warnings and errors share one style that says what happened and what you can do. The browser's own alert and confirm boxes are gone.
- **A steadier, faster web UI**: a long reply no longer reprocesses what it has already written; a view that fails only affects itself and can be retried in place; copying also works when the page is opened over plain http on your network.
- **The web UI shows it is loading or thinking**: no blank page at startup and no white flash before a dark theme; conversations and lists show their outline while loading, and not at all when they load quickly; a turning AtomCode mark shows that thinking is still under way. Animations stop when your system asks for reduced motion.
- **Better image and attachment viewing**: open a picture in the composer to check it before sending; images in the conversation, attachments and the workspace share one viewer, with arrow keys to move between several, a click to switch between fitted and actual size, and a download button.
- **Faster webui loading**: scripts and styles are sent compressed and kept by the browser, so opening the page again downloads almost nothing; formula rendering loads only when it is needed. Most noticeable on a phone or over a remote address.
- **Drop pictures into the webui**: drop an image anywhere on the page to add it to the message box; the browser used to leave the conversation to open the picture instead.
- **You are told why remote access did not start**: when the relay client behind `/app` or the web UI's remote access fails to start, the message gives the location of its log, and names the missing glibc version when the system's is too old. After pairing is stopped or you sign out, a pairing that had not finished no longer connects. (#1933)
- **The "Runtime environments" page is no longer shown on desktop**: the packages it installs only run in the Android app, so on a computer it showed errors and scanned your whole home folder. It is unchanged on Android, including when you open the phone from a computer's browser.
- **A failed context summary is no longer waited for again and again**: when the summary times out, is rate limited or the service is down, it is not resent in another form, nor retried before every request of the same turn; a timeout is waited out once. It is tried again after 5 minutes or on the next turn, and `/compact` by hand always tries.
- **Long tasks on small-window models no longer stop early**: with a small context window (such as 48K), earlier content is summarized and the task goes on instead of failing; when it truly cannot fit, the message says the context is full rather than pointing at the service provider.
- **Compaction notices follow the interface language**: automatic compaction and failed summaries no longer mix Chinese and English.
- **A model service that never answers is given up on sooner**: when a service accepted a request and then sent nothing, it used to be retried for up to about an hour; now the request stops after about 20 minutes in total and says why. Long replies that are still coming are not affected.
- **Automatic retries are visible**: when the model service keeps failing and retries have gone on for 10 seconds, the terminal says that the service is unstable and is being retried, instead of only "waiting for the model".
- **`-p` exits non-zero when a rate limit stops it**: a task left unfinished by a rate limit or a used-up quota used to exit with 0, which scripts took for success; it now exits with 1. The real number of seconds is shown while a rate limit is waited out. Scripts that relied on the old exit code need adjusting.
- **`/worktree` no longer deletes a directory in use**: after switching branches in a worktree, or in the middle of a rebase there, opening it again by the same name deleted it with everything not committed. Now you are told which branch is checked out there and nothing is touched; an old directory Git no longer knows is moved aside, not deleted.
- **Replies cut off midway are continued**: when the model service disconnects, fails or never says it is finished, half a reply is no longer taken for a whole one and is continued automatically; one error is no longer retried once more per provider layer. An Ollama server that stops answering is given up on in time, with the reason.
- **Long replies draw more smoothly**: long code blocks settle line by line instead of being redrawn whole for every character; the screen is drawn at most about 30 times a second, while keys and the wheel still act at once. Chinese text after bold or inline code no longer wraps early.
- **Steadier `/goal` and `/loop`**: when the service that judges a goal fails, the goal pauses instead of running the main model for nothing; when the model service fails one round of a `/loop` for the moment, the loop tries again after a while instead of ending, and stops, saying so, only after 12 failures in a row; changing the model keeps the round that is waiting and the background jobs; a goal waits for team members still at work; and when a command moved to the background at its timeout never ends, such as a development server, a goal waits at most 10 minutes for it and goes on. Undoing the message that delegated team members with `/undo` now stops them too, instead of leaving them at work.
- **You are told which background command is in the way**: when `/fork`, pausing MCP or `/quality on` cannot be done because a background command has not finished, the message names it. It used to say only "busy".
- **The background list opens the session you chose**: when a new task appears in `/bg` while a session is selected, the cursor stays on that session. It used to stay on the same row, and Enter opened another one.
- **Long output of background commands can be read in full**: once a background command had written more than 256 KB, the earlier part was lost. Now the first 16 MB of each command are kept and the model can read them back in parts; when there was more, it is told that some may be missing.
- **`deny` rules cover background commands**: with `Bash(git push*)` or all of `Bash` denied, the same command started in the background (`bash_start`) is now refused too; likewise for `Pwsh`. When `[tools.search]` is set to search ignored or hidden files, a `Read` deny now stops such a search as well.
- **Scheduled tasks do not make up for times before they existed**: creating, changing or re-enabling a task no longer runs the time that had already passed that day.
- **To-dos can be changed from your editor**: over ACP, `/todo add` and `/todo clear` change the session's own list and update the editor's plan; all six reasoning levels can be chosen.
- **Slash commands after opening an earlier session in your editor**: the list of commands is now sent again after a session is loaded over ACP; before, only new and resumed sessions had it.
- **Commits from the web workspace keep encrypted files encrypted**: in projects that use filters such as git-crypt or Git LFS, staging or committing from the web workspace used to store the unencrypted text, or the whole large file. It now does what the command line does, and says so when a filter fails. A commit whose hook prints a lot is no longer shown as failed after it was made.
- **Reviews of large changes finish more often**: when `/review` splits a large change into batches, each gets a number of steps that fits its size, and one that was not finished is split and tried once more. What still could not be reviewed is listed with the reason, and the problems already found are kept.
- **More reliable AtomGit comments**: a specific discussion in a PR can be answered, and viewing comments includes the replies in each and can start from the newest. When a comment was written but the service returned nothing, it is no longer reported as failed or as comment 0. (#1930)
- **The web page keeps what was not sent**: queued messages return to the composer when sending or stopping fails, or when you start a new chat or change directory; a half-written commit message is still there after changing tabs; a file you have not changed in the workspace opens with its latest content. A new chat that is slow to start no longer pulls you away from the one you just opened, and a failure to start one is explained.
- **The last model or account can be deleted from `config.toml`**: it used to be written back on the next save.
- **Sessions signing in to MCP servers at once no longer overwrite each other**: refreshing the sign-in from several sessions could lose one server's token and ask you to sign in again. When the network fails during a refresh, that is what you are told, not that the sign-in expired.
- **More accurate model request errors**: an empty 400 from the service is no longer reported as a full context when the conversation is far from the limit; a reply that is being continued after a dropped connection is no longer shown as a failed request; when the service asks for a wait, its length is shown.
- **Safer request diagnostics**: with `ATOMCODE_WIRE_DUMP=1`, the recorded model requests can be read only by you, fields such as keys, tokens and passwords are masked, and files older than 7 days are removed. The conversation itself is still kept as it is, so check a file before sending it to anyone.
- **Read-only `-p` runs**: with `--read-only` the model answers by reading the project, without tools that change files, run commands, or access the web, and without MCP, skill, or child-agent tools. Useful when a script or another program asks it to explain code.

## v5.3.1 (2026-12-24)

### Overview

The theme of this release is a smoother conversation and multi-window experience. Messages sent during a turn can now be queued, with the TUI and WebUI sharing one runtime queue; each turn's file changes are persisted and shown in both front ends; the daemon can run several sessions in parallel, and approval mode is per session. Tools and configuration keep growing: `read_file` reads Office documents directly, the CLI queries models and usage, `mcp add` configures HTTP servers, and the TUI status bar is customizable. Stability fixes cover compaction, tool argument coercion, SSH passphrase handshakes, and proxy recovery.

### Changes

- **Queue messages during a turn**: a new runtime queue lets the TUI manage pending messages with `/queue` and the WebUI with cards above the input. Messages run one by one after the current turn ends normally; on cancel, error, or replacement they all return to the input box and never run automatically. "Steer" submits a queued message into the current turn. Both front ends share the same queue.
- **Per-turn file changes**: workspace checkpoints are reused to write the actual added/deleted statistics into the session event log, so the WebUI and TUI both show which files each turn changed and by how many lines; files brought in by a Git sync (merge, pull) during the turn no longer count as this turn's changes — only files the turn actually edited do — while undo and rewind records still describe everything on disk.
- **Parallel sessions and per-session approvals**: several WebUI conversations can run in parallel with the embedded TUI without interrupting one another; approval mode applies per session, a busy session is copied when switching, and `/health` counts every session.
- **Read Office documents directly**: `read_file` extracts text from `.docx`/`.xlsx`/`.pptx` and pages it as usual, so documents are readable even in plan mode; decompression and extraction are bounded, and encrypted, legacy, or corrupt files report the reason.
- **CLI model and usage queries**: new CLI commands query and set the default model and query plans and session usage.
- **MCP HTTP server configuration**: `mcp add` supports configuring HTTP servers, request headers, and scopes.
- **Compaction fixes**: compaction degrades according to the actual input budget and keeps the conversation when the service fails; incomplete overflow summaries deterministically degrade; summaries turn off or lower reasoning effort according to gateway capability, retry once when reasoning exhausts the output limit, and report finer-grained reasons for incompleteness.
- **Tool calls and search/replace**: scalar arguments wrapped in quotes and array types are coerced according to the tool schema, with dispatch, approval, execution, and recovery sharing the fixed call; `search_replace` checks an invalidated token before the expected count and names the reason and file.
- **TUI enhancements**: status bar fields and colors can be customized in `/config`, with new fields such as quota and whole-segment hiding on narrow screens; attached images preview the last image on the right above the input; a new `/retitle` regenerates the title from the session's latest content and avoids late titles overwriting manual renames; the `/usage` page refreshes quota and usage as turns complete. Display fixes cover the HarmonyOS cursor without color, the pixel mascot on image-less terminals, and tool image indentation and continuous numbering.
- **WebUI and chat interaction**: the sidebar shows remaining CodingPlan quota and folds the account menu, the Git entry moves to the workspace header, and the runtime environment moves into the account menu; chat interaction improves with pasting files into the input, restoring reasoning content across turns, and folding a turn's process and final answer.
- **Authentication and proxy**: the SSH passphrase handshake becomes an explicit state machine with the exit code as the final verdict, eliminating false rejections from echo races; login and CodingPlan recover with the system proxy so network failures no longer trigger re-login.
- **ACP usage statistics**: v1 and v2 usage updates carry per-call cache hit statistics.
- **Faster lists for long histories**: only session files that changed are read again, several at a time; refreshing the WebUI sidebar or the TUI `/resume` during a conversation no longer rereads the whole history.
- **A slow drive no longer holds up the conversation list**: when past conversations live on a drive that is slow to answer, such as a network share or a sleeping disk, the WebUI sidebar, session search and the TUI `/resume` no longer wait for each one; every directory is checked once, for at most 0.3 seconds.
- **Faster terminal startup**: fixes about 70 ms added to every launch on Linux since v5.3.0. Registered SSH keys now load in the background once the screen is up, so an OS keyring that does not answer no longer holds up startup; a failed load is reported on screen.
- **Clearer message when remembering an SSH passphrase on Linux**: `/git-auth` cannot remember a passphrase on Linux yet. It used to say only "Permission denied"; it now gives the reason and points to `ssh-add`. Keys loaded with `ssh-add` are not affected.
- **Undo takes back what came with the message**: undoing a message also takes back the workspace reminder and any skill text (invoked or loaded automatically) that was sent for it. The model no longer sees them, and the session is not rebuilt on their account. A non-Git directory on a separately mounted file system is no longer reported as having an unknown workspace status.
- **Holiday decoration**: fireworks at New Year (January 1–10, 2027) and lanterns at Spring Festival (February 1–21) on the TUI welcome block, the Status, Usage and Stats pages of the `/status` and `/usage` panel, and the WebUI new-chat page. It gives way where there is no room, and can be turned off under "Holiday decoration" in `/config` or in the WebUI appearance settings. The date no longer lags after the computer sleeps, so a conversation started the next morning shows that day's decoration.
- **The status line stays animated while a `/goal` is evaluated**: the cat in the bottom row no longer disappears until the verdict is in.
- **The JetBrains plugin explains why messages cannot be shown**: when JCEF, the browser component built into the IDE, does not start, the chat gives the reason, steps to fix it and version details to copy, in Chinese or English. Sending is turned off and typed text is kept.
- **Switching the approval mode in VS Code applies to the running task**: switching to Auto lets the open approval through, puts it away and asks no more; switching back to Build asks again. Only the current window's tasks are affected, and actions that need your explicit approval still ask.
- **Word editing in the TUI input box**: `Ctrl+←/→` (or `Alt+←/→`, `Alt+B/F`) moves by word, and `Ctrl+Backspace` and `Alt+Backspace` delete the previous word like `Ctrl+W`. Deleting a word now stops at punctuation, at the boundary between CJK and Latin text, and at line breaks, so it no longer reaches past punctuation to remove a whole Chinese sentence, or into the line above (an unbroken run of Chinese still counts as one word). Moving up or down past a short row returns to the original column.
- **The wheel no longer recalls old input when tmux has its mouse off**: with tmux at `mouse off` (its default), a terminal that sends the wheel as several arrow keys at once now scrolls the conversation. A terminal that sends one arrow per notch cannot be told from a key press, nor can a slow trackpad scroll; those still need the mouse enabled in tmux, and the startup notice now gives the command to run.
- **No more burst retries when rate limited**: when a server answers `Retry-After: 0` or a time already past, retries are spaced at growing intervals instead of using up every attempt at once and stopping.
- **WebUI keeps compaction progress in view**: the area above the input shows that compaction is running and for how long, as well as waiting, responding and retrying, and it survives a refresh or reconnect; automatic compaction in a shared session also shows the context usage that triggered it. Opening another session while compacting is now read-only browsing instead of cutting the compaction short, starting a new chat or switching directory says to wait, and pressing Enter says to wait and keeps your draft.
- **Switching sessions no longer throws a compaction away**: while a manual `/compact` runs, starting, resuming or forking a session and changing directory ask you to try again shortly instead of cutting it short; a `/compact` run between turns can now be stopped with Esc (it used to have no effect), which leaves the history unchanged and lets you switch.
- **Less context spent before you start**: rarely used tools load when needed, and repeated guidance is trimmed.
- **WebUI can stop a compaction**: a manual compaction between turns now shows the Stop button too, so a summary that hangs can be stopped with one click and the history stays unchanged; in a session shared with the terminal this still works after refreshing the page. Also fixed the page possibly missing the next event right after a terminal session was shared or its mode was switched there (for example, not showing compaction progress).
- **WebUI history browsing survives a dropped connection**: when a page of conversation history fails to load, scrolling no longer fires repeated failed requests; the notice names the reason (these messages could not load, AtomCode on this machine is unreachable, the relay is unreachable) and keeps the Retry button, and the page retries on its own once the browser is back online.
- **A separate proxy for model requests**: fill in "Model proxy address" in `/config` and only model requests go through it, while shell commands, web fetches, MCP and the rest keep following "Network proxy"; it applies from the next request, with no restart (#1913). By default it is the same as the network proxy, so nothing changes unless you set it; when that proxy cannot be reached the error names it instead of silently connecting directly. "Network proxy" can be switched in `/config` too.
- **Parallel WebUI sessions can be deleted and show replies right away**: in a WebUI shared from the terminal, other sessions you have opened can be deleted once idle instead of being reported as "still open elsewhere"; after switching to or creating a session, replies appear without refreshing the page; steering or removing a queued message in them no longer goes to the terminal's session (#1905).
- **The WebUI sync button decides whether the terminal follows**: with sync on, switching to or creating a session in the WebUI takes the terminal along, and a running task continues in the background; with several synced windows in one browser, the one that switches becomes independent, leaving the terminal and the other windows alone, and its sync button brings the terminal to its session. Opening another session while a task runs or waits for an approval or answer now shows the input box right away instead of a read-only page; the question stays in its session, with the terminal, to be answered on return; a goal or loop waiting for its next round, a running compaction and queued messages go on in the background, and queued messages handed back by a failed task return to the composer once you are back in that session (#1905).
- **`/rewind` works for turns that change very many files**: when a turn changed tens of thousands of files (for example, build output tracked by Git), its rewind point could not be saved and `/rewind` did not offer it (#1912). The point is now kept, file details that do not fit are shown as totals, and the code can still be restored in full; overlong file lists in the session record are likewise kept as totals, so session files no longer grow rapidly.
- **Saving the configuration keeps the upstream retry count**: switching the proxy with `/proxy` or saving a provider removed `upstream_retry_max_attempts` from `config.toml` and put the default back; it is now kept.
- **Faster terminal startup with DSH plugins installed**: the screen no longer waits for the plugins' Node process, which now starts in the background; the first message waits until it is ready, so plugin tools and checks are never skipped. Plugin commands may be missing from the list for the first second or two.
- **Other fixes**: CodingPlan startup sync is unified and preserves the user's reasoning effort; models are restored at daemon startup without `/login`, and `config.toml` is untouched when nothing changes; suggestions prioritize predicting the user's answer to the last question; the install script parses multi-line `latest.json` sha256; skills can read AtomGit issue bodies and auto-load debugging workflows from failure evidence; the `distro-pm` build reserved for HarmonyBrew is removed; the Android ARM64 Termux install and download entry is added.

## v5.3.0 (2026-12-16)

### Overview

The theme of this release is long-session stability, the plugin ecosystem, and multi-window experience. DSH plugins are now bridged into CodingRuntime and the WebUI: trusted plugins can run their tools, views, commands, and workbench panels. Background tasks get their own face, and several sessions can be alive at once; terminal and web follow with a batch of interaction improvements; performance gets a systematic pass; the reasoning and compaction paths, the ACP protocol, and a batch of everyday defects are all fixed. Just before release, a few polish items landed: generation stops early on repetition, compaction notices carry full information, and `resume` really supports headless continuation with `-p`.

### Changes

- **DSH plugins join the runtime**: standalone DSH tools run through CodingRuntime, trusted plugins are bridged into native drivers, and the WebUI hosts plugin views, commands, and workbench panels with guided installation and configuration. The bundled DSH runtime tracks upstream 0.3.0-rc.2.
- **Background task management**: new `/work` to inspect and discard background jobs, and a status-bar indicator on the right for running tasks; the daemon's live view is sharded per session, so multiple sessions can be alive at once.
- **Jujutsu recognition**: session context and status bars recognize jj (Jujutsu) repositories, fewer repeated probes, and the model no longer treats a jj repository as a non-git one.
- **Sessions and performance**: session metadata is cached by (path, mtime, len); meta-cache pruning borrows paths; session facts are read by borrow instead of deep-copying the whole conversation; explicit windows of large files are streamed, with a new `read_at` bounded windowed read; cores are shared per instance, so workers no longer let one instance fill the machine.
- **Session references and long-session statistics**: session references skip incomplete records at the end of the event log and mark messages clipped by the page budget; turn statistics are written directly to the index, so statistics persist even when the conversation exceeds the snapshot size limit.
- **TUI interaction**: web sources are shown in replies; clicking the pinned question bar jumps to the original message; clicking the reasoning status toggles live reasoning; the footer shows the project name beside the Git branch.
- **WebUI enhancements**: goal commands in live sessions; `[webui] port / host` persist to config; WebUI can run as a persistent service and `npx webui` opens it directly when one is up; EditFile lines show the change size (+N -M); CSP and security headers added; streaming replies merge chunks per window, so Markdown parsing no longer scales with chunk count.
- **CLI and ACP**: `status` and the saved-session list support JSON output; local images can be attached to headless prompts; ACP supports editor-embedded file context (embeddedContext); daemon `/chat` gains the `isolated_workspace` parameter.
- **`resume` really supports headless continuation**: the `resume` subcommand now honors the `-p` flag its help text advertises (#1867); headless sessions can continue properly.
- **Generation stops early on repetition**: when a reply falls into a repetition loop, generation terminates early instead of burning tokens and waiting.
- **ACP protocol fixes**: local commands broadcast by `available_commands_update` (`/compact` and friends) actually execute on the v2 wire instead of being treated as a question; ignored `mcpServers` in `session/new` are reported in the response `_meta`; compaction lifecycle events are forwarded to the wire and compaction notices carry the removed item count and byte change.
- **New `atomcode skill check`**: validates skills before startup and reports file-and-line diagnostics.
- **Reasoning and compaction fixes**: reasoning-only model stops recover; repeated and split reasoning placeholders are handled; reasoning and tool batch order are preserved; compaction pressure and interruption handling corrected; request token estimation overflow guarded; user requirements in a compaction summary carry their scope.
- **Git and gate review**: gate review previews only staged diff entries; commit review is bounded by the staged diff; reviewed commits can trim their output with tail or head; a stuck Git workspace checkpoint is canceled.
- **Subagents and external agents**: Claude Code quota variants are recognized and backed off; external agent output is capped while read errors are kept; read-only delegations run together in one round; stderr diagnostics are tidied and overlong events are recorded.
- **Platform and build**: aarch64-linux-android (Termux) builds are supported and install/upgrade/release manifests recognize android-arm64; machine-local state moves into `local/` with a wildcard gitignore sentinel in front; the remaining hard-coded English user prompts go through the bilingual table.
- **Site and docs**: the whole site aligns with the new visual identity, the first screen is a 3D mechanical console adapting to dark/light, and a WebUI npx start entry was added.

## v5.2.10 (2026-11-30)

### Overview

A security release; everyone should upgrade. Commands that come with a project (`.hooks.json`, and the shell snippets and tool grants of project skills and commands) no longer take effect on their own. Review and authorize them with `atomcode trust`. It also fixes a batch of well-scoped everyday defects: first-run provider configuration getting stuck, the WebUI file picker breadcrumb failing with "os error 123" on Windows, copy/paste breaking inside tmux, and streaming calls falsely timing out across machine sleep. Requirements you state in a compaction summary now carry their scope — one-shot requirements are dropped when the task ends, standing ones survive repeated compactions.

### Changes

- **A project's commands need authorization**: `.hooks.json` in a project is not loaded until authorized, in the TUI, `-p`, ACP and the daemon alike. An authorization is for this directory and the file's exact content; a change or another directory needs a new one. A session says when it left hooks out. **If you rely on project hooks to block or audit, authorize them after upgrading.**
- **Project skills and commands too**: until authorized, shell snippets stay as text and `allowed-tools` grants nothing; they can still be read and used. Skills in your user directory and installed plugins are unaffected.
- **New `atomcode trust`**: lists what a project wants to run and asks. `--yes` is for automation that has reviewed the files; `--revoke` takes it back.
- **Skill shell snippets follow Bash deny rules**: a denied command does not run, and what a command prints is only ever text.
- **A staged upgrade can no longer downgrade**: at startup only a staged version newer than the running one is applied; anything else is discarded. Before, a leftover package could replace a newer, manually installed version at the next launch.
- **User requirements survive compaction**: Requirements stated by the user are written into the compaction summary with their scope — one-shot requirements are removed when the task ends, standing ones survive repeated compactions.
- **First-run provider configuration fixes**: First-run configuration puts the cursor on the first provider and Esc can skip the guide; short mode labels match the approval policy, the auto-mode label notes the scheduled-task exception, and frontend tests exit with /quit.
- **Windows file picker fixes**: Windows path separators are normalized, fixing the "os error 123" breadcrumb error in the WebUI file/directory picker ([#1850](https://atomgit.com/atomgit_atomcode/atomcode/issues/1850)); the picker's selectable state is driven explicitly by successful responses and navigation clears the old state immediately.
- **tmux copy/paste fixes**: Copy inside tmux is handed to tmux for forwarding, a copy is forwarded to all terminals with multiple clients, remote state follows the currently attached terminal, and Ctrl+V no longer reads the clipboard under a lock.
- **Other fixes**: Stream timeouts account for machine sleep, so waking no longer fakes a timeout; background review tolerates string scopes and tool failures are no longer misreported as ProviderError; the bash/pwsh tool descriptions state up front that git commit must run as its own call.
- **Site and docs**: The theme defaults to dark, the workflow timeline became an "error timeline" that compares verification rhythms, the WebUI gained an npx start entry, and the changelog directory scrolling and issue wording were fixed.

## v5.2.9 (2026-11-26)

### Overview

This release is about teamwork, long-session stability and everyday controls. Team members can hand work over to each other under an explicit authorization instead of routing everything through the lead; members can opt into request budgets and task cost accounting. Sessions gain cross-project browsing and resume, previews and cleanup of old sessions, and a write guard — an existing file the session never touched is no longer overwritten. The review text from before a compaction can be expanded again. A long turn can be asked for a recap when it ends, and the workbench can browse and download the files in a session's workspace.

The terminal and the web page were reworked together: `/provider` is now a list → detail pair, and the WebUI Git panel follows the VSCode source-control layout with read-only access to team members' conversations. On the security side, failed local API authentication is rate-limited and token comparison is constant-time. On the performance side, streamed replies are appended in place and rendered incrementally, session history and event logs are read incrementally, and file-index filtering no longer lowercases every entry.

### Changes

- **Authorized handovers between team members**: Members can hand tasks and conclusions directly to each other under an authorization instead of routing everything through the lead. `tell_parent` requires the delivered content to actually reach the report, a read-only member is told at once how to deliver, a member that stops after a progress report wakes the lead, and a member reporting completion reminds the lead to check it before stopping it. Members can opt into request budgets and task cost accounting, roles can look up read-only MCP tools by duty and verify the results, and delivery checks distinguish members with and without a shell.
- **Models and tools for team roles**: A role can say `model: inherit` (use the conversation's model) or `model: auto` (choose among the delegatable models that have a tier, following the difficulty: the weakest tier for a simple role, the strongest for a hard one; with fewer than two delegatable models, or when the current model is not among the candidates, nothing is chosen). Naming a model on top of either is refused. A role that names no model and is `simple` runs on the `llm-utility` seam. A model the role file names that is not in the catalog fails outright instead of falling back to another. `tools` and `allowed_tools` are two names for the same list and writing both is an error; `denied_tools` removes overlapping tools first; `allowed_mcp_servers` limits the read-only MCP tools a role may look up by server name, and `[]` turns them off.
- **Write guard for files**: `write_file` no longer overwrites an existing file this session never touched. Loop detection counts per session, compaction and overflow guards compute the window from the current agent's model, repeated retries of malformed tool calls are bounded, long-thinking models lose fewer useless rounds and share one streaming timeout.
- **Browse and resume sessions across projects**: The TUI can browse and resume sessions across working directories and preview and clean up old sessions. `/agents` lists one-shot task sub-agents, with the header carrying a sub-agent label. Background tasks read the session event log incrementally, history loading is faster and merges session preview requests, and the session start notice is de-duplicated while the SSE stream is consumed.
- **Review text from before a compaction**: Recall can expand the review text from before a compaction; team member sessions can be compacted too, and a delegation kept after a member's compaction is marked as a historical message; compaction discloses the user requirements dropped in favor of an alternative.
- **`/provider` is now a list → detail pair**: Enter / Ctrl+E / Ctrl+D behave the same throughout, forms use fixed key meanings and drop `^o` / `^f` and the Key field; the detail page offers "add and use" when no model is available, and the qualification is single and can be explicitly withdrawn.
- **WebUI source control follows VSCode**: The Git panel follows the VSCode source-control layout, with the discard and commit scope, read-only rendering and empty-repository loading fixed; a session goal status bar with live timing was added, team members' conversations can be viewed read-only, the attachment menu is no longer cut off on small screens, and larger images can be pasted in live chat.
- **Local API authentication hardened and rate-limited**: Failed local API requests are rate-limited by count, valid tokens stay usable during a block, token comparison is constant-time, Windows sets and verifies a user-only ACL for credential files, and panic telemetry is scrubbed while WebUI SSE events are size-limited. A new `X-Atomcode-Daemon-Authorization` header carries the credential through a relay that consumes `Authorization`; tokens are taken from that header first, then `Authorization`, then the cookie, and direct access behaves as before.
- **Browse and download the session workspace**: A new `GET /workbench/tree` returns the session workspace's directory tree, skipping directories such as `.git`, `node_modules` and `__pycache__`, not following symbolic links, bounded at depth 32 and 5000 entries, with truncation marked on `truncated`. A new `GET /workbench/download` serves a regular file from the session workspace, writing the filename twice — an ASCII fallback plus the RFC 5987 encoding — with a 100MB size limit. Creating a session can ask for an `isolated_workspace`, which opens a separate subdirectory under the current project as its workspace.
- **A recap for a long turn**: A new `POST /chat/recap` returns a recap of a turn by session and turn id (240 characters at most). Only a turn that ended normally counts, and the session must be a natively stored lead session; the request times out after 30 seconds and reads at most 32MB of log. If the turn's model has since changed or is gone, nothing is returned — the transcript is not sent to a different model. The WebUI asks for the recap on its own when a turn ends normally and either lasted over two minutes or you looked away.
- **Streamed replies append in place**: The TUI no longer copies the whole reply for every delta — it appends in place and renders incrementally, and buffered deltas survive a view switch. Unchanged render rows are reused, but only after the amended text is checked; generation speed excludes burst frames so the number is no longer inflated.
- **file-index filtering is faster**: Filtering no longer lowercases every entry and keeps only the top 30 — the selection is bounded and totally ordered, non-ASCII needles reuse one lowercase buffer, ASCII needles skip folding, and candidate clones and comparisons are bounded.
- **Terminal interaction fixes**: The `@` mention menu no longer pops up again after Esc, rejected tokens are identified by offset and text, the browse state keeps the rejection record, editing and cursor tracking are correct, a late receipt no longer closes the strength selector, Esc during a turn no longer discards the background-task completion notice, short screens no longer trade the command line for the panel's footer, narrow screens drop the timer before the badge state, the approval panel keeps a separating line between legend and status bar, and approvals on routes with no answer are hidden. A stop with unfinished items now folds into one quiet line — "— stopped <clock> · <figures>" — instead of a yellow warning sentence, and it no longer says "send 'continue'": whether to continue is left to the input box, which proposes it from the live task list. A folded task panel opens when the header, any item, or the "+N more" row is pressed; once open, only the header folds it again. When automatic recovery hits its limit on a weak network, the notice points at `/compact` — a smaller request body is easier to get through in one go.
- **The `/goal` badge shows its running time**: It counts up while running and freezes when paused, using only its own samples. The status bar shows the current member's worktree branch, and the footer reminder is rechecked immediately after a quota recovery.
- **Captured process output is bounded**: Captured process output has a cap, truncated foreground output keeps its encoding, and the TUI live cache is capped as well.
- **AI inline completion (ghost text)**: The editor extension and the daemon side support AI inline completion, expired completion requests are cancelled and the originally inserted text is preserved.
- **VS Code chat focus recovery**: Alt+Tab back restores the chat input focus and intercepts a lone Alt, with the focus-recovery condition tightened.
- **Session and runtime consistency**: The running state is synchronized and history loading blocks less; repeated tool checks are fewer and tasks end in time; background reviews keep their single-execution limit, and the peak whole-document copy in long-session requests and subscription catch-up is reduced. A session now tells the model what privilege level it has — on Windows both states are spelled out, together with the other causes of "access denied" (a file in use, or a lock held by another program, an installer or security software, which refuses an administrator too), so the model does not keep trying to elevate; elsewhere the line appears only for root. When a session reference exceeds the projection budget, the error now names a way forward: open the source session and copy the relevant excerpt, because `/compact` does not remove committed events.
- **Site and docs rework**: The bilingual changelog is shown with unified branding, the footer wordmark becomes an "electron orbit" — one electron runs around the word and lights up where it goes; a SkillHub skill library was added, installable with `/plugin install` or `atomcode plugin install`; the site and the docs pages were visually reworked, icons and landscape, touch and notch handling were filled in, tappable elements are at least 44px on touch, and the mobile installation experience improved with the docs calibrated.

## v5.2.8 (2026-11-20)

### Overview

This release makes "moving over from another AI coding tool" a real workflow: the new `atomcode import` command and `/import` scan the instructions, skills, MCP servers and provider settings left behind by Claude Code, Codex and OpenCode, explain item by item what already takes effect, what can be brought over and what cannot, and write provider accounts only after confirmation. Structured Git status, configurable vision preprocessing models, hosted web search with automatic failover give both the model and the user a more reliable view of the current situation.

Stability work focuses on long thinking and streaming. Continuous reasoning has no cumulative time limit, and reasoning content refreshes the stream idle timer. SSE line buffers have a size limit and scan only new bytes. Sessions, compaction, background tasks, teams and sub-agents have fewer races and polling loops. The terminal now guides first-time model setup and sign-in recovery, and `@` session references can be filtered to the current working directory.

### Changes

- **Import another AI coding tool's assets**: Add `atomcode import` (`--json` for a machine-readable report, `--apply` to write accounts after per-item confirmation, `--yes` to skip confirmation for accounts without a literal credential) and a TUI `/import` panel, scanning Claude Code, Codex and OpenCode instructions, skills, MCP servers and provider accounts. The report shares one skill-root resolution rule with the runtime, so it cannot claim a skill is in effect that the runtime does not read. Provider accounts already present in the configuration are reported as imported rather than offered again, and credentials are compared by kind only, never by value. Anything deliberately left out shows up in the exit code, so a script is never told everything went in when it did not.
- **Structured Git status**: Add a `git_status` tool that returns the branch, HEAD, upstream, ahead/behind commit counts and the staged, unstaged, untracked and conflicted paths in one call. Paths are repository-relative and exclude uncommitted changes inside submodules. It is read-only, does not fetch, and reports unavailable comparisons as nulls rather than guesses. Add a configurable diff wrapping policy so long diff lines are no longer cut off on narrow terminals.
- **Vision preprocessing and search**: Configure the vision preprocessing model (VL) from the TUI and WebUI, with multimodal requests following a separate provider and separate streaming path. Web search gains hosted backends and automatic failover, switching across services in routing order; a legacy Exa selection migrates to auto.
- **Providers and models**: Add vendor protocol choices. Model discovery preserves errors from providers and shows models.dev suggestions only when the protocol or endpoint does not support listing models. Expand the Alibaba, Xiaomi, Kimi and Tencent presets and keep subscription credentials separate from plan URLs. Support a per-model output token budget, and let CodingPlan name a provider account per model with automatic gateway whitelisting. Switching models can warn that the next message may exceed the context window or that automatic compaction is about to start. An unknown window stays silent.
- **Code intelligence and prompts**: The built-in LSP tool's diagnostics are no longer empty — on Windows the URI a server returns (lower-case drive letter and a percent-encoded colon) differs from the one sent in didOpen, so the whole push was dropped; the lookup now uses the filesystem's path identity. The system prompt asks for important conclusions to rest on inspected evidence, to distinguish observation from inference, and to report failed or unperformed checks honestly.
- **Long thinking and streaming**: Continuous reasoning is no longer cut off by a cumulative time limit — while the model keeps producing reasoning content the request keeps waiting, the first-response and stream-idle deadlines still apply and reasoning content refreshes the idle timer, and the manual and automatic recovery paths after a reasoning timeout are removed. Auxiliary calls of a model with a configured reasoning effort (session title, compaction summary and similar) inherit the model's default effort, an explicit value wins, and the effective effort and its source are logged. Bound SSE lines in the Anthropic, Ollama and Responses decoders: a line or unterminated tail above 16 MiB ends the stream with a terminal error. The decoders scan only new bytes instead of re-draining the buffer per line. Bare scalar enums in tool schemas now carry a type, fixing HTTP 400 responses from strict validators such as Volcano's kimi-k3-1-pro.
- **Sessions, compaction and recovery**: Report a rejected summary separately from "nothing to compact" and keep the diagnostics. Summarize long histories in recoverable windows. Name the reason for a refused session switch, report a turn that ended abnormally when resuming, and keep `Unavailable`/`Stale` typed across the embedded boundary. A rewind still takes effect when checkpoint retention fails, and rewind storage gains a retention bound so snapshots do not accumulate without limit.
- **Background tasks, teams and sub-agents**: Align background waits with host wakeups, bound the cancellation wait, preserve pending requests and limit the cost of Git statistics. Team members stop polling for status and resolve qualified model routes. Sub-agents support read-only Grok and OpenCode delegation, with a preflight check that reports blockers explicitly.
- **WebUI and TUI experience**: Session browsing keeps sessions held by other runtimes read-only and shows their activity. It offers independent forks, serializes history refreshes, and retries the final refresh. Workspace file previews link to the Git panel and bound the cost of read-only statistics. Model selection and reasoning effort share one control, with model labels and chronological turn navigation preserved. The turn highlight moves past completed reply tails. Mobile composer controls remain accessible by touch, and offline pages gain contrast in dark mode. Interrupted WebUI response streams finish cleanly. The workbench Git panel shows an empty state outside Git repositories. The TUI uses a blinking bar cursor and leaves room for it next to the empty-composer placeholder. It measures generation speed over streamed output, excludes display prompts from copied user messages, and wraps long diff lines by display policy.
- **TUI model setup and sign-in recovery**: On first launch, sign in to CodingPlan or choose a provider from the welcome screen. Click the authorization link to open it or press `c` to copy it. After signing out or when sign-in expires, the TUI points to `/login` or `/provider` and preserves the draft during sign-in recovery. CodingPlan models can show localized aliases and descriptions. Search slash commands by description in the TUI and WebUI. In the TUI, `/theme` opens the theme setting, and changes apply after restart.
- **Find session references by working directory**: In the TUI, use `@` to find local sessions from other working directories, or narrow the list to the current directory with “Sessions · this workspace.” Search by session ID or preview text. Unnamed sessions can show their first saved user message even if the turn never finished. Invalid references report the specific format error.
- **Tool approvals**: TUI tool approvals require explicit confirmation. Regular typing and input methods remain available for drafting. Managed headless runs can use `--require-approval-hook` to require a user-level approval hook covering every tool. A call is blocked if the hook fails, times out, or does not explicitly approve it.
- **Compaction and project knowledge**: Compaction reuses the already-sent request prefix where possible and treats a tool call during summarization as an incomplete summary. Previews of compacted tool output keep the beginning and end so final errors and exit details remain visible. The project knowledge index can list when a topic applies, why it matters, and its file path. The model opens relevant notes and source evidence as needed.
- **Windows WebUI and version rollback**: On Windows, the WebUI uses a system-assigned port if no port was specified and the default port range is unavailable. After a version rollback, startup honors the rollback and suppresses the previously staged automatic upgrade.
- **Import and batch operations**: Import reports flag failed session scans and identify where MCP settings came from. Large reviews run in batches and report how much finished if they time out. If a batch search-and-replace write fails, the tool attempts to restore verified writes and reports the result.
- **IDE plugin improvements**: The VS Code chat panel zooms its font with Ctrl (Cmd on macOS) plus the mouse wheel, and a change to `atomcode.fontSize` takes effect immediately without reloading the window. Body and code block sizes scale together.
- **Code review and tools**: Reviews trace timing and share Git evidence, candidate verification is scoped to the changed file, and merged dimension tags are compared as a slice. The `todowrite` full-plan receipt becomes a status count, and background review presets a task title to avoid reporting tools as unavailable. AtomGit tool arguments parse leniently and write paths give a consistent `UN_KNOW` self-correction hint. The grep sensitive-path check no longer round-trips JSON per file and keeps single-quote boundaries.
- **Network and credentials**: Use Termux DNS configuration when the system resolver is unavailable, fixing the static Linux build falling back to a loopback address when it cannot read `/etc/resolv.conf`, which blocked login. Keep relay diagnostics for remote task recovery. Manage saved SSH credentials from the TUI, diagnose unattended credential problems and suppress unattended prompts. Permission rules save literal Bash rules without wildcard expansion. Telemetry scrubs the longer path first and redacts provider errors before sending them.

## v5.2.7 (2026-11-12)

### Overview

This release improves long-running tasks and everyday controls: pause and resume all MCP servers for a session, load long conversation histories on demand, and recover more reliably from interruptions. It also expands skill invocation, debugging and project setup, with improvements to the WebUI workspace, terminal input and tool diagnostics.

### Changes

- **Pause and resume all MCP servers**: Use Ctrl+S at the top of the `/mcp` list to pause all MCP servers and press it again to resume. Controls are available in both TUI and WebUI, apply only to the current session, and preserve individual server configuration. Fix non-ASCII paths during environment variable expansion and improve MCP tool search relevance.
- **Long histories and context compaction**: TUI and WebUI load display history in pages on demand. Bound summary inputs and old tool records, reduce copying and repeated computation, and distinguish a failed summary from a compaction that needs no changes.
- **Recovery and task progress**: Improve recovery of accepted prompts after interruptions and keep todo records aligned across undo, rewind, forks and cancellation. Verify quota availability before resuming paused loops, with bounded retries and jitter for automatic recovery.
- **Automatic browser workflows**: Configure a separately installed browser backend once through `/browser`, then describe webpage navigation, forms, clicks or screenshots to automatically load browser guidance and use connected tools. Existing approvals and explicit session reload remain; no per-task skill or slash command is required.
- **Skill names and invocation**: Support Chinese skill names, separate display titles and multiple `$skill` references in one input. Add usage history and conservative spelling suggestions.
- **Debugging and project setup**: Add DAP debugging and local adapter discovery. Project setup checks existing capabilities and offers optional tool installation with confirmation. An optional read-only architecture evidence capability can be enabled in shared settings.
- **Task checks and automatic review**: Add configurable, audited checks for task handoffs and automatic review guidance. Improve background review permission inheritance, execution limits and failure reporting, including blocked writes by team members.
- **WebUI workspace and navigation**: Pin, clear and remove workspaces, resize the sidebar, and view the current Git branch and session identity. Improve cross-client image retention, file refresh, narrow layouts and scroll positioning for newly submitted turns.
- **Terminal input and upgrade feedback**: Show download progress, speed and remaining time during upgrades. Ctrl+C clears nonempty input first. Improve Windows and HarmonyOS scrolling, Unicode input and script encoding warnings, and clarify when the lead agent is waiting for members.
- **Tool results and diagnostics**: Reject undefined replacement capture groups that could erase text. Report invalid todo IDs, invalid structural search patterns and ambiguous symbols explicitly. Patch import errors identify the failing stage and path; artifact storage can fall back to a temporary directory.
- **Model transport and efficiency**: Improve streamed tool arguments, missing call IDs and SSE buffering. Reduce repeated context estimation and tool execution work, compress embedded WebUI assets, and expose native session identity in headless JSONL startup events.

## v5.2.6 (2026-11-05)

### Overview

This release focuses on continuity for long-running tasks and a more consistent experience across clients. Sessions can recover saved partial output and execution records after an abnormal exit, selected original task requirements survive context compaction, and reasoning loops have bounded detection and recovery. WebUI adds a project workbench for files, terminals, and Git. TUI and WebUI also gain model information, comparisons, and persona inspection, alongside improvements to skills, mobile session switching, and Windows reliability.

### Changes

- **Interrupted-session recovery and team persistence**: Streaming replies periodically save recovery records. Reopening a session preserves saved partial output and identifies the interrupted turn. Tools without recorded results are marked as having an unknown outcome and are not rerun automatically. Improve team-member lease ownership, stopping, and log persistence to reduce missing records at turn completion. Sessions containing the new recovery records require this or a newer version.
- **Preserve original requirements and task progress**: Retain selected original user requirements across context compaction so important constraints remain available. Task plans can reference their original user guidance. TUI and WebUI show recorded context-summary counts beside token usage to make context changes easier to follow.
- **WebUI project workbench**: Add a project start page and session-scoped access to files, terminals, and Git. Support a fullscreen workspace, more room for file content, and clearer narrow-screen layouts, errors, and operation feedback.
- **Reasoning-loop detection and recovery**: Detect clear repetition loops in reasoning streams, stop the current generation, and attempt one automatic recovery when replay is safe. Stop explicitly when retrying is unsafe or the recovery budget is exhausted. Discarded reasoning cannot reappear in partial replies.
- **Explicit one-shot follow-up tasks**: Register the next task to run after the current turn succeeds, either in the same session or in an independent session, with controls to inspect and clear registrations. Independent tasks use unattended approval rules and do not inherit temporary grants from the original session. Shared settings also expose automation approval policies.
- **Model information and local model setup**: Add offline model cards and comparisons to TUI and WebUI. Setup can detect Ollama and offer guidance when its local service is unavailable. Simplify model-card presentation while keeping list scrolling stable.
- **Custom personas and provenance inspection**: Configure and override the assistant persona and system prompt. Use `/context persona` or WebUI to inspect the effective persona fragment and its source after model switches, session resumes, or configuration reloads.
- **More complete skill invocation**: Improve when matching workflows are loaded for debugging and similar tasks. Preserve images attached to direct skill invocations, allow read-only access to resources belonging to loaded skills, improve catalog budgeting, and avoid dependency-tree scans and directory cycles.
- **Import and apply patch files**: TUI and WebUI can import raw text patches for inspection and application through immutable patch artifacts, making existing diff files easier to use without repeatedly pasting large patches.
- **Terminal scrolling and input**: Preserve the reading position when users scroll upward. Reduce selection and context-menu overhead during long streaming sessions, including dense mouse-move traffic, and hide the conversation scrollbar by default. Guard shortcuts during IME composition, allow suggested question answers to be edited, and fix caret visibility, SSH wheel/history interactions, window titles, and missing recent directories in `/cd`.
- **Mobile pairing and session navigation**: Make pairing content scrollable while keeping action hints visible when terminal zoom clips the QR code. Mobile and WebUI share project and session navigation, with clearer ownership errors and switching feedback. Browsing history no longer rebinds the active session. Improve link opening on HarmonyOS PC.
- **File search and language services**: Fix repository-external ignore rules leaking into file indexes and inconsistent ignore boundaries for relative or symlinked roots. Cancel obsolete scans and reuse WebUI search indexes to reduce repeated traversal. LSP initialization and settings file paths support template variables, with local outlines, bounded retries for empty results, and clearer search-scope feedback.
- **Windows proxy handling and background execution**: Provide clearer diagnostics and bounded retries when reading system proxy settings fails. Improve loopback probing: only explicit connection refusal permits a direct route, while timeouts preserve the proxy. Background command polling collects output and exit status promptly, completion notifications are enabled by default, and several Windows path and test-compatibility issues are fixed.
- **Permissions and tool-output protection**: Improve approval matching for compound Bash commands and saving exact project rules. Tool-output directories create their own Git ignore sentinel to reduce accidental tracking of full outputs. Tighten MCP server identity and prompt-label validation, and guide AtomGit API calls to consult documentation first.
- **Companion IDE plugin improvements**: VS Code improves local command-history refresh and model-specific reasoning choices. JetBrains improves project-scoped session history, model and slash-command selection, default execution modes, and error feedback; reduces redundant redraws; and fixes macOS sidecar files affecting packaging and runtime behavior.

## v5.2.5 (2026-10-28)

### Overview

This release improves context management and reliability for long-running tasks, including automatic compaction, protection against failed summaries, background completion notifications, and session recovery. It also adds shared automation management, configurable default execution modes, and improvements to model setup, history navigation, remote access, and terminal interaction.

### Changes

- **More reliable automatic compaction**: Long active turns can summarize their older content, and compaction can run again in the same turn after usage falls and rises. Reduce redundant tool output and schema overhead, with on-demand discovery for AtomGit tools.
- **Preserve dialogue when summaries fail**: With a summary model configured, failed, empty, truncated, interrupted, oversized, or timed-out summaries no longer authorize dropping old dialogue. Emergency recovery also preserves user input and assistant conclusions. If safe compaction cannot make the input fit, the turn stops with an explicit error and can resume after recovery. Explicit model-free behavior is unchanged.
- **Shared automation management**: TUI and WebUI share task management, schedules, execution history, and access to task results.
- **Configurable default execution mode**: Set `[permissions].default_mode` to `build`, `plan`, `accept-edits`, or `auto`, including through `/config`. New sessions use the configured mode, in-session switching remains available, and explicit permission-bypass startup flags take precedence.
- **Background completion and waiting**: Improve completion notifications and waiting for builds and downloads, reduce repetitive polling, and correct background checks, exit-status handling, and native tail previews.
- **Model setup and connections**: Simplify Provider connections with model capability discovery, batch additions, and per-model editing. Clarify batch review versus active model selection. WebUI follows the runtime model identity; expired-login errors retain sign-in guidance, and connections can recover after a local VPN proxy stops.
- **History and session navigation**: Read full history from native event logs, load archived WebUI turns inline in their original assistant/tool order, and provide history navigation. Keep interactive resume within the current project, hide unavailable workspaces, and show the latest content after background session switches.
- **Mobile and remote access**: Enable phone relay access from the browser and improve pairing links, explicit sharing, mobile resume, compatible links, and QR-code presentation.
- **Terminal interaction**: Accept visible history completion with Tab; improve SSH, PuTTY, and browser-terminal clipboard, mouse, and glyph handling. Hide unnecessary todo disclosure hints, reduce routine progress notices, reposition restart and history-loading notices, and avoid temporary allocations during panel changes.
- **Custom command arguments**: Declare command arguments and validate them consistently across user skill invocation paths.
- **Language services and diagnostics**: Configure LSP initialization options and expose read-only diagnostics. Add schema-size, background-job timing, and stream-idle phase diagnostics.
- **Streaming and execution boundaries**: Improve incomplete stream handling, tool-call fragments, output limits, and preservation of usage/error facts. Honor tool opt-out, and refine requirement review, team role precedence, and todo completion behavior.

## v5.2.4 (2026-10-21)

### Overview

This release strengthens long-running tasks and recovery, lets running terminal sessions continue in the background when switching history, and loads large MCP tool schemas on demand. It adds a read-only IDE language-service bridge, phone access to the WebUI and custom provider headers, alongside improvements to terminal editing, reading, configuration synchronization and plugin permissions.

### Changes

- **Long-task recovery and goal verification**: improve `/goal` recovery and persisted paused checkpoints, retaining observed work, verification evidence and pending questions. Distinguish execution, recovery, verification and completion, with duration and token usage accumulated across turns rather than presenting verification replies as completed tasks.
- **Switch sessions while work runs**: leave a running terminal session working in the background when switching history. Keep live state and queued input consistent through switches.
- **On-demand MCP tools**: search with `mcp_search` to load large MCP tool schemas as needed instead of sending them all on every request. Reconnect individual servers from their detail panels, with cancellable reconnects that keep the runtime responsive; fix request correlation for MCP replies.
- **IDE language-service bridge**: add a read-only bridge to editor-provided types, definitions, references and diagnostics. Discover IDE windows and inspect bridge connection status; existing file and code search remains available without an IDE connection.
- **Phone access to the WebUI**: connect through the relay, or scan a terminal QR code for LAN access. Update remote-access guidance accordingly.
- **More provider options**: configure custom HTTP headers per account and opt into the DeepSeek Messages protocol. Saved WebUI model settings reconcile live sessions, and reasoning effort accepts levels declared by the model, including `xhigh`.
- **More reliable streaming**: remove the default total deadline for responses that keep making progress, avoiding the 600-second cutoff. Align first-content timeouts, improve bounded continuations and diagnostics, and retain explicit failure when recovery is exhausted.
- **Round budgets follow configuration**: honor unlimited rounds for main and delegated tasks. Explicit budgets produce a progress summary when exhausted rather than letting implicit limits stop complex tasks early.
- **Terminal editing and reading**: configure newline shortcuts, restore backslash followed by Enter, and add a menu entry for newlines. Improve Shift+Backspace, repeated keys and Emacs editing while protecting drafts from Ctrl+D. Add a terminal reader and viewport paging; manual navigation stops edge autoscroll.
- **Clearer code and task display**: wrap long code lines instead of truncating commands. Background surfaces group code blocks without copying decorative gutters, and language labels stand out. Todo plans start folded with expandable scrolling; team panels acknowledge expanded, collapsed and empty states. Restore generation-speed display and improve cache-reuse statistics.
- **Consistent sessions and context**: retain the actual session storage binding across configuration reloads, avoiding lease mismatches after directory changes. Identify history and summaries retained by compaction rather than presenting them as new requests. Unify cross-platform file and history references and add local cross-session messaging.
- **WebUI interaction fixes**: refresh skills when reopening menus, keep directory creation controls reachable alongside recent projects, and resolve shared questions on the web when answered in the terminal.
- **Skill preauthorization and static permissions**: support user and project JSON allow/deny policies and turn-scoped skill `allowed-tools` preauthorization. Unlisted tools still follow normal approval rules; explicit denies and sensitive-operation boundaries remain in force.
- **Plugin and platform compatibility**: validate plugin hook script entry points, bind trust to bundle content and support checked script wrappers. Improve serialized Windows clipboard access, MobaXterm rendering and unsupported pipe-input errors. Ignore stale sudo identity for non-root home resolution and resolve installer fallback versions from the release manifest.
- **Command boundaries and startup**: standardize on the current terminal UI, removing `--classic` and the `ui.screen` selector. Clarify that `/worktree done` returns to the main checkout without merging. Reduce repeated Git probes, prepare automatic upgrades without blocking terminal startup, and clarify repository lookup and Git credential failures.

## v5.2.3 (2026-10-13)

### Overview

This release improves network recovery and terminal interaction: continue replies from confirmed progress, refresh connections after silent timeouts and bound total OPEN retry waits. It also improves scrolling, copying and SSH display, adds math rendering on the web, and fixes restored-session commands and configuration handling.

### Changes

- **Native Anthropic prompt caching**: add up to four cache breakpoints across tools, system and conversation history while preserving thinking blocks and signatures. Update cumulative streaming input and cache usage without double counting, retaining prior values when fields are absent.
- **Recover silent connections**: when response headers time out and retries are allowed, refresh the connection pool at most once. OPEN attempts and backoff share a total budget, 180 seconds by default, with no automatic retry after exhaustion. Covers OpenAI-compatible, Responses and Anthropic requests, with local diagnostics for timeouts and recovery.
- **Smoother terminal interaction**: click or drag the conversation scrollbar to navigate; fix jumps when grabbing an endpoint thumb and unstable geometry around changing task panels. Clipboard waits run off the UI thread; fix Linux copying, stale selection highlights and context menus closing on mouse release.
- **Math on the web**: render inline and block TeX formulas while preserving code and currency text. Unrenderable formulas retain their source text, and search highlighting leaves formula structures intact.
- **Commands in restored sessions**: `/goal`, `/loop`, `/queue`, `/policy` and `/worktree` remain available after restoring history. New sessions, project switches and runtime rebuilds also retain the same command entry point.
- **Worktrees use the current project**: `/worktree` operates on the current session's Git repository, avoiding operations on the startup repository after restoring a session or using `/cd`.
- **Consistent web session counts**: project counts use the same visibility rules as expanded session lists, excluding unused empty sessions and counting fork lineages once. Adding a workspace reuses the session already opened by the runtime instead of creating a duplicate empty record.
- **Read complete memories**: `/memory` shows full global, project and local memory in a reader with wrapping, scrolling and paging. Long workflows are no longer truncated by prompt budgets; model injection keeps its existing limits.
- **Continue interrupted replies**: after a connection reset, premature close, or provider stream idle timeout, a request with saved text or a fully successful tool batch can continue once, provided the broken stream has no new tool calls or argument fragments. During recovery, completed side-effecting calls with the same tool instance, arguments and working directory reuse their confirmed results. Recovery shares the timeout budget, remains cancellable, and reports progress in the terminal and web UI.
- **Pinned prompts in long conversations**: once a user message leaves the viewport, show a one-line summary for the turn being read. Long inputs collapse whitespace and use display-width ellipsis. Visible prompts and small windows need no header; copying and exports keep the original content.
- **Concise edit failures**: an unmatched original text shows a short explanation, with full errors and current file text available on expansion. The model still receives complete recovery details; tool guidance requires fresh text and discourages repeating failed arguments.
- **Less repetitive background waiting**: merge consecutive polls with no new output for the same task into an expandable waiting record with a check count. New output, completion and failure stay separate, with guidance to avoid repeated waiting narration.
- **Clearer request progress**: distinguish streaming reasoning, retry countdowns, renewed requests and periods without output. Ctrl+O directly shows or hides received live reasoning, with an explicit hint when nothing has arrived. Expanded reasoning keeps following the bottom, and outer blank lines no longer pad assistant replies.
- **Saved model preferences**: persist thinking and reasoning effort per model across restarts, validating supported effort levels before saving.
- **More reliable WebUI startup**: skip Windows reserved ports when selecting a default port. TUI `/webui --port` is honored and unsupported arguments produce an explicit error.
- **SSH and links**: restore the mascot on Linux and SSH, strip terminal control sequences from notices, and fix unstable link pointers in cmux and links losing metadata during selection.
- **Commands and skills**: resolve commands and same-named skills through their own entry points while retaining built-in command priority. Plugin commands appear in the slash menu, and input history recalls slash commands.
- **Windows Bash compatibility**: prefer Git Bash POSIX tools so Windows programs with the same names do not intercept `find` and `sort`.
- **Task failures stay failures**: one-shot agents report internal errors for task panics, abnormal cancellation or missing turn terminals, retaining partial text and tool results. Terminal, headless, web and ACP mappings recognize the failure.
- **Configuration and credential safety**: report missing explicitly selected configuration files across interactive, headless and ACP entry points; redact quoted secrets as well. Source builds without official gateway signing support reject requests explicitly instead of crashing.

## v5.2.2（v5.2.0） (2026-10-10)

### Overview

This release is about **rebuilding the architecture and the terminal UI**: the runtime is rewritten in layers, every front end shares one runtime, and a session is a log of events that comes back whole; the new full-screen terminal UI is the default, with settings, models, MCP, plugins and background sessions in panels.

### Changes

- **A new architecture**: the runtime is rebuilt in layers (agent loop / capability assembly / coding runtime) and the old engine is retired; the terminal, web UI, VS Code and ACP share one runtime and behave alike. A session is now a log of events: undo, rewind and compaction are appended rather than rewriting history, so a session comes back whole after an interruption or a crash.
- **The new terminal UI is the default**: running atomcode opens the new full-screen UI (switch back with --classic or [ui] screen); click, double-click a word, triple-click a line, right-click for a menu, drag-select across screens with auto-scroll, and click links and file paths to open them; the terminal title and tab show the session name and flag the session that is waiting for you.
- **Settings and management in panels**: /config opens a settings panel (Settings / Config / Status / Usage / Stats) with quota, daily usage and per-model usage; /provider manages accounts and models and checks connectivity once saved; /mcp turns MCP servers on and off one by one; /toolbox toggles single tools mid-session; /plugin manages plugins; /status shows the signed-in account and when the subscription ends.
- **Background sessions and teams**: /background (/bg) keeps the current session running in the background, grouped, switchable and retrievable; /review runs in the background by default; questions from background sessions come to the front to be answered in place; the team panel lists the main session, members and subagents with status, elapsed time and context use, and member sessions are saved and come back with their lead.
- **More reliable sessions**: /resume previews what a session last talked about, and Ctrl+D twice deletes one; sessions survive renaming the project folder; double Esc opens the rewind panel; in a Git repository /rewind can take the code back too, on by default (ATOMCODE_CODE_REWIND=0 turns it off).
- **New and better commands**: /changelog shows what changed in each release; /worktree creates a separate working copy and switches to it; /diff and /diff git show this session's and the workspace's changes; /loop 5m repeats on an interval; /todo add and /todo clear edit the plan; /cost itemizes tokens by model; /copy copies the last reply, /copy code the code blocks; /raw prints the whole conversation to the terminal for its own selection; !cmd runs a command locally; /cd keeps bookmarks and recent directories; the new UI also has /proxy, /schedule, /openrouter, /app, /webui and /sync, and /upgrade upgrades in place and restarts; the slash menu is ordered by how often you use each command.
- **Rebuilt model settings on the web**: grouped by provider, one card for the provider and its models, connectivity checked once saved; set the reasoning effort levels a model offers and its default.
- **Models and reasoning effort**: F2 / Shift+F2 switch models quickly, with effort chosen right after; /effort lists only the levels the model supports; GLM and Qwen reasoning is kept; when two accounts share a model name the status line says which provider; OpenRouter no longer sends you to the browser once authorized, and retired models drop off the list.
- **Smoother interaction**: paste screenshots and image paths into the composer, with long pastes folded; file writes and edits show their diff inline; Ctrl+R searches this project's input history; Ctrl+X interrupts the turn and sends queued messages at once; sudo and ssh in tools ask for the password in the composer instead of hanging.
- **Security, stability, Windows, and fixes**: reading credentials, keys or .env files asks for approval first; delegated subagents have clear limits; the repeated-call fuse is gentler and tunable with [coding] repeat_stop_rounds; images per request are capped and compressed so requests are no longer too large; legacy Windows consoles, colors, keys and box drawing work, and a console that cannot draw the new UI falls back to the classic one and says why; /upgrade on Windows no longer fails with "access denied" while an old version holds the slot; background processes in bash keep their output and stop reliably; switching to a strict provider no longer fails every request with 400.

## v5.1.0（v5.2.1） (2026-09-18)

### Overview

This release widens what you can connect: the OpenAI Responses API and OpenRouter's free models, stronger AtomGit tools and code graph, plus opt-in code rewind and a daily work recap.

### Changes

- **More providers**: support for the OpenAI Responses API.
- **AtomGit tools and code graph**: atomgit_issue can update and close issues; atomgit_pr can list your own PRs (list_mine) and update a PR; the code-graph tools (list_symbols / read_symbol / trace_callers) now understand Kotlin.
- **Sessions and memory**: a new list_sessions tool lists this project's past sessions; a new machine-local memory layer (global > project > local).
- **Code Rewind (opt-in)**: set ATOMCODE_CODE_REWIND to roll back the code changes a session made.
- **Approvals and safety**: a new "allow all Bash" option, with the reason shown when you are asked again; press Tab in the approval panel to see the full bash command.
- **OpenRouter in one step (free models included)**: /openrouter [key] or an OAuth (PKCE) sign-in connects OpenRouter and sets up its free models automatically.
- **/worklog daily recap**: sums up the day's work across projects into a short report.
- **Faster, smoother TUI, and fixes**: the /resume list scans in parallel, about 4× faster; -c / resume only scans the current session's directory at startup.

## v5.0.9 (2026-08-27)

### Overview

This release lets AtomCode bring in more help: Codex and Claude Code as external subagents, a deep code-review mode, reasoning effort driven by configuration, and the ACP v2 protocol.

### Changes

- **External subagents (Codex / Claude Code)**: use Codex or Claude Code as a subagent backend.
- **Deep code review**: /review deep and verify review along several dimensions in parallel, check every finding on its own, then merge the duplicates.
- **Reasoning effort from configuration, with a new xhigh level**: effort levels come from configuration, including reasoning_effort_levels sent by the server.
- **ACP v2**: sessions and resume, elicitation forms, MCP, and v2 HTTP MCP connections.
- **Resume a session from the command line**: -p --resume and the resume subcommand reopen a given session; its id is printed on exit.
- **TUI and compaction**: the ● dot turns green when a tool call succeeds (serial, parallel and resumed alike); even one huge turn can be compacted; compaction always keeps the latest real exchange.
- **Fixes**: sturdier provider and model management and weak-model handling, plus sign-in and security fixes.

## v5.0.8 (2026-08-20)

### Overview

This release improves selecting and copying in the terminal, adds a Zhipu Coding Plan preset and more hook events, and cuts the round trips weak models make on large files.

### Changes

- **Select and copy with the mouse**: double-click a word, triple-click a line, and the selection is copied; tool blocks such as bash commands and output can be drag-selected too; mouse capture is now off by default, so the terminal's own selection works.
- **Zhipu Coding Plan preset**: add Zhipu Coding Plan straight from /provider; the protocol toggle gains Ollama, filling in the local address when left empty.
- **New hook events**: Stop, StopFailure and PostToolUseFailure let plugins see a turn end, an API error, or a failed tool call.
- **/code-review shows progress**: the current round (round X/N) and the findings so far.
- **Fewer round trips on large files**: read_file can jump to a spot from the outline and read several ranges at once.
- **Fixes**: an interactive /resume of a busy session now forks it; replies cut off by the length limit happen less often; the web UI can send messages over plain HTTP on a LAN and no longer stacks duplicate notices; an unmatched edit_file is a yellow warning, not an error.

## v5.0.7 (2026-08-19)

### Overview

This release focuses on the web UI: manage providers and discover models there, and install it as a desktop app; reasoning effort can be set per model, and the terminal gets much better interaction.

### Changes

- **Providers and model discovery in the web UI**: manage providers, discover and add models, and reuse an existing account when adding a model.
- **Install the web UI as an app, with notifications**: install it as a desktop app (PWA) and get a browser notification when a task finishes; a persistent Todo panel, a reworked sidebar, adjustable font size, and per-turn stats.
- **Reasoning effort per model**: configure effort levels per model; /provider in the TUI takes several at once, the web UI offers only what the endpoint supports, and the choice stays in sync across clients.
- **Much better TUI interaction**: select conversation content by meaning, select text with the mouse in the composer and history, preview sessions in the picker, and move Up/Down by wrapped lines; repeated pastes can be expanded; long tasks wrap more reliably.
- **Security**: the credential shell guard is configurable, and approval conditions you grant are remembered.
- **Fixes**: IME input being overwritten, sidebar flicker, the waiting indicator, lost turn timestamps, the notification permission prompt, and message queueing and sync in the web UI; Orca terminal support, table rendering on Windows, and a proxy loopback leak; truncated session tab titles in VS Code and the model dropdown highlight in JetBrains; duplicate plugin scans of the home directory, per-project prompt history, and folded Team tool output.

## v5.0.6 (2026-08-12)

### Overview

This release brings agents working in parallel (Agent Team) and semantic code intelligence (LSP) when you want it, more reliable recovery for long tasks, and an interactive configuration editor.

### Changes

- **Agent Team**: several agents work in parallel, with each member's status, task details and token use shown live.
- **Semantic code intelligence**: enable LSP when you need it for symbol reading, reference search and call-chain analysis, making large projects easier to analyze.
- **Goal recovery for long tasks**: progress and context survive a pause, compaction, a model switch or a crash, so work is neither repeated nor lost.
- **Interactive /config editor**: manage configuration inside the TUI; new Xiaomi MiMo and OpenCode Zen presets, and per-model vision settings.
- **MCP improvements**: follows the usage instructions an MCP server provides; tighter HTTP response limits, stdio timeout recovery and concurrency handling make it steadier and safer.
- **Sessions and web UI**: configurable /resume history truncation, continuing a session across workspaces, and adding messages while a task runs; TodoWrite rows name the task; better input and model switching on mobile.
- **Images and large files**: a model can declare native image support with supports_vision; read_file hints at paging so a huge file never lands in context all at once.
- **Fixes**: DeepSeek V4 tool calls, F2 skipping unavailable models, Goal/Todo panels out of sync, long-task wrapping, a lost input prefix, web UI queueing and sync, and internal reminders leaking into the session.

## v5.0.5 (2026-08-07)

### Overview

This release makes a goal something you can keep pursuing, lets you steer a running task and suggests the next step when a turn ends, and edits GBK-encoded files in place.

### Changes

- **Persistent goals**: a goal stays after it is met or runs out of rounds, and your next message carries it on; Esc pauses it and your next submit resumes it; its status stays on screen.
- **Steer mid-task, with next-step suggestions**: add guidance while a task runs; when a turn ends you get a suggested next prompt based on its results.
- **Edit GBK / GB18030 files in place**: the edit tools keep a file's original encoding.
- **Redesigned directory picker**: /cd has a new picker; when a typed path prefix does not exist, Enter takes the highlighted match.
- **Every server address is configurable**: change any service address in configuration, for private deployments.
- **Fixes**: comments in .mcp.json, normalized MCP tool names and protocol negotiation; the first transient 429 is retried silently; a missing path suggests its nearest existing parent; credential shell commands are no longer retried in a loop; text contrast on light and dark terminals; reflow after resizing the legacy Windows console.

## v5.0.4 (2026-08-04)

### Overview

This release adds local scheduled tasks that run unattended through the system scheduler, along with a /rewind command and input history search.

### Changes

- **Local scheduled tasks**: a new atomcode schedule subcommand (add / list / remove / enable / disable) registers with the system scheduler (launchd, systemd, Windows Task Scheduler) and refuses risky commands in unattended runs; /schedule lists the tasks in the TUI.
- **/rewind and history search**: /rewind opens the checkpoint picker; Ctrl+R searches your input history.
- **CodingPlan models sync after sign-in**: signing in to CodingPlan fetches the available models.
- **Custom project memory directory**: ATOMCODE_PROJECT_MEMORY_DIR sets where project memory is kept.
- **Fixes**: output received before a dropped connection is kept, with a hint at a likely proxy cause (10054); pasting screenshots on Windows; overlapping tool blocks; unreadable grey text on dark themes; updating the bundled binary in the VS Code and JetBrains plugins; faster startup.

## v5.0.3 (2026-07-30)

### Overview

This release rebuilds the /provider panel and adds checkpoint-based rewind, an archive for tool output and a round-limit checkpoint, keeping long sessions under control.

### Changes

- **Rebuilt /provider panel**: separate Accounts and Models tabs, adding from vendor presets (TaoToken added), and editing accounts and models; /model groups models by account.
- **Safe rewind**: workspace checkpoints take the conversation and its code changes back to an earlier step together.
- **Tool output archive**: very long tool output is stored aside and read page by page with fetch_output when needed, so long sessions stay lean.
- **Round-limit checkpoint**: on reaching [coding] max_rounds you are asked whether to continue or stop, instead of being cut off.
- **TUI**: your input sits on a background block; subtask progress is pinned in the footer; shortcuts to switch models; /skills takes several skills with fuzzy filtering; shell completions.
- **More accurate /cost**: priced from models.dev and broken down by provider and model.
- **Fixes**: Windows uses the system TLS to get past fingerprint blocking; AtomGit sign-in recovers after a 401; HarmonyOS falls back to sh when bash is absent; MCP stdio servers recover after their process exits; /compact in the web UI's sync mode, uploaded images surviving a refresh, and refusing a model switch mid-turn.

## v5.0.2 (2026-07-24)

### Overview

A stability update: custom command arguments work, a broken configuration no longer stops startup, and network compatibility improves.

### Changes

- **Custom command arguments work**: the args field of a custom command now takes effect, filled into the command's text.
- **Tolerant configuration**: an invalid provider section is set aside instead of stopping startup, and writes such as /model still go through.
- **Network compatibility**: AtomGit connections retry over TLS 1.2; one broken system root certificate no longer stops all networking.
- **Fixes**: the web UI keeps the TUI in sync when switching projects and polls the model selector less; the install script matches whole PATH entries.

## v5.0.1 (2026-07-24)

### Overview

This release lets the model ask you questions right in the UI, tightens trust for project MCP servers and plugin hooks, and connects better on corporate networks.

### Changes

- **Answer questions right in the UI**: when the model needs a decision, the TUI or web UI shows a single-choice, multiple-choice or free-text question, and several questions can be answered at once; on by default.
- **Trust for project MCP servers**: servers in a project's .mcp.json connect only after /mcp trust, and /mcp untrust takes it back; .mcp.json accepts comments; plugin hooks run only once trusted, and you are asked again when a plugin changes.
- **Corporate networks**: follows the system proxy (Windows / macOS); trusts the system root certificates and SSL_CERT_FILE; sign-in connection failures come with troubleshooting hints.
- **TUI**: a live token counter while waiting, so long tasks no longer look stuck; a redesigned /resume picker that shows the delete and rename keys; /status, /diff, /rename and more run while a task is in progress; /todo add adds a task directly.
- **Skills trigger more reliably**: the skill catalog is in the system prompt and a matching skill is used first; the subagent task tool is on by default.
- **Fixes**: a bash timeout or cancel ends the whole process tree (Windows / Unix); the edit tool tolerates whitespace differences; wide tables, QR codes in Windows Terminal, and arrow keys under TERM=dumb; a third-party model's 429 is no longer reported as CodingPlan quota exhaustion; room is kept for the reply near the context limit.

## v5.0.0 (2026-07-17)

### Overview

The first AtomCode 5.0 release: four unified execution modes with approvals, read-only tools in parallel, a new /usage panel, and a better Todo panel, plugin marketplace and /init.

### Changes

- **Better Todo panel**: tasks update one item at a time, the in-progress item is checked every round to stop drift, and the run continues once more when items are left; /todo clear empties the list.
- **Unified execution modes and approvals**: Tab cycles four modes: plan, build, auto (no approvals) and accept edits.
- **Read-only tools run in parallel**: file reads, grep and read-only bash run concurrently, speeding up multi-tool turns.
- **/usage panel (replaces /cost)**: the current 5-hour window and CodingPlan plan, a 60-day heatmap, per-model charts and a usage table.
- **Better /plugin page**: marketplace browsing with search, install scope shown, and a two-line list.
- **Better /init**: an agent analyzes the repository and writes AGENTS.md; skills in ~/.agents/skills and .agents/skills are found and shared across agents.
- **Context, stability and terminals**: tighter tool-output limits keep long sessions lean; the web UI reconnects on its own and saves incrementally on a crash.
- **Fixes**: the context window now reloads after a model switch, /clear really starts a new session, and approvals and turns display better.

## v4.26.0 (2026-07-09)

### Overview

This release brings subagent delegation across strong and fast models, /loop, and Todo tasks, a much stronger web UI, and smarter context compaction.

### Changes

- **Subagents across strong and fast models**: the main model orchestrates and routes by provider capability (a strong model plans, a fast one executes), with subtasks in parallel; off by default, turn it on with ATOMCODE_SUBAGENT=1.
- **/loop**: repeat a task on a self-paced rhythm or a fixed interval, with stopping, a round limit and cancellation all handled.
- **/app for the GitCode app**: pair the GitCode app with AtomCode to use AtomCode from GitCode.
- **Todo tasks**: the todowrite tool manages a task list, the current list is given to the model each round, the footer shows the current task and progress (N/M), and /todo shows the list.
- **A much stronger web UI**: slash commands throughout (/undo, /compact, /context, /status, /config, /diff, /cost, /memory, /skills and more); three approval modes (Build / Plan / Bypass); a cross-project session sidebar; searching and jumping within a session; message timestamps; output follows only when you are at the bottom, with a back-to-bottom button.
- **Context and compaction**: multi-level compaction on overflow (mechanical plus an LLM summary) that keeps recent working context and bounds the summary's input, cache-friendly history compaction, and compaction pressure recomputed for the new model's window after a switch.
- **Export and copy**: /save exports the conversation as Markdown and /copy msg copies a whole reply; /provider can set context_window and suggests 128k / 256k / 512k / 1m.
- **Fixes**: grep no longer reads a whole large file into memory and freezes low-end machines, plus other fixes.

## v4.25.9 (2026-07-04)

### Overview

Sessions now name themselves, and the terminal tab shows the session name and its status, so several windows are easy to tell apart.

### Changes

- **Automatic session names**: after the first turn the AI names the session, never overriding a name you set with /rename, and the web UI shows it too; turn it off with [ui] ai_session_naming.
- **Tab status light**: the terminal tab title shows the session name with 🟢 idle, 🟡 working or 🔴 waiting for approval; turn it off with [ui] terminal_status_glyph.
- **/compact no longer hangs**: generating the summary is capped at 120 seconds.
- **Fixes**: /cd paths on Windows no longer carry the \\?\ prefix, and the /cd picker lists each directory once; > nul is rewritten to /dev/null under Git Bash; the web UI opens the browser correctly on Windows; web UI output no longer corrupts the TUI screen; the Ctrl+O expand hint appears as soon as a tool starts.

## v4.25.8 (2026-07-03)

### Overview

This release rounds out copying and exporting in the web UI, makes login state clear in /status, lets @ mentions step into directories, and improves bash detection on Windows.

### Changes

- **Web UI copy and export**: a copy button on messages copies the whole turn, tool calls included; sessions export to a Markdown file; image history displays properly, and a hard stop mid-turn no longer loses the whole turn.
- **Login state in /status**: the first line shows whether you are signed in and as whom (nickname and username), and an expired login clearly says to run /login; the Token line is gone.
- **@ mentions into directories**: @ completion steps into subdirectories and keeps the selected item in view; the / and @ menus share one highlight color.
- **Windows bash detection**: Git Bash is found on drives other than C:, WSL's app aliases are no longer mistaken for bash, and the model is told truthfully whether it is using Git Bash or cmd.exe.
- **VS Code extension**: @ file references, input history with the arrow keys, and an interface in Chinese and English.
- **Fixes**: auto-copy of code blocks is off by default and, when on, copies only when a reply has exactly one block; web_fetch decodes pages by their charset, so Chinese pages no longer garble and non-ASCII pages no longer crash it; paths from the model accept ~; MCP tool arguments show up to 450 characters; adding a plugin marketplace lists its plugins and the install command; tool names display correctly in resumed sessions; the input cursor shows while a reply streams; the web UI opens the browser reliably on Windows.

## v4.25.7 (2026-06-30)

### Overview

This release focuses on rate limits and long tasks: a 429 now waits or pauses based on your plan's window, sudo passwords can be entered in the interface, /goal is steadier, and compaction notices are unified.

### Changes

- **Waiting out rate limits**: on a 429, AtomCode uses the real reset time to decide whether to wait and resume automatically or pause with a countdown; the TUI and web UI show the reset time instead of an error.
- **sudo password prompt**: when a command needs a sudo or ssh password, the TUI shows a hidden input box; Ctrl+C cancels it and it closes when the turn ends.
- **Steadier /goal**: it keeps going after recoverable interruptions, gains round and duration limits, stops after repeated rounds without progress, and no longer comes back after the goal has ended.
- **Unified compaction notices**: automatic and manual compaction share one progress indicator and divider; the footer always shows how much context is used.
- **Double Esc to undo**: with an empty input box, press Esc twice to undo the last turn; the first press tells you to press again.
- **Vision models see images**: with a vision model, images read by read_file are passed to the model.
- **Long output no longer cut off**: when a reply hits the output limit it continues automatically, and large files are written in parts.
- **Fixes**: answers a model puts in its reasoning are shown instead of a blank turn; Windows bash detection, quoting and Chinese Python output are fixed; pasted text expands correctly in history recall and after sending; the terminal is restored after the process is killed by a signal; todo updates show the task title; web_search shows source domains; tildes are no longer read as strikethrough; /login shows your real plan name.

## v4.25.6 (2026-06-25)

### Overview

This release fixes a long list of Windows problems, improves automatic compaction and /cd, and adds a single network proxy setting; the web UI and JetBrains plugin also get many improvements.

### Changes

- **Unified proxy setting**: a new [network.proxy] section lets you follow the system proxy, pin a proxy, or use none, for every outbound connection; switch with /proxy in the TUI and check it with /status.
- **Windows experience**: the bash tool no longer flashes a console window each time; command output is decoded with the console's code page; CRLF line endings and GBK-encoded files no longer break reading and editing; /quit no longer hangs.
- **More reliable auto-compaction**: near the context limit it summarizes like /compact instead of only folding tool results; a very long paste no longer triggers empty summaries over and over; progress is shown while compacting.
- **Better /cd**: typing in the picker filters recent directories, and you can type a path directly; after changing directory, /resume lists that project's sessions.
- **Forgiving edits**: edits still match when tabs and spaces differ, so the model is no longer pushed into rewriting files with scripts.
- **Web UI**: a new welcome page, Skills and MCP menus, session search and date grouping; new sessions appear in the sidebar right away; the sync toggle survives a refresh; several instances no longer sign each other out.
- **JetBrains plugin**: a welcome page and onboarding, pasting or dragging in files, pasting images as attachments, and colors that follow the IDE theme.
- **Fixes**: MCP trust/autoApprove settings take effect and "Always" sticks for MCP tools; /setup writes MCP servers to the .mcp.json that is actually read; a connection reset mid-stream reconnects with a readable message; no more "authentication expired" after /login; resizing no longer duplicates output; a renamed session keeps its name; parallel_edit shows per-file progress.

## v4.25.5 (2026-06-23)

### Overview

A stability fix: a broken plugin hook no longer blocks every prompt, and empty model replies are retried automatically.

### Changes

- **Broken hooks no longer block**: a plugin hook that fails to launch or exits without giving a reason is no longer treated as a block, so prompts and tool calls go through.
- **Empty replies retried**: when the service occasionally returns a completely empty reply, AtomCode retries a few times with a notice instead of silently ending the turn.
- **Fixes**: the warning shown when running with administrator rights now advises running without elevation.

## v4.25.4 (2026-06-23)

### Overview

This release adds in-session code review with /review and persistent goals with /goal, ships a JetBrains IDE plugin, and improves context compaction.

### Changes

- **/review code review**: review your changes inside the session, with built-in rules per language, diff line numbers, and coverage driven by the changed files.
- **/goal persistent goals**: set a goal and the agent keeps working toward it across turns, checking progress each round.
- **JetBrains IDE plugin**: multi-tab chat, session state and a diff viewer, integrated with the IDE.
- **Context and compaction**: multi-level compaction on overflow (mechanical plus an LLM summary) and cache-friendly history compaction.
- **Fixes**: the context window now reloads after a model switch, /clear really starts a new session, and approvals and turns display better.

## v4.25.3 (2026-06-20)

### Overview

A small update: write approvals are scoped by path again, and mouse handling in Windows terminals works normally.

### Changes

- **Path-aware write approval**: ordinary edits inside the workspace are approved automatically; "Always" is remembered per path for files outside it; sensitive files such as .env or SSH keys are asked about every time.
- **Native mouse on Windows**: AtomCode no longer changes the console mode, so wheel scrolling, drag-select, copy and right-click paste all work on conhost and Windows Terminal.
- **Fixes**: no more garbled input from mouse movement in the JetBrains terminal.

## v4.25.2 (2026-06-19)

### Overview

This release moves to a new agent engine, makes cancelling, approvals and usage display more reliable, and fixes many web UI sync problems.

### Changes

- **Cancel means undo**: a turn cancelled with Esc no longer stays in the context, so the model won't bring it up later; a turn stuck while connecting can be cancelled at once.
- **A focus for /compact**: add a focus after /compact and the summary is written around it.
- **Truer usage in the footer**: each turn shows the tokens actually billed and the cache-hit share, instead of counting the re-sent context every round; token counts use K/M.
- **Sensitive reads need approval**: reading SSH keys, .env files, cloud credentials and similar files asks for approval first.
- **Fixes**: interactive approvals wait for your answer instead of timing out into a denial; new /exit; a "slow response" hint when the model is slow; private plugin marketplaces use your login and git no longer freezes the UI; stale connections recover on their own; the stream timeout rises to 300 seconds; web_fetch can return Markdown; skills in nested folders are found; table borders show on dark themes; the input box tops out at 6 rows; cancelled approvals no longer reappear after a /model switch; the web UI sidebar refreshes after starting a new chat.

## v4.25.1 (2026-06-12)

### Overview

This release adds /view for files and a WeChat channel, switches web search to Exa by default, and improves performance and rendering in large directories.

### Changes

- **/view files**: /view <path> shows a code file right in the terminal UI.
- **WeChat channel**: talk to AtomCode through a personal WeChat ClawBot; see the AtomCode-Channel repository for the plugin.
- **Exa web search by default**: WebSearch uses Exa by default, with the web_access skill as a fallback.
- **Performance and rendering**: faster @ file indexing in very large directories, whole-line CJK rendering fixed in the DevEco terminal, and stronger SSRF protection in WebFetch.
- **Fixes**: and other fixes.

## v4.25.0 (2026-06-06)

### Overview

This release adds ! to run commands directly and reasoning effort for DeepSeek V4, simplifies approvals, and improves WebFetch and the web UI.

### Changes

- **Run commands with !**: type ! and a command, such as !git status, to run it directly; its output goes into the model's context.
- **DeepSeek V4 reasoning effort**: pick high or max with /effort.
- **Simpler approvals**: approval rules are simpler; see the approvals page in the docs.
- **Faster WebFetch**: no more max_chars limit, and fetched HTML is converted to Markdown.
- **Web UI**: switching the working directory, model and effort in the browser works better.
- **Fixes**: and other fixes.

## v4.24.2 (2026-06-03)

### Overview

This release adds /undo to roll back the conversation, ties the web UI and TUI more closely together, and fixes several causes of periodic drops in the cache hit rate.

### Changes

- **/undo the conversation**: roll the conversation's memory back to an earlier prompt, so what came after leaves the context.
- **Web UI and TUI in sync**: model switches carry over both ways in real time; /webui opens the TUI's current session; approvals from the TUI work in sync mode, and a second tool in the same turn is no longer denied instantly.
- **Fuller session restore**: resuming a conversation brings back the dividers between turns along with each turn's token and tool counts.
- **Steadier caching**: the session's system prompt stays fixed, Plan mode notes and compaction summaries move out of it, and earlier file reads stay unchanged, so the prefix cache no longer collapses periodically.
- **Image paths recognised**: a local image path typed in, or pasted on Windows, is sent as an image attachment.
- **Fixes**: rate-limit retries wait for the cooldown the gateway suggests; web UI live output no longer leaks into other sessions, finished turns no longer leave approval cards behind, and the default port moves to 13457 to avoid clashing with VSCode; Windows system folders get sensitive-path protection, and Windows paths and multi-line content are no longer mis-escaped; files are found when you point at .atomcode, .claude and similar folders explicitly; CodingPlan no longer falsely reports model-list drift.

## v4.24.1 (2026-06-03)

### Overview

This release introduces a new local web UI that shares the same live session with the terminal, adds the $ skills menu, and simplifies adding a provider.

### Changes

- **A new local web UI**: /webui starts a web server in-process and opens the browser, with streaming chat, tool runs, approvals, a session sidebar and directory switching; the terminal and the browser share one live session, and remote access is supported.
- **$ skills menu**: type $ at the start of a line to list and filter skills, Tab to complete, and $name with arguments to run one.
- **Simpler /provider add**: pasted curl, JSON or TOML is recognized, the Base URL comes first and the type is filled in.
- **Bash**: long tasks can run in the background (run_in_background), and destructive commands are flagged before they run.
- **Fixes**: and other fixes.

## v4.24.0 (2026-06-01)

### Overview

This release centers on plugins, with an interactive /plugin manager and an official marketplace, and adds a -y flag to skip permission prompts and a much higher prompt cache hit rate.

### Changes

- **Interactive plugin manager**: type /plugin on its own to browse marketplaces and install or uninstall plugins in one step, with no name@marketplace to remember; plugins can also be installed and removed by name alone.
- **Official marketplace**: the official marketplace is now the default, marketplaces sync at startup and newly added plugins install automatically; plugins can come from a git subdirectory.
- **Skip permission prompts**: new --dangerously-skip-permissions (short form -y), shown as a red BYPASS badge in the footer.
- **Higher cache hit rate**: the system prompt stays identical across launches and compaction no longer fires needlessly, lifting the cache hit rate from about 79% to about 96%.
- **AGENTS.md support**: a project's AGENTS.md is read as project instructions; new /guide to ask how to use AtomCode; configurable hooks, including webhooks.
- **Fixes**: a failed turn shows "interrupted" instead of the success banner; the input box no longer flickers while streaming; pasting tab-indented text no longer misplaces the cursor; shell prompt characters are stripped from pastes; Windows no longer steers the model toward bash syntax; HarmonyOS self-update picks the right package; CodingPlan reports an exhausted monthly quota correctly; a failing UserPromptSubmit hook no longer blocks the conversation.

## v4.23.3 (2026-05-28)

### Overview

A fix update focused on display and Chinese output in Windows terminals, and on how much context thinking models use in long turns.

### Changes

- **Windows terminal improvements**: fixes duplicated Chinese characters and a flickering input box in PowerShell 7 and similar setups; Chinese text in bash output is no longer garbled.
- **Long turns stay within context**: compaction keeps recent content by token count, so models with heavy thinking output no longer overflow the context window.
- **CodingPlan usage notice**: when the monthly quota is used up, a single line says how many days to wait, and /status shows durations the same way as /login.
- **Fixes**: slash commands go into input history and come back with Up; web searches stop immediately on Ctrl+C; a stray {} at the end of a path is removed automatically; a 1M context window shows as 1m; Markdown table borders and widths are measured correctly; uninstall no longer triggers an automatic update first.

## v4.23.2 (2026-05-28)

### Overview

This release mostly improves the terminal interface: history flows into the terminal's native scrollback and the mouse wheel, selection and copy go back to the terminal. It also fixes many Windows display problems, and destructive commands always need approval.

### Changes

- **Native scrolling and copy**: AtomCode no longer captures the mouse, so the wheel scrolls through history and selection and copy work the terminal's own way.
- **Windows display fixes**: duplicated or shifted characters in Chinese locales and laggy menu navigation are fixed, and wide characters and emoji are measured more accurately.
- **Destructive actions always ask**: dangerous commands such as rm -rf or a force push, and edits to sensitive files such as .env or keys, are never skipped because of a session-wide grant.
- **Install with npm**: AtomCode can now be installed through npm, including on HarmonyOS.
- **Faster startup**: plugin and skills marketplace setup runs in the background, so the input box is ready sooner and new skills appear without a restart.
- **More models supported**: tool calls that Qwen3 and similar models write as text are recognised instead of shown as plain text.
- **Clearer CodingPlan usage**: /codingplan status shows usage per time window and says plainly when the monthly quota is used up.
- **Fixes**: sessions resumed after compression still begin with the original request; reading large files uses less memory; cancelling or timing out ends bash's child processes too; \t and similar sequences in Windows paths are no longer read as escapes; skills refresh after /setup, and /plugin gains reload; table rows with code or \| split correctly; startup no longer crashes when both tokens have expired.

## v4.23.1 (2026-05-24)

### Overview

A fix update: approval prompts are clearer and more reliable, reading outside the workspace needs confirmation, and an occasional long bash hang is fixed.

### Changes

- **Better approval prompts**: prompts show the replacement details and wrap in narrow windows so Y/A/N stay visible; the input box no longer disappears after you answer; while waiting the spinner says it is waiting for approval instead of counting up.
- **Stricter permissions**: actions that always need approval can no longer be passed by a session-wide grant; searching, diagnostics and symbol listing outside the workspace also ask first.
- **Bash hang fixed**: the workspace snapshot taken around each command now times out instead of holding a command up for minutes.
- **Consistent ATOMCODE_HOME**: when set, ATOMCODE_HOME is used as the config directory itself, without an extra .atomcode level.
- **Fixes**: Tab switches modes even with text in the input box; an expired token is refreshed and retried once, and silent refreshes no longer type into the input box; Enter on the QR step opens the link in a browser; headless mode no longer breaks thinking output onto a line per token; paths starting with ~ resolve correctly; automatic upgrades for Linux ARM64.

## v4.23.0 (2026-05-21)

### Overview

This release rebuilds first launch around a WeChat QR sign-in that also claims CodingPlan on one page, and adds /setup project recommendations, light and dark themes, and syntax highlighting in code blocks.

### Changes

- **QR quick start**: first launch shows a QR code; scan it with WeChat and AtomCode detects completion, saves the sign-in, claims CodingPlan and opens the interface.
- **/setup recommendations**: analyses the current project and recommends skills, MCP servers, hooks and more, installed in one step; also available as atomcode setup on the command line.
- **Light and dark themes**: colours follow the terminal's background automatically, with higher contrast on light backgrounds; code blocks are syntax-highlighted by language.
- **Default skills marketplace**: the official skills marketplace is installed on first launch, and installed marketplaces update after an upgrade.
- **Open files for preview**: a new open_file tool opens generated pages, PDFs and images in the system's default app, and says so plainly over SSH or without a display.
- **/keys shortcut reference**: lists every keyboard shortcut and notes which newline combinations your terminal may not pass through; in multi-line input Up and Down move between lines before browsing history.
- **Safer git commands**: force pushes, history rewrites, interactive rebases, forced checkouts or branch deletions, and skipping hooks now need approval.
- **Fixes**: approval prompts tell apart parallel calls on files with the same name; tools already allowed for the session no longer prompt again; upstream errors read more clearly (429 shortened to one line); the total request timeout rises to 30 minutes; finish notifications in Ghostty; the VS Code extension gains sessions in multiple tabs, bulk session deletion and a workspace file picker.

## v4.22.3 (2026-05-18)

### Overview

This release adds background session commands, launches the redesigned website, and fixes a few problems that got in the way.

### Changes

- **Background sessions**: the new /bg commands run a session in the background, list background sessions, and bring one back.
- **Redesigned website**: atomcode.atomgit.com has a new look.
- **Fixes**: the /codingplan 401 error; Ctrl+C failing to copy a selection on Windows; WebFetch parsing errors; cd switching directories by itself.
