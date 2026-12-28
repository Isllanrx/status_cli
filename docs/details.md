# status_cli: how it works

Full reference behind the [README](../README.md). The README shows the current two-row layout; examples here
focus on the data and may show labels in the older single-row form.

## Install

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/Isllanrx/status_cli/main/install.sh | sh
```

Windows (PowerShell 5.1 or 7, no administrator needed):

```powershell
irm https://raw.githubusercontent.com/Isllanrx/status_cli/main/install.ps1 | iex
```

The installer picks the binary for your system and architecture, checks its SHA-256 against the release, places it
in `~/.local/bin` and runs `status_cli setup`, which configures every host it finds and keeps a `.bak-status_cli`
copy of each file it changes. On Windows the folder is added to `PATH`; on Linux and macOS the host settings point
at the binary's full path, so `PATH` does not matter. Open a new session afterwards.

`status_cli doctor` checks the result: version, `PATH`, each host's settings and usage hooks, whether `codex`
runs through status_cli (Windows) and the detected terminal and language. It exits with 1 when something is missing.

The status line checks for a new release on its own at most once an hour: it starts a detached `status_cli update`
in the background (one per machine, claimed through `auto-update.stamp` in the cache folder) so the line itself never
waits on the network, and open sessions run the new binary on their next refresh. On Windows the line first marks its
own stdin, stdout and stderr as not inheritable: `CreateProcess` hands every inheritable handle to the child, and a
detached child holding the host's stdout pipe kept it open for the whole update or `agy -p /usage` run (about 9 s), so
the host waited for end of output and agy killed the line after 5 s (`statusline: command failed: exit status 1`
in agy's log). Builds running from a cargo `target`
folder never update themselves, and `STATUS_CLI_NO_AUTO_UPDATE=1` turns it off.

`status_cli update` moves to the latest GitHub release. It reads the latest tag from `api.github.com`; when that
fails (its anonymous limit of 60 calls an hour is shared by every program on the same IP and answers 403 once spent)
it falls back to the redirect of `github.com/<repo>/releases/latest`, which has no such limit. It compares the tag with
the running version and stops if there is nothing newer. Otherwise it downloads that release's binary for your system with `curl`, which ships with
Windows 10 and later, macOS and most Linux distributions. It checks the SHA-256 against the release's `SHA256SUMS`,
makes sure the new binary runs, and only then swaps it in place of the running one. Open sessions pick it up on their
next refresh. On Windows the running binary can't be overwritten, so it is renamed to `status_cli.old`, which the next
update deletes. Errors exit with 1 and leave the installed binary untouched. `STATUS_CLI_RELEASE_URL` (release JSON)
and `STATUS_CLI_BASE_URL` (asset folder) point it at another source, which is how the tests run it against a local
release.

### Install with an AI assistant

Ask Claude Code, Codex, agy or any assistant that can run commands:

> Install status_cli from https://github.com/Isllanrx/status_cli and configure it for me.

The steps it needs are short and safe to repeat:

1. On Linux or macOS run `curl -fsSL https://raw.githubusercontent.com/Isllanrx/status_cli/main/install.sh | sh`;
   on Windows run `irm https://raw.githubusercontent.com/Isllanrx/status_cli/main/install.ps1 | iex` in PowerShell.
2. Run `status_cli doctor` (on Windows, open a new terminal first or call `~/.local/bin/status_cli.exe`) and
   confirm it exits with 0.
3. Tell the user to open a new Claude Code or agy session. On Windows, for `codex` to show the line, the user runs
   `status_cli setup` once from an elevated PowerShell (see Codex CLI below) and opens a new terminal.

The installer asks no questions, needs no administrator rights and only touches `~/.local/bin` and the host settings,
backing them up first.

To install by hand, download your platform's binary from the
[latest release](https://github.com/Isllanrx/status_cli/releases/latest), save it on `PATH` as `status_cli` and run
`status_cli setup`. To update, run the install command again. To remove it, delete the binary and restore the
`.bak-status_cli` copies.

## Hosts

**Claude Code** runs `status_cli` from `statusLine` in `~/.claude/settings.json` (or `CLAUDE_CONFIG_DIR`) every
second, through Git Bash or PowerShell on Windows. A `statusLine` in a project's `.claude/settings.json` takes
precedence over it. Outside fullscreen mode Claude Code shows notifications on the right of the same row, where they
can cover the end of the line. The clock uses `cost.total_duration_ms`, capped by the age of the parent `claude`
process on Windows and Linux: Claude Code accumulates that duration across resumes, so a session resumed in a new
window would otherwise show days of earlier runs. On macOS, and when Claude Code runs under `node`, the accumulated
value is shown. After `/clear` Claude Code starts a new session and the clock starts over with it.

**agy** runs it from `statusLine` in `~/.gemini/antigravity-cli/settings.json`. The clock counts from when the
`agy` window opened: status_cli walks up its parent processes to `agy` and reads that process's start time (on
Windows from each process itself, on Linux from `/proc`, both well under a millisecond; macOS has no such lookup
without starting `ps` every second, so there the run log below is used). If `agy` isn't among its parents, it counts from the newest agy run log
(`~/.gemini/antigravity-cli/log/cli-*.log`, one per run) that mentions the conversation, using the log's creation
time, and only then from the conversation's first transcript entry, which for a resumed conversation is days older
than the window. agy only runs the command when the agent changes state and has no refresh interval, so while
the agent sits idle the line keeps the last value it drew. Idle time is not lost: the next refresh shows the full
time since the window opened. For the same reason the gauges don't animate on agy: a change of model or usage is
drawn at its new value right away, because a frame drawn mid-animation could stay on screen until the next state
change.

**Codex CLI** cannot run an external status line, so status_cli starts Codex for you; arguments pass through
unchanged:

```sh
codex
codex --model gpt-6-luna
```

Codex has no external status line item (its `[tui] status_line` only takes built-in items, see
`codex-rs/tui/src/bottom_pane/status_line_setup.rs`) and its npm launcher has no override for the binary it starts,
so the only way to keep typing `codex` is to intercept the command on `PATH`. On Windows, `status_cli setup` run from
an elevated PowerShell copies itself to `%ProgramFiles%\status_cli\codex.exe` (writable only by administrators) and
inserts that folder in the machine `PATH` right before the first folder holding a Codex launcher (npm's
`AppData\Roaming\npm` is usually in the machine `PATH`, which Windows puts before the user `PATH`). When Codex is only
on the user `PATH`, the folder goes at the end of the machine `PATH`, which still comes first; when no `codex` is on
`PATH` at all, setup leaves the machine untouched. `STATUS_CLI_NO_SHIM=1` makes setup skip this step (the tests set it).
The previous value is saved once to `%ProgramFiles%\status_cli\machine-path.bak`, the value keeps its `REG_EXPAND_SZ` type and is read
and written through the registry API, and open programs are told the environment changed; new terminals pick it up.
Without elevation setup only reports what it would do. PowerShell 7, Windows PowerShell, cmd and Git Bash then all
resolve `codex` to the shim. The shim hands the call to the `status_cli` found on `PATH` (so `status_cli update`
keeps it current) with `STATUS_CLI_SHIM` set; the wrapper starts the real Codex with that folder removed from its
`PATH` and `STATUS_CLI_IN_CODEX=1` set. If either variable is already present when the shim runs (a `codex` started
from inside Codex, or an older status_cli that doesn't strip the folder), the shim runs the real Codex directly,
without the wrapper, so it can never call itself. If the `status_cli` on `PATH` can't be started, the shim runs the
wrapper itself, and if the pseudo-terminal or console mode can't be set up, the wrapper runs Codex directly without
the line, so `codex` always opens. Codex's own files, settings, sandbox and approvals are not touched.
To undo it, restore the machine `PATH` from the backup and delete the folder. The old `codex-stt` shortcut is removed
by setup; `status_cli codex` still runs the wrapper explicitly, which is the way on Linux and macOS. Subcommands that
don't open the TUI (`exec`, `login`, `mcp`, `--help`,
`--version` and the like) run Codex directly, without the wrapper; `resume` and `fork` are wrapped. Codex runs in a
pseudo-terminal one row shorter than the window (ConPTY on Windows, openpty elsewhere) and the line is drawn on the
last row of the same terminal:

- keys, mouse, paste and resizes pass straight through, and clicks on the status row are ignored;
- the line is only drawn between Codex frames, so it never splits an escape sequence, link or synchronized update;
- Codex's scroll regions are kept off the reserved row, also across alternate-screen switches;
- the data comes from the session this launch started in the current folder (resumed sessions included). A rollout
  counts when its `session_meta.source` is `cli` or `exec`, or another string such as `vscode` with an
  `originator` of `codex-tui` or `codex_exec`: since Codex 0.157 the terminal UI can attach to the local app-server
  daemon, which records its sessions as `vscode`. Codex Desktop's own sessions (`originator` "Codex Desktop", no
  window or limits), sub-agents (`parent_thread_id`) and internal sessions (an object `source`, such as guardian or
  review) are ignored. The model and effort come from the newest of the session's `turn_context` (once per turn) and
  `thread_settings_applied` event (written as soon as `/model` or the effort changes, `thread_settings.model` and
  `.reasoning_effort`), read incrementally past the 256 KB tail, so a switch shows before the next turn; limits are
  matched by window length (more than 8 days, like the 30-day `window_minutes: 43200`, shows as the month) and context computed the way Codex shows it (12k baseline over
  `model_context_window`; when a `token_count` carries no window, the usable window Codex derives from
  `models_cache.json` for the model, `context_window` or `config.toml`'s `model_context_window` capped at
  `max_context_window`, times `effective_context_window_percent`); until Codex writes
  that session, the line shows the configured model and the account's latest limits. Among several `codex`
  launches in the same folder, each one prefers a session created after it started, so two windows don't share a
  session. The clock counts from the later of Codex's session start and the launch, so `codex resume` counts this
  window, not the original session;
- Codex's exit code is returned and the terminal modes are restored even if it crashes.

`status_cli codex --once` prints the line once for tmux status bars or shell prompts. Setup turns off Codex's own
footer: it sets `[tui] status_line = ["raw-output"]` in `config.toml` (keeping comments and other settings). With a
status line configured Codex drops "? for shortcuts" and "N% context left" from its footer, and `raw-output` stays empty
unless raw scrollback mode is on, so only this line is shown. An empty list (`[]`) or a missing key brings the native
footer back.

### agy wrapper

agy runs its status line only when the agent state changes (in agy 1.5.20 `Manager.notify` is the only caller of
`triggerStatusLineUpdate`), has no refresh timer, fires no `Stop` hook after a quota error (none of the 19 quota errors
in the local logs had one) and has no auto-resume. `status_cli agy`, and the `agy.exe` shim that `status_cli setup`
places next to `codex.exe` when agy is on `PATH`, runs agy in a pseudo-terminal the same way as Codex: the last two
rows hold the line and it is redrawn every 250 ms. The shim follows the Codex rules, with `STATUS_CLI_IN_AGY` as the
guard; it forwards to the `status_cli` on `PATH`, so updates reach it, but adding `agy.exe` to an existing install
needs `status_cli setup` once from an elevated PowerShell.

agy still supplies the data. The wrapper starts it with
`--settings {"statusLine":{"type":"command","command":"<path of this status_cli>"}}`, which applies to that session
only (the rest of settings.json still loads; nothing is added when you pass your own `--settings`), and with
`STATUS_CLI_AGY_FEED=<wrapper pid>`. When agy runs the line, status_cli sees the variable, saves the payload as
`agy-feed-<pid>.json` in the cache folder and prints a blank (U+2800), so agy's own line stays empty instead of
showing twice. The wrapper reads the file again whenever it changes, counts `reset_in_seconds` down from its
modification time and deletes it on exit. The path is absolute because a bare `status_cli` in agy's settings may
resolve to another copy. On Windows agy 1.6.4 hands it to `cmd /c` as it is, so a path with spaces
(`C:\Users\First Last\…`) was cut at the first one and agy showed `Statusline Error`. Older versions quoted it, and a
pre-quoted path reached cmd as `\"…\"`, which cmd cannot parse. A folder with spaces is therefore passed in its 8.3 form (`C:\Users\FIRSTL~1\…`),
which works either way; on a volume without 8.3 names the path is double-quoted. The file name is never shortened,
because `update` replaces the binary under the name it was started with. Elsewhere it is single-quoted for `sh -c`.

A turn counts as stopped by the quota when the wrapper saw it running (`agent_state` `working` or `tool_use`) and the
next payload outside those states has one of the current model's buckets spent (at least 99.5% used and not
disabled). A turn that ends with quota left, or a new turn, clears it, and opening agy with the quota already spent
arms nothing. One minute
after the latest reset among the spent buckets the wrapper types `Your quota has reset. Continue where you left off.`
and presses Enter 300 ms later, with the same typing rules as Codex. It does not type while `banked_resets` reports a
claimable reset: agy then shows its quota reset card, and the card's key handler (`quotaResetCard.update`, read with
Ghidra) takes `y` and Enter as "redeem a banked reset", so typed text could spend one. Subcommands and one-shot runs
(`-p`/`--print`/`--prompt`, `--help`, `--version`, `plugin`, `update`, `mcp`, `models` and the like) run agy directly.

### claude-rs wrapper

[claude-rs](https://www.npmjs.com/package/claude-code-rust) (npm `claude-code-rust`) is a Ratatui terminal over the
Claude Agent SDK. It never runs the `statusLine` command from the Claude settings (its footer is its own), so the
stdin payload can't reach status_cli. `status_cli claude-rs [args]` runs it in the same pseudo-terminal wrapper as
Codex and agy (two reserved rows, redrawn every 250 ms, exit code returned, keys passed through) and builds a Claude
payload from the session transcript. Arguments pass through unchanged. On Windows the program is started as
`cmd /d /c claude-rs <args>` because npm installs it as `claude-rs.cmd`/`claude-rs.ps1`, the same way as Codex;
`STATUS_CLI_CLAUDE_RS` replaces the program (the tests use it). Without a terminal the wrapper runs claude-rs directly,
and the subcommands that don't open the TUI (`completions`, `man`, `update-worker`, `doctor`, `logs`, `config`, `help`,
`--help`, `--version`) run it directly too; `resume` is wrapped.

The Agent SDK writes the transcript the way Claude Code does: `<CLAUDE_CONFIG_DIR or ~/.claude>/projects/<slug>/<sessionId>.jsonl`,
where the slug is the working folder with every character outside `[A-Za-z0-9]` replaced by `-` (one per UTF-16
unit, as the SDK's JavaScript does; past 200 characters the SDK appends a hash, so then every folder starting with the
first 200 is searched). The folder is the current one, or `--dir`/`-C` resolved against it. Session discovery mirrors
the Codex launch rules: once a second the wrapper lists the `*.jsonl` files of that folder modified since the launch
(2 s tolerance), newest first, and takes the first whose latest record that carries `entrypoint` says `sdk-ts` (the
Claude Code CLI writes `cli`) with a `cwd` equal to the launch folder (same comparison as Codex). Checking the latest
such record instead of the first lets a Claude Code session resumed inside claude-rs count. Because the scan repeats,
`/new` and `/resume` inside claude-rs are followed as soon as the other file is written. Each file is read once per
change of size or modification time: the first 64 KB for the first record's `timestamp` and the last 256 KB for
everything else.

From that tail, the newest `assistant` record that is not `isSidechain` and whose `message.model` is not
`<synthetic>` (the SDK's local error replies) gives:

- the model: `message.model` named the way Claude Code names it, `claude-opus-5-5` as `Opus 5.5`, `claude-haiku-4-5-20251001`
  as `Haiku 4.5` (date suffix and `[1m]` dropped, family capitalized, version digits joined with dots); an id with no
  Claude family is shown as is;
- the effort: the record's top-level `effort`;
- the context: `input_tokens + cache_creation_input_tokens + cache_read_input_tokens` of `message.usage` over a
  1 000 000-token window when `requestedModel` or `message.model` carries `[1m]`, otherwise 200 000 (the transcript
  has no window size). The gauge is the Claude `Compactar` gauge with the auto-compact window from the Claude
  settings and environment, using the launch folder as the project folder.

`session_id` is the newest record's `sessionId`, so the per-session state is the Claude one. The clock counts from the
later of the transcript's first `timestamp` and the launch, so a resumed session counts this window. Before the first
turn (no transcript yet, or no assistant record in it) the model and effort are the ones passed with `--model` and
`--effort`, through the same naming; without them the model column stays out, as on Claude Code with no data.

The `Sessão`/`Semana` columns belong to a Claude account login only. One rule, `metered()` in `src/claude_rs/mod.rs`,
decides it: when `ANTHROPIC_API_KEY` is set and not empty in the wrapper's environment (claude-rs inherits it and the
Agent SDK bills the API key, not the account), the payload is marked metered, the line has no `Sessão`/`Semana`
columns, no live usage read is scheduled and the shared usage file is not touched. The Claude `guard` hook stays
silent in that environment too, so the subscription's limits never block a session billed to the key. Without the key claude-rs runs on
the account login, and the columns come from the shared Claude usage and the live `/usage` read, exactly as in Claude
Code. An `apiKeyHelper` or cloud-provider login is not detected. There is no auto-resume after a usage limit: the
transcript carries no rate-limit reading to time a resume.

claude-rs renders its composer and footer inline, right below the scrollback, so on a fresh screen they sit at the top
with empty rows down to the status line. The wrapper therefore does not start claude-rs directly: it starts
`status_cli claude-rs-child <pad> <args>` inside the PTY, which prints `pad` blank lines (PTY rows minus one) and then
runs claude-rs with the same arguments, returning its exit code. claude-rs reads the cursor at the bottom and places its
live area just above the status rows, the way Claude Code looks once the screen is full. Without a terminal, or when the
current executable cannot be located, claude-rs is started directly. `status_cli claude-rs --once`
prints the line once for the newest claude-rs session of the current folder.

## What it shows

| Segment | Meaning |
| --- | --- |
| `Opus 5.5 - High` | Model name with its version as the host reports it (a trailing `(…)` such as `(1M context)` or `(High)` is dropped), reasoning effort, and `· fast` in fast mode |
| `sessão` | 5-hour usage window. `↻` is the time until it resets; `⇥` appears when the current pace would use it up first; `· Sem Mudança Há 12m` ("Unchanged For 12m" in English) appears once the shared reading has not moved for 10 minutes or more: time since it last changed, not proof that it is stale |
| `semana` | Weekly usage window, same markers. On agy, `Suspensa` ("Suspended") replaces the bar value for a bucket agy reports as `disabled`, which it explains as not applying right now (for example the 5-hour bucket while the weekly limit is used up); `–` means the model's group has no such window |
| `compactar` | Claude Code only: how far the context is from auto-compact. |
| `contexto` | agy and Codex: share of the context window in use |
| `tempo` | Time since the session's window opened |

The status line uses two rows: labels with icons above, values below, columns separated by `│`, and `By Isllan T.` at
the end of the bottom row. Claude Code and agy render multi-line status output; the Codex wrapper reserves the last two
terminal rows (Codex runs in a pseudo-terminal two rows shorter, its scroll regions are clamped above them and clicks on
them never reach Codex). Error messages are one line. Labels start each word with a capital letter. Icons come from the
CaskaydiaCove Nerd Font when `CaskaydiaCoveNerdFont-Regular.ttf` is in the user or system font folder (the installers
put it there), plain Unicode symbols otherwise, and none in ASCII mode; `STATUS_CLI_ICONS` overrides the choice. The
dark panel behind both rows needs 256 colors or more and gets Powerline triangles on its four outer corners with the Nerd Font, so both rows read as one band.

Each host reports usage from its own last API response, so a terminal that has been idle for a while would show an
older percentage than one in use. status_cli keeps the latest reading of each window in a shared file per host and
account (`usage-claude.json`, `usage-codex.json`, `usage-agy.json` in the cache folder; `CLAUDE_CONFIG_DIR` and
`CODEX_HOME` get their own file). The file also keeps the length of each window when the host reports it
(`window_minutes`), so a session that has not heard from the server yet labels a 30-day window as the month too, and
the `guard` hook names it the same way. The file also keeps what each session last reported; a session whose reading
changed (or a session reporting for the first time) has just heard from the server, so its reading becomes the shared
value, while a session repeating an old reading does not. Usage can go down inside a window (Codex rollouts show
drops such as 97% to 93% with the same reset time), so the latest change wins, not the highest value. A live reading (see Live usage) always replaces the shared
value, up or down, because it was just fetched from the server. A reading with
a reset time more than 15 minutes later starts a new window, and expired sessions are dropped. Every open
terminal then shows the same value, and a new session shows it before its first response. A window whose reset time
has passed shows 0% until the host reports the new one, instead of the usage from before the reset: the shared file
keeps it as a cleared reading (0%, no reset time) for up to 7 days, because Claude Code drops a window from
`rate_limits` as soon as its `resets_at` passes and would otherwise leave the column empty until the next response.
Claude Code re-runs the line at `resets_at` and every second (`refreshInterval: 1`), and the Codex wrapper redraws
every 250 ms, so the gauge falls to 0% with the usual 3-second transition right at the reset. agy only runs the
command on agent state changes; through the agy wrapper the line is redrawn every 250 ms from the last payload, so
the reset shows at once there too, while agy started without it shows the reset on its next state change. agy reports a
window that hasn't started yet (a group nobody used this week) with `reset_time` `1970-01-01T00:00:00Z` and the whole
quota left; when a session newly reports that, the shared reading for the bucket becomes a cleared 0% reading, so an
old 100% from another conversation doesn't stick.

### Live usage

A host only learns about usage from its own API responses, so a reset the server applies on its own (an early or
partial reset, a weekly limit refilled before `resets_at`) would stay hidden until the next reply. While a line is
being drawn, status_cli therefore asks the host's own usage source every minute, in a detached
`status_cli usage-refresh <host>` (claimed through `live-<host>.stamp` in the cache folder, one per account where
`CLAUDE_CONFIG_DIR` or `CODEX_HOME` is set, as `live-<host>-<hash>.stamp`). The claim lasts until the next minute, or
210 s for agy, whose query may run for 150 s, so a second one never starts beside it; a finished read sets the next
one a minute later. When there is nothing to read it waits 5 minutes. Each consecutive failure doubles the wait (5,
10, 20, then 30 minutes), a success resets it, and a longer `Retry-After` from a refused Claude request wins (up to a
day); the failure count is kept beside the stamp in `live-<host>.failures`. The answer enters the shared file as the session `live`,
so it wins like any session whose reading changed, and every open terminal (and the wrappers, which redraw every
250 ms) shows it on the next frame:

| Host | Source |
| --- | --- |
| Claude Code | `GET https://api.anthropic.com/api/oauth/usage` (what `/usage` shows), `five_hour`/`seven_day` `utilization` and `resets_at`; `resets_at: null` is a window that hasn't started (0%) |
| Codex CLI | `codex app-server` over stdio: `initialize`, then `account/rateLimits/read`, bucket `codex` of `rateLimitsByLimitId` (or `rateLimits`); the server exits when its stdin closes |
| agy | `agy usage --output-format json` (`agy -p /usage --output-format json` on versions without that subcommand): each bucket's `remaining_fraction` and `reset_time`; the same call refreshes `agy-quota-groups.json`. A plan that reports only informational groups without buckets is an empty result, not a failure |

Codex and agy authenticate through their own CLI; status_cli never sees a credential. Claude Code has no such command,
so the Claude request uses the login Claude Code keeps in `.credentials.json` under `CLAUDE_CONFIG_DIR` (or
`~/.claude`; on macOS it lives in the Keychain and the live read is skipped):

- the token is read in the refresh process only, never stored, logged or written into an error;
- it goes to curl through `--config -` on stdin, never on the command line where other processes could read it, and
  only if it consists of token characters (`A-Z a-z 0-9 - . _ ~ + / =`), so it cannot inject curl options;
- curl only speaks HTTPS (`--proto =https`), follows no redirect (`--max-redirs 0`) and gives up after 15 s;
- an expired token is skipped: Claude Code renews it on its next request;
- only the two percentages and reset times are kept.

The endpoint is the one Claude Code's `/usage` calls and is not documented; if it changes, the request fails, the
error goes to the error log at the backed-off cadence and the line keeps the host's own readings. `STATUS_CLI_NO_LIVE_USAGE`
turns the live read off for every host. Child processes start without a console window on Windows.

Model names and effort levels come straight from the host, so new models need no update. On agy, which bucket
belongs to which model comes from agy itself: its status line payload only lists buckets by id, so status_cli keeps
the groups that `agy usage --output-format json` reports (for example "Gemini Models: Gemini Flash, Gemini Pro"
with `gemini-5h` and `gemini-weekly`, "Claude and GPT models: Claude Opus, Claude Sonnet, GPT-OSS" with `3p-…`, and
"Gemini 4 Argon" with only `gemini-argon-wtu-weekly`) in `agy-quota-groups.json` in the cache folder. That query costs
no quota and starts no conversation, but can take from a few seconds to over a minute, more than agy gives the status line, so it runs in
the minute-by-minute live refresh (see Live usage), which keeps both the groups and the quotas current. The model is matched to the group whose listed model (or group name) has all its words in
the model name, or whose listed model contains every word of a short name such as `Orchestrator` (listed as
`Orchestrator (Neon)`). Until the file exists, or for a model no group lists, the bucket
prefix sharing the most words with the model name is used instead. agy always shows `sessão` and `semana`: a group
without a 5-hour bucket (Argon) or with a bucket agy marks `disabled` (the 5-hour limit of a group whose weekly limit
is used up "does not currently apply") shows `–` there. The segment follows a model switch on the next run, which agy
only triggers when the agent changes state.
Usage limits only exist on subscription plans and appear after the first reply; until then a segment shows `–`.

Claude Code does not send its auto-compact threshold, so `compactar` rebuilds it the way the documentation and
changelog describe it: the auto-compact window minus 33k tokens (967k on a 1M window, about 367k on the 400k `auto`
window of current 1M models). Since 2.1.336 (payload `version`) `used_percentage` is measured against the auto-compact
window and `total_input_tokens` is the context in tokens; when no window is configured the window is derived from the
two (`total_input_tokens / used_percentage`). Older versions measure `used_percentage` against the full window. The window is resolved in Claude Code's order:
`CLAUDE_CODE_AUTO_COMPACT_WINDOW` (`k`/`M` suffixes, raised to 100k and capped at 1M, ignored when it isn't a number),
then the first settings file that sets one, searched from managed (`managed-settings.d/*.json`, then
`managed-settings.json` in `C:\Program Files\ClaudeCode`, `/Library/Application Support/ClaudeCode` or
`/etc/claude-code`) through the project's `.claude/settings.local.json` and `.claude/settings.json` (from
`workspace.project_dir`) to the user's `settings.json`. In each file the model's `modelSettings` entry (what
`/autocompact` saves; matched by canonical ID, ignoring `[1m]` and date suffixes, `"auto"` meaning the default) beats
the top-level `autoCompactWindow`. The window is capped at the model's context, and `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`
can only bring the threshold down. With `autoCompactEnabled: false`, `DISABLE_AUTO_COMPACT` or `DISABLE_COMPACT`, the segment shows the
raw context as `contexto` (`total_input_tokens / context_window_size` on 2.1.336+). Not visible to status_cli as settings: the `--autocompact` launch flag, `--settings`, and managed
settings delivered by MDM, the registry or the claude.ai console. On 2.1.336+ they are followed anyway: when the
window the settings show disagrees with what the host reports (`total_input_tokens / used_percentage`, more than one
point apart), the host's window is used.

## Usage limits for agents

`status_cli setup` also hooks `status_cli guard` into every host, so the agent knows how much of the 5-hour and
weekly limits is used and when each one resets, without being asked:

| Host | Where | When |
| --- | --- | --- |
| Claude Code | `hooks` in `settings.json` | every prompt (`UserPromptSubmit`), and before `Agent`, `Task` or `Workflow` |
| Codex CLI | `~/.codex/hooks.json` | session start and every prompt |
| agy | plugin in `~/.gemini/config/plugins/status_cli/` | session start, and before each model call near the limit |

The agent reads a line such as `status_cli: session 57% (resets in 58m), week 21% (resets in 5d0h).` From 85% of
the session or 90% of the week it is also told to keep its task notes current and to ask before starting subagents
or workflows. From 95% of the session or 97% of the week it is told not to start new tasks: record what is done
and what comes next, tell the user, and stop. In Claude Code, subagents then need confirmation, and are blocked once
the limit is nearly exhausted. Codex has no confirmation step, so it only blocks.

Claude Code and agy are read from the state the status line saves for that session; Codex is read from the session
file Codex itself writes, so it works with or without the wrapper. A window that already reset is not reported.
Codex runs only hooks you trust: after `status_cli setup`, approve the new ones once with `/hooks` in Codex.
Running setup again replaces the previous guard entries and leaves every other hook alone.

### Continuing after the limit resets

When a turn stops because the usage limit ran out, the agent picks it up again once the limit resets:

| Host | How |
| --- | --- |
| Claude Code | Built in: "Continue automatically at usage limit" in `/config` (`autoContinueAtUsageLimit`, on by default since 2.1.234); a `Notification` hook sees `quota_auto_resume_fired` |
| Codex CLI | The wrapper. Codex has no auto-resume; its session file ends the stopped turn with `task_complete` whose `error.codex_error_info` is `usage_limit_exceeded`. Once the blocked window (the one at 100% in the last `token_count`, or the soonest reset when none is) has reset plus one minute, the wrapper types `Your usage limit has reset. Continue where you left off.` into Codex and presses Enter 300 ms later, so Codex's paste-burst detection (Enter within 120 ms of fast typing becomes a newline) doesn't swallow it |
| agy | The agy wrapper. agy has no auto-resume, no timer and no `Stop` hook after a quota error, so only something outside agy can start the turn: the wrapper watches the payload agy feeds it and types `Your quota has reset. Continue where you left off.` one minute after the spent bucket resets, never while a banked reset is claimable (see the agy wrapper above) |

Each wrapper sends it once per stopped turn, and not at all if you typed or pasted anything in that terminal after the
turn stopped, so it never mixes into a draft. Input that starts with an escape (focus in/out, cursor reports, arrow
keys) doesn't count as typing, so switching windows doesn't cancel it. If the limit is still in effect, Codex stops again and the next reset
retries. `STATUS_CLI_NO_AUTO_RESUME=1` turns it off. `status_cli codex --watch` only draws the line and never types.

## Languages

Labels follow the system language, with English for anything else. `STATUS_CLI_LANG` overrides it; otherwise
`LC_ALL`, `LC_MESSAGES` and `LANG` are used, and the Windows display language when those are empty. The first two
letters pick the language, so `pt`, `pt_BR` and `pt-PT` all give Brazilian Portuguese and `zh_TW` gives simplified
Chinese.

| Code | Language | 5-hour window | Weekly window | Auto-compact | Context | Duration |
| --- | --- | --- | --- | --- | --- | --- |
| `en` | English | session | week | compact | context | time |
| `pt` | Portuguese (Brazil) | sessão | semana | compactar | contexto | tempo |
| `es` | Spanish | sesión | semana | compactar | contexto | tiempo |
| `zh` | Chinese (simplified) | 会话 | 本周 | 压缩 | 上下文 | 时长 |
| `hi` | Hindi | सत्र | सप्ताह | संक्षेपण | संदर्भ | समय |
| `ar` | Arabic | الجلسة | الأسبوع | الضغط | السياق | الوقت |
| `fr` | French | session | semaine | compacter | contexte | temps |
| `de` | German | Sitzung | Woche | verdichten | Kontext | Zeit |
| `ja` | Japanese | セッション | 今週 | 圧縮 | コンテキスト | 時間 |
| `ru` | Russian | сессия | неделя | сжатие | контекст | время |
| `ko` | Korean | 세션 | 주간 | 압축 | 컨텍스트 | 시간 |
| `it` | Italian | sessione | settimana | compattare | contesto | tempo |
| `id` | Indonesian | sesi | minggu | ringkas | konteks | waktu |
| `tr` | Turkish | oturum | hafta | sıkıştır | bağlam | süre |
| `vi` | Vietnamese | phiên | tuần | nén | ngữ cảnh | thời gian |
| `th` | Thai | เซสชัน | สัปดาห์ | บีบอัด | บริบท | เวลา |
| `bn` | Bengali | সেশন | সপ্তাহ | সংকোচন | প্রসঙ্গ | সময় |
| `ur` | Urdu | سیشن | ہفتہ | کمپیکٹ | سیاق | وقت |
| `pl` | Polish | sesja | tydzień | kompaktowanie | kontekst | czas |
| `nl` | Dutch | sessie | week | compacteren | context | tijd |

Chinese, Japanese and Korean characters count as two columns and combining marks (Thai, Hindi, Bengali, Arabic
vowel signs) as none, so the line keeps its width. Arabic and Urdu are written in logical order; how they read
depends on the terminal's right-to-left support. The guard's messages to the agent use the same language.

## Configuration

Everything works out of the box. These environment variables change the defaults:

| Variable | Effect |
| --- | --- |
| `STATUS_CLI_COLOR` | `truecolor`, `256`, `16` or `none`, for terminals that do not advertise their depth (tmux, screen) |
| `STATUS_CLI_ASCII` | ASCII instead of Unicode glyphs |
| `STATUS_CLI_LANG` | Language code from the table above, such as `en`, `pt`, `zh`, `ja` or `ar` |
| `NO_COLOR` | No colors |
| `STATUS_CLI_LOG` | JSON Lines log with per-phase timings, host, model, effort and the rendered line |
| `STATUS_CLI_NO_AUTO_UPDATE` | No hourly background update check |
| `STATUS_CLI_NO_LIVE_USAGE` | No background usage read (see Live usage): only what the hosts report |
| `STATUS_CLI_NO_AUTO_RESUME` | The Codex and agy wrappers do not continue a turn stopped by the usage limit after the reset |
| `STATUS_CLI_CODEX` | Program the wrapper runs instead of the real `codex` |
| `STATUS_CLI_AGY` | Program the agy wrapper runs instead of the real `agy` |
| `STATUS_CLI_CLAUDE_RS` | Program the claude-rs wrapper runs instead of the real `claude-rs` |
| `STATUS_CLI_NO_SHIM` | `status_cli setup` does not install the `codex.exe`/`agy.exe` shims |

## Compatibility

Colors and glyphs adapt to the terminal: 24-bit color where it is advertised (Windows Terminal, iTerm2, WezTerm,
Ghostty, Kitty, Alacritty, Konsole, GNOME Terminal and other VTE terminals), 256 colors on Terminal.app, tmux and
PuTTY, and 16 colors with ASCII glyphs on the Linux console. Under CJK locales box drawing falls back to ASCII,
since those terminals draw it double width. The line never exceeds the terminal width.

Every release runs the binary through cmd, PowerShell 5.1 and 7, Git Bash, sh, dash, bash, zsh, ksh, tcsh, fish and
nushell on Windows, Linux and macOS (x64 and ARM), inside Ubuntu, Debian, Arch, Fedora, Alpine, openSUSE, Rocky and
Amazon Linux containers, and installs it from the published release on each platform.

## Performance

| | Linux | Windows |
| --- | --- | --- |
| Process start to exit | 0.6 ms | 5.5 ms |
| Time spent in status_cli | 0.07 ms | 0.18 ms |

Most of the Windows figure is the operating system creating the process. State is one small file per session in
`status_cli/` under `XDG_RUNTIME_DIR`, `%LOCALAPPDATA%`, `XDG_CACHE_HOME` or `~/.cache`, read once per refresh,
written only when something changes and removed after seven days.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo llvm-cov --summary-only
```

The code is split by slice, and each slice owns its parsing, rendering and tests:

| Folder | Contents |
|---|---|
| `src/statusline/` | Line segments (`model`, `context`, `quota`, `clock`) and the width-based `layout` |
| `src/statusline/clock/` | Session clock and the process lookup that dates the agy window |
| `src/agy/` | Official agy quota groups from `agy -p /usage`, cached and refreshed in the background |
| `src/claude/` | Claude Code auto-compact window from the environment and settings files |
| `src/codex/` | Codex rollout reader, model window, launch arguments; `wrap/` runs Codex inside a pseudo-terminal |
| `src/usage/` | Usage shared across terminals and the `guard` hook |
| `src/install/` | `setup`, `doctor`, host hooks, the PowerShell `codex` function and `update` |
| `src/shared/` | Host payload, session state, time parsing and telemetry |
| `src/render/` | Colors, gauges and terminal capabilities |
| `src/i18n/` | Labels in every language |

The suite has unit tests beside each module and one integration crate per slice in `tests/`, sharing `tests/common/`:
`statusline` (`cli` rendering, `matrix` with every model, effort and mode, `i18n` with every language, `regression`
with one test per fixed bug), `codex` (`reader`, and `wrap` with Codex inside a real pseudo-terminal), `install`
(`setup`, `update`, and `e2e`, which installs, configures and runs the configured command through the host's shell)
and `usage` (`guard` hooks and their registration). CI runs them on every platform and reports coverage.

Releases are automatic. Every push to `main` that changes `src/`, `Cargo.toml` or `Cargo.lock`
since the last `vX.Y.Z` tag ships the next minor version: `v1.1.0` becomes `v1.2.0`. CI writes that number into
`Cargo.toml` and `Cargo.lock` inside the runner before building, so nothing is committed back. The `version` in
`Cargo.toml` is a floor: raise it by hand for a major or a specific version, and CI uses it when it's higher. Pushes
that only touch docs or CI don't release. Once every test, shell and distro check passes, CI tags the commit,
publishes the binaries with `SHA256SUMS` and installs them on each platform. Local builds report the `Cargo.toml`
version, which can trail the latest release.

## License

[MIT](../LICENSE)

## Error log

Failures that do not stop the line (unreadable settings or caches, broken JSON or TOML, state that could not be saved,
background refreshes and updates that failed, terminal writes in the Codex wrapper, invalid numeric environment
variables) are appended as JSON Lines to `status_cli.log` in the cache folder (`%LOCALAPPDATA%\status_cli` on
Windows, `$XDG_RUNTIME_DIR/status_cli` or `~/.cache/status_cli` elsewhere). Each line has `ts`, `pid`, `version`,
`scope` and `error`. The file and `validation.jsonl` rotate past 4 MiB, keeping `.1` to `.3` (16 MiB per log); each line is written
with a single write so concurrent processes never interleave. Stale `agy-feed-*.json` (1 day), `*.tmp<n>` and
the old `agy-quota-groups.lock` (1 hour) are pruned with the session state. A process does not repeat the same error
twice in a row. Missing optional files (a host that is not installed, a cache not written yet) are expected and not
logged, and neither is a Windows `status_cli.old` that an open session still runs. `status_cli doctor` prints the path and the last five entries. `STATUS_CLI_LOG` is separate: it records every
run with timings and is meant for profiling.

## Colors on light and dark themes

With 24-bit or 256 colors the line sits on its own dark panel with its own light text color, so it reads the same on
light and dark terminal themes; every text color keeps at least 4.5:1 contrast against the panel. With 16 colors there
is no panel and the terminal theme owns the palette, so status_cli only uses colors themes keep readable: the theme's
default foreground for labels and secondary text, bright black for tracks and separators, and green, yellow, red, cyan
and magenta for values. `STATUS_CLI_COLOR=16` forces that mode and `NO_COLOR` drops colors entirely.
