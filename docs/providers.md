# Providers

GitCode supports Anthropic Messages, OpenAI Chat Completions, and OpenAI Responses over HTTP/SSE. Run `/provider` to choose a saved profile or add one with the exact base URL, protocol, authentication header, model ID, and a masked token. OpenAI-compatible relay URLs usually include `/v1`; use the API root, not the generation endpoint. For a CLI launch, `--provider NAME` accepts a saved profile or bundled preset. `--base-url` and `--protocol` can override the matching settings for that run.

A profile keeps a credential variable name, not a token. The matching environment variable takes precedence over the same name under `~/.gitcode/credentials/`. An empty `api_key_env` is intentional for a keyless endpoint. Use `/login` without arguments to enter a missing token, `/logout confirm` to remove its saved copy, and `/doctor` (or `gitcode doctor`) to check what the active profile reads. These checks do not contact providers or verify account access. Removing a stored key does not change an environment variable or revoke the key with the provider.

Reopening a saved chat is local. Before the first prompt or compaction, GitCode
asks before sending its history to a different or unknown provider. Older and
imported sessions have no known provider until you approve the destination. For a
noninteractive `--resume` or `--continue`, use the original provider, start a
new chat, or add `--share-session-history` to explicitly share history with the
currently selected endpoint. The private destination marker stores a fingerprint,
not credentials. Provider-specific reasoning is not carried across a change.

GitCode includes the selected model ID as runtime metadata in the system prompt so the assistant can identify the current selection. The ID identifies the requested route, not the system actually serving it. Unusual IDs remain usable but are not copied into system text.

Model and reasoning support varies by provider. If no effort is selected, GitCode leaves it up to the API. Modern Claude models use adaptive thinking when effort is requested. Anthropic signed thinking and encrypted stateless Responses reasoning items are retained for compatible follow-up calls. GitCode does not surface opaque state in the transcript. Tests use local TCP fixtures rather than live credentials.

## Multiple keys for one provider

A single saved key works unchanged. To add alternatives, edit the existing
`~/.gitcode/credentials/<api_key_env>` file, **not** `config.toml`, and put
one raw key on each line. For example, if the profile's `api_key_env` is
`MY_PROVIDER_KEY`, the file is `~/.gitcode/credentials/MY_PROVIDER_KEY`:

```text
first-key
second-key
third-key
```

Use only credentials authorized for this endpoint and workload. Keep the file
private (mode `0600` on Unix). Blank lines and repeated keys are ignored.
Restart GitCode to reload it. A nonempty environment variable still supplies
**one** key and overrides the whole file; it is never combined with saved
keys. Profiles with the same credential variable share its file. Use a distinct
variable per provider. `/logout confirm` removes the entire saved file.

If a key is rejected or the provider returns an eligible failure, GitCode
finishes the usual retries for that key before silently trying up to five
distinct alternatives for the same request. The last working key is preferred
in memory, without rewriting the file. A general rate limit, invalid request
or interrupted response stream does not trigger a replay on another key.
