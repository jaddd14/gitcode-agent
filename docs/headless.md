# Headless execution

```bash
gitcode -p 'Summarize src/lib.rs' --output-format stream-json
printf 'Summarize src/lib.rs' | gitcode --output-format json
```

Live stream-JSON can contain `init`, `message_delta`, `thinking_delta`, `tool_use`, and `tool_result` events, followed by `result` on success or `error` if a begun turn fails. Init identifies the real session; the terminal event includes elapsed duration. This is newline-delimited JSON, not one JSON array. Plain `--output-format json` emits only the terminal event for a begun turn. A failed turn exits nonzero; a tool error may still be resolved within a successful turn. See `src/headless.rs` for the event schema.

Stdin is bounded to 8 MiB. Stream-JSON input accepts lines with string `text`, `content`, `prompt`, or `message.content`; arbitrary content-block arrays are unsupported. See also [known gaps](dev/PROGRESS.md#known-gaps).

Completed turns persist and can be resumed with `--resume <id>` or `--continue`. On a reported failure, completed tool results are checkpointed so the session can be resumed; abrupt process termination can still lose in-flight work. See [usage](usage-and-cost.md).
