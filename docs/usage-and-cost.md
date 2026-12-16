# Usage and cost

CLI and TUI record validated per-request token usage, elapsed time and output tokens/second in a private JSONL ledger after completed turns. Each entry identifies the model requested and whether it ran in the main agent or a named subagent profile. TUI counters update during streaming. `/usage` and `/cost` read the ledger; `gitcode usage --json` exposes a summary.

The CLI's text report uses the latest recorded session in the current workspace, when available. `gitcode usage --session <id> --period 7d --json` filters to a real session and period; also available are `today`, `30d`, `all`, and the Unix millisecond lower bound `--since`. Periods use UTC calendar days. With no filters, JSON still emits all-time totals for the ledger.

The borderless `/usage` panel is read-only: use Tab or the left/right arrows to change the period, `t` to switch the chart, the up/down arrows or Page Up/Page Down to scroll, and Escape to close it.

Provider/model pricing is not automatically known: cost is represented as unknown, not zero. Requests with a USD budget fail before network access if pricing cannot be enforced. Failed/interrupted requests are not fully captured in the ledger yet.

See [headless](headless.md) and [Known gaps](dev/PROGRESS.md#known-gaps).
