# Built-in slash commands

The dispatcher renders bounded cards, not interactive pickers unless noted below. Descriptions describe actual local behavior, not the full M18 target. The /compact command calls the configured model; the remaining dispatcher actions do not. Unsupported arguments are rejected rather than silently ignored. Changes to model, limits, and permission rules are process-local and are not saved to configuration.

| Command | Accepted arguments | Current UI and behavior |
|---|---|---|
| `/help` | None | Grouped command card and keyboard reference. |
| `/clear` | None | Clears in-memory messages; saved journals remain. |
| `/new` | None | Alias for `/clear`, not a new persistent session. |
| `/compact` | Optional focus | Generates a resumable model checkpoint while preserving the full journal. |
| `/config` | `[model <id>\|max_turns <nonnegative integer>]` | Settings table; max_turns 0 means unlimited. Other displayed settings are read-only. |
| `/model` | `[model-id]` | Opens the active provider's model picker or accepts an exact model ID. Available models depend on the configured endpoint. |
| `/effort` | `[default\|low\|medium\|high\|xhigh\|max]` | Select reasoning effort in the TUI or specify it directly; defaults to the provider's own setting and remembers explicit choices per model. Model/provider support varies. |
| `/provider` | None | Select a saved profile or add an endpoint, protocol, authentication header, model and masked token. |
| `/usage` | None | Interactive period tabs and chart toggle in the TUI app; dispatcher returns a static card. See limitations below. |
| `/cost` | None | Current status counters and estimated cost; no top-model ranking. |
| `/status` | None | Model, permission, workspace, branch, message count and counters table. |
| `/context` | None | Approximate text-based token table and aggregate bar, assuming an explicitly labeled 200k window. Not a measured model window or stacked bar. |
| `/import` | `[path]` | Import a Claude Code or Codex JSONL session. Choose Claude Code or Codex to import all discovered sessions from all projects, or enter a path; existing imports are skipped and source titles are preserved where available; imported conversations appear in `/resume`. Text, tool calls/results, available reasoning, inline images and PDFs become portable context (attachment support depends on the model); the complete original journal is saved in a private `.source` file beside the session, including attachments and provider-specific state. Source files are limited to 128 MiB and converted sessions to 16 MiB. |
| `/resume` | `[session-id]` | Interactive scrollable project session picker with search by title, branch, or ID; or open an ID directly. Loads the messages and switches the active journal so new turns are saved to that session. Invalid IDs preserve the current session. Counters and workspace files are not restored. |
| `/rewind` | `[message-index]` | Lists recent messages or forks the conversation before a zero-based index. The original conversation stays available in `/resume`. Cuts between tool calls and results are rejected, and workspace files are not changed. |
| `/plan` | `[task]` | Enables read-only permission mode. Task text is displayed, not submitted for execution. |
| `/permissions` | `[allow\|ask\|deny Tool(pattern)]` | Rule counts/list and process-local additions. No deletion/editor/persistence. |
| `/agents` | None | Profile table, not a launch/detail picker. |
| `/mcp` | None | Configured server/transport table; not live connection health or tool counts. |
| `/init` | None | Creates missing `GITCODE.md` using the shared Write executor, including path checks, permission rules, PLAN prohibition and read guards. Existing files are not overwritten. An Ask decision is reported, not auto-approved; no inline approval flow is wired. |
| `/review` | None | `git status --short --branch` summary only; no code review. |
| `/diff` | None | Separate staged and unstaged previews, up to 18 lines each, with a truncation notice when content is omitted. Untracked paths are listed by `/review`. |
| `/commit` | `[draft-message]` | Readiness/status and draft only. Never stages or commits. |
| `/memory` | None | First 14 lines of workspace `GITCODE.md`; not a memory editor. |
| `/doctor` | None | Check local platform, settings and the active profile's credential source. Does not contact the provider. |
| `/theme` | None | Current palette and compatibility reference; no theme switching. |
| `/vim` | None | Explicitly reports that Vim mode is unavailable; shows actual editor shortcuts. |
| `/export` | `[relative-path.json]` | Serializes messages through shared Write permission/path/read guards. Without path shows usage. Ask is not auto-approved. |
| `/copy` | None | On an interactive Windows terminal, copies the last assistant text through a fixed PowerShell clipboard script with UTF-8 stdin and a five-second timeout. Success toast follows only a successful native exit. Redirected/non-Windows/unavailable clipboards retain an honest failure card and `/export` alternative. |
| `/hooks` | None | Supported-event reference, not a configured-hook viewer/editor. |
| `/skills` | None | Discovery list, not a detail/execute picker. |
| `/add-dir` | `[path]` | Add an explicitly authorized workspace directory for the current session. |
| `/login` | None | Open masked input to save and use a missing credential for the active profile. Do not pass a token as an argument. |
| `/logout` | Optional `confirm` | Remove the active profile's saved credential after confirmation. Does not unset environment variables or revoke provider-side keys. |
| `/terminal-setup` | None | Shortcut reference; does not modify terminal configuration. |
| `/exit` | None | App intercepts exact `/exit` and exits; direct dispatcher call returns a farewell card. |

## Verification

`cargo test --test command_actions` exercises commands offline with temporary HOME/workspace directories and a non-serving localhost provider URL. It checks permission rejection and accepted writes, context restore/failure preservation, honest clipboard/commit/Vim responses, config validation, exports and card cell bounds at widths 60/80/120. It does not contact a provider or use the operator's real `~/.gitcode`. The width checks execute command handlers, not synthetic frames, but are not per-command golden snapshots.


The command surface continues to evolve. The running application’s `/help` and individual guides are the authoritative descriptions of current behavior.
