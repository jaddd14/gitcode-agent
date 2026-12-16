//! Native read-only workspace tools with bounded output and permission checks.

/// Guarded, atomic workspace editing primitives.
pub mod editing;
/// Persistent non-interactive Bash sessions and permission checks.
pub mod shell;
mod shell_jobs;

pub(crate) use shell_jobs::BackgroundResults;
pub use shell_jobs::{BackgroundCompletion, ForegroundShellControl};

use crate::{
    perm::{Decision, Engine},
    provider::canonical::Tool,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Read as _,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Workspace tool executor, including read-before-edit state for later mutations.
pub struct Tools {
    /// Effective permission policy.
    pub permissions: Engine,
    /// Bounded fingerprints used by the read-before-edit guard.
    pub read_state: editing::ReadState,
    jobs: shell_jobs::Jobs,
    memory: Option<crate::memory::Memory>,
    todos: crate::agent::agency::TodoList,
    approved_shell_prefixes: Vec<String>,
    shell_selection: String,
    wait_for_shell_completion: bool,
    hooks: Vec<crate::extensibility::HookRule>,
    mcp_stdio: BTreeMap<String, (crate::mcp::McpServerConfig, crate::mcp::StdioMcpSession)>,
}

pub(crate) struct PreparedMcpCall {
    server: String,
    tool: String,
    resource: String,
    arguments: Value,
    configuration: crate::mcp::McpServerConfig,
}

impl PreparedMcpCall {
    pub(crate) fn approval_target(&self) -> Result<String, String> {
        self.configuration.approval_target()
    }
}

const DEFAULT_SHELL_TIMEOUT_SECONDS: u64 = 600;
const MAX_SHELL_TIMEOUT_SECONDS: u64 = 86_400;
const MAX_JOB_WAIT_MS: u64 = 30_000;

impl Tools {
    /// Create a tool executor at a canonical workspace root.
    pub fn new(permissions: Engine) -> Self {
        Self {
            permissions,
            read_state: editing::ReadState::new(),
            jobs: shell_jobs::Jobs::default(),
            memory: None,
            todos: crate::agent::agency::TodoList::new(),
            approved_shell_prefixes: Vec::new(),
            shell_selection: "auto".into(),
            wait_for_shell_completion: false,
            hooks: Vec::new(),
            mcp_stdio: BTreeMap::new(),
        }
    }

    /// Attach the native operator-approved memory store.
    pub fn set_memory(&mut self, memory: crate::memory::Memory) {
        self.memory = Some(memory);
    }

    /// Native memory for this workspace, if initialized.
    pub fn memory(&self) -> Option<&crate::memory::Memory> {
        self.memory.as_ref()
    }

    pub(crate) fn add_memory_secret(&mut self, secret: crate::credentials::Secret) {
        if let Some(memory) = &mut self.memory {
            memory.add_secret(secret);
        }
    }

    /// Configure explicitly trusted lifecycle hooks.
    pub fn set_hooks(&mut self, hooks: Vec<crate::extensibility::HookRule>) {
        self.hooks = hooks;
    }

    /// Hooks configured for this executor.
    pub fn hooks(&self) -> &[crate::extensibility::HookRule] {
        &self.hooks
    }

    /// Local control for moving the running foreground shell into the background.
    pub fn foreground_shell_control(&self) -> ForegroundShellControl {
        self.jobs.control()
    }

    /// Shared completion handles for reporting active background jobs.
    pub fn background_handles(&self) -> Arc<Mutex<Vec<tokio::task::AbortHandle>>> {
        self.jobs.handles()
    }

    /// Wake the interactive loop when a local result is ready.
    pub fn completion_notify(&self) -> Arc<tokio::sync::Notify> {
        self.jobs.completion_notify()
    }

    pub(crate) fn background_results(&self) -> BackgroundResults {
        self.jobs.background_results()
    }

    /// Set which conversation owns new background work and can query its results.
    pub(crate) fn set_background_owner(&mut self, owner: Option<&str>) {
        self.read_state.clear();
        self.jobs.set_owner(owner);
    }

    /// Take local completion notices for the active session only.
    pub fn take_completed(&self) -> Vec<BackgroundCompletion> {
        self.jobs.take_completed(true)
    }

    /// Take local completion notices belonging to other sessions.
    #[cfg(all(test, unix))]
    pub(crate) fn take_inactive_completed(&self) -> Vec<BackgroundCompletion> {
        self.jobs.take_completed(false)
    }

    /// Stop owned background jobs before releasing their workspace.
    pub async fn shutdown(&mut self) -> Result<(), String> {
        for (_, (_, session)) in std::mem::take(&mut self.mcp_stdio) {
            session.close().await;
        }
        self.jobs.shutdown().await
    }

    /// Create a tool executor with an explicitly validated native shell selection.
    pub fn with_shell(permissions: Engine, selection: &str) -> Result<Self, String> {
        crate::platform::detect_shell(selection)?;
        let mut tools = Self::new(permissions);
        tools.shell_selection = selection.into();
        Ok(tools)
    }

    /// Active interpreter information for system prompts and tool descriptions.
    pub fn shell(&self) -> Result<crate::platform::Shell, String> {
        crate::platform::detect_shell(&self.shell_selection)
    }

    /// Stable tool schemas used by all provider adapters.
    pub fn definitions() -> Vec<Tool> {
        vec![
            tool("Agent", "Delegate an independent, clearly scoped task to a specialized subagent. Multiple independent Agent calls run concurrently. The subagent has its own context and returns its findings. Available types: explore (read-only research), plan (read-only planning), general-purpose (research and coding), plus configured custom agents. Provide all necessary context in prompt. Use only when delegation is useful.", json!({"description":{"type":"string","description":"Short task title"},"prompt":{"type":"string","description":"Self-contained task and relevant context"},"subagent_type":{"type":"string","description":"Agent profile name"}}), &["description","prompt","subagent_type"]),
            tool("McpCall", "Call an explicitly configured MCP server tool; execution permission is required.", json!({"server":{"type":"string"},"tool":{"type":"string"},"arguments":{"type":"object"}}), &["server","tool","arguments"]),
            tool("WebFetch", "Fetch an explicitly authorized HTTP URL as untrusted text; network permission is required.", json!({"url":{"type":"string"}}), &["url"]),
            tool("Skill", "Load an installed skill by its registered name; its content does not override permission policy.", json!({"name":{"type":"string"}}), &["name"]),
            tool("TodoWrite", "Replace the task list with current progress.", json!({"todos":{"type":"array","items":{"type":"object","properties":{"content":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","completed"]},"activeForm":{"type":"string"}},"required":["content","status"]}}}), &["todos"]),
            tool("Write", "Atomically write text at any filesystem path. Existing files must be read first; approval is required.", json!({"path":{"type":"string"},"content":{"type":"string"}}), &["path","content"]),
            tool("Edit", "Replace exact unique text in a previously read file.", json!({"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}}), &["path","old_string","new_string"]),
            tool("MultiEdit", "Apply an ordered atomic batch of exact replacements to one previously read file.", json!({"path":{"type":"string"},"edits":{"type":"array","items":{"type":"object","properties":{"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["old_string","new_string"],"additionalProperties":false}}}), &["path","edits"]),
            tool("NotebookEdit", "Edit a previously read notebook cell, preserving notebook metadata.", json!({"path":{"type":"string"},"cell_id":{"type":"string"},"cell_number":{"type":"integer","minimum":0},"edit_mode":{"type":"string","enum":["replace","insert","delete"]},"cell_type":{"type":"string","enum":["code","markdown","raw"]},"new_source":{"type":"string"}}), &["path","edit_mode"]),
            tool("apply_patch", "Apply a Codex Begin Patch / End Patch document. Read existing files first.", json!({"patch":{"type":"string"}}), &["patch"]),
            tool(
                "Read",
                "Read an existing text file at any filesystem path with numbered lines. Read before editing.",
                json!({"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1}}),
                &["path"],
            ),
            tool(
                "LS",
                "List any existing filesystem directory.",
                json!({"path":{"type":"string"}}),
                &["path"],
            ),
            tool(
                "Glob",
                "Find files by glob in the optional path (workspace by default), respecting ignore files.",
                json!({"pattern":{"type":"string"},"path":{"type":"string"},"head_limit":{"type":"integer","minimum":1,"maximum":10000}}),
                &["pattern"],
            ),
            tool(
                "Grep",
                "Search text files using a Rust regular expression; paths outside the workspace are allowed.",
                json!({"pattern":{"type":"string"},"path":{"type":"string","description":"File or directory to search (workspace by default)"},"ignore_case":{"type":"boolean"},"glob":{"type":"string"},"head_limit":{"type":"integer","minimum":1}}),
                &["pattern"],
            ),
            tool(
                "Bash",
                "Run a command in its own non-interactive shell at the workspace root; cd and export do not persist across calls. Provide command (not job_id) to run. The command stays attached until it finishes or hits timeout_seconds (default 600). Use run_in_background: true only for independent work that should continue while you do something else. To check a background task without running a new command, provide its job_id (not command) and optional wait_ms (0–30000). The response includes status and captured output. If you need its result, wait on that same job_id; do not rerun it or start a separate wait command.",
                json!({
                    "command":{"type":"string","description":"Shell command to run; omit when checking a job"},
                    "timeout_seconds":{"type":"integer","minimum":1,"maximum":MAX_SHELL_TIMEOUT_SECONDS},
                    "run_in_background":{"type":"boolean","description":"Explicitly run the new command as a background task"},
                    "job_id":{"type":"string","description":"Existing task label; omit when running a command"},
                    "wait_ms":{"type":"integer","minimum":0,"maximum":MAX_JOB_WAIT_MS,"description":"How long to wait for this existing job before returning status; zero checks immediately"}
                }),
                &[],
            ),
            tool(
                "KillShell",
                "Cancel a background task owned by this conversation by its label, for example `cargo-build-1`.",
                json!({"job_id":{"type":"string","description":"Task label returned when it started"}}),
                &["job_id"],
            ),
        ]
    }

    // A subagent already runs independently of the parent. Its shell result
    // must arrive in its own tool response, rather than a parent-style wake.
    pub(crate) fn for_subagent(permissions: Engine) -> Self {
        let mut tools = Self::new(permissions);
        tools.wait_for_shell_completion = true;
        tools
    }

    pub(crate) fn subagent_definitions() -> Vec<Tool> {
        Self::definitions()
            .into_iter()
            .filter_map(|mut tool| match tool.name.as_str() {
                "KillShell" => None,
                "Bash" => {
                    tool.description = "Execute a command in its own non-interactive shell, starting in the workspace. Each call waits for completion; the default timeout is 10 minutes. Use timeout_seconds for a different limit. Shell state does not persist between calls.".into();
                    if let Some(properties) = tool.input_schema["properties"].as_object_mut() {
                        properties.remove("run_in_background");
                        properties.remove("job_id");
                        properties.remove("wait_ms");
                    }
                    tool.input_schema["required"] = json!(["command"]);
                    Some(tool)
                }
                _ => Some(tool),
            })
            .collect()
    }

    fn new_shell(&self) -> Result<shell::Session, String> {
        let home = crate::platform::home_dir().unwrap_or_else(|| self.permissions.root.clone());
        shell::Session::with_shell(&self.permissions, &home, &self.shell_selection)
    }

    /// Remove remembered command approvals when a new conversation starts.
    pub fn clear_shell_approvals(&mut self) {
        self.approved_shell_prefixes.clear();
    }

    /// Whether this single command matches a remembered prefix and has no explicit ask rule.
    pub fn shell_is_remembered(&self, command: &str) -> bool {
        shell::similar_prefix(command).is_some_and(|prefix| {
            self.approved_shell_prefixes.contains(&prefix)
                && !self.permissions.explicitly_asks("Bash", command)
        })
    }

    /// Remember the displayed prefix for this conversation only.
    pub fn remember_shell_prefix(&mut self, command: &str) {
        if let Some(prefix) = shell::similar_prefix(command) {
            if !self.approved_shell_prefixes.contains(&prefix) {
                self.approved_shell_prefixes.push(prefix);
            }
        }
    }

    /// Execute a validated operation; errors become model-visible tool results.
    pub async fn execute(&mut self, name: &str, input: &Value) -> Result<String, String> {
        self.execute_inner(name, input, false).await
    }

    /// Execute the exact Bash invocation explicitly approved by the operator.
    pub async fn execute_approved_shell(&mut self, input: &Value) -> Result<String, String> {
        self.execute_inner("Bash", input, true).await
    }

    /// Execute one explicitly approved tool invocation while retaining deny and plan rules.
    pub async fn execute_approved_tool(
        &mut self,
        name: &str,
        input: &Value,
    ) -> Result<String, String> {
        if !matches!(
            name,
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" | "WebFetch"
        ) {
            return Err("tool does not support interactive approval".into());
        }
        self.execute_inner(name, input, true).await
    }

    async fn configured_mcp_server(
        &mut self,
        server: &str,
    ) -> Result<crate::mcp::McpServerConfig, String> {
        let path = self.permissions.root.join(".mcp.json");
        let mut config = tokio::task::spawn_blocking(move || crate::mcp::load_mcp_config(&path))
            .await
            .map_err(|_| "cannot load MCP configuration")?
            .map_err(|_| "invalid MCP configuration")?;
        config.servers.remove(server).ok_or_else(|| {
            self.mcp_stdio.remove(server);
            "unknown MCP server".into()
        })
    }

    pub(crate) async fn prepare_mcp_call(
        &mut self,
        input: &Value,
    ) -> Result<PreparedMcpCall, String> {
        let server = required(input, "server")?.to_owned();
        let tool = required(input, "tool")?.to_owned();
        let resource = crate::mcp::qualify_tool_name(&server, &tool)?;
        if self.permissions.decide("McpCall", &resource, true) == Decision::Deny {
            return Err("permission denied by policy".into());
        }
        let arguments = input
            .get("arguments")
            .filter(|value| value.is_object())
            .ok_or("arguments must be an object")?
            .clone();
        let configuration = self.configured_mcp_server(&server).await?;
        Ok(PreparedMcpCall {
            server,
            tool,
            resource,
            arguments,
            configuration,
        })
    }

    pub(crate) async fn execute_approved_mcp_call(
        &mut self,
        call: PreparedMcpCall,
    ) -> Result<String, String> {
        if self.permissions.decide("McpCall", &call.resource, true) == Decision::Deny {
            return Err("permission denied by policy".into());
        }
        // Resolve once more after approval, but execute the exact snapshot the operator saw.
        // Changes to the destination or its parameters require a fresh approval.
        if self.configured_mcp_server(&call.server).await? != call.configuration {
            return Err("MCP configuration changed; request approval again".into());
        }
        self.run_mcp_call(call, true).await
    }

    async fn run_mcp_call(
        &mut self,
        call: PreparedMcpCall,
        approved: bool,
    ) -> Result<String, String> {
        match self.permissions.decide("McpCall", &call.resource, true) {
            Decision::Deny => return Err("permission denied by policy".into()),
            Decision::Ask if !approved => {
                return Err("permission requires explicit approval".into())
            }
            _ => {}
        }
        let PreparedMcpCall {
            server,
            tool,
            arguments,
            configuration,
            ..
        } = call;
        match &configuration {
            crate::mcp::McpServerConfig::Stdio { command, args, env } => {
                if self
                    .mcp_stdio
                    .get(&server)
                    .is_some_and(|(old, _)| old != &configuration)
                {
                    self.mcp_stdio.remove(&server);
                }
                if !self.mcp_stdio.contains_key(&server) {
                    let session = crate::mcp::StdioMcpSession::connect(
                        command,
                        args,
                        env,
                        Duration::from_secs(30),
                    )
                    .await
                    .map_err(|_| "MCP server initialization failed")?;
                    self.mcp_stdio
                        .insert(server.clone(), (configuration, session));
                }
                // On cancellation, dropping the in-flight session kills its process.
                let (configuration, mut session) = self
                    .mcp_stdio
                    .remove(&server)
                    .ok_or("MCP session unavailable")?;
                let result = session.call_tool(&tool, arguments).await;
                if result.is_ok() {
                    self.mcp_stdio.insert(server, (configuration, session));
                }
                result.map_err(crate::mcp::tool_error)
            }
            crate::mcp::McpServerConfig::Http { url, headers } => {
                self.mcp_stdio.remove(&server);
                crate::mcp::HttpMcpClient::new(url, headers.clone(), Duration::from_secs(30))?
                    .call_tool(&tool, arguments)
                    .await
                    .map_err(crate::mcp::tool_error)
            }
        }
    }

    async fn execute_inner(
        &mut self,
        name: &str,
        input: &Value,
        approved: bool,
    ) -> Result<String, String> {
        match name {
            "TodoWrite" => return self.todos.update_from_value(input),
            "McpCall" => {
                let resource = crate::mcp::qualify_tool_name(
                    required(input, "server")?,
                    required(input, "tool")?,
                )?;
                match self.permissions.decide("McpCall", &resource, true) {
                    Decision::Deny => return Err("permission denied by policy".into()),
                    Decision::Ask => return Err("permission requires explicit approval".into()),
                    Decision::Allow => {}
                }
                let call = self.prepare_mcp_call(input).await?;
                return self.run_mcp_call(call, false).await;
            }
            "WebFetch" => {
                let url = required(input, "url")?;
                match self.permissions.decide("WebFetch", url, true) {
                    Decision::Deny => return Err("permission denied by policy".into()),
                    Decision::Ask if !approved => {
                        return Err("permission requires explicit approval".into())
                    }
                    _ => {}
                }
                return crate::web_git::WebFetcher::new(
                    crate::web_git::DomainPolicy::default(),
                    Duration::from_secs(900),
                )?
                .fetch(url)
                .await;
            }
            "Skill" => {
                let name = required(input, "name")?.to_owned();
                let home = crate::platform::home_dir().ok_or("home directory is required")?;
                let permissions = self.permissions.clone();
                let root = permissions.root.clone();
                if permissions.decide("Skill", &name, false) != Decision::Allow {
                    return Err("skill permission denied or requires approval".into());
                }
                return tokio::task::spawn_blocking(move || {
                    let skills = crate::extensibility::discover_skills(&home, &root)
                        .map_err(|e| e.to_string())?;
                    let skill = skills
                        .iter()
                        .find(|skill| skill.name == name)
                        .ok_or("unknown skill")?;
                    let resolved = permissions.existing(&skill.path)?;
                    if !permissions.can_read_resolved(&resolved) {
                        return Err("permission denied for resolved skill path".into());
                    }
                    crate::extensibility::load_skill_body(skill).map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())?
                .map(bound);
            }
            "Bash" => {
                let supplied = |key| input.get(key).filter(|value| !value.is_null());
                if supplied("job_id").is_some() {
                    if self.wait_for_shell_completion {
                        return Err("Background jobs are not available to subagents.".into());
                    }
                    if ["command", "timeout_seconds", "run_in_background"]
                        .iter()
                        .any(|key| supplied(key).is_some())
                    {
                        return Err(
                            "Use job_id and optional wait_ms without command arguments.".into()
                        );
                    }
                    let requested = required(input, "job_id")?;
                    let wait = supplied("wait_ms")
                        .map_or(Some(0), Value::as_u64)
                        .filter(|&value| value <= MAX_JOB_WAIT_MS)
                        .ok_or("wait_ms must be an integer between 0 and 30000")?;
                    return self
                        .jobs
                        .report(requested, Duration::from_millis(wait))
                        .await;
                }
                if supplied("wait_ms").is_some() {
                    return Err("wait_ms requires a job_id.".into());
                }
                let command = required(input, "command")?;
                let mut shell_permissions = self.permissions.clone();
                if approved {
                    if shell::permission_decision_for(
                        &shell_permissions,
                        command,
                        self.shell()?.kind,
                    )? == Decision::Deny
                    {
                        return Err("permission denied by policy".into());
                    }
                    // Approval applies only to this invocation; deny and plan restrictions remain.
                    shell_permissions.ask.clear();
                    shell_permissions
                        .allow
                        .push(crate::perm::Rule::parse("Bash(**)")?);
                }
                let timeout = supplied("timeout_seconds")
                    .map_or(Some(DEFAULT_SHELL_TIMEOUT_SECONDS), Value::as_u64)
                    .filter(|value| (1..=MAX_SHELL_TIMEOUT_SECONDS).contains(value))
                    .ok_or("timeout_seconds must be an integer between 1 and 86400")?;
                let session = self.new_shell()?;
                // Older clients may still send yield_time_ms. It no longer detaches a command.
                return self
                    .jobs
                    .execute(
                        &session,
                        &shell_permissions,
                        command,
                        Duration::from_secs(timeout),
                        input["run_in_background"].as_bool().unwrap_or(false),
                        self.wait_for_shell_completion,
                    )
                    .await;
            }
            "KillShell" => {
                let requested = required(input, "job_id")?;
                return self.jobs.cancel(requested).await;
            }
            _ => {}
        }
        let resource = input["path"]
            .as_str()
            .or_else(|| input["pattern"].as_str())
            .unwrap_or("");
        if matches!(
            name,
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch"
        ) {
            let mut permissions = self.permissions.clone();
            if approved {
                permissions
                    .ask
                    .retain(|rule| rule.tool != name && rule.tool != "*");
                permissions
                    .allow
                    .push(crate::perm::Rule::parse(&format!("{name}(**)"))?);
            }
            let state = self.read_state.clone();
            let name = name.to_owned();
            let input = input.clone();
            let changes = tokio::task::spawn_blocking(move || {
                editing::execute_changes(&permissions, &state, &name, &input)
            })
            .await
            .map_err(|_| "editing worker failed")??;
            self.read_state.record_changes(&changes);
            return Ok(changes
                .iter()
                .map(|change| {
                    format!(
                        "Updated {} ({} -> {} bytes)",
                        change.path.display(),
                        change.before.as_ref().map_or(0, Vec::len),
                        change.after.as_ref().map_or(0, Vec::len)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        match self.permissions.decide(name, resource, false) {
            Decision::Allow => {}
            Decision::Ask => return Err("permission requires explicit approval".into()),
            Decision::Deny => return Err("permission denied by policy".into()),
        }
        match name {
            "Read" => {
                let path = self
                    .permissions
                    .existing(Path::new(required(input, "path")?))?;
                if !self.permissions.can_read_resolved(&path) {
                    return Err("permission denied for resolved read path".into());
                }
                use tokio::io::AsyncReadExt;
                let file = tokio::fs::File::open(&path)
                    .await
                    .map_err(|_| "cannot read file")?;
                let mut bytes = Vec::new();
                file.take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| "cannot read file")?;
                if bytes.len() > 16 * 1024 * 1024 {
                    return Err("file exceeds 16 MiB read limit".into());
                }
                if bytes.contains(&0) {
                    return Err("binary file requires an attachment-capable reader".into());
                }
                let text = std::str::from_utf8(&bytes).map_err(|_| "file is not UTF-8 text")?;
                let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
                let limit = (input["limit"].as_u64().unwrap_or(2000) as usize).min(10000);
                let output = text
                    .lines()
                    .enumerate()
                    .skip(offset - 1)
                    .take(limit)
                    .map(|(i, line)| format!("{}\t{line}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.read_state.insert(path, &bytes);
                Ok(bound(output))
            }
            "LS" => {
                let path = self
                    .permissions
                    .existing(Path::new(required(input, "path")?))?;
                let mut entries = tokio::fs::read_dir(path)
                    .await
                    .map_err(|_| "cannot list directory")?;
                let mut names = Vec::new();
                while let Some(entry) = entries
                    .next_entry()
                    .await
                    .map_err(|_| "cannot read directory entry")?
                {
                    names.push(entry.file_name().to_string_lossy().into_owned());
                    if names.len() >= 10000 {
                        break;
                    }
                }
                names.sort();
                Ok(bound(names.join("\n")))
            }
            "Glob" | "Grep" => {
                let root = self.permissions.root.clone();
                let input = input.clone();
                let name = name.to_owned();
                let permissions = self.permissions.clone();
                tokio::task::spawn_blocking(move || search(&root, &name, &input, &permissions))
                    .await
                    .map_err(|_| "search worker failed")?
            }
            _ => Err("unknown tool".into()),
        }
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    }
}

fn required<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key]
        .as_str()
        .ok_or_else(|| format!("missing string argument: {key}"))
}

fn foreground_shell_result(output: shell::Output) -> Result<String, String> {
    let failure = if output.timed_out {
        Some("\n[command timed out]".to_owned())
    } else {
        output
            .exit_code
            .filter(|&code| code != 0)
            .map(|code| format!("\n[exit code: {code}]"))
    };
    let text = bound_with_notice(
        output.output,
        output.truncated,
        failure.as_deref().unwrap_or_default(),
    );
    match failure {
        Some(_) => Err(text),
        None => Ok(text),
    }
}

fn bound(output: String) -> String {
    bound_with_notice(output, false, "")
}

// Reserve space for both truncation and the caller's status/limit message so
// that shortening an already-capped payload cannot hide its outcome.
fn bound_with_notice(mut output: String, already_truncated: bool, notice: &str) -> String {
    const TRUNCATED: &str = "\n[output truncated]";
    let payload_limit = shell::OUTPUT_LIMIT.saturating_sub(notice.len());
    if already_truncated || output.len() > payload_limit {
        let mut end = output
            .len()
            .min(payload_limit.saturating_sub(TRUNCATED.len()));
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        output.push_str(TRUNCATED);
    }
    output.push_str(notice);
    output
}

fn search(root: &Path, name: &str, input: &Value, permissions: &Engine) -> Result<String, String> {
    const GREP_MAX_FILE: u64 = 4 * 1024 * 1024;
    let pattern = required(input, "pattern")?;
    let search_root = input["path"]
        .as_str()
        .map(|path| permissions.existing(Path::new(path)))
        .transpose()?;
    let glob = if name == "Glob" {
        Some(pattern)
    } else {
        input["glob"].as_str()
    }
    .map(|p| {
        globset::Glob::new(p)
            .map(|g| g.compile_matcher())
            .map_err(|_| "invalid glob")
    })
    .transpose()?;
    let regex = if name == "Grep" {
        Some(
            regex::RegexBuilder::new(pattern)
                .case_insensitive(input["ignore_case"].as_bool().unwrap_or(false))
                .size_limit(4 * 1024 * 1024)
                .build()
                .map_err(|_| "invalid regular expression")?,
        )
    } else {
        None
    };
    let mut output = Vec::new();
    let mut skipped_large_files = 0;
    let limit = input["head_limit"].as_u64().unwrap_or(1000).clamp(1, 10000) as usize;
    for entry in ignore::WalkBuilder::new(search_root.as_deref().unwrap_or(root))
        .hidden(false)
        .follow_links(false)
        .build()
    {
        let entry = entry.map_err(|_| "cannot walk workspace")?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap_or(path);
        if !permissions.can_read_resolved(path) {
            continue;
        }
        let match_path = search_root
            .as_deref()
            .and_then(|base| path.strip_prefix(base).ok())
            .map(|stripped| {
                if stripped.as_os_str().is_empty() {
                    path.file_name().map(Path::new).unwrap_or(relative)
                } else {
                    stripped
                }
            })
            .unwrap_or(relative);
        if glob.as_ref().is_some_and(|g| !g.is_match(match_path)) {
            continue;
        }
        // Search results use a stable slash-separated display on every platform.
        // Keep native paths for filesystem access, matching and permissions above.
        let display_path = relative.to_string_lossy();
        #[cfg(windows)]
        let display_path = display_path.replace('\\', "/");
        if let Some(regex) = &regex {
            let too_large = entry
                .metadata()
                .map_err(|_| "cannot inspect search file")?
                .len()
                > GREP_MAX_FILE;
            let mut bytes = Vec::new();
            if !too_large {
                std::fs::File::open(path)
                    .and_then(|file| file.take(GREP_MAX_FILE + 1).read_to_end(&mut bytes))
                    .map_err(|_| "cannot read search file")?;
            }
            if too_large || bytes.len() as u64 > GREP_MAX_FILE {
                if search_root.as_deref() == Some(path) {
                    return Err(
                        "Grep did not search the requested file: it exceeds the 4 MiB limit".into(),
                    );
                }
                skipped_large_files += 1;
                continue;
            }
            if bytes.contains(&0) {
                continue;
            }
            if let Ok(text) = std::str::from_utf8(&bytes) {
                for (index, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        let mut characters = line.chars();
                        let preview = characters.by_ref().take(2000).collect::<String>();
                        let notice = if characters.next().is_some() {
                            " [line truncated]"
                        } else {
                            ""
                        };
                        output.push(format!("{}:{}:{preview}{notice}", display_path, index + 1,));
                        if output.len() > limit {
                            break;
                        }
                    }
                }
            }
        } else {
            output.push(display_path.to_string());
        }
        if output.len() > limit {
            break;
        }
    }
    let mut notice = if output.len() > limit {
        output.truncate(limit);
        format!("\n[more matches omitted at {limit}; narrow the search]")
    } else {
        String::new()
    };
    if skipped_large_files > 0 {
        notice.push_str(&format!(
            "\n[search incomplete: skipped {skipped_large_files} file(s) exceeding the 4 MiB limit]"
        ));
    }
    if name == "Glob" {
        output.sort();
    }
    Ok(bound_with_notice(output.join("\n"), false, &notice))
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod background_owner_tests {
    use super::*;
    use crate::perm::Mode;

    #[tokio::test]
    async fn active_and_completed_jobs_are_visible_to_their_owner_only() {
        let project = tempfile::tempdir().unwrap();
        let project = project.path().canonicalize().unwrap();
        let mut tools = Tools::new(Engine::new(&project, Mode::Bypass).unwrap());
        let control = tools.foreground_shell_control();
        tools.set_background_owner(Some("original-chat"));
        tools
            .execute(
                "Bash",
                &json!({
                    "command": "sleep 0.5; printf origin-result",
                    "run_in_background": true
                }),
            )
            .await
            .unwrap();
        assert_eq!(control.running_background_count(), 1);
        tools.set_background_owner(Some("different-chat"));
        assert_eq!(control.running_background_count(), 0);
        for id in ["sleep-1", "job-1"] {
            for name in ["Bash", "KillShell"] {
                let error = tools
                    .execute(name, &json!({"job_id":id}))
                    .await
                    .unwrap_err();
                assert_eq!(error, format!("Unknown background task: {id}"));
            }
        }
        tokio::time::timeout(Duration::from_secs(5), tools.completion_notify().notified())
            .await
            .unwrap();
        assert!(tools.take_completed().is_empty());
        let mut other = tools.take_inactive_completed();
        assert_eq!(other.len(), 1);
        let job = other.pop().unwrap();
        assert_eq!(job.owner.as_deref(), Some("original-chat"));
        assert!(job.transcript_note().contains("origin-result"));
        assert!(tools
            .execute("Bash", &json!({"job_id":"sleep-1"}))
            .await
            .is_err());
        tools.set_background_owner(Some("original-chat"));
        let result = tools
            .execute("Bash", &json!({"job_id":"sleep-1"}))
            .await
            .unwrap();
        assert!(result.contains("origin-result"));
        assert!(result.contains("succeeded (exit 0)"));
        tools.shutdown().await.unwrap();
    }
}
