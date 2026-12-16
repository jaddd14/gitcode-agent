# Architecture

One Cargo package exposes a library and executable. `main` resolves config/auth/session state; CLI and TUI share the agent loop. The per-turn model limit is optional, not a hard cap on all traffic. Provider adapters translate canonical requests/events; tools enforce permissions before workspace or external operations. Session and usage stores persist completed turns.

```mermaid
flowchart LR
  Input[CLI or TUI] --> Agent[Agent loop]
  Agent --> Transport[Retrying HTTP transport]
  Transport --> Adapter[Messages / Chat / Responses]
  Adapter --> Agent
  Agent --> Permissions[Permission engine]
  Permissions --> Tools[Native tools]
  Tools --> Agent
  Agent --> Store[Session and usage JSONL]
```

See [development architecture](dev/ARCHITECTURE.md), [providers](providers.md), [permissions](permissions.md), and [known gaps](dev/PROGRESS.md#known-gaps).

## Chat titles

The interactive UI names newly created chats through an independent structured model request. The model is asked for a short noun phrase in the conversation’s primary language. There is no topic vocabulary or word-count filter. The call runs beside the main turn after destination consent and durable prompt storage, with no tools or access to replies, private memory, files or tool results. The input combines the first safe user text and, on a later retry, the new safe user text in a single block of up to 4,096 bytes. Attachments and inputs detected as sensitive are excluded.

The first malformed answer or rejected format can be retried with the same schema; after two failures another input can prompt the third and last attempt. No parallel title attempts run for the same chat. A valid title is written once; a manual `/rename` wins over a late result. Existing chats are not retitled. Unnamed chats may show a safe first prompt preview, or the latest visible one after a graceful exit. This is a picker preview only. A tiny private index points to the durable title record so even a title between two large replies can be read without loading the complete journal. The index is not authoritative, and does not contain any text from the chat.

The title request uses the active provider, with Claude Haiku on the official Anthropic endpoint and the selected chat model on other endpoints. Set `GITCODE_TITLE_MODEL` to another model available on that provider, or `GITCODE_AUTO_TITLE=0` to disable these requests. There is no automatic naming request in noninteractive mode.
