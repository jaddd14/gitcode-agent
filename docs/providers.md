# Providers

GitCode supports Anthropic Messages, OpenAI Chat Completions, and OpenAI Responses over HTTP/SSE. Run `/provider` to choose a saved profile or add one with the exact base URL, protocol, authentication header, model ID, and a masked token. OpenAI-compatible relay URLs usually include `/v1`; use the API root, not the generation endpoint. For a CLI launch, `--provider NAME` accepts a saved profile or bundled preset. `--base-url` and `--protocol` can override the matching settings for that run.

A profile keeps a credential variable name, not a token. The matching environment variable takes precedence over the same name under `~/.gitcode/credentials/`. An empty `api_key_env` is intentional for a keyless endpoint. Use `/login` without arguments to enter a missing token, `/logout confirm` to remove its saved copy, and `/doctor` (or `gitcode doctor`) to check what the active profile reads. These checks do not contact providers or verify account access. Removing a stored key does not change an environment variable or revoke the key with the provider.

GitCode includes the selected model ID as runtime metadata in the system prompt so the assistant can identify the current selection. The ID identifies the requested route, not the system actually serving it. Unusual IDs remain usable but are not copied into system text.

Model and reasoning support varies by provider. If no effort is selected, GitCode leaves it up to the API. Modern Claude models use adaptive thinking when effort is requested. Anthropic signed thinking and encrypted stateless Responses reasoning items are retained for compatible follow-up calls. GitCode does not surface opaque state in the transcript. Tests use local TCP fixtures rather than live credentials.
