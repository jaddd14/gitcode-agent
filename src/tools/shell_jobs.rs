//! Attach-to-background handoff and bounded, conversation-scoped shell jobs.

use super::{bound_with_notice, foreground_shell_result, shell};
use crate::perm::Engine;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    task::AbortHandle,
};

const MAX_ACTIVE_JOBS: usize = 64;
const MAX_RETAINED_JOBS: usize = 64;
const RUNNING_OUTPUT_LIMIT: usize = 4_000;

#[derive(Default)]
struct ControlState {
    promotion: Option<oneshot::Sender<()>>,
    owner: Option<String>,
    background: Vec<(Option<String>, AbortHandle)>,
}

/// A local UI control for an attached Bash call and the current conversation's jobs.
#[derive(Clone, Default)]
pub struct ForegroundShellControl(Arc<Mutex<ControlState>>);

impl ForegroundShellControl {
    /// Whether there is an attached command currently eligible for backgrounding.
    pub fn is_running(&self) -> bool {
        self.state().promotion.is_some()
    }

    /// Request that the current attached command move to the background in place.
    /// Returns false if no command can be moved or a handoff was already requested.
    pub fn send_to_background(&self) -> bool {
        self.state()
            .promotion
            .take()
            .is_some_and(|sender| sender.send(()).is_ok())
    }

    /// Count live background jobs belonging to the current conversation only.
    pub fn running_background_count(&self) -> usize {
        let mut state = self.state();
        state.background.retain(|(_, handle)| !handle.is_finished());
        state
            .background
            .iter()
            .filter(|(owner, _)| owner == &state.owner)
            .count()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn attach(&self) -> (ForegroundRegistration, oneshot::Receiver<()>) {
        let (sender, receiver) = oneshot::channel();
        self.state().promotion = Some(sender);
        (ForegroundRegistration(self.clone()), receiver)
    }

    fn owner(&self) -> Option<String> {
        self.state().owner.clone()
    }

    fn at_capacity(&self) -> bool {
        let mut state = self.state();
        state.background.retain(|(_, handle)| !handle.is_finished());
        state.background.len() >= MAX_ACTIVE_JOBS
    }
}

struct ForegroundRegistration(ForegroundShellControl);

impl Drop for ForegroundRegistration {
    fn drop(&mut self) {
        self.0.state().promotion.take();
    }
}

struct BackgroundJob {
    owner: Option<String>,
    label: String,
    job: shell::Job,
}

/// Terminal shell result available for local display; it is not a model message.
#[derive(Debug, Clone)]
pub struct BackgroundCompletion {
    /// Conversation that started the job, if this was a persistent session.
    pub owner: Option<String>,
    /// Human-readable job label.
    pub label: String,
    /// Executed command.
    pub command: String,
    /// Captured output.
    pub output: String,
    /// Whether the job should be reported as a failure.
    pub is_error: bool,
    /// Exit code when the job exited normally.
    pub exit_code: Option<i32>,
    /// Whether the job hit its timeout.
    pub timed_out: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

impl BackgroundCompletion {
    /// Bounded text for a local display of an already completed job.
    pub fn transcript_note(&self) -> String {
        let status = if self.timed_out {
            "timed out".to_string()
        } else if let Some(code) = self.exit_code {
            format!("exit {code}")
        } else if self.is_error {
            "failed".to_string()
        } else {
            "finished".to_string()
        };
        let mut note = format!(
            "[Background task {} finished: {status}]\n$ {}\n{}",
            self.label, self.command, self.output
        );
        if note.len() > 20_000 {
            let at = note.floor_char_boundary(20_000);
            note.truncate(at);
            note.push_str("\n[output truncated]");
        }
        note
    }
}

pub(super) struct Jobs {
    jobs: BTreeMap<u64, BackgroundJob>,
    next_id: u64,
    foreground_workers: Vec<watch::Receiver<Option<shell::CompletedJob>>>,
    control: ForegroundShellControl,
    handles: Arc<Mutex<Vec<AbortHandle>>>,
    completed: Arc<Mutex<VecDeque<BackgroundCompletion>>>,
    notify: Arc<tokio::sync::Notify>,
}

/// Local UI access to completions while the agent is busy borrowing Tools.
#[derive(Clone)]
pub(crate) struct BackgroundResults {
    control: ForegroundShellControl,
    completed: Arc<Mutex<VecDeque<BackgroundCompletion>>>,
    notify: Arc<tokio::sync::Notify>,
}

impl BackgroundResults {
    pub(crate) async fn changed(&self) {
        self.notify.notified().await;
    }

    pub(crate) fn take(&self) -> Vec<BackgroundCompletion> {
        self.take_for_owner(true)
    }

    fn take_for_owner(&self, active: bool) -> Vec<BackgroundCompletion> {
        let owner = self.control.owner();
        let mut completed = self.completed.lock().unwrap_or_else(|e| e.into_inner());
        let (found, retained) = std::mem::take(&mut *completed)
            .into_iter()
            .partition(|job| (job.owner == owner) == active);
        *completed = retained;
        found.into()
    }
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            jobs: BTreeMap::new(),
            next_id: 1,
            foreground_workers: Vec::new(),
            control: ForegroundShellControl::default(),
            handles: Arc::default(),
            completed: Arc::default(),
            notify: Arc::default(),
        }
    }
}

impl Jobs {
    pub(super) fn control(&self) -> ForegroundShellControl {
        self.control.clone()
    }

    pub(super) fn handles(&self) -> Arc<Mutex<Vec<AbortHandle>>> {
        self.handles.clone()
    }

    pub(super) fn completion_notify(&self) -> Arc<tokio::sync::Notify> {
        self.notify.clone()
    }

    pub(super) fn background_results(&self) -> BackgroundResults {
        BackgroundResults {
            control: self.control.clone(),
            completed: self.completed.clone(),
            notify: self.notify.clone(),
        }
    }

    pub(super) fn set_owner(&mut self, owner: Option<&str>) {
        self.control.state().owner = owner.map(str::to_owned);
    }

    pub(super) fn take_completed(&self, active: bool) -> Vec<BackgroundCompletion> {
        self.background_results().take_for_owner(active)
    }

    pub(super) async fn execute(
        &mut self,
        session: &shell::Session,
        permissions: &Engine,
        command: &str,
        timeout: Duration,
        background: bool,
        attached_only: bool,
    ) -> Result<String, String> {
        if attached_only || self.control.at_capacity() {
            if !attached_only && background {
                return Err(
                    "Too many running background tasks; wait for one to finish or use KillShell."
                        .into(),
                );
            }
            return foreground_shell_result(session.execute(permissions, command, timeout).await?);
        }
        let mut job = session.background(permissions, command, timeout).await?;
        if background {
            let label = self.register(job, command);
            return Ok(launch_result(&label, "started"));
        }

        // Keep an observer if cancelling the turn drops the foreground Job.
        // Job::drop signals the worker, but it does not wait for process cleanup.
        self.foreground_workers
            .retain(|worker| worker.has_changed().is_ok() && worker.borrow().is_none());
        self.foreground_workers.push(job.completion_watch());
        let (registration, promotion) = self.control.attach();
        let promoted = tokio::select! {
            biased;
            () = job.wait_until_finished() => false,
            request = promotion => request.is_ok(),
        };
        drop(registration);
        if promoted {
            self.foreground_workers.pop();
            let label = self.register(job, command);
            return Ok(launch_result(&label, "moved to background"));
        }
        let result = job.wait().await.and_then(foreground_shell_result);
        self.foreground_workers.pop();
        result
    }

    fn register(&mut self, job: shell::Job, command: &str) -> String {
        // Keep the most recent outcomes addressable, without holding completed output forever.
        let finished = self
            .jobs
            .values()
            .filter(|entry| entry.job.is_finished())
            .count();
        let mut remove = finished.saturating_sub(MAX_RETAINED_JOBS - 1);
        self.jobs.retain(|_, entry| {
            if remove != 0 && entry.job.is_finished() {
                remove -= 1;
                return false;
            }
            true
        });

        let id = self.next_id;
        self.next_id += 1;
        let label = format!("{}-{id}", job_label(command));
        let owner = self.control.owner();
        if let Some(handle) = job.completion_handle() {
            self.control
                .state()
                .background
                .push((owner.clone(), handle.clone()));
            let mut handles = self
                .handles
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            handles.retain(|handle| !handle.is_finished());
            handles.push(handle);
        }
        let mut watch = job.completion_watch();
        self.jobs.insert(
            id,
            BackgroundJob {
                owner: owner.clone(),
                label: label.clone(),
                job,
            },
        );
        let (results, notify) = (self.completed.clone(), self.notify.clone());
        let (job_label, command) = (label.clone(), command.to_owned());
        tokio::spawn(async move {
            let Ok(result) = watch.wait_for(Option::is_some).await else {
                return;
            };
            let Some(outcome) = result.as_ref() else {
                return;
            };
            // KillShell already returns the cancellation result to its own caller.
            if outcome.cancelled {
                return;
            }
            let describe = shell::Job::describe(outcome);
            let output = bound_with_notice(
                outcome.output.clone(),
                outcome.truncated,
                &format!("\n[{describe}]"),
            );
            remember(
                &results,
                BackgroundCompletion {
                    owner,
                    label: job_label,
                    command,
                    output,
                    is_error: shell::Job::failed(outcome),
                    exit_code: outcome.exit_code,
                    timed_out: outcome.timed_out,
                    duration_ms: outcome.elapsed_ms,
                },
            );
            notify.notify_one();
        });
        label
    }

    fn get(&mut self, requested: &str) -> Result<&mut BackgroundJob, String> {
        let owner = self.control.owner();
        let id = requested
            .strip_prefix("job-")
            .and_then(|id| id.parse::<u64>().ok());
        self.jobs
            .iter_mut()
            .find_map(|(&key, entry)| {
                (entry.owner == owner && (id == Some(key) || entry.label == requested))
                    .then_some(entry)
            })
            .ok_or_else(|| format!("Unknown background task: {requested}"))
    }

    pub(super) async fn report(
        &mut self,
        requested: &str,
        wait: Duration,
    ) -> Result<String, String> {
        let entry = self.get(requested)?;
        if !wait.is_zero() && !entry.job.is_finished() {
            entry.job.wait_ready(wait).await;
        }
        let finished = entry.job.is_finished();
        if let Some(outcome) = entry.job.completed_outcome() {
            let is_error = shell::Job::failed(&outcome);
            let status = final_status(&outcome);
            let report = report_result(&entry.label, &status, outcome.output, outcome.truncated);
            return if is_error { Err(report) } else { Ok(report) };
        }
        let (mut output, truncated) = entry.job.output_so_far()?;
        if finished {
            return Err(report_result(
                &entry.label,
                "failed (shell worker failed)",
                output,
                truncated,
            ));
        }
        let preview_truncated = output.len() > RUNNING_OUTPUT_LIMIT;
        output.truncate(output.floor_char_boundary(RUNNING_OUTPUT_LIMIT));
        Ok(report_result(
            &entry.label,
            "running",
            output,
            truncated || preview_truncated,
        ))
    }

    pub(super) async fn cancel(&mut self, requested: &str) -> Result<String, String> {
        let entry = self.get(requested)?;
        entry.job.cancel().await?;
        let outcome = entry
            .job
            .completed_outcome()
            .ok_or("Shell worker finished without a job result")?;
        if outcome.cancelled {
            Ok(format!("Background task {}: cancelled.", entry.label))
        } else {
            Ok(format!(
                "Background task {} was already finished: {}.",
                entry.label,
                final_status(&outcome)
            ))
        }
    }

    pub(super) async fn shutdown(&mut self) -> Result<(), String> {
        let mut result = Ok(());
        for mut worker in std::mem::take(&mut self.foreground_workers) {
            // A cancelled worker publishes its result only after the process
            // guard is dropped. A panic also drops the worker and closes the watch.
            let _ = worker.wait_for(Option::is_some).await;
        }
        for (_, entry) in std::mem::take(&mut self.jobs) {
            if let Err(error) = entry.job.kill().await {
                result = Err(error);
            }
        }
        result
    }
}

fn remember(queue: &Mutex<VecDeque<BackgroundCompletion>>, job: BackgroundCompletion) {
    let mut queue = queue.lock().unwrap_or_else(|error| error.into_inner());
    if queue.len() == MAX_RETAINED_JOBS {
        queue.pop_front();
    }
    queue.push_back(job);
}

fn launch_result(label: &str, action: &str) -> String {
    format!("Background task {label} {action} (running). Use Bash with job_id to check its status and output, or KillShell to cancel it.")
}

fn report_result(label: &str, status: &str, output: String, truncated: bool) -> String {
    let mut report = format!("Background task {label}: {status}.");
    if !output.is_empty() {
        report.push('\n');
        report.push_str(&output);
    }
    bound_with_notice(report, truncated, "")
}

fn final_status(outcome: &shell::CompletedJob) -> String {
    if outcome.cancelled {
        "cancelled".into()
    } else if outcome.timed_out {
        "timed out".into()
    } else if let Some(error) = &outcome.error {
        format!("failed ({error})")
    } else {
        match outcome.exit_code {
            Some(0) => "succeeded (exit 0)".into(),
            Some(code) => format!("failed (exit {code})"),
            None => "failed (no exit status)".into(),
        }
    }
}

/// Short, readable label such as `cargo-build` taken from the command line.
fn job_label(command: &str) -> String {
    let lowered = command.trim().to_ascii_lowercase();
    let mut words = lowered
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '>'))
        .filter(|word| {
            !word.is_empty()
                && !matches!(
                    *word,
                    "sudo" | "env" | "nohup" | "time" | "then" | "do" | "cd" | "&&" | "||" | "exec"
                )
                && !word.starts_with('#')
        })
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_'))
        .filter(|word| !word.is_empty());
    let first = words.next().unwrap_or("command");
    let label = if first == "cargo" {
        words.next().map(|arg| format!("{first}-{arg}"))
    } else {
        None
    };
    label.as_deref().unwrap_or(first).chars().take(24).collect()
}
