# Changelog

All notable changes are documented here. This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [5.1.0]

### Platform support

- Linux x86-64 and ARM64, and Windows x64 (including on Windows ARM64 through x64 emulation). macOS remains unsupported.

### Compatibility

- 5.1.0 reads older conversation journals. 5.0.0 cannot read new atomic batch records written by 5.1.0; back up your session data before upgrading if you may need to roll back.

### Added

- Allow one key per line in a provider credential file. After normal retries, eligible failures can silently switch to up to five other keys for the same provider. Single-key use is unchanged.
- Name new interactive chats in the background using a separate model request. The picker previews unnamed chats without inventing a title. Use `/rename` to set a manual name. Existing titles stay unchanged.

### Fixed

- Install from GitHub Releases when the mirror archive is unavailable. The installer uses the same release and still refuses an incorrect SHA-256 checksum.

## [5.0.0] - 2026-12-14

### Platform support

- This release ships for Linux x86-64 and ARM64, and Windows x64 (also usable on Windows ARM64 through x64 emulation). macOS builds and automatic updates are not available for 5.0.0.

### Terminal polish

- Place one quiet mixed tool receipt before the related response. Keep full commands and results in the expandable transcript; show elapsed time after completed responses.
- Refine response Markdown, settings and the fixed activity row in Rose and Black without moving the input prompt. The English interface keeps model replies in the conversation language.

### Added

- Compact Ray startup header, a neutral Black theme, and a theme picker which fits a 24-line terminal.
- Grouped activity in the main chat and an expandable, scrollable Ctrl+O transcript with the detailed tool results.
- JSONL tool-start, tool-result and terminal-error events for headless use.
- Explicit private project and account memory controls. New sessions get descriptive titles without changing existing titles.

### Fixed

- Preserve accepted response text on screen, in history and after reconnect; do not retain discarded text after a transient provider retry. Keep activity and retry status in a fixed row, follow the last answer on demand, and retain the scroll position while reading earlier messages.
- Persist tool outcomes and prompts in order. Keep shell commands in the foreground by default and let Ctrl+G detach the same running command by job ID without making an automatic model request. Preserve complete requests through compaction and interruption.
- Keep provider profile, model, authentication and usage attribution consistent. Report credential sources without revealing secrets, handle no-key local providers, and use supported reasoning and message formats.
- Show both staged and unstaged changes in Git previews. Report exact edits, truncation and command failures, and use the correct time windows in the text usage report.
- Keep live command previews steady while the provider is quiet and group rapid calls before the next response.
- Ask before sending an existing conversation to another provider. Refresh the header after model changes and support pasting into model search.
- Keep healthy conversations available in `/resume` and `--continue` when another saved chat is damaged.
- On Unix, stop the foreground shell on termination and preserve completed tool results without replaying interrupted commands on resume.
- Verify Linux release binaries against glibc 2.34 before packaging. Run native terminal disconnect and reattachment checks as part of Linux release verification.
- Include the active model route in requests across all three provider protocols.
- Update serde_json to 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650, and RUSTSEC-2026-0659.

## [0.4.8] - 2026-11-25

### Fixed

- Update the `url` dependency to address RUSTSEC-2026-0592.
- Isolate terminal guard tests that share the process-wide panic handler, preventing intermittent macOS CI failures.
- Wait for interrupted processes to release their files during the Windows integration test cleanup.
- Set accepted mock provider sockets to blocking mode to prevent intermittent Windows test failures.
- Remove the left border from submitted user messages so it does not appear when selecting and copying text.
- Avoid rebuilding a completed selection on every chat redraw and scroll, reducing work for long selections in large conversations.
- Copy selections only after releasing the mouse button; show the copy notice in the existing status row to keep the chat stationary.
- Accept bracketed paste in both the provider base URL and token fields, including complete URLs pasted over the default scheme.

### Added

- `scroll_animation` configuration option (default `false`). Immediate scrolling remains the default; set it to `true` for animated mouse-wheel scrolling.

## [0.4.4] - 2026-11-17

### Added

- Interactive `/provider` picker and setup flow matching `/effort`: choose from saved provider profiles or select adding a new one at the top, enter a base URL, choose API key or Bearer token authentication, and enter the token with masked input (saved securely under `~/.gitcode/credentials/`).
- `auto_compact` configuration option (default `true`) to disable automatic context compaction when desired.
- `mouse_scroll_speed` configuration option (default `3`) along with Codex-style keyboard history paging (`PageUp`/`PageDown`, `Shift+Up`/`Shift+Down`, `Shift+End`) and immediate scroll steps without per-frame lag.
- Automatic session title assignment from the opening prompt so `/resume` lists meaningful chat titles.

### Fixed

- Slash commands typed while a model turn is streaming are executed immediately upon submission instead of staying queued until manual cancellation.
- Permission approval picker (`approval_picker`) reliably accepts `Enter` on allow and similar-command scopes and ignores unintended input cleanly.
- Styled retry notices (`▲ Переподключаюсь · попытка 1/3 · через Nс`) with 1-based attempt numbering and non-zero countdowns (`>= 1с`).
- Live turn visibility and terminal geometry synchronization after tmux/SSH disconnect and reconnect, plus bounded session persistence avoiding `[exited]` crashes on large chats.

## [0.4.3] - 2026-11-16

### Fixed

- Native file tools allow paths outside the workspace and sensitive filenames in every permission mode. The built-in directory and sensitive-filename denylist is gone, so reading or editing a path outside the project no longer needs a mode switch. Explicit user deny/ask/allow rules outside bypass mode, default edit approval, Plan read-only enforcement, read-before-write, stale-content checks and OS permissions are unchanged.
- `Glob` honours search paths outside the workspace instead of confining matches to the project directory, matching the wider path access the other file tools now have.

## [0.4.2] - 2026-11-15

### Fixed

- Shell commands run in independent sessions, wait ten seconds by default, and continue as named background tasks if still running. Completion wakes the idle interface without relying on a timing-sensitive status update. Shell state such as `cd` and `export` no longer persists between calls.
- Parallel read and search results are displayed alongside their respective calls, and Grep's optional path restricts the actual search to that workspace file or directory.
- Bypass mode now bypasses deny rules and the built-in sensitive-path block for native tools and shell commands, as its name promises. Workspace boundaries and editing consistency checks still apply.

## [0.4.1] - 2026-11-16

### Added

- Startup update banner. When a newer release is published, `gitcode` opens with a picker modelled on Codex: a bold `Update available · current → latest` headline, a dim release-notes link, and three choices — run the verified self-update now, skip this time, or skip until the next version. The published version is cached in `~/.gitcode/version.json` and refreshed in the background every 20 hours, so a slow or unreachable network never delays the first frame and the banner that is shown always comes from a completed lookup. A skipped version stays hidden until something newer appears.

## [0.4.0] - 2026-11-16

### Changed

- Permission mode switches now take effect immediately, including in the middle of a running turn. The engine keeps the mode in shared state, so a turn that started in `default` or `plan` stops asking for approval as soon as `bypass` is confirmed instead of waiting for the turn to finish.
- Background commands report their result by themselves. `BashOutput` is gone: a command that outlives `yield_time_ms` becomes a named task (`cargo-build-1`, `npm-test-2`) and its output is appended to the conversation as soon as it exits, both during a turn and while the session idles, so the model continues instead of polling. `KillShell` accepts the label.
- The session journal is updated while a turn is running: the operator prompt is written before the model runs and completed steps are flushed as tools finish. Reopening a chat after a dropped connection shows the current history immediately.
- `/resume` starts a clean transcript instead of appending under the previous one.

### Fixed

- Context grows much slower. Requests now send a trimmed projection where older tool results keep only a bounded prefix, and compaction occupancy is measured the same way the status bar measures it. Full history remains in the session and in `/transcript`.

## [0.3.3] - 2026-11-15

### Added

- `UserPromptSubmit`, `Stop`, `SubagentStop` and `PreCompact` lifecycle hooks now dispatch in interactive and headless sessions, including subagent turns. Their `additionalContext` is appended to the conversation as a `[Hook context]` message. `SessionStart`, `SessionEnd` and `Notification` remain rejected at configuration load rather than silently ignored.
- MCP clients expose `resources/list`, `resources/read`, `prompts/list` and `prompts/get` on both the stdio and HTTP transports, with bounded list sizes, truncated text and placeholder substitution for binary contents.
- Extended thinking is requested for Anthropic when a reasoning effort is configured; the budget is derived from effort and kept below `max_tokens`.

### Fixed

- Prompt caching now actually applies. Anthropic ignores a top-level `cache_control`, so the markers moved onto the operator prompt block and the trailing conversation blocks, which is where the Messages API reads them. Caching also no longer requires the official Anthropic host, so Anthropic-compatible relays benefit too.
- Removed the unused official-host tracking that the previous cache heuristic required.

## [0.3.2] - 2026-11-14

### Fixed

- Context summarization sends the whole older history in one request instead of 15–47 sequential chunked requests, matching OpenCode 2.2.6. Provider "too long" and "payload too large" rejections now shrink the transcript and retry instead of failing, and a failed summary keeps the existing checkpoint.
- A turn that reaches the output token limit is continued from the cut-off point (up to three times) instead of failing with `provider turn stopped without completion: max_tokens`.
- The per-request timeout now bounds each attempt rather than the whole retry loop, so a slow generation is retried instead of ending the turn.
- `provider.max_tokens` is configurable and defaults to 32,000, which stops long answers from being truncated mid-sentence.
- Completing a truncated answer collects its whole text rather than only the last part.

## [0.3.1] - 2026-11-14

### Added

- Automatic context summaries with retained session history, attachments and a live progress indicator.
- Windows session persistence through an installed psmux.
- Session import and a token-sized recent context tail for compaction.
- Remember the selected model per provider across launches and new sessions.

### Fixed

- Hardened project configuration, command completion, session recovery and interactive approvals.
- Deny common credential paths in native file tools and redact common credential forms in diagnostic logs.
- Update the README to describe current functionality, setup and security boundaries.
- Hide empty sessions from resume and continue, while retaining their journals.
- Close table borders, shorten long tool-call previews, and prevent stale mouse selections.
- Recognize current psmux version output on Windows.

## [0.3.0] - 2026-11-09

### Added

- Native Windows platform boundaries, shell selection, process-tree Job Objects, native home paths and credential ACL hardening.
- Checksum-verified per-user installers, bounded self-update and source revision in version output.
- Three-platform CI and native installer smoke workflows; Windows availability remains pending their successful execution.
- Distribution assembly and static-hosting deployment instructions. The custom-domain installer endpoint is not enabled yet.

## [0.2.2] - 2026-11-12

### Fixed

- Tool calls whose arguments arrive as several complete JSON objects in one streamed block are now expanded into separate calls instead of failing with `invalid tool argument JSON`; the silent whole-request retry that masked the lost call is gone.
- A held mouse selection keeps extending while the wheel scrolls the conversation, including the automatic edge scroll at the top and bottom of the viewport.
- The slash-command popup stays closed for pasted text, paths, multi-line input and commands with arguments.
- `2>/dev/null`, `>/dev/null` and `2>&1` pass the conservative Bash splitter; every other redirect still fails closed.
- Runs of blank lines between blocks collapse into a single separator, so model-emitted extra newlines no longer open wide gaps in the transcript.

### Changed

- Model guidance now asks for one short sentence before the first tool call and at direction changes, and for an outcome-first final message.
- Startup header lists a shorter command set, two releases, and a smaller emblem shifted left so it is not clipped on narrow terminals.

## [0.2.1] - 2026-11-08

### Fixed

- Unified terminal chrome around a muted rose hue with HSL-derived accents; removed gray metadata and purple chrome.
- Closed header edges, padded footer tips, shared frame-title indentation, and a chevron that replaces the first prompt-row border.
- Added a live `/theme` picker with four rose presets and soft/pure white text, preserving existing user configuration on save.
- Corrected terminal escape stripping and added cell-level palette regressions; preserved the original intro colors and timing.

## [0.2.0] - 2026-11-08

### Added

- Reusable terminal widget library (`Frame`, `Chip`, `Keycap`, `KeyHints`, `ProgressBar`, `Table`, `Tabs`, `BarChart`, `vertical_bar_chart`, `Sparkline`, `List`, `Spinner`, `Card`, `Divider`, `Toast`) with Unicode/ASCII fallback and snapshot coverage across widths 50–200.
- Framed startup header block (`✿ gitcode 0.2.0`) pairing the pixel sakura mascot with aligned Russian metadata (`Модель`, `Провайдер`, `Режим`, `Папка`, `Ветка`), changelog highlights (`Новое`), and contextual tips.
- Framed multiline prompt box (`gitcode (•ᴗ•) ~`) with mode chip footer (`DEFAULT · shift+tab`), contextual keycap hint line, and up to 12 visible input rows before internal scrolling.
- Instant synchronous `/` slash-command popup (`Команды`) directly above the prompt box with category chips, fuzzy/prefix filtering, and `↑`/`↓`/`Tab`/`Enter`/`Esc` keyboard navigation.
- Structured `Card` output for all 34 built-in slash commands (`docs/dev/COMMANDS.md`), including the interactive 5-tab `/usage` panel (`Сессия · Сегодня · 7 дней · 30 дней · Всё время`) with `По моделям` and `По агентам` tables, 14-day bar chart, and rate-limit summary.
- Segmented two-zone status bar on the panel background strip with live token counters, cache totals, throughput, Rotating Russian busy activity line (`✻ Колдую…`), in-place retry notice (`▲ Лимит запросов…`), and context progress bar.
- Native `aarch64-unknown-linux-gnu` release build target in the deployment pipeline.

## [0.1.0] - 2026-11-08

### Added

- Terminal coding agent with Anthropic Messages, OpenAI Chat Completions and Responses HTTP/SSE adapters.
- Bounded model/tool loop, native workspace read/search/edit tools and persistent shell sessions.
- Unicode terminal input, incremental Markdown and cumulative live token counters.
- JSONL conversation persistence, resume/continue and hierarchical project memory.
- Headless execution with live JSON deltas and validated-request usage records.
- Local TCP mock acceptance tests, retry/cancellation checks and repository quality gate.

### Known limitations

- Permission prompts, OS sandboxing, complete slash commands and several advanced integrations remain unfinished; see `docs/dev/PROGRESS.md`.
- Initial release verified with Linux/macOS CI, Security and successful staging/release deployments; documented feature gaps remain.
