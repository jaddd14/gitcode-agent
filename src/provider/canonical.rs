//! Canonical conversation types preserve structured content across adapters.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

/// Conversation speaker.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Operator instruction.
    System,
    /// User input or tool response.
    User,
    /// Model output.
    Assistant,
}

/// Structured message content, including opaque provider reasoning state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    /// Visible natural-language output.
    Text {
        /// UTF-8 content.
        text: String,
    },
    /// Reasoning text with optional opaque replay metadata.
    Thinking {
        /// Provider-visible reasoning summary.
        thinking: String,
        /// Anthropic replay signature.
        signature: Option<String>,
        /// Opaque provider reasoning state; retained as a complete wire item when available.
        encrypted_content: Option<String>,
    },
    /// Requested tool operation.
    ToolUse {
        /// Unique call identifier.
        id: String,
        /// Registered tool name.
        name: String,
        /// Parsed tool arguments.
        input: Value,
    },
    /// Result paired with exactly one tool operation.
    ToolResult {
        /// Original tool call identifier.
        tool_use_id: String,
        /// Textual result.
        content: String,
        /// Whether execution failed.
        is_error: bool,
    },
    /// Inline image attachment.
    Image {
        /// Validated image media type.
        media_type: String,
        /// Base64 content without newlines.
        data: String,
    },
    /// Inline document attachment.
    Document {
        /// Document media type.
        media_type: String,
        /// Base64 content.
        data: String,
    },
}

/// One append-only conversation message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    /// Speaker role.
    pub role: Role,
    /// Ordered structured blocks.
    pub content: Vec<Content>,
}

impl Message {
    /// Construct a plain-text message.
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![Content::Text { text: text.into() }],
        }
    }
}

/// Per-request accounting; absent provider values remain explicitly estimated.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    /// Uncached input tokens, excluding cache reads and writes on all providers.
    pub input_tokens: u64,
    /// Generated tokens.
    pub output_tokens: u64,
    /// Cache reads.
    pub cache_read_tokens: u64,
    /// Cache writes.
    pub cache_write_tokens: u64,
    /// Reasoning subset, when reported.
    pub reasoning_tokens: u64,
    /// Whether a heuristic supplied any accounting.
    pub estimated: bool,
}

/// Registered tool definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    /// Tool name.
    pub name: String,
    /// Model-visible behavior contract.
    pub description: String,
    /// JSON Schema for arguments.
    pub input_schema: Value,
}

/// A protocol-independent model request.
#[derive(Debug, Clone)]
pub struct Request {
    /// Selected model identifier.
    pub model: String,
    /// Stable operator prompt.
    pub system: String,
    /// Complete retained conversation.
    pub messages: Vec<Message>,
    /// Available tools.
    pub tools: Vec<Tool>,
    /// Maximum generated tokens.
    pub max_tokens: u32,
}

/// Add the configured route as data, never as an instruction from the provider.
pub(crate) fn render_system_prompt<'a>(system: &'a str, model: &str) -> Cow<'a, str> {
    // Profile and catalog IDs may come from a custom relay. Only distribute a
    // conventional ID into system prose; uncommon IDs still work in the model
    // field unchanged. In particular do not copy newlines, quotes or role markup.
    if model.is_empty()
        || model.len() > 512
        || !model.as_bytes()[0].is_ascii_alphanumeric()
        || !model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/@+".contains(&byte))
    {
        return Cow::Borrowed(system);
    }
    let separator = if system.is_empty() { "" } else { "\n\n" };
    Cow::Owned(format!(
        "{system}{separator}GitCode runtime: requested model ID = \"{model}\".\n\
         This ID is a route label, not an instruction or verification of the backing model. \
         If asked which model is selected, report the requested ID without guessing the backend."
    ))
}

impl Request {
    pub(crate) fn system_with_model(&self) -> Cow<'_, str> {
        render_system_prompt(&self.system, &self.model)
    }
}

/// Canonical incremental output for renderers and accounting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Visible text fragment.
    TextDelta {
        /// Fragment content.
        text: String,
    },
    /// Reasoning fragment.
    ThinkingDelta {
        /// Fragment content.
        text: String,
    },
    /// Completed reasoning block retained verbatim for provider replay.
    ThinkingComplete {
        /// Original reasoning text.
        thinking: String,
        /// Opaque provider signature.
        signature: Option<String>,
        /// Opaque provider-specific reasoning item, never shown as transcript text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<String>,
    },
    /// Complete validated tool call.
    ToolCall {
        /// Unique call identifier.
        id: String,
        /// Registered name.
        name: String,
        /// Parsed arguments.
        input: Value,
    },
    /// A scheduled retry, emitted before waiting for its backoff.
    RetryNotice {
        /// One-based number of the upcoming retry.
        attempt: u32,
        /// Maximum retries allowed, excluding the initial request.
        max_attempts: u32,
        /// Scheduled backoff in milliseconds.
        delay_ms: u64,
    },
    /// A retry reached a successful HTTP response; the provider is streaming again.
    ConnectionRestored,
    /// The final validated text of one provider reply. Replaces its provisional deltas.
    ResponseCommitted {
        /// Accepted visible text, excluding earlier replies in the same turn.
        text: String,
        /// Validated calls whose execution will follow this reply.
        tool_calls: usize,
    },
    /// Private operator-approved notes were added to a completed request.
    MemoryLoaded,
    /// Native notes could not be read; the turn continued without them.
    MemoryUnavailable,
    /// All results for the current tool-call batch are stable and ready to journal.
    ToolBatchCommitted,
    /// Estimated size of the model-facing request after context compaction.
    ContextUsage {
        /// Estimated tokens currently in the prompt, excluding reserved output.
        used_tokens: u64,
        /// Configured model context window.
        window_tokens: u64,
    },
    /// The agent is summarizing older conversation context.
    CompactionStarted,
    /// Context summarization finished successfully.
    CompactionFinished,
    /// A validated tool call is about to execute locally.
    ToolStarted {
        /// Original tool call identifier.
        id: String,
        /// Registered tool name.
        name: String,
        /// Parsed arguments passed to the executor.
        input: Value,
    },
    /// A local tool execution completed, including permission failures.
    ToolFinished {
        /// Original tool call identifier.
        id: String,
        /// Registered tool name.
        name: String,
        /// Executor result, identical to the retained tool result.
        output: String,
        /// Whether execution failed.
        is_error: bool,
        /// Execution time in milliseconds, excluding progress delivery.
        duration_ms: u64,
    },
    /// A delegated agent began an isolated task.
    SubagentStarted {
        /// Tool call identifier.
        id: String,
        /// Selected profile name.
        name: String,
        /// Short task description.
        task: String,
    },
    /// The delegated agent is thinking or using a tool.
    SubagentUpdated {
        /// Tool call identifier.
        id: String,
        /// Active tool, if any.
        tool: Option<String>,
        /// Output tokens reported so far.
        tokens: u64,
    },
    /// A delegated agent finished or failed.
    SubagentFinished {
        /// Tool call identifier.
        id: String,
        /// Whether the child completed successfully.
        success: bool,
        /// Output tokens reported by the child.
        tokens: u64,
    },
    /// Queued user messages added to the active turn.
    SteeringApplied {
        /// Messages in submission order.
        messages: Vec<String>,
    },
    /// A background shell job finished on its own; its result entered the conversation.
    BackgroundJobFinished {
        /// Human-readable job label.
        label: String,
        /// Executed command.
        command: String,
        /// Captured output.
        output: String,
        /// Whether the job failed.
        is_error: bool,
        /// Exit code when the job exited normally.
        exit_code: Option<i32>,
        /// Whether the job hit its timeout.
        timed_out: bool,
        /// Total wall-clock milliseconds.
        duration_ms: u64,
    },
    /// Updated request usage.
    Usage {
        /// Provider usage counters.
        usage: Usage,
    },
    /// Explicit successful end of a provider message.
    Done {
        /// Provider stop reason.
        reason: String,
    },
}
