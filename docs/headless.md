# Headless execution

```bash
gitcode -p 'Summarize src/lib.rs' --output-format stream-json
printf 'Summarize src/lib.rs' | gitcode --output-format json
```

Live stream-JSON can contain `init`, `message_delta`, `thinking_delta`, `retry_notice`, `response_committed`, `tool_use`, and `tool_result` events, followed by `result` on success or `error` if a begun turn fails. Deltas are provisional: on `retry_notice`, discard the current response draft and any provisional thinking; on `response_committed`, replace that draft with the event's validated `text`, then begin a new draft for subsequent deltas. Earlier committed responses are not affected. Init identifies the real session; the terminal event includes elapsed duration. This is newline-delimited JSON, not one JSON array. Plain `--output-format json` emits only the terminal event for a begun turn. A failed turn exits nonzero; a tool error may still be resolved within a successful turn. See `src/headless.rs` for the event schema.

Stdin is bounded to 8 MiB. Stream-JSON input accepts lines with string `text`, `content`, `prompt`, or `message.content`; arbitrary content-block arrays are unsupported. See also [known gaps](dev/PROGRESS.md#known-gaps).

Safe checkpoints are saved while work proceeds and can be reopened with `--resume <id>` or `--continue`. On Unix SIGINT, SIGTERM, or SIGHUP, GitCode stops starting new work, preserves the recoverable transcript, stops owned tools, then exits with the signal status. If stdout is closed, the active turn stops without discarding completed results. An uncatchable stop can still lose an unfinished batch, and cancellation does not undo operations that already changed files. See [usage](usage-and-cost.md).
