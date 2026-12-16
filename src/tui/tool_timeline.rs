//! Structured tool UI state shared by live events and session replay.

use super::{plain, tool_card::invocation};
use crate::provider::canonical::{Content, Message, Role};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum State {
    Succeeded,
    Failed,
    Background,
    Unfinished,
}

#[derive(Clone, Debug)]
pub(super) struct Step {
    pub name: String,
    pub input: Value,
    pub output: String,
    pub state: State,
    pub duration_ms: u64,
}

impl Step {
    fn new(name: String, input: Value) -> Self {
        let (name, input) = normalize(name, input);
        Self {
            name,
            input,
            output: String::new(),
            state: State::Unfinished,
            duration_ms: 0,
        }
    }

    pub fn invocation(&self) -> String {
        invocation(&self.name, &self.input)
    }

    pub fn detail_label(&self) -> String {
        let state = match self.state {
            State::Failed => " · failed".to_owned(),
            State::Background => " · running in background".to_owned(),
            State::Unfinished => " · no recorded result".to_owned(),
            State::Succeeded if self.duration_ms > 0 => format!(" · {} ms", self.duration_ms),
            State::Succeeded => String::new(),
        };
        format!("{}{state}", self.invocation())
    }

    fn finish(&mut self, output: String, is_error: bool, duration_ms: u64) {
        let unsuccessful_shell = self.name == "Bash"
            && output.lines().any(|line| {
                line == "[command timed out]"
                    || line
                        .strip_prefix("[exit code: ")
                        .and_then(|code| code.strip_suffix(']'))
                        .and_then(|code| code.parse::<i32>().ok())
                        .is_some_and(|code| code != 0)
            });
        self.state = if is_error || unsuccessful_shell {
            State::Failed
        } else if self.name == "Bash"
            && self.input.get("job_id").is_none()
            && (output.starts_with("Command still running as background task ")
                || output.starts_with("Started background command ")
                || (output.starts_with("Background task ")
                    && (output
                        .lines()
                        .next()
                        .unwrap_or("")
                        .contains(" started (running)")
                        || output
                            .lines()
                            .next()
                            .unwrap_or("")
                            .contains(" moved to background (running)"))))
        {
            State::Background
        } else {
            State::Succeeded
        };
        self.output = output;
        self.duration_ms = duration_ms;
    }
}

fn normalize(name: String, input: Value) -> (String, Value) {
    if !matches!(
        name.as_str(),
        "exec_command"
            | "shell_command"
            | "functions.exec_command"
            | "functions.shell_command"
            | "shell"
            | "functions.shell"
            | "local_shell_call"
            | "local_shell"
    ) {
        return (name, input);
    }
    let command = input
        .get("cmd")
        .or_else(|| input.get("command"))
        .or_else(|| input.pointer("/action/command"));
    let command = match command {
        Some(Value::String(command)) => command.clone(),
        Some(Value::Array(args)) => args
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    ("Bash".into(), json!({"command": command}))
}

const BACKGROUND_NAME: &str = "Background command";

/// Recognize the runner's journal note without changing the saved/provider message.
fn background_parts(text: &str) -> Option<(&str, bool, Option<i32>, bool)> {
    let (header, detail) = text.split_once("\n$ ")?;
    let (label, status) = header
        .strip_prefix("[Background task ")?
        .strip_suffix(']')?
        .rsplit_once(" finished: ")?;
    if label.is_empty()
        || !label
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        return None;
    }
    let code = status
        .strip_prefix("exit ")
        .and_then(|code| code.parse::<i32>().ok());
    if let Some(code) = code {
        return Some((detail, code != 0, Some(code), false));
    }
    match status {
        "finished" => Some((detail, false, None, false)),
        "failed" => Some((detail, true, None, false)),
        "timed out" => Some((detail, true, None, true)),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(super) struct Group {
    pub steps: Vec<Step>,
}

impl Group {
    fn single(step: Step) -> Self {
        Self { steps: vec![step] }
    }

    pub fn completed_background(
        output: String,
        is_error: bool,
        exit_code: Option<i32>,
        timed_out: bool,
        duration_ms: u64,
    ) -> Self {
        let mut step = Step::new(BACKGROUND_NAME.into(), Value::Null);
        let mut output = output;
        if timed_out {
            output.push_str("\n[command timed out]");
        } else if let Some(code) = exit_code {
            output.push_str(&format!("\n[exit code: {code}]"));
        }
        let failed = is_error || timed_out || exit_code.is_some_and(|code| code != 0);
        step.finish(output, failed, duration_ms);
        Self::single(step)
    }

    fn from_background_note(text: &str) -> Option<Self> {
        let (detail, failed, code, timeout) = background_parts(text)?;
        // The serialized note may contain a multiline command followed by output.
        // Preserve the combined text in details rather than guessing that boundary.
        Some(Self::completed_background(
            format!("$ {detail}"),
            failed,
            code,
            timeout,
            0,
        ))
    }

    pub fn from_local_completion(job: &crate::tools::BackgroundCompletion) -> Self {
        let mut step = Step::new(BACKGROUND_NAME.into(), json!({"job_id": job.label}));
        step.finish(
            format!("$ {}\n{}", job.command, job.output),
            job.is_error,
            job.duration_ms,
        );
        Self::single(step)
    }

    pub fn first(&self) -> &Step {
        &self.steps[0]
    }

    pub fn label(&self, detail: bool) -> String {
        let first = self.first();
        let count = self.steps.len();
        let name = plain(&first.name);
        match (first.state, first.name.as_str(), count) {
            (State::Failed, _, _) => format!("{name} failed"),
            (State::Background, _, _) => format!("{name} · running in background"),
            (State::Unfinished, _, _) => format!("{name} · no recorded result"),
            (State::Succeeded, "Bash", _) if detail => {
                format!("{count} Bash {}", plural(count, "command", "commands"))
            }
            (State::Succeeded, "Bash", _) => {
                format!("Ran {count} {}", plural(count, "command", "commands"))
            }
            (State::Succeeded, "Read", _) => {
                let paths: std::collections::BTreeSet<_> = self
                    .steps
                    .iter()
                    .filter_map(|step| {
                        step.input
                            .get("path")
                            .or_else(|| step.input.get("file_path"))
                    })
                    .filter_map(Value::as_str)
                    .collect();
                if paths.len() == count {
                    format!("Read {count} {}", plural(count, "file", "files"))
                } else {
                    format!("Read · {count} {}", plural(count, "call", "calls"))
                }
            }
            (State::Succeeded, BACKGROUND_NAME, _) => "Background command finished".into(),
            (State::Succeeded, "LS", 1) => "Listed directory".into(),
            (State::Succeeded, "LS", _) => format!("{count} directory listings"),
            (State::Succeeded, "Grep" | "Glob", _) => {
                format!("{name} · {count} {}", plural(count, "search", "searches"))
            }
            (State::Succeeded, _, 1) => name,
            (State::Succeeded, _, _) => format!("{name} ×{count}"),
        }
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 {
        one
    } else {
        many
    }
}

/// Groups only adjacent successful results of the same tool. Failure, queuing a
/// background process, and actual chat text are boundaries, not successes.
#[derive(Default)]
pub(super) struct Timeline {
    pending: Vec<(String, Step)>,
    group: Option<Group>,
}

impl Timeline {
    pub fn started(&mut self, id: String, name: String, input: Value) {
        self.pending.push((id, Step::new(name, input)));
    }

    pub fn finished(
        &mut self,
        id: &str,
        name: &str,
        output: String,
        is_error: bool,
        duration_ms: u64,
    ) -> Vec<Group> {
        let mut step = self
            .pending
            .iter()
            .position(|(key, _)| key == id)
            .map(|index| self.pending.remove(index).1)
            .unwrap_or_else(|| Step::new(name.to_owned(), Value::Null));
        step.finish(output, is_error, duration_ms);
        let same = self
            .group
            .as_ref()
            .is_some_and(|group| group.first().name == step.name);
        let mut ready = Vec::new();
        if step.state != State::Succeeded || !same {
            ready.extend(self.flush());
        }
        if step.state != State::Succeeded {
            ready.push(Group::single(step));
        } else if let Some(group) = &mut self.group {
            group.steps.push(step);
        } else {
            self.group = Some(Group::single(step));
        }
        ready
    }

    pub fn flush(&mut self) -> Option<Group> {
        self.group.take()
    }

    pub fn unfinished(&mut self) -> impl Iterator<Item = Group> + '_ {
        self.pending.drain(..).map(|(_, step)| Group::single(step))
    }

    /// One fixed-height slot in the composer. For parallel searches, count the
    /// active batch without appending provisional invocations to the transcript.
    pub fn activity(&self) -> Option<String> {
        if let Some((_, active)) = self.pending.first() {
            let count = self
                .pending
                .iter()
                .take_while(|(_, step)| step.name == active.name)
                .count();
            let complete = self
                .group
                .as_ref()
                .filter(|group| group.first().name == active.name)
                .map_or(0, |group| group.steps.len());
            let verb = match active.name.as_str() {
                "Read" => "Reading files".into(),
                "LS" => "Listing directories".into(),
                "Grep" | "Glob" => format!("Searching · {}", active.name),
                "Bash" => "Running Bash".into(),
                name => format!("Running {}", plain(name)),
            };
            return Some(if count + complete > 1 {
                format!("{verb} · {}/{}", complete + 1, complete + count)
            } else {
                verb
            });
        }
        self.group.as_ref().map(|group| group.label(false))
    }
}

/// One compact receipt for all adjacent, resolved operations, with full
/// invocation/result groups kept for the transcript drawer.
#[derive(Clone, Debug, Default)]
pub(super) struct Receipt {
    pub groups: Vec<Group>,
}

impl Receipt {
    pub fn steps(&self) -> impl Iterator<Item = &Step> {
        self.groups.iter().flat_map(|group| &group.steps)
    }

    /// Keep a predictable reading order; count only outcomes actually known.
    pub fn summary(&self) -> (Vec<String>, usize) {
        self.summary_with(std::iter::empty())
    }

    fn summary_with<'a>(
        &'a self,
        additional: impl Iterator<Item = &'a Step>,
    ) -> (Vec<String>, usize) {
        let mut files = std::collections::BTreeSet::new();
        let mut reads = 0;
        let mut searches = 0;
        let mut listings = 0;
        let mut commands = 0;
        let mut checks = 0;
        let mut background = 0;
        let mut background_completions = 0;
        let mut failed = 0;
        let mut unfinished = 0;
        let mut other = 0;
        for step in self.steps().chain(additional) {
            match (step.state, step.name.as_str()) {
                (State::Failed, _) => failed += 1,
                (State::Unfinished, _) => unfinished += 1,
                (State::Background, _) => background += 1,
                (State::Succeeded, "Read") => {
                    reads += 1;
                    if let Some(path) = step
                        .input
                        .get("path")
                        .or_else(|| step.input.get("file_path"))
                        .and_then(Value::as_str)
                    {
                        files.insert(path);
                    }
                }
                (State::Succeeded, "Grep" | "Glob") => searches += 1,
                (State::Succeeded, "LS") => listings += 1,
                (State::Succeeded, "Bash") if step.input.get("job_id").is_some() => checks += 1,
                (State::Succeeded, "Bash") => commands += 1,
                (State::Succeeded, BACKGROUND_NAME) => background_completions += 1,
                (State::Succeeded, _) => other += 1,
            }
        }

        let mut labels = Vec::new();
        if reads > 0 {
            let count = files.len();
            labels.push(if count == reads {
                format!("Read {count} {}", plural(count, "file", "files"))
            } else {
                format!("{reads} read {}", plural(reads, "call", "calls"))
            });
        }
        if searches > 0 {
            labels.push(format!(
                "{searches} {}",
                plural(searches, "search", "searches")
            ));
        }
        if listings == 1 {
            labels.push("Listed directory".into());
        } else if listings > 0 {
            labels.push(format!("{listings} directory listings"));
        }
        if commands > 0 {
            labels.push(format!(
                "Ran {commands} {}",
                plural(commands, "command", "commands")
            ));
        }
        if checks > 0 {
            labels.push(format!(
                "Checked {checks} background {}",
                plural(checks, "job", "jobs")
            ));
        }
        if other > 0 {
            labels.push(format!(
                "{other} tool {}",
                plural(other, "action", "actions")
            ));
        }
        if background > 0 {
            labels.push(format!("{background} in background"));
        }
        if background_completions == 1 {
            labels.push("Background command finished".into());
        } else if background_completions > 0 {
            labels.push(format!(
                "{background_completions} background commands finished"
            ));
        }
        if unfinished > 0 {
            labels.push(format!("{unfinished} unfinished"));
        }
        (labels, failed)
    }

    #[cfg(test)]
    pub fn label(&self) -> String {
        let (mut labels, failed) = self.summary();
        if failed > 0 {
            labels.push(format!("{failed} failed"));
        }
        labels.join(" · ")
    }
}

#[derive(Default)]
pub(super) struct Flow {
    timeline: Timeline,
    preview: super::tool_card::Preview,
    receipt: Receipt,
    aside: Option<String>,
}

impl Flow {
    pub fn started(&mut self, id: String, name: String, input: Value) {
        self.preview.invalidate();
        self.timeline.started(id, name, input);
    }

    pub fn finished(
        &mut self,
        id: &str,
        name: &str,
        output: String,
        is_error: bool,
        duration_ms: u64,
    ) -> bool {
        self.preview.invalidate();
        let groups = self
            .timeline
            .finished(id, name, output, is_error, duration_ms);
        let failed = groups
            .last()
            .is_some_and(|group| group.first().state == State::Failed);
        self.receipt.groups.extend(groups);
        failed
    }

    pub fn activity(&self) -> Option<String> {
        self.timeline.activity()
    }

    pub fn preview(
        &mut self,
        attached: bool,
        now: u64,
        exact: impl Fn(&str) -> String,
    ) -> &super::tool_card::Preview {
        self.preview.update(
            self.timeline.pending.iter().map(|(_, step)| step),
            attached,
            now,
            exact,
        );
        &self.preview
    }

    pub fn has_pending(&self) -> bool {
        !self.timeline.pending.is_empty()
    }

    pub fn defer_aside(&mut self, text: String) {
        self.aside = (!text.trim().is_empty()).then_some(text);
    }

    pub fn take_receipt(&mut self) -> Receipt {
        self.preview = Default::default();
        self.receipt.groups.extend(self.timeline.flush());
        std::mem::take(&mut self.receipt)
    }

    pub fn preview_summary(&self) -> (Vec<String>, usize) {
        self.receipt
            .summary_with(self.timeline.group.iter().flat_map(|group| &group.steps))
    }

    /// A silent tool round is not a transcript boundary. A meaningful accepted
    /// note is published only after the results it describes.
    pub fn complete_batch(&mut self) -> Option<(Receipt, String)> {
        let text = self.aside.take()?;
        Some((self.take_receipt(), text))
    }

    pub fn settle(&mut self) -> (Receipt, Option<String>) {
        self.preview = Default::default();
        self.receipt.groups.extend(self.timeline.flush());
        self.receipt.groups.extend(self.timeline.unfinished());
        (std::mem::take(&mut self.receipt), self.aside.take())
    }
}

pub(super) enum Item {
    Text { role: Role, text: String },
    Tools(Receipt),
}

fn push_receipt(items: &mut Vec<Item>, receipt: Receipt) {
    if !receipt.groups.is_empty() {
        items.push(Item::Tools(receipt));
    }
}

fn push_settled(items: &mut Vec<Item>, (receipt, aside): (Receipt, Option<String>)) {
    push_receipt(items, receipt);
    if let Some(text) = aside {
        items.push(Item::Text {
            role: Role::Assistant,
            text,
        });
    }
}

pub(super) fn items(messages: &[Message]) -> Vec<Item> {
    let mut flow = Flow::default();
    let mut items = Vec::new();
    for message in messages {
        if message.role == Role::System {
            continue;
        }
        let tool_reply = message.role == Role::Assistant
            && message
                .content
                .iter()
                .any(|block| matches!(block, Content::ToolUse { .. }));
        if tool_reply {
            // Recover incomplete imported/interrupted tool runs without moving their
            // model note ahead of the partial results.
            if flow.has_pending() {
                push_settled(&mut items, flow.settle());
            }
            let aside = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            flow.defer_aside(aside);
        }
        for content in &message.content {
            match content {
                Content::Text { text } if !tool_reply && !text.trim().is_empty() => {
                    if let Some(group) = (message.role == Role::User)
                        .then(|| Group::from_background_note(text))
                        .flatten()
                    {
                        flow.receipt.groups.push(group);
                    } else {
                        push_settled(&mut items, flow.settle());
                        items.push(Item::Text {
                            role: message.role,
                            text: text.clone(),
                        });
                    }
                }
                Content::ToolUse { id, name, input } => {
                    flow.started(id.clone(), name.clone(), input.clone());
                }
                Content::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    flow.finished(tool_use_id, "Tool", content.clone(), *is_error, 0);
                }
                _ => {}
            }
        }
        if !flow.has_pending() {
            if let Some((receipt, aside)) = flow.complete_batch() {
                push_settled(&mut items, (receipt, Some(aside)));
            }
        }
    }
    push_settled(&mut items, flow.settle());
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_success_and_reports_failures_or_background_separately() {
        let mut trace = Timeline::default();
        for index in 0..3 {
            trace.started(index.to_string(), "Bash".into(), json!({"command": "pwd"}));
        }
        assert_eq!(trace.activity().as_deref(), Some("Running Bash · 1/3"));
        for index in 0..3 {
            assert!(trace
                .finished(&index.to_string(), "Bash", "/tmp".into(), false, 1)
                .is_empty());
        }
        assert_eq!(trace.activity().as_deref(), Some("Ran 3 commands"));
        trace.started("fourth".into(), "Bash".into(), json!({"command": "false"}));
        let groups = trace.finished("fourth", "Bash", "oops\n[exit code: 1]".into(), false, 0);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].label(true), "3 Bash commands");
        assert_eq!(groups[1].first().state, State::Failed);
        trace.started("fifth".into(), "Bash".into(), json!({"command": "slow"}));
        let groups = trace.finished(
            "fifth",
            "Bash",
            "Command still running as background task demo.".into(),
            false,
            0,
        );
        assert_eq!(groups[0].first().state, State::Background);
        assert!(!groups[0].label(false).contains("Ran"));
    }

    #[test]
    fn delayed_aside_waits_for_its_mixed_batch_and_silent_batches_accumulate() {
        let mut flow = Flow::default();
        for index in 0..3 {
            let id = format!("read-{index}");
            flow.started(id.clone(), "Read".into(), json!({"path":id}));
            assert!(!flow.finished(&id, "Read", "ok".into(), false, 1));
        }
        assert!(flow.complete_batch().is_none());
        flow.defer_aside("Validated note".into());
        for index in 0..5 {
            let id = format!("bash-{index}");
            flow.started(id.clone(), "Bash".into(), json!({"command":"synthetic"}));
            let output = match index {
                2 => "Background task fixture started (running).",
                3 => "Background task fixture moved to background (running).",
                4 => "[exit code: 7]",
                _ => "[exit code: 0]",
            };
            assert_eq!(
                flow.finished(&id, "Bash", output.into(), false, 1),
                index == 4
            );
        }
        let Some((receipt, aside)) = flow.complete_batch() else {
            panic!("missing accepted aside");
        };
        assert_eq!(aside, "Validated note");
        assert_eq!(
            receipt.label(),
            "Read 3 files · Ran 2 commands · 2 in background · 1 failed"
        );
        assert_eq!(receipt.steps().count(), 8);
        assert!(flow.take_receipt().groups.is_empty());
    }

    #[test]
    fn consecutive_differs_from_global_deduplication() {
        let mut trace = Timeline::default();
        for name in ["Read", "Grep", "Read"] {
            trace.started(name.into(), name.into(), json!({"path": "fixture"}));
            let finished = trace.finished(name, name, "one line".into(), false, 0);
            if name == "Grep" {
                assert_eq!(finished[0].first().name, "Read");
            }
        }
        assert_eq!(trace.flush().map(|group| group.steps.len()), Some(1));
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use crate::theme::{ColorMode, Theme};

    fn rows(flow: &mut Flow, attached: bool, now: u64) -> String {
        flow.preview(attached, now, str::to_owned)
            .rows(
                true,
                (96, 4),
                &Theme::default(),
                ColorMode::TrueColor,
                Some(now),
            )
            .join("\n")
    }

    #[test]
    fn quiet_gaps_and_fast_successors_never_blank_or_flash_before_receipt() {
        let mut flow = Flow::default();
        flow.started(
            "long".into(),
            "Bash".into(),
            json!({"command":"echo original"}),
        );
        assert!(rows(&mut flow, true, 10).contains("Ctrl+G"));
        assert_ne!(rows(&mut flow, true, 10), rows(&mut flow, true, 750));
        flow.finished("long", "Bash", String::new(), false, 2050);
        assert!(flow.complete_batch().is_none());
        let held = rows(&mut flow, false, 2100);
        assert!(held.contains("echo original"));
        assert!(!held.contains("Ctrl+G"));
        assert_eq!(rows(&mut flow, false, 2700), held);
        for i in 0..5 {
            let now = 3000 + i * 90;
            let id = i.to_string();
            flow.started(
                id.clone(),
                "Bash".into(),
                json!({"command":format!("echo brief{i}")}),
            );
            assert_eq!(rows(&mut flow, true, now), held);
            assert_eq!(rows(&mut flow, true, now + 40), held);
            flow.finished(&id, "Bash", String::new(), false, 45);
            assert_eq!(rows(&mut flow, false, now + 45), held);
        }
        flow.defer_aside("next".into());
        let Some((receipt, note)) = flow.complete_batch() else {
            panic!("missing receipt")
        };
        assert_eq!(receipt.label(), "Ran 6 commands");
        assert_eq!(note, "next");
        assert!(rows(&mut flow, false, 3800).is_empty());
    }

    #[test]
    fn sustained_successor_replaces_preview_but_interruption_clears_it() {
        let mut flow = Flow::default();
        flow.started("a".into(), "Bash".into(), json!({"command":"echo first"}));
        assert!(rows(&mut flow, true, 0).contains("echo first"));
        flow.finished("a", "Bash", String::new(), false, 40);
        flow.started("b".into(), "Bash".into(), json!({"command":"echo second"}));
        assert!(rows(&mut flow, true, 80).contains("echo first"));
        assert!(rows(&mut flow, true, 395).contains("echo first"));
        assert!(rows(&mut flow, true, 500).contains("echo second"));
        assert!(rows(&mut flow, true, 500).contains("Ctrl+G"));
        let (receipt, _) = flow.settle();
        assert_eq!(receipt.label(), "Ran 1 command · 1 unfinished");
        assert!(rows(&mut flow, false, 600).is_empty());
    }

    #[test]
    fn continuous_burst_samples_latest_instead_of_replaying_pending_commands() {
        let mut flow = Flow::default();
        let mut changes = 0;
        let mut previous = String::new();
        for i in 0..35 {
            let now = i * 100;
            let id = i.to_string();
            flow.started(
                id.clone(),
                "Bash".into(),
                json!({"command":format!("echo current{i}")}),
            );
            let visible = super::super::plain(&rows(&mut flow, true, now));
            let preview = visible.split(" (Ctrl+G").next().unwrap_or_default();
            if preview != previous {
                assert!(preview.ends_with(&format!("echo current{i}")));
                previous = preview.to_owned();
                changes += 1;
            }
            flow.finished(&id, "Bash", String::new(), false, 50);
            assert!(rows(&mut flow, false, now + 50).contains("echo current"));
        }
        assert_eq!(changes, 4);
        assert_eq!(flow.take_receipt().label(), "Ran 35 commands");
        assert!(rows(&mut flow, false, 4000).is_empty());
    }
}
