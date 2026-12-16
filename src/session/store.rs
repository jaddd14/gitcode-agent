//! Blocking, bounded JSONL session storage. Run operations in `tokio::task::spawn_blocking`.
//!
//! Each complete line is committed independently. An unterminated tail is never replayed;
//! the next mutation truncates that tail before appending. Complete corrupt lines fail closed.
//! Managed paths reject symlinks. The caller must keep storage ancestors trusted: portable
//! std filesystem APIs cannot prevent a hostile process from replacing ancestor directories.

use crate::session::title;

use crate::provider::canonical::Message;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum on-disk bytes per session, including an interrupted tail.
///
/// Long chats with large tool output used to reach the 16 MiB ceiling, and the
/// resulting write error tore down the whole TUI; the journal now has room for
/// a full working day of a real session.
pub const MAX_SESSION_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum bytes read from the end of one journal before its initial display.
const PREVIEW_BYTES: usize = 384 * 1024;
// The picker reads at most two of these fixed-size windows per cold journal.
const LIST_EDGE_BYTES: usize = 16 * 1024;
/// Message count isn't known until the entire journal has been validated.
pub const UNCOUNTED_SESSION_MESSAGES: usize = usize::MAX;
/// Current JSONL record schema.
pub const SCHEMA_VERSION: u32 = 1;
fn is_false(value: &bool) -> bool {
    !*value
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Session metadata, stored as a complete snapshot on every metadata update.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    /// Human-readable title.
    pub title: String,
    /// Creation time in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last metadata or message append time in Unix milliseconds.
    pub updated_at_ms: u64,
    /// Optional branch label; no git process is invoked.
    pub branch: Option<String>,
    /// Source session for a fork.
    pub forked_from: Option<String>,
}

/// Fully recovered session, containing only committed canonical messages.
#[derive(Debug, Clone)]
pub struct Session {
    /// Stable filename-safe session identifier.
    pub id: String,
    /// Canonical project path captured at creation.
    pub project: PathBuf,
    /// Latest committed metadata.
    pub metadata: Metadata,
    /// Committed messages in append order.
    pub messages: Vec<Message>,
    /// Number of ignored bytes following the last newline.
    pub interrupted_bytes: u64,
    auto_title_pending: bool,
    semantic_titles: bool,
    // Previous journals used paired claim/result records. Only replay those;
    // new chats never derive or write names while appending messages.
    title_refine_index: Option<usize>,
    title_budget: Arc<tokio::sync::Mutex<u8>>,
    title_claimed: bool,
}

impl Session {
    /// Only one in-flight request per chat. The guard is released on error or
    /// cancellation; reaching zero or successfully naming a chat stops retries.
    pub(crate) fn begin_title(&self) -> Option<tokio::sync::OwnedMutexGuard<u8>> {
        if !self.needs_title() {
            return None;
        }
        let attempts = self.title_budget.clone().try_lock_owned().ok()?;
        (*attempts > 0).then_some(attempts)
    }

    fn needs_title(&self) -> bool {
        self.semantic_titles && self.auto_title_pending && self.title_refine_index.is_none()
    }

    pub(crate) fn mark_manually_named(&mut self, title: String) {
        self.auto_title_pending = false;
        self.metadata.title = title;
    }
}

/// Bounded session index entry.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    /// Session identifier.
    pub id: String,
    /// Latest committed metadata.
    pub metadata: Metadata,
    /// Number of committed messages.
    pub message_count: usize,
    /// Ignored trailing byte count.
    pub interrupted_bytes: u64,
}

/// Project sessions that can be opened, plus a count of logs excluded by validation.
#[derive(Debug, Default)]
pub struct SessionListing {
    /// Recoverable chats, newest first.
    pub sessions: Vec<SessionSummary>,
    /// Logs with invalid, unsupported, or oversized content. No files are modified.
    pub skipped_invalid: usize,
}

impl SessionListing {
    /// A terse notice for the picker and CLI. Never include a journal's contents.
    pub fn warning(&self) -> Option<String> {
        match self.skipped_invalid {
            0 => None,
            1 => Some("Skipped 1 invalid chat log".into()),
            n => Some(format!("Skipped {n} invalid chat logs")),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    schema_version: u32,
    #[serde(flatten)]
    body: Body,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Body {
    Header {
        id: String,
        project: PathBuf,
        metadata: Metadata,
        #[serde(default, skip_serializing_if = "is_false")]
        auto_title_pending: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        semantic_titles: bool,
    },
    Message {
        message: Message,
        updated_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_title: Option<String>,
    },
    // A group of messages (such as a tool call and its results) is one
    // transaction. Older, individual Message records remain readable.
    Batch {
        messages: Vec<Message>,
        updated_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_title: Option<(usize, String)>,
    },
    Metadata {
        metadata: Metadata,
        #[serde(default, skip_serializing_if = "is_false")]
        title_claimed: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        semantic_title_claimed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_job: Option<usize>,
    },
}

// Only a pointer into the journal, never a second copy of a title or prompt.
// Misses, stale hints and malformed hints always fall back to bounded previews.
#[derive(Serialize, Deserialize)]
enum TitleHint {
    Metadata { offset: u64, len: u64 },
    LatestPrompt,
}

/// Exclusive live write access to one conversation. Dropping the lease also
/// releases it after process termination; the empty companion file may remain.
#[derive(Debug)]
pub struct SessionWriter {
    _file: File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct JournalStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl JournalStamp {
    fn capture(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }
}

#[derive(Debug, Clone)]
struct JournalCursor {
    summary: SessionSummary,
    committed: u64,
    needs_title: bool,
}

/// The endpoint last authorized to receive a session and the boundary of
/// provider-specific opaque state that must not be sent to that endpoint.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderScope {
    destination: String,
    opaque_before: usize,
}

impl ProviderScope {
    /// Decide whether sending existing messages needs explicit authorization.
    pub fn needs_confirmation(
        previous: Option<&Self>,
        destination: &str,
        message_count: usize,
    ) -> bool {
        message_count > 0 && previous.is_none_or(|scope| scope.destination != destination)
    }

    /// Keep a matching scope or record an approved destination change.
    pub fn approve(previous: Option<&Self>, destination: String, message_count: usize) -> Self {
        match previous {
            Some(scope) if scope.destination == destination => scope.clone(),
            _ => Self {
                destination,
                opaque_before: message_count,
            },
        }
    }

    /// Drop incompatible opaque state from the request copy without changing the
    /// journal's message indices or modifying its existing bytes.
    pub fn filter_history(&self, messages: &mut [Message]) -> bool {
        let mut changed = false;
        for message in messages.iter_mut().take(self.opaque_before) {
            let count = message.content.len();
            message.content.retain(|block| {
                !matches!(block, crate::provider::canonical::Content::Thinking { .. })
            });
            changed |= message.content.len() != count;
        }
        changed
    }

    fn validate(&self) -> io::Result<()> {
        if self.destination.len() != 64 || !self.destination.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(invalid("invalid session provider destination"));
        }
        Ok(())
    }
}

/// A project-scoped session store. All methods perform blocking filesystem I/O.
#[derive(Debug, Clone)]
pub struct SessionStore {
    directory: PathBuf,
    project: PathBuf,
    cursors: Arc<Mutex<HashMap<String, (JournalStamp, JournalCursor)>>>,
}

impl SessionStore {
    /// Open/create `<home>/.gitcode/sessions/<stable-project-slug>` privately.
    /// `home` is explicit so tests never need the operator's real home.
    pub fn open(home: impl AsRef<Path>, project: impl AsRef<Path>) -> io::Result<Self> {
        reject_symlinks(home.as_ref())?;
        reject_symlinks(project.as_ref())?;
        let home = fs::canonicalize(home)?;
        let project = fs::canonicalize(project)?;
        if !home.is_dir() || !project.is_dir() {
            return Err(invalid("home and project must be directories"));
        }
        let base = home.join(".gitcode");
        private_directory(&base)?;
        let sessions = base.join("sessions");
        private_directory(&sessions)?;
        let directory = sessions.join(project_slug(&project));
        private_directory(&directory)?;
        Ok(Self {
            directory,
            project,
            cursors: Arc::default(),
        })
    }

    /// Directory containing this project's session files.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Create a session without overwriting any existing session.
    pub fn create(&self, title: impl Into<String>, branch: Option<String>) -> io::Result<Session> {
        self.create_with_messages(title.into(), branch, None, &[], false)
    }

    /// Create a new conversational session eligible for one automatic title.
    pub fn create_auto(&self, branch: Option<String>) -> io::Result<Session> {
        self.create_with_messages("New chat".into(), branch, None, &[], true)
    }

    /// Create a session and retain its original journal in a private companion file.
    #[cfg_attr(test, allow(dead_code))]
    pub fn import(
        &self,
        title: impl Into<String>,
        messages: &[Message],
        original: &[u8],
    ) -> io::Result<Session> {
        let session = self.create_with_messages(title.into(), None, None, messages, false)?;
        let source_path = self.directory.join(format!("{}.source", session.id));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        private_mode(&mut options);
        let source = match options.open(&source_path) {
            Ok(file) => file,
            Err(error) => {
                let _ = fs::remove_file(self.path(&session.id)?);
                return Err(error);
            }
        };
        let result = (|| {
            let mut source = source;
            source.write_all(original)?;
            source.sync_all()?;
            #[cfg(unix)]
            File::open(&self.directory)?.sync_all()?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&source_path);
            let _ = fs::remove_file(self.path(&session.id)?);
            return Err(error);
        }
        Ok(session)
    }

    pub(crate) fn read_provenance(&self, id: &str) -> io::Result<Vec<u8>> {
        self.check_directory()?;
        let path = self.path(id)?.with_extension("provenance");
        reject_symlinks(&path)?;
        check_private(&path, false)?;
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options);
        let file = options.open(path)?;
        check_file(&file)?;
        if file.metadata()?.len() > 1024 * 1024 {
            return Err(invalid("provenance exceeds byte limit"));
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn write_provenance(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        self.check_directory()?;
        let path = self.path(id)?.with_extension("provenance");
        reject_symlinks(&path)?;
        let temporary = self.directory.join(format!(
            "{id}-{}.tmp",
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        private_mode(&mut options);
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(temporary, path)?;
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Load the private provider authorization marker, if it exists. Legacy
    /// and imported journals intentionally have no marker.
    pub fn load_provider_scope(&self, id: &str) -> io::Result<Option<ProviderScope>> {
        self.check_directory()?;
        let path = self.path(id)?.with_extension("provider");
        reject_symlinks(&path)?;
        match check_private(&path, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        }
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options);
        let file = options.open(path)?;
        check_file(&file)?;
        let mut bytes = Vec::new();
        file.take(1025).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 {
            return Err(invalid("session provider marker exceeds byte limit"));
        }
        let scope: ProviderScope = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        scope.validate()?;
        Ok(Some(scope))
    }

    /// Verify that the caller opened the currently committed history before
    /// reading or writing an authorization marker under its live writer lease.
    pub fn verify_message_count(&self, id: &str, expected: usize) -> io::Result<()> {
        let mut file = self.open_shared(id)?;
        if self.cursor(id, &mut file)?.summary.message_count != expected {
            return Err(stale_journal());
        }
        Ok(())
    }

    /// Record explicit authorization before sending history to a new endpoint.
    pub fn save_provider_scope(&self, id: &str, scope: &ProviderScope) -> io::Result<()> {
        scope.validate()?;
        self.check_directory()?;
        let session_path = self.path(id)?;
        check_private(&session_path, false)?;
        let path = session_path.with_extension("provider");
        reject_symlinks(&path)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(&mut temp, scope).map_err(io::Error::other)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Load the optional compacted-context checkpoint for an existing session.
    pub fn load_compaction(&self, id: &str) -> io::Result<Option<Vec<u8>>> {
        // The sidecar is replaced atomically. The consumer verifies its digest
        // against the recovered message prefix, so it needn't wait on a writer.
        let _session = self.open_file(id)?;
        let path = self.path(id)?.with_extension("compaction");
        reject_symlinks(&path)?;
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options);
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        check_file(&file)?;
        if file.metadata()?.len() > 1024 * 1024 {
            return Err(invalid("compaction checkpoint exceeds byte limit"));
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// Atomically save a private compacted-context checkpoint beside the full journal.
    pub fn save_compaction(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > 1024 * 1024 {
            return Err(invalid("compaction checkpoint exceeds byte limit"));
        }
        let session = self.open_file(id)?;
        session.lock()?;
        let path = self.path(id)?.with_extension("compaction");
        reject_symlinks(&path)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.directory)?;
        check_file(temporary.as_file())?;
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Recover complete records. A newline-free or corrupt header is not fabricated.
    pub fn resume(&self, id: &str) -> io::Result<Session> {
        let mut file = self.open_shared(id)?;
        self.read_session(id, &mut file).map(|(session, _)| session)
    }

    /// Reserve a session for one live writer. Do this before loading its
    /// history for mutation, and retain the guard across model/tool work.
    pub fn claim_writer(&self, id: &str) -> io::Result<SessionWriter> {
        // Validate that the actual journal exists before creating a lease file.
        self.open_file(id)?;
        let path = self.path(id)?.with_extension("writer");
        reject_symlinks(&path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        private_mode(&mut options);
        let file = options.open(path)?;
        check_file(&file)?;
        file.try_lock().map_err(|error| io::Error::other(format!(
            "could not acquire live session writer (another GitCode may have this chat open): {error}"
        )))?;
        Ok(SessionWriter { _file: file })
    }

    /// Read only a bounded, read-only suffix for the first screen. Nothing from
    /// this preview may be sent to a provider or committed to the journal.
    pub(crate) fn preview_recent(&self, id: &str, max_messages: usize) -> io::Result<Vec<Message>> {
        let mut file = self.open_file(id)?;
        file.try_lock_shared().map_err(io::Error::other)?;
        let len = checked_journal_len(&file)?;
        let header = read_window(&mut file, 0, len.min(LIST_EDGE_BYTES as u64) as usize)?;
        checked_header(&header, id, &self.project)?;
        let offset = len.saturating_sub(PREVIEW_BYTES as u64);
        let bytes = read_window(&mut file, offset, (len - offset) as usize)?;
        let mut recent = VecDeque::new();
        for line in complete_lines(&bytes, offset != 0).rev() {
            if recent.len() >= max_messages {
                break;
            }
            match parse_preview_record(line, id)?.body {
                Body::Header { .. } => break,
                Body::Metadata { .. } => {}
                Body::Message { message, .. } => recent.push_front(message),
                Body::Batch {
                    messages,
                    auto_title,
                    ..
                } => {
                    if messages.is_empty()
                        || auto_title
                            .as_ref()
                            .is_some_and(|(index, _)| *index >= messages.len())
                    {
                        return Err(invalid("invalid session batch"));
                    }
                    for message in messages.into_iter().rev().take(max_messages - recent.len()) {
                        recent.push_front(message);
                    }
                }
            }
        }
        // A byte or message boundary may land between a call and its results.
        // Don't display the orphan; the complete validated history has both.
        while recent.front().is_some_and(|message| {
            message.content.iter().any(|block| {
                matches!(
                    block,
                    crate::provider::canonical::Content::ToolResult { .. }
                )
            })
        }) {
            recent.pop_front();
        }
        Ok(recent.into())
    }

    /// Find quick, provisional picker entries without decoding middle records.
    /// A selected journal is always fully validated before opening for work.
    pub fn preview_listing(&self) -> io::Result<SessionListing> {
        self.check_directory()?;
        let mut listing = SessionListing::default();
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| invalid("non-UTF-8 session identifier"))?;
            let mut file = self.open_file(id)?;
            // No cold picker entry receives a blocking lock. A busy chat may
            // appear on the next visit, without delaying unrelated chats.
            if file.try_lock_shared().is_err() {
                continue;
            }
            if let Some(cursor) = self.cached_cursor(id, &file).filter(|c| !c.needs_title) {
                if cursor.summary.message_count > 0 {
                    listing.sessions.push(cursor.summary);
                }
                continue;
            }
            match self.preview_summary(id, &mut file) {
                Ok(Some(summary)) => listing.sessions.push(summary),
                Ok(None) => (),
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    listing.skipped_invalid += 1
                }
                Err(error) => return Err(error),
            }
        }
        if listing.sessions.is_empty() && listing.skipped_invalid != 0 {
            return Err(invalid(format!(
                "No recoverable chats. Invalid chat logs: {}. Files left unchanged.",
                listing.skipped_invalid
            )));
        }
        listing.sessions.sort_by(|a, b| {
            b.metadata
                .updated_at_ms
                .cmp(&a.metadata.updated_at_ms)
                .then(a.id.cmp(&b.id))
        });
        Ok(listing)
    }

    fn preview_summary(&self, id: &str, file: &mut File) -> io::Result<Option<SessionSummary>> {
        let len = checked_journal_len(file)?;
        let prefix = read_window(file, 0, len.min(LIST_EDGE_BYTES as u64) as usize)?;
        let (mut metadata, mut pending) = checked_header(&prefix, id, &self.project)?;
        let mut latest = false;
        let mut indexed_metadata = None;
        match self.read_title_hint(id) {
            Some(TitleHint::LatestPrompt) => latest = true,
            Some(TitleHint::Metadata { offset, len: size })
                if offset > 0
                    && offset.saturating_add(size) > prefix.len() as u64
                    && size > 1
                    && size <= LIST_EDGE_BYTES as u64
                    && offset.saturating_add(size) <= len =>
            {
                if let Ok(bytes) = read_window(file, offset - 1, size as usize + 1) {
                    if bytes.first() == Some(&b'\n') && bytes.last() == Some(&b'\n') {
                        if let Ok(Record {
                            body: Body::Metadata { metadata: hint, .. },
                            ..
                        }) = parse_preview_record(&bytes[1..], id)
                        {
                            if hint.created_at_ms == metadata.created_at_ms
                                && hint.forked_from == metadata.forked_from
                            {
                                indexed_metadata = Some(bytes);
                                pending = false;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let mut preview = None;
        let mut message_count = 0usize;
        let mut update = |line: &[u8]| -> io::Result<()> {
            match parse_preview_record(line, id)?.body {
                Body::Header { .. } => return Err(invalid("duplicate session header")),
                Body::Metadata { metadata: next, .. } => {
                    pending = false;
                    metadata = next;
                }
                Body::Message {
                    message,
                    updated_at_ms,
                    auto_title,
                } => {
                    pending &= auto_title.is_none();
                    if pending && (latest || preview.is_none()) {
                        if let Some(text) = title::preview(&message) {
                            preview = Some(text);
                        }
                    }
                    message_count = message_count.saturating_add(1);
                    metadata.updated_at_ms = updated_at_ms;
                    if let Some(title) = auto_title {
                        metadata.title = title;
                    }
                }
                Body::Batch {
                    messages,
                    updated_at_ms,
                    auto_title,
                    ..
                } => {
                    pending &= auto_title.is_none();
                    if pending && (latest || preview.is_none()) {
                        for message in &messages {
                            if let Some(text) = title::preview(message) {
                                preview = Some(text);
                                if !latest {
                                    break;
                                }
                            }
                        }
                    }
                    message_count = message_count.saturating_add(messages.len());
                    metadata.updated_at_ms = updated_at_ms;
                    if let Some((_, title)) = auto_title {
                        metadata.title = title;
                    }
                }
            }
            Ok(())
        };
        for line in complete_lines(&prefix, false).skip(1) {
            update(line)?;
        }
        if let Some(record) = indexed_metadata {
            update(&record[1..])?;
        }
        let mut interrupted = interrupted_tail(&prefix);
        let cold_partial = len > prefix.len() as u64;
        if cold_partial {
            let offset = len
                .saturating_sub(LIST_EDGE_BYTES as u64)
                .max(prefix.len() as u64);
            let suffix = read_window(file, offset, (len - offset) as usize)?;
            let mut lines = complete_lines(&suffix, true).peekable();
            let has_tail = lines.peek().is_some();
            for line in lines {
                update(line)?;
            }
            interrupted = interrupted_tail(&suffix);
            if !has_tail {
                // An oversized last record might not fit; use mtime only as a
                // picker sort hint, never as validation or authorization.
                if let Ok(timestamp) = file.metadata()?.modified()?.duration_since(UNIX_EPOCH) {
                    metadata.updated_at_ms = metadata
                        .updated_at_ms
                        .max(u64::try_from(timestamp.as_millis()).unwrap_or(u64::MAX));
                }
            }
        }
        if message_count == 0 && !cold_partial {
            return Ok(None);
        }
        if let Some(text) = preview.filter(|_| pending) {
            metadata.title = text;
        }
        Ok(Some(SessionSummary {
            id: id.to_owned(),
            metadata,
            message_count: if cold_partial {
                UNCOUNTED_SESSION_MESSAGES
            } else {
                message_count
            },
            interrupted_bytes: interrupted as u64,
        }))
    }

    /// Fully validate a selected journal outside the UI. A superseded or closed
    /// picker can stop the canonical replay without affecting anything on disk.
    pub(crate) fn resume_cancelable(&self, id: &str, cancel: &AtomicBool) -> io::Result<Session> {
        check_resume_cancelled(Some(cancel))?;
        let mut file = self.open_file(id)?;
        loop {
            check_resume_cancelled(Some(cancel))?;
            match file.try_lock_shared() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        self.read_journal(id, &mut file, true, Some(cancel))
            .map(|(session, _)| session)
    }

    /// Append one canonical message and sync it before returning.
    pub fn append(&self, id: &str, message: &Message) -> io::Result<()> {
        self.append_many(id, std::slice::from_ref(message))
    }

    /// Append several canonical messages as a single durable journal record.
    pub fn append_many(&self, id: &str, messages: &[Message]) -> io::Result<()> {
        self.append_inner(id, None, messages)
    }

    /// Append from the caller's known journal length. A retry of an identical,
    /// already recorded suffix is safe, including after an uncertain fsync.
    /// A live driver should hold `claim_writer` across its whole session.
    pub fn append_checked(
        &self,
        id: &str,
        expected_count: usize,
        messages: &[Message],
    ) -> io::Result<()> {
        self.append_inner(id, Some(expected_count), messages)
    }

    fn append_inner(
        &self,
        id: &str,
        expected: Option<usize>,
        mut messages: &[Message],
    ) -> io::Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut file = self.open_file(id)?;
        file.lock()?;
        let mut cursor = self.cursor(id, &mut file)?;
        if let Some(expected) =
            expected.filter(|expected| *expected != cursor.summary.message_count)
        {
            let (session, _) = self.read_session(id, &mut file)?;
            let known = session.messages.get(expected..).ok_or_else(stale_journal)?;
            if !messages.starts_with(known) {
                return Err(stale_journal());
            }
            messages = &messages[known.len()..];
            if messages.is_empty() {
                return file.sync_all();
            }
        }
        let updated_at_ms = now_ms()?.max(cursor.summary.metadata.updated_at_ms);
        let record = if let [message] = messages {
            Body::Message {
                message: message.clone(),
                updated_at_ms,
                auto_title: None,
            }
        } else {
            Body::Batch {
                messages: messages.to_vec(),
                updated_at_ms,
                auto_title: None,
            }
        };
        let bytes = encode(record)?;
        append_bytes(&mut file, cursor.committed, &bytes)?;
        cursor.committed += bytes.len() as u64;
        cursor.summary.interrupted_bytes = 0;
        cursor.summary.message_count += messages.len();
        cursor.summary.metadata.updated_at_ms = updated_at_ms;
        self.save_cursor(id, &file, cursor);
        Ok(())
    }

    fn cursor(&self, id: &str, file: &mut File) -> io::Result<JournalCursor> {
        if let Some(cursor) = self.cached_cursor(id, file) {
            return Ok(cursor);
        }
        let (_, cursor) = self.read_journal(id, file, false, None)?;
        Ok(cursor)
    }

    fn cached_cursor(&self, id: &str, file: &File) -> Option<JournalCursor> {
        let stamp = JournalStamp::capture(file).ok()?;
        let cursors = self
            .cursors
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        cursors
            .get(id)
            .filter(|(stored, _)| *stored == stamp)
            .map(|(_, cursor)| cursor.clone())
    }

    fn save_cursor(&self, id: &str, file: &File, cursor: JournalCursor) {
        if let Ok(stamp) = JournalStamp::capture(file) {
            let mut cursors = self
                .cursors
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if cursors.len() >= 4_096 && !cursors.contains_key(id) {
                cursors.clear();
            }
            cursors.insert(id.to_owned(), (stamp, cursor));
        }
    }

    /// Append title/branch metadata without rewriting committed records.
    pub fn update_metadata(
        &self,
        id: &str,
        title: impl Into<String>,
        branch: Option<String>,
    ) -> io::Result<()> {
        let mut file = self.open_file(id)?;
        file.lock()?;
        let (session, committed) = self.read_session(id, &mut file)?;
        let mut metadata = session.metadata;
        metadata.title = title.into();
        metadata.branch = branch;
        metadata.updated_at_ms = now_ms()?.max(metadata.updated_at_ms);
        self.append_title(
            id,
            &mut file,
            committed,
            &encode(Body::Metadata {
                metadata,
                title_claimed: false,
                semantic_title_claimed: false,
                title_job: None,
            })?,
        )
    }

    /// Assign a manual title without changing the branch or conversation.
    pub(crate) fn rename(&self, id: &str, name: &str) -> io::Result<String> {
        let name = title::manual(name).ok_or_else(|| invalid("Enter a nonempty chat name"))?;
        let mut file = self.open_file(id)?;
        file.lock()?;
        let (session, committed) = self.read_session(id, &mut file)?;
        let mut metadata = session.metadata;
        metadata.title.clone_from(&name);
        metadata.updated_at_ms = now_ms()?.max(metadata.updated_at_ms);
        self.append_title(
            id,
            &mut file,
            committed,
            &encode(Body::Metadata {
                metadata,
                title_claimed: false,
                semantic_title_claimed: false,
                title_job: None,
            })?,
        )?;
        Ok(name)
    }

    fn read_title_hint(&self, id: &str) -> Option<TitleHint> {
        let path = self.path(id).ok()?.with_extension("title-index");
        reject_symlinks(&path).ok()?;
        check_private(&path, false).ok()?;
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options);
        let file = options.open(path).ok()?;
        check_file(&file).ok()?;
        if file.metadata().ok()?.len() > 128 {
            return None;
        }
        serde_json::from_reader(file.take(129)).ok()
    }

    fn set_title_hint(&self, id: &str, hint: TitleHint) -> io::Result<()> {
        let path = self.path(id)?.with_extension("title-index");
        reject_symlinks(&path)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.directory)?;
        check_file(tmp.as_file())?;
        serde_json::to_writer(&mut tmp, &hint).map_err(io::Error::other)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// The picker previews the opener until a graceful exit. No prompt text is copied.
    pub(crate) fn select_latest_preview(&self, id: &str) -> io::Result<()> {
        let file = self.open_file(id)?;
        if file.try_lock().is_err() {
            return Ok(());
        }
        if self
            .cached_cursor(id, &file)
            .is_some_and(|cursor| cursor.needs_title && cursor.summary.message_count > 0)
        {
            self.set_title_hint(id, TitleHint::LatestPrompt)?;
        }
        Ok(())
    }

    fn append_title(&self, id: &str, file: &mut File, offset: u64, bytes: &[u8]) -> io::Result<()> {
        append_bytes(file, offset, bytes)?;
        // Cache failures must never invalidate a successfully committed journal.
        let _ = self.set_title_hint(
            id,
            TitleHint::Metadata {
                offset,
                len: bytes.len() as u64,
            },
        );
        Ok(())
    }

    /// Store the provider's title exactly once. Recheck under the same file
    /// lock as /rename, including when a manual name matches the placeholder.
    pub(crate) fn save_model_title(&self, id: &str, title: String) -> io::Result<()> {
        if !title::valid(&title) {
            return Err(invalid("invalid session title"));
        }
        let mut file = self.open_file(id)?;
        file.lock()?;
        let mut cursor = self.cursor(id, &mut file)?;
        if !cursor.needs_title || cursor.summary.message_count == 0 {
            return Ok(());
        }
        cursor.summary.metadata.title = title;
        let bytes = encode(Body::Metadata {
            metadata: cursor.summary.metadata.clone(),
            title_claimed: false,
            semantic_title_claimed: false,
            title_job: None,
        })?;
        self.append_title(id, &mut file, cursor.committed, &bytes)?;
        cursor.committed += bytes.len() as u64;
        cursor.summary.interrupted_bytes = 0;
        cursor.needs_title = false;
        self.save_cursor(id, &file, cursor);
        Ok(())
    }

    /// List valid sessions, including empty ones, newest first.
    /// If every log is invalid, report an error rather than an empty project.
    pub fn list(&self) -> io::Result<Vec<SessionSummary>> {
        Ok(self.scan(false)?.sessions)
    }

    /// List recoverable conversations, excluding sessions with no messages.
    pub fn list_nonempty(&self) -> io::Result<Vec<SessionSummary>> {
        Ok(self.resumable()?.sessions)
    }

    /// Find nonempty conversations and report how many invalid logs were skipped.
    pub fn resumable(&self) -> io::Result<SessionListing> {
        self.scan(true)
    }

    fn scan(&self, nonempty_only: bool) -> io::Result<SessionListing> {
        self.check_directory()?;
        let mut result = SessionListing::default();
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| invalid("non-UTF-8 session identifier"))?;
            // Path, permission, and link checks also use InvalidData. Do not mask
            // those failures: only isolate bad journal contents after locking.
            let mut file = self.open_shared(id)?;
            let summary = match self.cursor(id, &mut file) {
                Ok(cursor) => cursor.summary,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    result.skipped_invalid += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if nonempty_only && summary.message_count == 0 {
                continue;
            }
            result.sessions.push(summary);
        }
        if result.sessions.is_empty() && result.skipped_invalid > 0 {
            return Err(invalid(format!(
                "No recoverable chats. Invalid chat logs: {}. Files left unchanged.",
                result.skipped_invalid
            )));
        }
        result.sessions.sort_by(|a, b| {
            b.metadata
                .updated_at_ms
                .cmp(&a.metadata.updated_at_ms)
                .then(a.id.cmp(&b.id))
        });
        Ok(result)
    }

    /// Fork exactly the first `message_count` committed messages into a new session.
    /// Reject an out-of-range count; never invent missing messages from a damaged tail.
    pub fn fork(
        &self,
        id: &str,
        message_count: usize,
        title: impl Into<String>,
    ) -> io::Result<Session> {
        let source = self.resume(id)?;
        if message_count > source.messages.len() {
            return Err(invalid("fork count exceeds committed messages"));
        }
        let scope = self.load_provider_scope(id)?;
        let session = self.create_with_messages(
            title.into(),
            source.metadata.branch,
            Some(id.to_owned()),
            &source.messages[..message_count],
            false,
        )?;
        if let Some(mut scope) = scope {
            let _writer = self.claim_writer(&session.id)?;
            scope.opaque_before = scope.opaque_before.min(message_count);
            self.save_provider_scope(&session.id, &scope)?;
        }
        Ok(session)
    }

    fn check_directory(&self) -> io::Result<()> {
        reject_symlinks(&self.directory)?;
        check_private(&self.directory, true)
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if id.is_empty()
            || id.len() > 96
            || !id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err(invalid("invalid session identifier"));
        }
        Ok(self.directory.join(format!("{id}.jsonl")))
    }

    fn open_shared(&self, id: &str) -> io::Result<File> {
        let file = self.open_file(id)?;
        file.lock_shared()?;
        Ok(file)
    }

    fn open_file(&self, id: &str) -> io::Result<File> {
        self.check_directory()?;
        let path = self.path(id)?;
        reject_symlinks(&path)?;
        check_private(&path, false)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        no_follow(&mut options);
        let file = options.open(&path)?;
        check_file(&file)?;
        Ok(file)
    }

    fn create_with_messages(
        &self,
        title: String,
        branch: Option<String>,
        forked_from: Option<String>,
        messages: &[Message],
        auto_title_pending: bool,
    ) -> io::Result<Session> {
        self.check_directory()?;
        let time = now_ms()?;
        let metadata = Metadata {
            title,
            branch,
            forked_from,
            created_at_ms: time,
            updated_at_ms: time,
        };
        for _ in 0..32 {
            let id = format!(
                "s-{time:x}-{:x}-{:x}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            );
            let path = self.path(&id)?;
            let mut bytes = encode(Body::Header {
                id: id.clone(),
                project: self.project.clone(),
                metadata: metadata.clone(),
                auto_title_pending,
                semantic_titles: auto_title_pending,
            })?;
            for message in messages {
                let record = encode(Body::Message {
                    message: message.clone(),
                    updated_at_ms: time,
                    auto_title: None,
                })?;
                if (bytes.len() as u64).saturating_add(record.len() as u64) > MAX_SESSION_BYTES {
                    return Err(invalid("session exceeds byte limit"));
                }
                bytes.extend(record);
            }
            if bytes.len() as u64 > MAX_SESSION_BYTES {
                return Err(invalid("session exceeds byte limit"));
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            private_mode(&mut options);
            let mut file = match options.open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            file.lock()?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            // Ordinary directory handles cannot be opened/synced on Windows.
            // The regular session file is still synchronously committed above.
            #[cfg(unix)]
            File::open(&self.directory)?.sync_all()?;
            return Ok(Session {
                id,
                project: self.project.clone(),
                metadata,
                messages: messages.to_vec(),
                interrupted_bytes: 0,
                auto_title_pending,
                semantic_titles: auto_title_pending,
                title_refine_index: None,
                title_budget: Arc::new(tokio::sync::Mutex::new(3)),
                title_claimed: false,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "session identifier collisions",
        ))
    }

    fn read_session(&self, id: &str, file: &mut File) -> io::Result<(Session, u64)> {
        let (session, cursor) = self.read_journal(id, file, true, None)?;
        Ok((session, cursor.committed))
    }

    fn read_journal(
        &self,
        id: &str,
        file: &mut File,
        collect: bool,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<(Session, JournalCursor)> {
        let size = file.metadata()?.len();
        if size > MAX_SESSION_BYTES {
            return Err(invalid("session exceeds byte limit"));
        }
        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::with_capacity(size as usize);
        if cancel.is_some() {
            let mut bounded = file.take(MAX_SESSION_BYTES + 1);
            let mut chunk = [0; 64 * 1024];
            loop {
                check_resume_cancelled(cancel)?;
                let size = bounded.read(&mut chunk)?;
                if size == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..size]);
            }
        } else {
            file.take(MAX_SESSION_BYTES + 1).read_to_end(&mut bytes)?;
        }
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            return Err(invalid("session exceeds byte limit"));
        }
        let committed = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |index| index + 1);
        let mut session: Option<Session> = None;
        let mut message_count = 0;
        for (index, line) in bytes[..committed.saturating_sub(1)]
            .split(|b| *b == b'\n')
            .filter(|_| committed != 0)
            .enumerate()
        {
            if index % 128 == 0 {
                check_resume_cancelled(cancel)?;
            }
            let record: Record = serde_json::from_slice(line).map_err(|_| {
                invalid(format!(
                    "invalid record in session {id} at line {}",
                    index + 1
                ))
            })?;
            if record.schema_version != SCHEMA_VERSION {
                return Err(invalid("unsupported session schema"));
            }
            match (record.body, session.as_mut()) {
                (
                    Body::Header {
                        id: stored_id,
                        project,
                        metadata,
                        auto_title_pending,
                        semantic_titles,
                    },
                    None,
                ) if stored_id == id && project == self.project => {
                    validate_metadata(&metadata)?;
                    session = Some(Session {
                        id: stored_id,
                        project,
                        metadata,
                        messages: Vec::new(),
                        interrupted_bytes: (bytes.len() - committed) as u64,
                        auto_title_pending,
                        semantic_titles,
                        title_refine_index: None,
                        // Resuming an existing journal never starts a new naming job.
                        title_budget: Arc::new(tokio::sync::Mutex::new(0)),
                        title_claimed: false,
                    });
                }
                (
                    Body::Message {
                        message,
                        updated_at_ms,
                        auto_title,
                    },
                    Some(session),
                ) => {
                    restore_message(
                        session,
                        message,
                        updated_at_ms,
                        auto_title,
                        &mut message_count,
                        collect,
                    )?;
                }
                (
                    Body::Batch {
                        messages,
                        updated_at_ms,
                        mut auto_title,
                    },
                    Some(session),
                ) => {
                    if messages.is_empty()
                        || auto_title
                            .as_ref()
                            .is_some_and(|(index, _)| *index >= messages.len())
                    {
                        return Err(invalid("invalid session batch"));
                    }
                    for (index, message) in messages.into_iter().enumerate() {
                        let name = if auto_title.as_ref().is_some_and(|(at, _)| *at == index) {
                            auto_title.take().map(|(_, name)| name)
                        } else {
                            None
                        };
                        restore_message(
                            session,
                            message,
                            updated_at_ms,
                            name,
                            &mut message_count,
                            collect,
                        )?;
                    }
                }
                (
                    Body::Metadata {
                        metadata,
                        title_claimed,
                        semantic_title_claimed,
                        title_job,
                    },
                    Some(session),
                ) => {
                    validate_metadata(&metadata)?;
                    if metadata.created_at_ms != session.metadata.created_at_ms
                        || metadata.forked_from != session.metadata.forked_from
                        || metadata.updated_at_ms < session.metadata.updated_at_ms
                    {
                        return Err(invalid("invalid metadata transition"));
                    }
                    if let Some(index) = title_job {
                        if !session.semantic_titles
                            || title_claimed
                            || session.title_refine_index != Some(index)
                            || if semantic_title_claimed {
                                session.title_claimed || session.metadata.title != metadata.title
                            } else {
                                !session.title_claimed || !title::valid(&metadata.title)
                            }
                        {
                            return Err(invalid("invalid title job"));
                        }
                        session.title_claimed = semantic_title_claimed;
                        if !semantic_title_claimed {
                            session.auto_title_pending = false;
                            session.title_refine_index = None;
                        }
                    } else {
                        if (semantic_title_claimed && (title_claimed || !session.semantic_titles))
                            || ((title_claimed || semantic_title_claimed)
                                && (session.title_refine_index.is_none()
                                    || session.title_claimed
                                    || session.metadata.title != metadata.title))
                        {
                            return Err(invalid("invalid title claim"));
                        }
                        session.auto_title_pending = false;
                        session.title_refine_index = None;
                        session.title_claimed = title_claimed || semantic_title_claimed;
                    }
                    session.metadata = metadata;
                }
                _ => return Err(invalid("missing, duplicate, or mismatched session header")),
            }
        }
        let session = session.ok_or_else(|| invalid("no committed session header"))?;
        let cursor = JournalCursor::from_session(&session, committed as u64, message_count);
        self.save_cursor(id, file, cursor.clone());
        Ok((session, cursor))
    }
}

fn check_resume_cancelled(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "chat opening was superseded",
        ));
    }
    Ok(())
}

fn checked_journal_len(file: &File) -> io::Result<u64> {
    let len = file.metadata()?.len();
    if len > MAX_SESSION_BYTES {
        return Err(invalid("session exceeds byte limit"));
    }
    Ok(len)
}

fn read_window(file: &mut File, start: u64, size: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0; size];
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn complete_lines(bytes: &[u8], cut_prefix: bool) -> impl DoubleEndedIterator<Item = &[u8]> {
    let from = if cut_prefix {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |at| at + 1)
    } else {
        0
    };
    let to = bytes.iter().rposition(|byte| *byte == b'\n').unwrap_or(0);
    // Do not validate anything after EOF's last complete newline or the
    // first newline of a cut byte window (even if it happens to be aligned).
    let (slice, complete) = if from <= to && bytes.get(to) == Some(&b'\n') {
        (&bytes[from..to], true)
    } else {
        (&[][..], false)
    };
    slice.split(|byte| *byte == b'\n').filter(move |_| complete)
}

fn interrupted_tail(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(bytes.len(), |at| bytes.len() - at - 1)
}

fn parse_preview_record(line: &[u8], id: &str) -> io::Result<Record> {
    let record: Record = serde_json::from_slice(line)
        .map_err(|_| invalid(format!("invalid record near the edge of session {id}")))?;
    if record.schema_version != SCHEMA_VERSION {
        return Err(invalid("unsupported session schema"));
    }
    Ok(record)
}

fn checked_header(bytes: &[u8], id: &str, directory: &Path) -> io::Result<(Metadata, bool)> {
    let line = complete_lines(bytes, false)
        .next()
        .ok_or_else(|| invalid("no complete session header in preview"))?;
    match parse_preview_record(line, id)?.body {
        Body::Header {
            id: stored,
            project,
            metadata,
            auto_title_pending,
            semantic_titles,
        } if stored == id && project == directory => {
            validate_metadata(&metadata)?;
            Ok((metadata, auto_title_pending && semantic_titles))
        }
        _ => Err(invalid("missing or mismatched session header")),
    }
}

impl JournalCursor {
    fn from_session(session: &Session, committed: u64, message_count: usize) -> Self {
        Self {
            summary: SessionSummary {
                id: session.id.clone(),
                metadata: session.metadata.clone(),
                message_count,
                interrupted_bytes: session.interrupted_bytes,
            },
            committed,
            needs_title: session.needs_title(),
        }
    }
}

fn stale_journal() -> io::Error {
    io::Error::other(
        "session history changed in another process; reopen the chat before continuing",
    )
}

fn restore_message(
    session: &mut Session,
    message: Message,
    updated_at_ms: u64,
    auto_title: Option<String>,
    message_count: &mut usize,
    collect: bool,
) -> io::Result<()> {
    if updated_at_ms < session.metadata.updated_at_ms {
        return Err(invalid("nonmonotonic message time"));
    }
    if let Some(title) = auto_title {
        if !session.auto_title_pending
            || message.role != crate::provider::canonical::Role::User
            || !title::valid(&title)
        {
            return Err(invalid("invalid automatic title transition"));
        }
        // Replay older preview builds' inline titles as data only. Any of them
        // reserves the title and prevents a fresh request on resume.
        session.title_refine_index = Some(*message_count);
        session.title_claimed = false;
        session.metadata.title = title;
        session.auto_title_pending = session.semantic_titles;
    }
    session.metadata.updated_at_ms = updated_at_ms;
    if collect {
        session.messages.push(message);
    }
    *message_count += 1;
    Ok(())
}

fn validate_metadata(metadata: &Metadata) -> io::Result<()> {
    if metadata.updated_at_ms < metadata.created_at_ms {
        return Err(invalid("invalid metadata times"));
    }
    Ok(())
}

fn append_bytes(file: &mut File, committed: u64, bytes: &[u8]) -> io::Result<()> {
    if committed.saturating_add(bytes.len() as u64) > MAX_SESSION_BYTES {
        return Err(invalid("session exceeds byte limit"));
    }
    file.set_len(committed)?;
    file.seek(SeekFrom::Start(committed))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn encode(body: Body) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&Record {
        schema_version: SCHEMA_VERSION,
        body,
    })
    .map_err(|error| invalid(error.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn now_ms() -> io::Result<u64> {
    let value = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    u64::try_from(value).map_err(|_| invalid("timestamp overflow"))
}

fn project_slug(path: &Path) -> String {
    // FNV-1a is deterministic across processes, unlike DefaultHasher. The header
    // also verifies the full canonical path, so a hash collision fails closed.
    let mut hash = 0xcbf29ce484222325u64;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let label: String = name
        .chars()
        .take(40)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!(
        "{}-{hash:016x}",
        if label.is_empty() { "project" } else { &label }
    )
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn reject_symlinks(path: &Path) -> io::Result<()> {
    // Verbatim Windows paths treat '/' as an ordinary character rather than a
    // separator. Reject both spellings before component parsing so model-supplied
    // mixed slashes cannot disguise parent traversal at this boundary.
    #[cfg(windows)]
    if path
        .to_string_lossy()
        .split(['/', '\\'])
        .any(|part| part == "..")
    {
        return Err(invalid("parent traversal is not allowed"));
    }
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(invalid("parent traversal is not allowed"));
        }
        current.push(component);
        // A Windows drive/UNC prefix is not a filesystem entry until RootDir
        // completes it; probing a bare verbatim prefix fails with ERROR_INVALID_FUNCTION.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(invalid("symlinks are not allowed"))
            }
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) fn private_directory(path: &Path) -> io::Result<()> {
    reject_symlinks(path)?;
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    check_private(path, true)
}

pub(crate) fn check_private(path: &Path, directory: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || (if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        })
    {
        return Err(invalid("unexpected storage file type"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let expected = if directory { 0o700 } else { 0o600 };
        if metadata.permissions().mode() & 0o777 != expected {
            return Err(invalid("storage permissions must be private"));
        }
    }
    Ok(())
}

pub(crate) fn check_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("session must be a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o777 != 0o600 || metadata.nlink() != 1 {
            return Err(invalid("session must be private and have one link"));
        }
    }
    Ok(())
}

pub(crate) fn private_mode(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(options);
}

pub(crate) fn no_follow(options: &mut OpenOptions) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20000); // O_NOFOLLOW, without adding a libc dependency.
    }
    #[cfg(not(target_os = "linux"))]
    let _ = options;
}
