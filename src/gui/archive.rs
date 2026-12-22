//! Durable message metadata and cancellable saved-history search.
//! The journal is authoritative; SQLite is a replaceable search projection.
use super::ChatMessage;
use super::identity::{ConversationKey, LogicalNetworkKey, MessageRef};
use super::logging::{LogSpan, file_generation, line_digest, line_record_id};
use base64::Engine;
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn new_record_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("operating system randomness unavailable");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn epoch_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ArchiveRecord {
    pub id: String,
    pub conversation: ConversationKey,
    pub received_at: Option<i64>,
    pub display_time: String,
    pub server_time: Option<String>,
    pub msgid: Option<String>,
    pub account: Option<String>,
    pub reply_to: Option<String>,
    pub sender: String,
    pub body: String,
    pub action: bool,
    pub system: bool,
    #[serde(default)]
    pub redacted: bool,
    #[serde(default)]
    pub legacy: bool,
    #[serde(default)]
    pub text_span: Option<LogSpan>,
    #[serde(default)]
    pub reactions: Vec<super::message_ui::ReactionGroup>,
}

impl ArchiveRecord {
    pub(crate) fn from_message(conversation: ConversationKey, message: &ChatMessage) -> Self {
        Self {
            id: message.message_key.clone(),
            conversation,
            received_at: Some(epoch_now()),
            display_time: message.timestamp.clone(),
            server_time: message.server_time.clone(),
            msgid: message.msgid.clone(),
            account: message.account.clone(),
            reply_to: message.reply_to.clone(),
            sender: message.sender.clone(),
            body: message.content.clone(),
            action: message.is_action,
            system: message.is_system,
            redacted: false,
            legacy: false,
            text_span: None,
            reactions: message.reactions.clone(),
        }
    }
    pub(crate) fn reference(&self) -> MessageRef {
        MessageRef {
            conversation: self.conversation.clone(),
            archive_id: Some(self.id.clone()),
            server_msgid: self.msgid.clone(),
            server_time: self.server_time.clone(),
        }
    }
    pub(crate) fn occurred_at(&self) -> Option<i64> {
        self.server_time
            .as_ref()
            .and_then(|time| {
                crate::irc::IrcMessage::parse(&format!("@time={time} :archive NOTICE * :time"))
            })
            .and_then(|message| message.get_server_time())
            .map(|time| time.min(i64::MAX as u64) as i64)
            .or(self.received_at)
    }
}

/// Keyset position of the last row of a result page: the coalesced `occurred`
/// time and the table rowid, in the order results are sorted.
pub(crate) type SearchCursor = (i64, i64);

#[derive(Clone, Debug, Default)]
pub(crate) struct SearchQuery {
    pub network_pattern: String,
    pub text: String,
    pub network: Option<LogicalNetworkKey>,
    pub target: Option<String>,
    /// Other spellings of `target` that also name the conversation (at most
    /// three), for when the casemapping that stored it is unknown.
    pub target_also: Vec<String>,
    pub sender: String,
    pub from: Option<i64>,
    pub until: Option<i64>,
    pub include_undated: bool,
    /// Continue strictly after this position. Unlike an OFFSET, new, redacted
    /// or removed rows cannot shift where the next page starts.
    pub after: Option<SearchCursor>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ArchiveStatus {
    pub indexing: bool,
    pub records: usize,
    pub error: Option<String>,
}

pub(crate) enum ArchiveReply {
    Restored {
        token: u64,
        reference: MessageRef,
        records: Vec<ArchiveRecord>,
    },
    RestoredError {
        token: u64,
        message: String,
    },
    Search {
        generation: u64,
        records: Vec<ArchiveRecord>,
        /// Cursor for the next page, present only when more rows match.
        next: Option<SearchCursor>,
    },
    Context {
        generation: u64,
        reference: MessageRef,
        records: Vec<ArchiveRecord>,
    },
    Error {
        generation: u64,
        message: String,
    },
    ContextError {
        generation: u64,
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum JournalEvent {
    Upsert {
        record: Box<ArchiveRecord>,
    },
    Redact {
        conversation: ConversationKey,
        msgid: String,
    },
    Reaction {
        conversation: ConversationKey,
        msgid: String,
        actor: String,
        emoji: String,
        present: bool,
    },
}

enum Task {
    ApplyRedactions,
    #[cfg(test)]
    Pause(mpsc::SyncSender<()>, mpsc::Receiver<()>),
    Restore(u64, MessageRef, usize),
    Event(JournalEvent),
    Search(u64, SearchQuery),
    Context(u64, MessageRef, usize),
    Flush(mpsc::SyncSender<bool>),
}

#[cfg(test)]
pub(crate) struct TestSink(mpsc::Receiver<Task>);
#[cfg(test)]
impl TestSink {
    pub(crate) fn queued(&self) -> usize {
        self.0.try_iter().count()
    }
}

#[derive(Clone, Default)]
pub(crate) struct ArchiveClient {
    tx: Option<mpsc::SyncSender<Task>>,
    generation: Arc<AtomicU64>,
    context_generation: Arc<AtomicU64>,
    status: Arc<Mutex<ArchiveStatus>>,
    stop: Arc<AtomicBool>,
    redactions: Arc<Mutex<HashSet<(ConversationKey, String)>>>,
    pending_redactions: Arc<Mutex<HashSet<(ConversationKey, String)>>>,
    redacted_ids: Arc<Mutex<HashSet<(ConversationKey, String)>>>,
    /// Text-log lines (keyed like scrollback rebuilt from them) whose archive
    /// record is redacted, so reloaded history can omit them.
    redacted_lines: Arc<Mutex<HashSet<String>>>,
    redacted_lines_version: Arc<AtomicU64>,
    available: Arc<AtomicBool>,
    query_failure: Arc<Mutex<Option<ArchiveReply>>>,
    context_failure: Arc<Mutex<Option<ArchiveReply>>>,
}

impl ArchiveClient {
    pub(crate) fn is_enabled(&self) -> bool {
        self.tx.is_some() && self.available.load(Ordering::Acquire)
    }
    pub(crate) fn restore_context(&self, token: u64, reference: MessageRef, radius: usize) -> bool {
        self.submit(Task::Restore(token, reference, radius.min(250)))
    }
    fn submit(&self, task: Task) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        if !self.available.load(Ordering::Acquire) {
            return false;
        }
        match tx.try_send(task) {
            Ok(()) => true,
            Err(error) => {
                if matches!(error, mpsc::TrySendError::Disconnected(_)) {
                    self.available.store(false, Ordering::Release);
                }
                self.status.lock().unwrap().error=Some("History archive is unavailable or its queue is full; some new history may not be saved".into());
                false
            }
        }
    }
    pub(crate) fn upsert(&self, record: ArchiveRecord) -> bool {
        if super::commands::service_message_contains_credentials(
            &record.conversation.target,
            &record.body,
        ) {
            return false;
        }
        self.submit(Task::Event(JournalEvent::Upsert {
            record: Box::new(record),
        }))
    }
    pub(crate) fn is_redacted(&self, reference: &MessageRef) -> bool {
        reference.server_msgid.as_ref().is_some_and(|msgid| {
            self.redactions
                .lock()
                .unwrap()
                .contains(&(reference.conversation.clone(), msgid.clone()))
        }) || reference.archive_id.as_ref().is_some_and(|id| {
            self.redacted_ids
                .lock()
                .unwrap()
                .contains(&(reference.conversation.clone(), id.clone()))
        })
    }
    pub(crate) fn redact_reference(&self, reference: &MessageRef) {
        if let Some(id) = &reference.archive_id {
            self.redacted_ids
                .lock()
                .unwrap()
                .insert((reference.conversation.clone(), id.clone()));
        }
        if let Some(msgid) = &reference.server_msgid {
            self.redact(reference.conversation.clone(), msgid.clone());
        }
    }
    pub(crate) fn is_line_redacted(&self, key: &str) -> bool {
        self.redacted_lines.lock().unwrap().contains(key)
    }
    /// Changes whenever a line is added to the redacted set.
    pub(crate) fn redacted_lines_version(&self) -> u64 {
        self.redacted_lines_version.load(Ordering::Acquire)
    }
    fn note_redacted_lines(&self, spans: Vec<(String, u64, u64, String)>) {
        if spans.is_empty() {
            return;
        }
        let mut lines = self.redacted_lines.lock().unwrap();
        let mut added = false;
        for (generation, offset, len, digest) in spans {
            added |= lines.insert(super::logging::span_record_id(&LogSpan {
                path: String::new(),
                generation,
                offset,
                len,
                digest,
            }));
        }
        if added {
            self.redacted_lines_version.fetch_add(1, Ordering::Release);
        }
    }
    pub(crate) fn apply_redactions(&self, record: &mut ArchiveRecord) {
        if record.redacted || self.is_redacted(&record.reference()) {
            record.redacted = true;
            record.body.clear();
        }
    }
    pub(crate) fn redact(&self, conversation: ConversationKey, msgid: String) {
        // Privacy takes effect before the worker queue, including already returned UI rows.
        let key = (conversation, msgid);
        if !self.redactions.lock().unwrap().insert(key.clone()) {
            return;
        }
        // Unlike ordinary history, privacy controls must survive a full queue.
        // The deduplicated outbox is drained before queued work and flush barriers.
        self.pending_redactions.lock().unwrap().insert(key);
        if let Some(tx) = &self.tx
            && let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(Task::ApplyRedactions)
        {
            self.available.store(false, Ordering::Release);
            self.status.lock().unwrap().error = Some(
                "History archive is unavailable; a message redaction could not be saved".into(),
            );
        }
    }
    /// A client whose queue holds `capacity` tasks and nothing consumes them;
    /// beyond that every submit fails like a full archive queue.
    #[cfg(test)]
    pub(crate) fn test_sink(capacity: usize) -> (Self, TestSink) {
        let (tx, rx) = mpsc::sync_channel(capacity);
        let client = Self {
            tx: Some(tx),
            available: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        (client, TestSink(rx))
    }
    pub(crate) fn reaction(
        &self,
        conversation: ConversationKey,
        msgid: String,
        actor: String,
        emoji: String,
        present: bool,
    ) -> bool {
        self.submit(Task::Event(JournalEvent::Reaction {
            conversation,
            msgid,
            actor,
            emoji,
            present,
        }))
    }
    pub(crate) fn search(&self, query: SearchQuery) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.submit(Task::Search(generation, query)) {
            self.fail_query(generation);
        }
        generation
    }
    pub(crate) fn context(&self, reference: MessageRef, radius: usize) -> u64 {
        let generation = self.context_generation.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.submit(Task::Context(generation, reference, radius.min(250))) {
            let message = self
                .status
                .lock()
                .unwrap()
                .error
                .clone()
                .unwrap_or_else(|| "History archive is unavailable".into());
            *self.context_failure.lock().unwrap() = Some(ArchiveReply::ContextError {
                generation,
                message,
            });
        }
        generation
    }
    fn fail_query(&self, generation: u64) {
        let message = self
            .status
            .lock()
            .unwrap()
            .error
            .clone()
            .unwrap_or_else(|| "History archive is unavailable".into());
        *self.query_failure.lock().unwrap() = Some(ArchiveReply::Error {
            generation,
            message,
        });
    }
    pub(crate) fn cancel_query(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn cancel_context(&self) {
        self.context_generation.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn status(&self) -> ArchiveStatus {
        self.status.lock().unwrap().clone()
    }
    pub(crate) fn flush_barrier(&self, timeout: Duration) -> bool {
        if self.tx.is_none() {
            return true;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.submit(Task::Flush(tx)) && rx.recv_timeout(timeout).unwrap_or(false)
    }
}

#[derive(Default)]
pub(crate) struct ArchiveService {
    pub client: ArchiveClient,
    replies: Option<mpsc::Receiver<ArchiveReply>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ArchiveService {
    pub(crate) fn open(config_root: &Path) -> Self {
        Self::start(Some(config_root.to_path_buf()))
    }
    #[cfg(test)]
    fn memory() -> Self {
        Self::start(None)
    }
    fn start(root: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::sync_channel(4096);
        let (reply_tx, reply_rx) = mpsc::channel();
        let client = ArchiveClient {
            tx: Some(tx),
            available: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        client.status.lock().unwrap().indexing = true;
        let worker_client = client.clone();
        let worker = std::thread::spawn(move || {
            let mut deferred = VecDeque::new();
            let dir = root.as_ref().map(|root| root.join("archive"));
            if let Err(error) = run_archive(root, &rx, &reply_tx, &worker_client, &mut deferred) {
                if let Some(dir) = &dir {
                    request_rebuild(dir, &error);
                }
                worker_client.available.store(false, Ordering::Release);
                let mut status = worker_client.status.lock().unwrap();
                status.error = Some(format!("History archive: {error}"));
                status.indexing = false;
                drop(status);
                for task in deferred.into_iter().chain(rx.try_iter()) {
                    match task {
                        Task::Restore(token, ..) => {
                            let _ = reply_tx.send(ArchiveReply::RestoredError {
                                token,
                                message: "History archive is unavailable".into(),
                            });
                        }
                        Task::Flush(response) => {
                            let _ = response.send(false);
                        }
                        Task::Search(generation, _) => {
                            let _ = reply_tx.send(ArchiveReply::Error {
                                generation,
                                message: "History archive is unavailable".into(),
                            });
                        }
                        Task::Context(generation, ..) => {
                            let _ = reply_tx.send(ArchiveReply::ContextError {
                                generation,
                                message: "History archive is unavailable".into(),
                            });
                        }
                        _ => {}
                    }
                }
            }
        });
        Self {
            client,
            replies: Some(reply_rx),
            worker: Some(worker),
        }
    }
    pub(crate) fn poll(&self) -> Vec<ArchiveReply> {
        let mut replies = Vec::new();
        if let Some(error) = self.client.query_failure.lock().unwrap().take() {
            replies.push(error);
        }
        if let Some(error) = self.client.context_failure.lock().unwrap().take() {
            replies.push(error);
        }
        if let Some(rx) = &self.replies {
            replies.extend(rx.try_iter().take(32 - replies.len()));
        }
        for reply in &mut replies {
            match reply {
                ArchiveReply::Search { records, .. }
                | ArchiveReply::Context { records, .. }
                | ArchiveReply::Restored { records, .. } => {
                    for record in records {
                        self.client.apply_redactions(record);
                    }
                }
                _ => {}
            }
        }
        replies
    }
}

impl Drop for ArchiveService {
    fn drop(&mut self) {
        self.client.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            while !worker.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    super::logging::tighten_private_dir(path)?;
    Ok(())
}

fn private_append(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

const SCHEMA_VERSION: i64 = 2;
const MAX_ARCHIVE_LINE: usize = 1024 * 1024;
const MAX_JOURNAL_RECORD: usize = 64 * 1024 * 1024;
const JOURNAL_CHUNK_BYTES: usize = 256 * 1024;
const JOURNAL_RECORD_TOO_LARGE: &str =
    "A history entry exceeds the 64 MiB archive limit and was not saved";

#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum JournalFrame {
    Chunk {
        version: u8,
        id: String,
        index: usize,
        parts: usize,
        total: usize,
        sha256: String,
        data: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JournalLine {
    Event(JournalEvent),
    Frame(JournalFrame),
}

enum JournalWriteError {
    TooLarge,
    Failed(String),
}
impl JournalWriteError {
    fn message(self) -> String {
        match self {
            Self::TooLarge => JOURNAL_RECORD_TOO_LARGE.into(),
            Self::Failed(message) => message,
        }
    }
}

struct ArchiveJournal {
    file: Option<File>,
    dir: PathBuf,
    name: String,
    digest: Sha256,
    previous: Vec<(String, String)>,
    /// Holds an event the index does not. Its manifest is not saved from then
    /// on, so that the next start replays it.
    ahead: bool,
}
impl Write for ArchiveJournal {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("archive journal handle is closed"))?;
        let written = file.write(bytes)?;
        self.digest.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("archive journal handle is closed"))?;
        file.flush()
    }
}
impl ArchiveJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<(), JournalWriteError> {
        struct Limited {
            bytes: Vec<u8>,
            exceeded: bool,
        }
        impl Write for Limited {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > MAX_JOURNAL_RECORD.saturating_sub(self.bytes.len()) {
                    self.exceeded = true;
                    return Err(std::io::Error::other(JOURNAL_RECORD_TOO_LARGE));
                }
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut encoded = Limited {
            bytes: Vec::new(),
            exceeded: false,
        };
        if let Err(error) = serde_json::to_writer(&mut encoded, event) {
            return Err(if encoded.exceeded {
                JournalWriteError::TooLarge
            } else {
                JournalWriteError::Failed(error.to_string())
            });
        }
        let result = (|| -> std::io::Result<()> {
            if encoded.bytes.len() <= MAX_ARCHIVE_LINE {
                self.write_all(&encoded.bytes)?;
                return self.write_all(b"\n");
            }
            let id = new_record_id();
            let sha256 = line_digest(&encoded.bytes);
            let parts = encoded.bytes.len().div_ceil(JOURNAL_CHUNK_BYTES);
            for (index, bytes) in encoded.bytes.chunks(JOURNAL_CHUNK_BYTES).enumerate() {
                let frame = JournalFrame::Chunk {
                    version: 1,
                    id: id.clone(),
                    index,
                    parts,
                    total: encoded.bytes.len(),
                    sha256: sha256.clone(),
                    data: base64::engine::general_purpose::STANDARD.encode(bytes),
                };
                serde_json::to_writer(&mut *self, &frame).map_err(std::io::Error::other)?;
                self.write_all(b"\n")?;
            }
            Ok(())
        })();
        result.map_err(|error| JournalWriteError::Failed(error.to_string()))
    }

    /// Rewrite every journal file without the bodies of the targeted records.
    /// A file that cannot be rewritten is left exactly as it was; the first
    /// such failure is returned after the remaining files were attempted. A
    /// failure to continue appending to the rewritten active journal is fatal.
    fn scrub(&mut self, db: &Connection, targets: &ScrubTargets) -> Result<(), ScrubError> {
        let mut failure = None;
        let mut rewritten = false;
        let names: Vec<String> = self
            .previous
            .iter()
            .map(|(name, _)| name.clone())
            .chain(std::iter::once(self.name.clone()))
            .collect();
        for name in names {
            let path = self.dir.join(&name);
            let is_active = name == self.name;
            if is_active {
                // Close the active handle before renaming over it so Windows
                // non-NTFS filesystems (SMB, exFAT, FAT32) do not reject the
                // rename while the file is still open.
                if let Some(mut file) = self.file.take() {
                    let _ = file.flush();
                }
            }
            let result = scrub_journal_file(&path, targets);
            if is_active {
                self.file =
                    Some(private_append(&path).map_err(|e| ScrubError::Fatal(e.to_string()))?);
            }
            match result {
                Ok(None) => {}
                Ok(Some(digest)) => {
                    rewritten = true;
                    if is_active {
                        self.digest = digest;
                    } else if let Some(entry) = self.previous.iter_mut().find(|e| e.0 == name) {
                        entry.1 = hex_digest(&digest);
                    }
                }
                Err(error) => {
                    tracing::warn!("Could not remove redacted text from {name}: {error}");
                    failure.get_or_insert(error);
                }
            }
        }
        if rewritten {
            self.sync(db).map_err(ScrubError::Fatal)?;
        }
        failure.map_or(Ok(()), |error| Err(ScrubError::Failed(error)))
    }

    fn sync(&mut self, db: &Connection) -> Result<(), String> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| "archive journal handle is closed".to_string())?;
        file.flush()
            .and_then(|_| file.sync_data())
            .map_err(describe)?;
        if self.ahead {
            return Ok(());
        }
        let mut sources = self.previous.clone();
        sources.push((
            self.name.clone(),
            self.digest
                .clone()
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        ));
        save_journal_manifest(db, &sources)
    }
}

enum ScrubError {
    /// The archive can no longer be trusted to append correctly.
    Fatal(String),
    /// Some journal could not be rewritten; it was left untouched.
    Failed(String),
}

fn hex_digest(digest: &Sha256) -> String {
    digest
        .clone()
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The records whose bodies a journal rewrite removes.
#[derive(Default)]
struct ScrubTargets {
    ids: HashSet<String>,
    msgids: HashMap<String, Vec<ConversationKey>>,
}
impl ScrubTargets {
    fn matches(&self, record: &ArchiveRecord) -> bool {
        self.ids.contains(&record.id)
            || record
                .msgid
                .as_ref()
                .and_then(|msgid| self.msgids.get(msgid))
                .is_some_and(|conversations| conversations.contains(&record.conversation))
    }
    fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.msgids.is_empty()
    }
    /// Also reach journal events written under ids that were merged into a
    /// targeted record before it acquired its server identity.
    fn follow_redirects(&mut self, db: &Connection) -> Result<(), String> {
        let mut frontier: Vec<String> = self.ids.iter().cloned().collect();
        for _ in 0..32 {
            let mut next = Vec::new();
            for survivor in &frontier {
                let mut stmt = db
                    .prepare("SELECT id FROM redirects WHERE survivor=?1")
                    .map_err(describe)?;
                let merged = stmt
                    .query_map([survivor], |r| r.get::<_, String>(0))
                    .map_err(describe)?;
                for id in merged {
                    let id = id.map_err(describe)?;
                    if self.ids.insert(id.clone()) {
                        next.push(id);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        Ok(())
    }
    /// Targets for server redactions just applied. A redaction naming a
    /// message the archive never stored has nothing in any journal to remove.
    fn for_redactions(
        db: &Connection,
        redactions: &[(ConversationKey, String)],
    ) -> Result<Self, String> {
        let mut targets = Self::default();
        for (conversation, msgid) in redactions {
            let encoded = serde_json::to_string(conversation).map_err(describe)?;
            let mut stmt = db
                .prepare("SELECT id FROM records WHERE conversation=?1 AND msgid=?2")
                .map_err(describe)?;
            let ids = stmt
                .query_map(params![encoded, msgid], |r| r.get::<_, String>(0))
                .map_err(describe)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(describe)?;
            if !ids.is_empty() {
                targets.ids.extend(ids);
                targets
                    .msgids
                    .entry(msgid.clone())
                    .or_default()
                    .push(conversation.clone());
            }
        }
        targets.follow_redirects(db)?;
        Ok(targets)
    }
    /// Targets for every redaction the projection knows about.
    fn for_all_redactions(db: &Connection) -> Result<Self, String> {
        let mut targets = Self::default();
        let mut stmt = db
            .prepare("SELECT id FROM records WHERE deleted=1")
            .map_err(describe)?;
        for id in stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(describe)?
        {
            targets.ids.insert(id.map_err(describe)?);
        }
        let mut stmt = db
            .prepare("SELECT conversation,msgid FROM tombstones")
            .map_err(describe)?;
        let tombstones = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(describe)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(describe)?;
        for (conversation, msgid) in tombstones {
            if let Ok(conversation) = serde_json::from_str::<ConversationKey>(&conversation) {
                targets.msgids.entry(msgid).or_default().push(conversation);
            }
        }
        targets.follow_redirects(db)?;
        Ok(targets)
    }
}

/// Byte patterns a journal line must contain to concern a scrub: every target
/// id and msgid in the form serde_json writes it. A line holding none of them
/// cannot be a targeted record, so it is never parsed.
struct NeedleSet {
    /// `None` if the matcher could not be built: then every line is parsed.
    matcher: Option<aho_corasick::AhoCorasick>,
}
impl NeedleSet {
    fn new(targets: &ScrubTargets) -> Self {
        let escaped = |text: &String| {
            let quoted = serde_json::to_string(text).unwrap_or_default();
            quoted
                .get(1..quoted.len().saturating_sub(1))
                .unwrap_or_default()
                .to_string()
        };
        let needles = targets.ids.iter().chain(targets.msgids.keys()).map(escaped);
        Self {
            matcher: aho_corasick::AhoCorasick::new(needles).ok(),
        }
    }
    fn found_in(&self, haystack: &[u8]) -> bool {
        self.matcher
            .as_ref()
            .is_none_or(|matcher| matcher.is_match(haystack))
    }
}

#[cfg(test)]
thread_local! {
    /// Journal lines (or reassembled records) the scrubber parsed as JSON.
    static SCRUB_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn note_scrub_parse() {
    #[cfg(test)]
    SCRUB_PARSES.with(|count| count.set(count.get() + 1));
}

struct HashingWriter<W: Write> {
    inner: W,
    digest: Sha256,
}
impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.digest.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct ScrubLine {
    bytes: Vec<u8>,
    /// Longer than the record limit: `bytes` is only its beginning and the
    /// rest, up to the newline, is still unread.
    oversized: bool,
}
fn read_scrub_line(reader: &mut impl BufRead, limit: usize) -> std::io::Result<Option<ScrubLine>> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!bytes.is_empty()).then_some(ScrubLine {
                bytes,
                oversized: false,
            }));
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        if bytes.len().saturating_add(take) > limit {
            return Ok(Some(ScrubLine {
                bytes,
                oversized: true,
            }));
        }
        let ends = available[take - 1] == b'\n';
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if ends {
            return Ok(Some(ScrubLine {
                bytes,
                oversized: false,
            }));
        }
    }
}
fn copy_rest_of_line(reader: &mut impl BufRead, out: &mut dyn Write) -> std::io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        let ends = available[take - 1] == b'\n';
        out.write_all(&available[..take])?;
        reader.consume(take);
        if ends {
            return Ok(());
        }
    }
}

/// Copy one journal to `out`, replacing each targeted Upsert (single-line or
/// reassembled from checked chunk frames) with the same record carrying no
/// body. Every other byte is copied unchanged, including lines this build
/// cannot parse, unless such a line mentions a target (it is dropped). Returns whether anything was replaced; with `stop_at_first` it
/// returns as soon as the first replacement is found, without finishing `out`.
fn rewrite_journal(
    path: &Path,
    targets: &ScrubTargets,
    out: &mut dyn Write,
    stop_at_first: bool,
) -> Result<bool, String> {
    const CHUNK_PREFIX: &[u8] = b"{\"event\":\"chunk\"";
    let needles = NeedleSet::new(targets);
    struct Run {
        id: String,
        parts: usize,
        total: usize,
        sha256: String,
        next: usize,
        bytes: Vec<u8>,
        raw: Vec<Vec<u8>>,
    }
    fn flush_run(run: &mut Option<Run>, out: &mut dyn Write) -> Result<(), String> {
        if let Some(run) = run.take() {
            for line in run.raw {
                out.write_all(&line).map_err(describe)?;
            }
        }
        Ok(())
    }
    fn needs_scrub(targets: &ScrubTargets, record: &ArchiveRecord) -> bool {
        targets.matches(record) && (!record.body.is_empty() || !record.redacted)
    }
    fn scrubbed(record: &ArchiveRecord) -> Result<Vec<u8>, String> {
        let mut record = record.clone();
        record.body.clear();
        record.redacted = true;
        let mut line = serde_json::to_vec(&JournalEvent::Upsert {
            record: Box::new(record),
        })
        .map_err(describe)?;
        line.push(b'\n');
        Ok(line)
    }
    let io = |e: std::io::Error| e.to_string();
    let mut reader = BufReader::new(File::open(path).map_err(io)?);
    let mut run: Option<Run> = None;
    let mut changed = false;
    while let Some(line) = read_scrub_line(&mut reader, MAX_JOURNAL_RECORD).map_err(io)? {
        let bytes = line.bytes;
        if line.oversized {
            flush_run(&mut run, out)?;
            out.write_all(&bytes).map_err(io)?;
            copy_rest_of_line(&mut reader, out).map_err(io)?;
            continue;
        }
        // Only chunk frames can extend a run, and only a line holding a target
        // can be one to scrub; every other line is carried over unparsed.
        if !bytes.starts_with(CHUNK_PREFIX) && !needles.found_in(&bytes) {
            flush_run(&mut run, out)?;
            out.write_all(&bytes).map_err(io)?;
            continue;
        }
        note_scrub_parse();
        match serde_json::from_slice::<JournalLine>(&bytes) {
            Ok(JournalLine::Event(event)) => {
                flush_run(&mut run, out)?;
                match &event {
                    JournalEvent::Upsert { record } if needs_scrub(targets, record) => {
                        changed = true;
                        if stop_at_first {
                            return Ok(true);
                        }
                        out.write_all(&scrubbed(record)?).map_err(io)?;
                    }
                    _ => out.write_all(&bytes).map_err(io)?,
                }
            }
            Ok(JournalLine::Frame(JournalFrame::Chunk {
                version,
                id,
                index,
                parts,
                total,
                sha256,
                data,
            })) => {
                // The same frame checks replay applies; anything that fails
                // them is not a record and is carried over untouched.
                let valid = version == 1
                    && total > MAX_ARCHIVE_LINE
                    && total <= MAX_JOURNAL_RECORD
                    && parts == total.div_ceil(JOURNAL_CHUNK_BYTES)
                    && index < parts
                    && id.len() == 32
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                    && sha256.len() == 64
                    && sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    && data.len() <= JOURNAL_CHUNK_BYTES.div_ceil(3) * 4;
                let decoded = valid
                    .then(|| base64::engine::general_purpose::STANDARD.decode(&data).ok())
                    .flatten()
                    .filter(|decoded| {
                        decoded.len()
                            == (total - index * JOURNAL_CHUNK_BYTES).min(JOURNAL_CHUNK_BYTES)
                    });
                let Some(decoded) = decoded else {
                    flush_run(&mut run, out)?;
                    out.write_all(&bytes).map_err(io)?;
                    continue;
                };
                if index == 0 {
                    flush_run(&mut run, out)?;
                    run = Some(Run {
                        id: id.clone(),
                        parts,
                        total,
                        sha256: sha256.clone(),
                        next: 0,
                        bytes: Vec::new(),
                        raw: Vec::new(),
                    });
                }
                let continues = run.as_ref().is_some_and(|run| {
                    run.id == id
                        && run.parts == parts
                        && run.total == total
                        && run.sha256 == sha256
                        && run.next == index
                });
                if !continues {
                    flush_run(&mut run, out)?;
                    out.write_all(&bytes).map_err(io)?;
                    continue;
                }
                let current = run.as_mut().expect("run continues");
                current.bytes.extend_from_slice(&decoded);
                current.raw.push(bytes);
                current.next += 1;
                if current.next == parts {
                    let complete = run.take().expect("run completes");
                    if complete.bytes.len() == total
                        && line_digest(&complete.bytes) == sha256
                        && needles.found_in(&complete.bytes)
                        && {
                            note_scrub_parse();
                            true
                        }
                        && let Ok(JournalEvent::Upsert { record }) =
                            serde_json::from_slice::<JournalEvent>(&complete.bytes)
                        && needs_scrub(targets, &record)
                    {
                        changed = true;
                        if stop_at_first {
                            return Ok(true);
                        }
                        out.write_all(&scrubbed(&record)?).map_err(io)?;
                    } else {
                        for line in complete.raw {
                            out.write_all(&line).map_err(io)?;
                        }
                    }
                }
            }
            Err(_) => {
                flush_run(&mut run, out)?;
                if needles.found_in(&bytes) {
                    // A torn or unreadable line is never replayed, but it may
                    // still hold a redacted body: drop it rather than keep it.
                    tracing::warn!(
                        "Dropping an unreadable history journal line that mentions a redacted message"
                    );
                    changed = true;
                    if stop_at_first {
                        return Ok(true);
                    }
                } else {
                    out.write_all(&bytes).map_err(io)?;
                }
            }
        }
    }
    flush_run(&mut run, out)?;
    Ok(changed)
}

/// Atomically replace one journal with its scrubbed copy. Returns the digest
/// state of the new content, or `None` when nothing in the file was targeted.
/// The original is only replaced by a complete, synced temporary file; on any
/// error it is untouched and the temporary file is removed.
fn scrub_journal_file(path: &Path, targets: &ScrubTargets) -> Result<Option<Sha256>, String> {
    if targets.is_empty() || !rewrite_journal(path, targets, &mut std::io::sink(), true)? {
        return Ok(None);
    }
    #[cfg(test)]
    if OBSTRUCTED_SCRUBS
        .lock()
        .unwrap()
        .iter()
        .any(|obstructed| obstructed == path)
    {
        return Err("the test obstructed this rewrite".into());
    }
    // A name of its own, created exclusively: two writers sharing one fixed
    // name could interleave their copies, or remove each other's (#417).
    let temporary = path.with_extension(format!("jsonl.{}.scrub", new_record_id()));
    let result = (|| -> Result<Sha256, String> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&temporary).map_err(describe)?;
        let mut out = HashingWriter {
            inner: BufWriter::new(file),
            digest: Sha256::new(),
        };
        rewrite_journal(path, targets, &mut out, false)?;
        let HashingWriter { inner, digest } = out;
        let file = inner.into_inner().map_err(describe)?;
        file.sync_all().map_err(describe)?;
        drop(file);
        fs::rename(&temporary, path).map_err(describe)?;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            File::open(dir)
                .and_then(|dir| dir.sync_all())
                .map_err(describe)?;
        }
        Ok(digest)
    })();
    match result {
        Ok(digest) => Ok(Some(digest)),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// Journals whose rewrite fails, so tests can exercise a failed scrub: the
/// temporary name is random, and the tests may run as root.
#[cfg(test)]
static OBSTRUCTED_SCRUBS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Archive directories whose startup indexing is held back, so tests can act
/// while it is still running.
#[cfg(test)]
static STALLED_INDEXING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
fn indexing_stalled(dir: &Path) -> bool {
    STALLED_INDEXING
        .lock()
        .unwrap()
        .iter()
        .any(|stalled| stalled == dir)
}

/// A temporary copy untouched this long belongs to a rewrite that died: no
/// live rewrite takes an hour, and another instance's may still be running.
const STALE_SCRUB_AGE: Duration = Duration::from_secs(60 * 60);

/// Interrupted rewrites leave a temporary copy beside the intact original.
/// Only `.jsonl` files are journals, so it is never replayed; remove it once
/// it is old enough that no writer can still own it (#417).
fn remove_stale_scrub_files(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let stale = entry
                .metadata()
                .ok()
                .filter(fs::Metadata::is_file)
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= STALE_SCRUB_AGE);
            if stale && path.extension().is_some_and(|ext| ext == "scrub") {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn journal_manifest(sources: &[(String, String)]) -> Result<String, String> {
    serde_json::to_vec(sources)
        .map(|bytes| line_digest(&bytes))
        .map_err(describe)
}
fn save_journal_manifest(db: &Connection, sources: &[(String, String)]) -> Result<(), String> {
    db.execute(
        "INSERT OR REPLACE INTO journal_manifest VALUES(1,?1)",
        [journal_manifest(sources)?],
    )
    .map(|_| ())
    .map_err(describe)
}

/// Empty the projection before a rebuild. Dropping the search table costs next
/// to nothing, where deleting its rows one secure delete at a time took
/// minutes (#457).
fn reset_projection(db: &Connection) -> Result<(), String> {
    db.execute_batch(&format!(
        "BEGIN IMMEDIATE;
        DROP TABLE IF EXISTS record_search;
        DELETE FROM records; DELETE FROM tombstones;
        DELETE FROM reactions; DELETE FROM redirects; DELETE FROM sources;
        DELETE FROM legacy_sources; DELETE FROM text_copies; DELETE FROM journal_manifest; DELETE FROM log_progress;
        {SEARCH_TABLE}
        INSERT INTO record_search(record_search, rank) VALUES('secure-delete', 1);
        COMMIT;"
    ))
    .map_err(describe)?;
    // The write-ahead log may still hold the pages just dropped.
    let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    Ok(())
}

/// The digest `replay_journal` would report for this file, without projecting
/// it. Returns `None` when `tick` asks to stop.
fn hash_journal(
    path: &Path,
    tick: &mut dyn FnMut() -> Result<bool, String>,
) -> Result<Option<String>, String> {
    let mut file = File::open(path).map_err(describe)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; JOURNAL_CHUNK_BYTES];
    loop {
        let read = file.read(&mut buffer).map_err(describe)?;
        if read == 0 {
            return Ok(Some(hex_digest(&digest)));
        }
        digest.update(&buffer[..read]);
        if !tick()? {
            return Ok(None);
        }
    }
}

struct DigestReader {
    file: File,
    digest: Sha256,
}
impl Read for DigestReader {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(bytes)?;
        self.digest.update(&bytes[..read]);
        Ok(read)
    }
}

fn replay_journal(
    path: &Path,
    db: &Connection,
    client: &ArchiveClient,
    tick: &mut dyn FnMut() -> Result<bool, String>,
) -> Result<Option<String>, String> {
    struct Assembly {
        id: String,
        parts: usize,
        total: usize,
        sha256: String,
        next: usize,
        bytes: Vec<u8>,
    }
    let mut assembly: Option<Assembly> = None;
    let mut pending = 0;
    let mut apply = |event: &JournalEvent| -> Result<(), String> {
        project(db, event)?;
        pending += 1;
        if pending % BATCH == 0 {
            commit(db)?;
            begin(db)?;
        }
        Ok(())
    };
    let mut reader = BufReader::new(DigestReader {
        file: File::open(path).map_err(describe)?,
        digest: Sha256::new(),
    });
    let warn = || {
        client.status.lock().unwrap().error =
            Some("An incomplete or invalid history journal record was skipped".into());
    };
    begin(db)?;
    let mut lines = 0usize;
    // The larger legacy-line bound reads pre-framing journals produced by
    // earlier builds, while all new large records use small checked frames.
    while let Some((bytes, _, oversized)) =
        bounded_line_limit(&mut reader, MAX_JOURNAL_RECORD).map_err(describe)?
    {
        lines += 1;
        if lines.is_multiple_of(INTAKE_EVERY) && !tick()? {
            commit(db)?;
            return Ok(None);
        }
        if oversized {
            assembly = None;
            warn();
            continue;
        }
        match serde_json::from_slice::<JournalLine>(&bytes) {
            Ok(JournalLine::Event(event)) => {
                if assembly.take().is_some() {
                    warn();
                }
                apply(&event)?;
            }
            Ok(JournalLine::Frame(JournalFrame::Chunk {
                version,
                id,
                index,
                parts,
                total,
                sha256,
                data,
            })) => {
                let valid = version == 1
                    && total > MAX_ARCHIVE_LINE
                    && total <= MAX_JOURNAL_RECORD
                    && parts == total.div_ceil(JOURNAL_CHUNK_BYTES)
                    && index < parts
                    && id.len() == 32
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                    && sha256.len() == 64
                    && sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    && data.len() <= JOURNAL_CHUNK_BYTES.div_ceil(3) * 4;
                if !valid {
                    assembly = None;
                    warn();
                    continue;
                }
                let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(data) else {
                    assembly = None;
                    warn();
                    continue;
                };
                if decoded.len() != (total - index * JOURNAL_CHUNK_BYTES).min(JOURNAL_CHUNK_BYTES) {
                    assembly = None;
                    warn();
                    continue;
                }
                if index == 0 {
                    if assembly.take().is_some() {
                        warn();
                    }
                    assembly = Some(Assembly {
                        id: id.clone(),
                        parts,
                        total,
                        sha256: sha256.clone(),
                        next: 0,
                        bytes: Vec::new(),
                    });
                }
                let Some(current) = assembly.as_mut() else {
                    warn();
                    continue;
                };
                if current.id != id
                    || current.parts != parts
                    || current.total != total
                    || current.sha256 != sha256
                    || current.next != index
                {
                    assembly = None;
                    warn();
                    continue;
                }
                current.bytes.extend_from_slice(&decoded);
                current.next += 1;
                if current.next == parts {
                    let complete = assembly.take().unwrap();
                    if complete.bytes.len() == total && line_digest(&complete.bytes) == sha256 {
                        match serde_json::from_slice::<JournalEvent>(&complete.bytes) {
                            Ok(event) => apply(&event)?,
                            Err(_) => warn(),
                        }
                    } else {
                        warn();
                    }
                }
            }
            Err(_) => {
                assembly = None;
                warn();
            }
        }
    }
    if assembly.is_some() {
        warn();
    }
    commit(db)?;
    Ok(Some(hex_digest(&reader.into_inner().digest)))
}

const SEARCH_TABLE: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS record_search \
    USING fts5(body_fold,sender_fold,tokenize='trigram');";

fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.busy_timeout(Duration::from_secs(2))?;
    db.set_prepared_statement_cache_capacity(64);
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != SCHEMA_VERSION {
        // This database is a cache. The journal and original text logs remain authoritative.
        db.execute_batch("DROP TABLE IF EXISTS record_search; DROP TABLE IF EXISTS records;
          DROP TABLE IF EXISTS tombstones; DROP TABLE IF EXISTS reactions; DROP TABLE IF EXISTS redirects;
          DROP TABLE IF EXISTS sources; DROP TABLE IF EXISTS legacy_sources; DROP TABLE IF EXISTS text_copies; DROP TABLE IF EXISTS journal_manifest; DROP TABLE IF EXISTS log_progress;")?;
    }
    db.execute_batch(&format!("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS records(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,
          conversation TEXT NOT NULL, network TEXT NOT NULL, target TEXT NOT NULL, sender_fold TEXT NOT NULL,
          body_fold TEXT NOT NULL, occurred INTEGER, msgid TEXT, data TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
        -- History is ordered by time with unknown first; these match TIME (#461).
        DROP INDEX IF EXISTS conversation_order;
        CREATE INDEX IF NOT EXISTS record_time ON records({TIME});
        CREATE INDEX IF NOT EXISTS network_time ON records(network,{TIME});
        CREATE INDEX IF NOT EXISTS conversation_time ON records(conversation,{TIME});
        CREATE UNIQUE INDEX IF NOT EXISTS server_identity ON records(conversation,msgid) WHERE msgid IS NOT NULL;
        {SEARCH_TABLE}
        CREATE TABLE IF NOT EXISTS tombstones(conversation TEXT NOT NULL,msgid TEXT NOT NULL,PRIMARY KEY(conversation,msgid));
        CREATE TABLE IF NOT EXISTS reactions(conversation TEXT NOT NULL,msgid TEXT NOT NULL,actor TEXT NOT NULL,emoji TEXT NOT NULL,present INTEGER NOT NULL DEFAULT 1,
          PRIMARY KEY(conversation,msgid,actor,emoji));
        CREATE TABLE IF NOT EXISTS redirects(id TEXT PRIMARY KEY,survivor TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS sources(path TEXT PRIMARY KEY,fingerprint TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS legacy_sources(id TEXT PRIMARY KEY,path TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS text_copies(generation TEXT NOT NULL,offset INTEGER NOT NULL,len INTEGER NOT NULL,
          digest TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(generation,offset,len,digest,id));
        CREATE TABLE IF NOT EXISTS journal_manifest(id INTEGER PRIMARY KEY,digest TEXT NOT NULL);
        -- Merges and purges look both tables up by these columns, once or more per row (#458).
        CREATE INDEX IF NOT EXISTS copy_record ON text_copies(id);
        CREATE INDEX IF NOT EXISTS redirect_survivor ON redirects(survivor);
        -- A restored log is matched by position and content (#475).
        CREATE INDEX IF NOT EXISTS copy_line ON text_copies(offset,len);
        CREATE INDEX IF NOT EXISTS legacy_path ON legacy_sources(path);
        -- How much of each text log is imported, and what that part held (#459).
        CREATE TABLE IF NOT EXISTS log_progress(path TEXT PRIMARY KEY,generation TEXT NOT NULL,
          length INTEGER NOT NULL,digest TEXT NOT NULL);
        PRAGMA user_version=2;"))?;
    // An FTS5 delete appends a tombstone and leaves the deleted terms in the
    // segment b-tree until a merge; PRAGMA secure_delete does not reach them,
    // so a redacted body could be rebuilt from its trigrams. Turn on FTS5's
    // own secure-delete, and once, when it is first enabled, purge what
    // earlier deletes left behind (#400).
    let secure: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM record_search_config WHERE k='secure-delete' AND v=1)",
        [],
        |r| r.get(0),
    )?;
    if !secure {
        db.execute_batch(
            "INSERT INTO record_search(record_search, rank) VALUES('secure-delete', 1);
            INSERT INTO record_search(record_search) VALUES('optimize');",
        )?;
    }
    Ok(())
}

/// Statements run once or more per message are prepared once (#460).
trait Cached {
    fn run(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize>;
    fn one<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
}
impl Cached for Connection {
    fn run(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }
    fn one<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(params, read)
    }
}

/// How many events a replay, an import or a queued backlog commits at once;
/// a commit per message dominated indexing (#460).
const BATCH: usize = 1000;

fn begin(db: &Connection) -> Result<(), String> {
    db.run("BEGIN", []).map(|_| ()).map_err(describe)
}
fn commit(db: &Connection) -> Result<(), String> {
    db.run("COMMIT", []).map(|_| ()).map_err(describe)
}

/// Marks an error that means the index itself is damaged.
const CORRUPT_INDEX: &str = "damaged index";
/// Left beside an index found damaged, to have the next start rebuild it.
const REBUILD_REQUEST: &str = "index.rebuild";
/// The row of `journal_manifest` saying the index was closed cleanly.
const CLOSED_MARKER: i64 = 3;

fn describe(error: impl std::error::Error + 'static) -> String {
    let code = (&error as &dyn std::any::Any)
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    if matches!(
        code,
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    ) {
        format!("{CORRUPT_INDEX}: {error}")
    } else {
        error.to_string()
    }
}

/// A matching manifest would keep a damaged index in use for ever (#464).
fn request_rebuild(dir: &Path, error: &str) {
    if error.starts_with(CORRUPT_INDEX)
        && let Err(error) = private_append(&dir.join(REBUILD_REQUEST))
    {
        tracing::warn!("Could not ask for the history index to be rebuilt: {error}");
    }
}

fn remove_index(dir: &Path) -> Result<(), String> {
    for name in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm"] {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn delete_record(db: &Connection, id: &str) -> Result<(), String> {
    db.run(
        "DELETE FROM record_search WHERE rowid IN (SELECT rowid FROM records WHERE id=?1)",
        [id],
    )
    .map_err(describe)?;
    db.run("DELETE FROM records WHERE id=?1", [id])
        .map_err(describe)?;
    db.run("DELETE FROM legacy_sources WHERE id=?1", [id])
        .map_err(describe)?;
    db.run("DELETE FROM text_copies WHERE id=?1", [id])
        .map_err(describe)?;
    Ok(())
}

fn load_record(db: &Connection, id: &str) -> Result<Option<ArchiveRecord>, String> {
    let data: Option<String> = db
        .one("SELECT data FROM records WHERE id=?1", [id], |r| r.get(0))
        .optional()
        .map_err(describe)?;
    data.map(|data| serde_json::from_str(&data).map_err(describe))
        .transpose()
}

/// Physical text-log position (generation, offset, len, digest) of a line.
type SpanKey = (String, u64, u64, String);

fn project(db: &Connection, event: &JournalEvent) -> Result<(), String> {
    project_collecting(db, event).map(|_| ())
}
/// Project an event and publish the text-log lines of any record it leaves
/// redacted, so scrollback rebuilt from those logs can omit them.
fn project_noting(
    db: &Connection,
    event: &JournalEvent,
    client: &ArchiveClient,
) -> Result<(), String> {
    client.note_redacted_lines(project_collecting(db, event)?);
    Ok(())
}
fn project_collecting(db: &Connection, event: &JournalEvent) -> Result<Vec<SpanKey>, String> {
    db.run("SAVEPOINT archive_project", []).map_err(describe)?;
    match project_inner(db, event) {
        Ok(spans) => db
            .run("RELEASE archive_project", [])
            .map(|_| spans)
            .map_err(describe),
        Err(error) => {
            let _ = db.execute_batch("ROLLBACK TO archive_project; RELEASE archive_project");
            Err(error)
        }
    }
}
/// Every physical text-log copy recorded for one archive record.
fn physical_spans(
    db: &Connection,
    id: &str,
    own: Option<&LogSpan>,
) -> Result<Vec<SpanKey>, String> {
    let mut spans: Vec<SpanKey> = own
        .map(|span| {
            (
                span.generation.clone(),
                span.offset,
                span.len,
                span.digest.clone(),
            )
        })
        .into_iter()
        .collect();
    let mut stmt = db
        .prepare_cached("SELECT generation,offset,len,digest FROM text_copies WHERE id=?1")
        .map_err(describe)?;
    let copies = stmt
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(describe)?;
    for copy in copies {
        spans.push(copy.map_err(describe)?);
    }
    Ok(spans)
}
/// Text-log lines of every redacted record, for a freshly replayed projection.
fn note_all_redacted_lines(db: &Connection, client: &ArchiveClient) -> Result<(), String> {
    let mut stmt = db
        .prepare_cached(
            "SELECT c.generation,c.offset,c.len,c.digest FROM text_copies c
             JOIN records r ON r.id=c.id WHERE r.deleted=1",
        )
        .map_err(describe)?;
    let spans = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(describe)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(describe)?;
    client.note_redacted_lines(spans);
    Ok(())
}
fn project_inner(db: &Connection, event: &JournalEvent) -> Result<Vec<SpanKey>, String> {
    let mut spans = Vec::new();
    match event {
        JournalEvent::Upsert { record } => {
            let mut record = record.as_ref().clone();
            let conversation = serde_json::to_string(&record.conversation).map_err(describe)?;
            let existing: Option<String> = if let Some(msgid) = &record.msgid {
                db.one(
                    "SELECT id FROM records WHERE conversation=?1 AND msgid=?2",
                    params![conversation, msgid],
                    |row| row.get(0),
                )
                .optional()
                .map_err(describe)?
            } else {
                None
            };
            if let Some(existing) = existing
                && existing != record.id
            {
                if let Some(previous) = load_record(db, &record.id)? {
                    record.received_at = previous.received_at.or(record.received_at);
                    record.text_span = record.text_span.or(previous.text_span);
                }
                // A local row may already exist before its echo acquires a server msgid.
                // Redirect all references and transfer physical-copy provenance before deletion.
                db.run(
                    "UPDATE redirects SET survivor=?1 WHERE survivor=?2",
                    params![existing, record.id],
                )
                .map_err(describe)?;
                db.run("INSERT OR IGNORE INTO text_copies SELECT generation,offset,len,digest,?1 FROM text_copies WHERE id=?2",params![existing,record.id]).map_err(describe)?;
                delete_record(db, &record.id)?;
                db.run(
                    "INSERT OR REPLACE INTO redirects VALUES(?1,?2)",
                    params![record.id, existing],
                )
                .map_err(describe)?;
                record.id = existing;
            }
            let previous = load_record(db, &record.id)?;
            if let Some(previous) = &previous {
                record.received_at = previous.received_at.or(record.received_at);
                record.text_span = record.text_span.or_else(|| previous.text_span.clone());
                record.redacted |= previous.redacted;
            }
            if let Some(span) = &record.text_span {
                let mut stmt = db.prepare_cached("SELECT c.id,r.data FROM text_copies c JOIN records r ON r.id=c.id WHERE c.generation=?1 AND c.offset=?2 AND c.len=?3 AND c.digest=?4").map_err(describe)?;
                let copies: Vec<(String, String)> = stmt
                    .query_map(
                        params![
                            span.generation,
                            span.offset as i64,
                            span.len as i64,
                            span.digest
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(describe)?
                    .collect::<Result<_, _>>()
                    .map_err(describe)?;
                for (id, data) in copies {
                    let copy: ArchiveRecord = serde_json::from_str(&data).map_err(describe)?;
                    if record.legacy && !copy.legacy {
                        return Ok(Vec::new());
                    }
                    if !record.legacy && copy.legacy {
                        delete_record(db, &id)?;
                    }
                }
            }
            let tombstone: bool = if let Some(msgid) = &record.msgid {
                db.one(
                    "SELECT EXISTS(SELECT 1 FROM tombstones WHERE conversation=?1 AND msgid=?2)",
                    params![conversation, msgid],
                    |r| r.get(0),
                )
                .map_err(describe)?
            } else {
                false
            };
            if tombstone || record.redacted {
                record.redacted = true;
                record.body.clear();
            }
            if let Some(msgid) = &record.msgid {
                for group in &record.reactions {
                    for actor in &group.actors {
                        db.run(
                            "INSERT OR IGNORE INTO reactions VALUES(?1,?2,?3,?4,1)",
                            params![conversation, msgid, actor, group.emoji],
                        )
                        .map_err(describe)?;
                    }
                }
            }
            let encoded = serde_json::to_string(&record).map_err(describe)?;
            let sender_fold = record.sender.to_lowercase();
            let body_fold = record.body.to_lowercase();
            let rowid: i64 = db.one("INSERT INTO records(id,conversation,network,target,sender_fold,body_fold,occurred,msgid,data,deleted)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                ON CONFLICT(id) DO UPDATE SET conversation=excluded.conversation,network=excluded.network,target=excluded.target,sender_fold=excluded.sender_fold,body_fold=excluded.body_fold,
                occurred=excluded.occurred,msgid=excluded.msgid,data=excluded.data,deleted=excluded.deleted
                RETURNING rowid",
                params![record.id,conversation,record.conversation.network.storage_key(),record.conversation.target,
                    sender_fold,body_fold,record.occurred_at(),record.msgid,encoded,record.redacted], |r| r.get(0)).map_err(describe)?;
            if let Some(span) = &record.text_span {
                db.run(
                    "INSERT OR IGNORE INTO text_copies VALUES(?1,?2,?3,?4,?5)",
                    params![
                        span.generation,
                        span.offset as i64,
                        span.len as i64,
                        span.digest,
                        record.id
                    ],
                )
                .map_err(describe)?;
            }
            // Only a change of text touches the search table: with secure
            // delete, rewriting a row is the expensive part (#460).
            let indexed = previous.as_ref().filter(|previous| !previous.redacted);
            let unchanged = !record.redacted
                && indexed.is_some_and(|previous| {
                    previous.body.to_lowercase() == body_fold
                        && previous.sender.to_lowercase() == sender_fold
                });
            if !unchanged {
                if indexed.is_some() {
                    db.run("DELETE FROM record_search WHERE rowid=?1", [rowid])
                        .map_err(describe)?;
                }
                if !record.redacted {
                    db.run(
                        "INSERT INTO record_search(rowid,body_fold,sender_fold) VALUES(?1,?2,?3)",
                        params![rowid, body_fold, sender_fold],
                    )
                    .map_err(describe)?;
                }
            }
            if record.redacted {
                spans = physical_spans(db, &record.id, record.text_span.as_ref())?;
            }
        }
        JournalEvent::Redact {
            conversation,
            msgid,
        } => {
            let conversation = serde_json::to_string(conversation).map_err(describe)?;
            db.run(
                "INSERT OR IGNORE INTO tombstones VALUES(?1,?2)",
                params![conversation, msgid],
            )
            .map_err(describe)?;
            let found: Option<(i64, String)> = db
                .one(
                    "SELECT rowid,data FROM records WHERE conversation=?1 AND msgid=?2",
                    params![conversation, msgid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(describe)?;
            if let Some((rowid, data)) = found {
                let mut record: ArchiveRecord = serde_json::from_str(&data).map_err(describe)?;
                record.redacted = true;
                record.body.clear();
                db.run(
                    "UPDATE records SET body_fold='',data=?1,deleted=1 WHERE rowid=?2",
                    params![serde_json::to_string(&record).map_err(describe)?, rowid],
                )
                .map_err(describe)?;
                db.run("DELETE FROM record_search WHERE rowid=?1", [rowid])
                    .map_err(describe)?;
                spans = physical_spans(db, &record.id, record.text_span.as_ref())?;
            }
        }
        JournalEvent::Reaction {
            conversation,
            msgid,
            actor,
            emoji,
            present,
        } => {
            let conversation = serde_json::to_string(conversation).map_err(describe)?;
            db.run(
                "INSERT OR REPLACE INTO reactions VALUES(?1,?2,?3,?4,?5)",
                params![conversation, msgid, actor, emoji, present],
            )
            .map_err(describe)?;
        }
    }
    Ok(spans)
}

fn hydrate_reactions(db: &Connection, record: &mut ArchiveRecord) -> Result<(), String> {
    let Some(msgid) = &record.msgid else {
        return Ok(());
    };
    let conversation = serde_json::to_string(&record.conversation).map_err(describe)?;
    let mut stmt = db.prepare_cached("SELECT actor,emoji FROM reactions WHERE conversation=?1 AND msgid=?2 AND present=1 ORDER BY emoji,actor").map_err(describe)?;
    let entries = stmt
        .query_map(params![conversation, msgid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(describe)?;
    record.reactions.clear();
    for entry in entries {
        let (actor, emoji) = entry.map_err(describe)?;
        if let Some(group) = record.reactions.iter_mut().find(|g| g.emoji == emoji) {
            group.actors.push(actor);
        } else {
            record.reactions.push(super::message_ui::ReactionGroup {
                emoji,
                actors: vec![actor],
            });
        }
    }
    Ok(())
}

struct QueryProgress<'a>(&'a mut Connection);
impl<'a> QueryProgress<'a> {
    fn new(
        db: &'a mut Connection,
        client: &ArchiveClient,
        generation: Option<u64>,
    ) -> Result<Self, String> {
        Self::with_counter(db, client, generation, client.generation.clone())
    }
    fn context(
        db: &'a mut Connection,
        client: &ArchiveClient,
        generation: u64,
    ) -> Result<Self, String> {
        Self::with_counter(
            db,
            client,
            Some(generation),
            client.context_generation.clone(),
        )
    }
    fn with_counter(
        db: &'a mut Connection,
        client: &ArchiveClient,
        generation: Option<u64>,
        counter: Arc<AtomicU64>,
    ) -> Result<Self, String> {
        let stop = client.stop.clone();
        db.progress_handler(
            1000,
            Some(move || {
                stop.load(Ordering::Relaxed)
                    || generation.is_some_and(|g| counter.load(Ordering::Relaxed) != g)
            }),
        )
        .map_err(describe)?;
        Ok(Self(db))
    }
}
impl Drop for QueryProgress<'_> {
    fn drop(&mut self) {
        let _ = self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

/// The key history is ordered and paged by. Queries must spell it as the
/// time indexes do, or SQLite sorts every row instead of walking one (#461).
const TIME: &str = "coalesce(occurred,-9223372036854775808)";

/// The statement for one page of results, holding only the filters in use so
/// that the indexes can serve them.
fn search_sql(query: &SearchQuery) -> Result<(String, Vec<Value>), String> {
    let text = query.text.to_lowercase();
    let mut values = Vec::new();
    let mut bind = |value: Value| {
        values.push(value);
        format!("?{}", values.len())
    };
    // The trigram index needs three characters. It drives the join: probing
    // it once per row in time order would be far slower for a rare term.
    let use_fts = text.chars().count() >= 3;
    let mut sql = format!(
        "SELECT r.data,{TIME},r.rowid FROM {} WHERE r.deleted=0",
        if use_fts {
            "record_search CROSS JOIN records r ON r.rowid=record_search.rowid"
        } else {
            "records r"
        }
    );
    if use_fts {
        let phrase = format!("\"{}\"", text.replace('"', "\"\""));
        sql += &format!(" AND record_search MATCH {}", bind(phrase.into()));
    } else if !text.is_empty() {
        let needle = bind(text.into());
        sql += &format!(" AND (instr(r.body_fold,{needle})>0 OR instr(r.sender_fold,{needle})>0)");
    }
    if let Some(network) = &query.network {
        sql += &format!(" AND r.network={}", bind(network.storage_key().into()));
    }
    if let Some(target) = query.target.as_ref().filter(|target| !target.is_empty()) {
        if let Some(network) = &query.network
            && query.target_also.is_empty()
        {
            // One conversation: named as stored, to use its own index.
            let conversation = serde_json::to_string(&ConversationKey {
                network: network.clone(),
                target: target.clone(),
            })
            .map_err(describe)?;
            sql += &format!(" AND r.conversation={}", bind(conversation.into()));
        }
        let targets: Vec<String> = std::iter::once(target)
            .chain(&query.target_also)
            .map(|target| bind(target.clone().into()))
            .collect();
        sql += &format!(" AND r.target IN ({})", targets.join(","));
    }
    if !query.sender.is_empty() {
        sql += &format!(
            " AND r.sender_fold={}",
            bind(query.sender.to_lowercase().into())
        );
    }
    if query.from.is_some() || query.until.is_some() {
        let mut range = "r.occurred IS NOT NULL".to_string();
        if let Some(from) = query.from {
            range += &format!(" AND {TIME}>={}", bind(from.into()));
        }
        if let Some(until) = query.until {
            range += &format!(" AND {TIME}<{}", bind(until.into()));
        }
        sql += &if query.include_undated {
            format!(" AND (r.occurred IS NULL OR ({range}))")
        } else {
            format!(" AND {range}")
        };
    }
    if !query.network_pattern.is_empty() {
        sql += &format!(
            " AND instr(lower(r.network),{})>0",
            bind(query.network_pattern.to_lowercase().into())
        );
    }
    if let Some((occurred, rowid)) = query.after {
        let (at, row) = (bind(occurred.into()), bind(rowid.into()));
        sql += &format!(" AND {TIME}<={at} AND ({TIME}<{at} OR r.rowid<{row})");
    }
    sql += &format!(" ORDER BY {TIME} DESC,r.rowid DESC LIMIT 101");
    Ok((sql, values))
}

/// The rows either side of `(?5,?2)` in conversation `?1`, the centre among
/// the earlier ones.
fn context_sql() -> String {
    format!(
        "SELECT rowid,data FROM (SELECT rowid,data FROM records WHERE conversation=?1
           AND {TIME}<=?5 AND ({TIME}<?5 OR rowid<=?2) ORDER BY {TIME} DESC,rowid DESC LIMIT ?3)
         UNION ALL SELECT rowid,data FROM (SELECT rowid,data FROM records WHERE conversation=?1
           AND {TIME}>=?5 AND ({TIME}>?5 OR rowid>?2) ORDER BY {TIME},rowid LIMIT ?4)"
    )
}

fn execute_search(
    db: &mut Connection,
    query: &SearchQuery,
    cancel: &ArchiveClient,
    generation: u64,
) -> Result<(Vec<ArchiveRecord>, Option<SearchCursor>), String> {
    let progress = QueryProgress::new(db, cancel, Some(generation))?;
    let db = &*progress.0;
    let (sql, values) = search_sql(query)?;
    let mut stmt = db.prepare(&sql).map_err(describe)?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(describe)?;
    let mut found = Vec::new();
    let mut cursors = Vec::new();
    while let Some(row) = rows.next().map_err(describe)? {
        if cancel.generation.load(Ordering::SeqCst) != generation {
            return Ok((Vec::new(), None));
        }
        let data: String = row.get(0).map_err(describe)?;
        let mut record = serde_json::from_str(&data).map_err(describe)?;
        hydrate_reactions(db, &mut record)?;
        found.push(record);
        cursors.push((row.get(1).map_err(describe)?, row.get(2).map_err(describe)?));
    }
    let more = found.len() > 100;
    found.truncate(100);
    let next = if more { cursors.get(99).copied() } else { None };
    Ok((found, next))
}

fn execute_context(
    db: &Connection,
    reference: &MessageRef,
    radius: usize,
) -> Result<Vec<ArchiveRecord>, String> {
    let conversation = serde_json::to_string(&reference.conversation).map_err(describe)?;
    let id = reference.archive_id.as_deref().unwrap_or("");
    let survivor: Option<String> = db
        .query_row("WITH RECURSIVE chain(id,depth) AS (SELECT ?1,0 UNION ALL SELECT survivor,depth+1 FROM redirects JOIN chain ON redirects.id=chain.id WHERE depth<32) SELECT id FROM chain ORDER BY depth DESC LIMIT 1", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(describe)?;
    let row = |r: &rusqlite::Row<'_>| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?));
    // By id, then by server id: one statement with both would walk the whole
    // conversation. The `+` keeps the planner on the id index.
    let mut center = db
        .query_row(
            "SELECT rowid,occurred FROM records WHERE id=?2 AND +conversation=?1",
            params![conversation, survivor.as_deref().unwrap_or(id)],
            row,
        )
        .optional()
        .map_err(describe)?;
    if center.is_none()
        && let Some(msgid) = reference
            .server_msgid
            .as_deref()
            .filter(|id| !id.is_empty())
    {
        center = db
            .query_row(
                "SELECT rowid,occurred FROM records WHERE conversation=?1 AND msgid=?2",
                params![conversation, msgid],
                row,
            )
            .optional()
            .map_err(describe)?;
    }
    let Some((center, occurred)) = center else {
        return Ok(Vec::new());
    };
    let mut stmt = db.prepare(&context_sql()).map_err(describe)?;
    let rows = stmt
        .query_map(
            params![
                conversation,
                center,
                (radius + 1) as i64,
                radius as i64,
                occurred.unwrap_or(i64::MIN)
            ],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .map_err(describe)?;
    let mut found = Vec::new();
    for row in rows {
        let (sequence, data) = row.map_err(describe)?;
        let mut record = serde_json::from_str::<ArchiveRecord>(&data).map_err(describe)?;
        hydrate_reactions(db, &mut record)?;
        found.push((sequence, record));
    }
    found.sort_by(|a, b| {
        a.1.occurred_at()
            .cmp(&b.1.occurred_at())
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(found.into_iter().map(|(_, record)| record).collect())
}

fn process_task(
    task: Task,
    db: &mut Connection,
    journal: &mut Option<ArchiveJournal>,
    reply: &mpsc::Sender<ArchiveReply>,
    client: &ArchiveClient,
) -> Result<(), String> {
    drain_redactions(db, journal, client)?;
    let dir = journal.as_ref().map(|journal| journal.dir.clone());
    let damaged = |error: &str| {
        if let Some(dir) = &dir {
            request_rebuild(dir, error);
        }
    };
    match task {
        Task::ApplyRedactions => {}
        #[cfg(test)]
        Task::Pause(entered, release) => {
            let _ = entered.send(());
            let _ = release.recv();
        }
        Task::Restore(token, reference, radius) => {
            let result = (|| {
                let progress = QueryProgress::new(db, client, None)?;
                execute_context(progress.0, &reference, radius)
            })();
            let response = match result {
                Ok(records) => ArchiveReply::Restored {
                    token,
                    reference,
                    records,
                },
                Err(message) => {
                    damaged(&message);
                    ArchiveReply::RestoredError { token, message }
                }
            };
            let _ = reply.send(response);
        }
        Task::Event(event) => apply_event(event, db, journal, client)?,
        Task::Flush(response) => {
            client.status.lock().unwrap().records = db
                .query_row("SELECT count(*) FROM records", [], |r| r.get::<_, i64>(0))
                .map_err(describe)? as usize;
            let ok = journal.as_mut().is_none_or(|file| file.sync(db).is_ok());
            let _ = response.send(ok);
        }
        Task::Search(generation, query) => {
            if client.generation.load(Ordering::SeqCst) == generation {
                match execute_search(db, &query, client, generation) {
                    Ok((records, next)) => {
                        let _ = reply.send(ArchiveReply::Search {
                            generation,
                            records,
                            next,
                        });
                    }
                    Err(message) if client.generation.load(Ordering::SeqCst) == generation => {
                        damaged(&message);
                        let _ = reply.send(ArchiveReply::Error {
                            generation,
                            message,
                        });
                    }
                    Err(_) => {}
                }
            }
        }
        Task::Context(generation, reference, radius) => {
            if client.context_generation.load(Ordering::SeqCst) == generation {
                let progress = QueryProgress::context(db, client, generation)?;
                match execute_context(progress.0, &reference, radius) {
                    Ok(records) => {
                        let _ = reply.send(ArchiveReply::Context {
                            generation,
                            reference,
                            records,
                        });
                    }
                    Err(message)
                        if client.context_generation.load(Ordering::SeqCst) == generation =>
                    {
                        damaged(&message);
                        let _ = reply.send(ArchiveReply::ContextError {
                            generation,
                            message,
                        });
                    }
                    Err(_) => {}
                }
            }
        }
    }
    Ok(())
}

/// Whether projecting `record` would leave the index as it is, as when a
/// server replays history that is already stored (#463).
fn already_stored(db: &Connection, record: &ArchiveRecord) -> Result<bool, String> {
    let conversation = serde_json::to_string(&record.conversation).map_err(describe)?;
    let id = match &record.msgid {
        Some(msgid) => db
            .one(
                "SELECT id FROM records WHERE conversation=?1 AND msgid=?2",
                params![conversation, msgid],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(describe)?,
        None => Some(record.id.clone()),
    };
    let Some(id) = id else {
        return Ok(false);
    };
    // A second row under the incoming id still has to be merged away.
    if id != record.id && load_record(db, &record.id)?.is_some() {
        return Ok(false);
    }
    let data: Option<String> = db
        .one("SELECT data FROM records WHERE id=?1", [&id], |r| r.get(0))
        .optional()
        .map_err(describe)?;
    let Some(data) = data else {
        return Ok(false);
    };
    let stored: ArchiveRecord = serde_json::from_str(&data).map_err(describe)?;
    // What `project_inner` would write over it.
    let mut merged = record.clone();
    merged.id = id;
    merged.received_at = stored.received_at.or(merged.received_at);
    merged.text_span = merged.text_span.or(stored.text_span);
    merged.redacted |= stored.redacted;
    if merged.redacted {
        merged.body.clear();
    }
    if serde_json::to_string(&merged).map_err(describe)? != data {
        return Ok(false);
    }
    // Reactions live in their own table, where one may have been withdrawn.
    if let Some(msgid) = &record.msgid {
        for group in &record.reactions {
            for actor in &group.actors {
                let known: bool = db
                    .one(
                        "SELECT EXISTS(SELECT 1 FROM reactions
                           WHERE conversation=?1 AND msgid=?2 AND actor=?3 AND emoji=?4)",
                        params![conversation, msgid, actor, group.emoji],
                        |r| r.get(0),
                    )
                    .map_err(describe)?;
                if !known {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// Journal and project one queued event.
fn apply_event(
    mut event: JournalEvent,
    db: &Connection,
    journal: &mut Option<ArchiveJournal>,
    client: &ArchiveClient,
) -> Result<(), String> {
    withhold_redacted_body(db, &mut event)?;
    if let JournalEvent::Upsert { record } = &event
        && already_stored(db, record)?
    {
        return Ok(());
    }
    if let Some(file) = journal {
        match file.append(&event) {
            Ok(()) => {}
            Err(JournalWriteError::TooLarge) => {
                client.status.lock().unwrap().error = Some(JOURNAL_RECORD_TOO_LARGE.into());
                return Ok(());
            }
            Err(error) => return Err(error.message()),
        }
    }
    project_noting(db, &event, client)
    // Exact count is refreshed at barriers, avoiding a table scan per incoming row.
}

/// Whether this redaction has nothing left to do: its tombstone is stored,
/// and the scrubbed marker, present only while every known redaction has been
/// erased from the journals, stands (#462).
fn already_erased(
    db: &Connection,
    conversation: &ConversationKey,
    msgid: &str,
) -> Result<bool, String> {
    let conversation = serde_json::to_string(conversation).map_err(describe)?;
    db.one(
        "SELECT EXISTS(SELECT 1 FROM journal_manifest WHERE id=?1)
           AND EXISTS(SELECT 1 FROM tombstones WHERE conversation=?2 AND msgid=?3)",
        params![SCRUBBED_MARKER, conversation, msgid],
        |r| r.get(0),
    )
    .map_err(describe)
}

fn drain_redactions(
    db: &Connection,
    journal: &mut Option<ArchiveJournal>,
    client: &ArchiveClient,
) -> Result<(), String> {
    let pending = std::mem::take(&mut *client.pending_redactions.lock().unwrap());
    let mut pending = pending.into_iter();
    let mut applied = Vec::new();
    let mut failure = None;
    while let Some((conversation, msgid)) = pending.next() {
        // The memory-only archive has no journal to have erased anything from.
        // If that cannot be read, it is journaled like any other.
        if journal.is_some() && already_erased(db, &conversation, &msgid).unwrap_or(false) {
            continue;
        }
        let event = JournalEvent::Redact {
            conversation: conversation.clone(),
            msgid: msgid.clone(),
        };
        let result = (|| {
            if let Some(file) = journal.as_mut() {
                file.append(&event).map_err(JournalWriteError::message)?;
            }
            project_noting(db, &event, client)
        })();
        match result {
            Ok(()) => applied.push((conversation, msgid)),
            Err(error) => {
                if let Some(file) = journal.as_mut() {
                    file.ahead = true;
                }
                // Keep failed controls available without holding the GUI-facing
                // mutex during filesystem or SQLite work.
                let mut outbox = client.pending_redactions.lock().unwrap();
                outbox.insert((conversation, msgid));
                outbox.extend(pending.by_ref());
                failure = Some(error);
                break;
            }
        }
    }
    // The tombstones are journaled and projected, so the earlier bodies can go.
    if !applied.is_empty() {
        if let Some(file) = journal.as_mut() {
            let targets = ScrubTargets::for_redactions(db, &applied)?;
            scrub_journals(db, file, client, &targets)?;
        }
        // Forget pages and write-ahead frames that still hold the old bodies.
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }
    failure.map_or(Ok(()), Err)
}

const SCRUBBED_MARKER: i64 = 2;

/// Remove targeted bodies from every journal. Only a failure that leaves the
/// journal unusable is an error; otherwise the unscrubbed files are intact,
/// the user is told, and the next start retries every known redaction.
/// Returns whether every targeted body was erased.
fn scrub_journals(
    db: &Connection,
    file: &mut ArchiveJournal,
    client: &ArchiveClient,
    targets: &ScrubTargets,
) -> Result<bool, String> {
    match file.scrub(db, targets) {
        Ok(()) => Ok(true),
        Err(ScrubError::Failed(error)) => {
            client.status.lock().unwrap().error = Some(format!(
                "A redacted message could not be erased from the history journal ({error}); it will be retried at the next start"
            ));
            db.execute(
                "DELETE FROM journal_manifest WHERE id=?1",
                [SCRUBBED_MARKER],
            )
            .map(|_| false)
            .map_err(describe)
        }
        Err(ScrubError::Fatal(error)) => Err(error),
    }
}

/// Journals written before redactions were erased, or by a run that failed to
/// erase one, still hold bodies. Once per projection, scrub all known redactions.
fn scrub_known_redactions(
    db: &Connection,
    journal: &mut Option<ArchiveJournal>,
    client: &ArchiveClient,
) -> Result<(), String> {
    let Some(file) = journal.as_mut() else {
        return Ok(());
    };
    let done: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM journal_manifest WHERE id=?1)",
            [SCRUBBED_MARKER],
            |r| r.get(0),
        )
        .map_err(describe)?;
    if done {
        return Ok(());
    }
    let targets = ScrubTargets::for_all_redactions(db)?;
    // Decided by the outcome itself: the status error is never cleared, so a
    // repeat of an earlier failure would compare equal to it (#401).
    if scrub_journals(db, file, client, &targets)? {
        db.execute(
            "INSERT OR REPLACE INTO journal_manifest VALUES(?1,'scrubbed')",
            [SCRUBBED_MARKER],
        )
        .map_err(describe)?;
    }
    Ok(())
}

/// A message arriving after its redaction must never be journaled with its body.
fn withhold_redacted_body(db: &Connection, event: &mut JournalEvent) -> Result<(), String> {
    let JournalEvent::Upsert { record } = event else {
        return Ok(());
    };
    if record.body.is_empty() {
        return Ok(());
    }
    let tombstoned: bool = if let Some(msgid) = &record.msgid {
        let conversation = serde_json::to_string(&record.conversation).map_err(describe)?;
        db.one(
            "SELECT EXISTS(SELECT 1 FROM tombstones WHERE conversation=?1 AND msgid=?2)",
            params![conversation, msgid],
            |r| r.get(0),
        )
        .map_err(describe)?
    } else {
        false
    };
    if tombstoned || load_record(db, &record.id)?.is_some_and(|previous| previous.redacted) {
        record.body.clear();
        record.redacted = true;
    }
    Ok(())
}

/// Read one physical line while bounding retained bytes even for corrupt or hostile files.
fn bounded_line(reader: &mut impl BufRead) -> std::io::Result<Option<(Vec<u8>, u64, bool)>> {
    bounded_line_limit(reader, MAX_ARCHIVE_LINE)
}

fn bounded_line_limit(
    reader: &mut impl BufRead,
    limit: usize,
) -> std::io::Result<Option<(Vec<u8>, u64, bool)>> {
    let mut bytes = Vec::new();
    let mut consumed = 0u64;
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((consumed > 0).then_some((bytes, consumed, oversized)));
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        let end = available[take - 1] == b'\n';
        if bytes.len().saturating_add(take) <= limit && !oversized {
            bytes.extend_from_slice(&available[..take]);
        } else {
            oversized = true;
            bytes.clear();
        }
        consumed = consumed.saturating_add(take as u64);
        reader.consume(take);
        if end {
            return Ok(Some((bytes, consumed, oversized)));
        }
    }
}

fn open_projection(root: Option<&Path>) -> Result<Connection, String> {
    let Some(root) = root else {
        let db = Connection::open_in_memory().map_err(describe)?;
        initialize(&db).map_err(describe)?;
        return Ok(db);
    };
    let dir = root.join("archive");
    private_dir(&dir).map_err(describe)?;
    let path = dir.join("index.sqlite3");
    let request = dir.join(REBUILD_REQUEST);
    if request.exists() {
        remove_index(&dir)?;
        fs::remove_file(request).map_err(|e| e.to_string())?;
    }
    for retry in 0..2 {
        // Create privately before SQLite opens the database (and its private WAL).
        let file = private_append(&path).map_err(describe)?;
        #[cfg(unix)]
        super::logging::tighten_private_file(&path, &file).map_err(describe)?;
        drop(file);
        let db = Connection::open(&path).map_err(describe)?;
        let result = initialize(&db).and_then(|_| {
            // The check reads every page, so it is kept for an index that was
            // not closed cleanly. Taking the marker also means this session
            // counts as unclean until it closes (#464).
            if db.execute("DELETE FROM journal_manifest WHERE id=?1", [CLOSED_MARKER])? == 1 {
                return Ok(());
            }
            db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
                .and_then(|value| {
                    if value == "ok" {
                        Ok(())
                    } else {
                        Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                            Some(value),
                        ))
                    }
                })
        });
        match result {
            Ok(()) => return Ok(db),
            Err(error)
                if retry == 0
                    && matches!(
                        error.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseCorrupt
                                | rusqlite::ErrorCode::NotADatabase
                        )
                    ) =>
            {
                drop(db);
                remove_index(&dir)?;
            }
            Err(error) => return Err(describe(error)),
        }
    }
    unreachable!()
}

/// Journal lines replayed between looks at the queue while indexing.
const INTAKE_EVERY: usize = 128;

/// What arrives while the journals are being indexed. Messages and redactions
/// go straight into this session's journal, so that quitting before the index
/// is ready loses none of them; they are projected once the older journals
/// are. Searches, restores and barriers wait (#427).
struct Intake<'a> {
    rx: &'a mpsc::Receiver<Task>,
    client: &'a ArchiveClient,
    journal: ArchiveJournal,
    /// Journaled, not yet projected.
    backlog: VecDeque<JournalEvent>,
    /// To erase from the journals once they are projected.
    redactions: Vec<(ConversationKey, String)>,
    appended: bool,
    deferred: &'a mut VecDeque<Task>,
}
impl Intake<'_> {
    /// Returns false once the app is quitting.
    fn drain(&mut self) -> Result<bool, String> {
        // Read first: whatever was sent before the request to stop is taken.
        let quitting = self.client.stop.load(Ordering::SeqCst);
        let mut durable = false;
        let pending = std::mem::take(&mut *self.client.pending_redactions.lock().unwrap());
        for (conversation, msgid) in pending {
            self.redactions.push((conversation.clone(), msgid.clone()));
            self.keep(JournalEvent::Redact {
                conversation,
                msgid,
            })?;
            durable = true;
        }
        while let Ok(task) = self.rx.try_recv() {
            match task {
                Task::ApplyRedactions => {}
                Task::Event(mut event) => {
                    // The index cannot be asked yet, but redactions made in
                    // this session are known.
                    if let JournalEvent::Upsert { record } = &mut event
                        && self.client.is_redacted(&record.reference())
                    {
                        record.body.clear();
                        record.redacted = true;
                    }
                    self.keep(event)?;
                }
                task => {
                    durable |= matches!(task, Task::Flush(_));
                    self.deferred.push_back(task);
                }
            }
        }
        if durable && let Some(file) = &self.journal.file {
            file.sync_data().map_err(describe)?;
        }
        Ok(!quitting)
    }

    fn keep(&mut self, event: JournalEvent) -> Result<(), String> {
        match self.journal.append(&event) {
            Ok(()) => {
                self.appended = true;
                self.backlog.push_back(event);
            }
            Err(JournalWriteError::TooLarge) => {
                self.client.status.lock().unwrap().error = Some(JOURNAL_RECORD_TOO_LARGE.into());
            }
            Err(error) => return Err(error.message()),
        }
        Ok(())
    }

    /// Run one long step on another thread and keep the queue moving meanwhile.
    fn while_draining<T: Send>(
        &mut self,
        step: impl FnOnce() -> Result<T, String> + Send,
    ) -> Result<T, String> {
        std::thread::scope(|scope| {
            let step = scope.spawn(step);
            let mut failure = None;
            while !step.is_finished() {
                if let Err(error) = self.drain() {
                    failure.get_or_insert(error);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let value = step
                .join()
                .map_err(|_| "indexing stopped unexpectedly".to_string())??;
            failure.map_or(Ok(value), Err)
        })
    }

    /// Project `journals` in order. Returns false if the app quit first.
    fn replay(&mut self, db: &Connection, journals: &[PathBuf]) -> Result<bool, String> {
        let client = self.client;
        for path in journals {
            // Looked at after every journal, however short: a launch leaves
            // one each time, so there can be many.
            if replay_journal(path, db, client, &mut || self.drain())?.is_none() || !self.drain()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Bring the index up to date with `journals`, then with what arrived in
    /// the meantime. Returns `None` if the app quit first.
    fn index(&mut self, root: &Path, journals: &[PathBuf]) -> Result<Option<Connection>, String> {
        #[cfg(test)]
        while indexing_stalled(&self.journal.dir) {
            if !self.drain()? {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut sources = Vec::new();
        for path in journals {
            let Some(digest) = hash_journal(path, &mut || self.drain())? else {
                return Ok(None);
            };
            sources.push((
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                digest,
            ));
        }
        let mut db = self.while_draining(|| open_projection(Some(root)))?;
        let previous: Option<String> = db
            .query_row(
                "SELECT digest FROM journal_manifest WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(describe)?;
        // The manifest is saved only once everything in these files has been
        // projected, so a match means there is nothing to replay (#457). A
        // journal that changed, appeared or disappeared rebuilds from scratch:
        // replaying over old rows cannot remove the ones no journal holds.
        if previous.as_deref() != Some(journal_manifest(&sources)?.as_str()) {
            let projection = &mut db;
            self.while_draining(move || reset_projection(projection))?;
            if !self.replay(&db, journals)? {
                return Ok(None);
            }
        }
        // Recorded while this session's journal counts as empty: a launch that
        // writes nothing must not look changed, and one that writes must.
        self.journal.previous = sources.clone();
        sources.push((self.journal.name.clone(), hex_digest(&Sha256::new())));
        save_journal_manifest(&db, &sources)?;
        note_all_redacted_lines(&db, self.client)?;

        // Redactions the server replayed, erased in an earlier session.
        self.redactions.retain(|(conversation, msgid)| {
            !already_erased(&db, conversation, msgid).unwrap_or(false)
        });

        // Ids journaled with a body that the index says is redacted.
        let mut stale = Vec::new();
        let mut projected = 0;
        begin(&db)?;
        while let Some(mut event) = self.backlog.pop_front() {
            let body = |event: &JournalEvent| match event {
                JournalEvent::Upsert { record } if !record.body.is_empty() => {
                    Some(record.id.clone())
                }
                _ => None,
            };
            let held = body(&event);
            withhold_redacted_body(&db, &mut event)?;
            if body(&event).is_none() {
                stale.extend(held);
            }
            project_noting(&db, &event, self.client)?;
            projected += 1;
            if projected % INTAKE_EVERY == 0 {
                commit(&db)?;
                if !self.drain()? {
                    return Ok(None);
                }
                begin(&db)?;
            }
        }
        commit(&db)?;
        let mut targets = ScrubTargets::for_redactions(&db, &self.redactions)?;
        targets.ids.extend(stale);
        targets.follow_redirects(&db)?;
        if !targets.is_empty() {
            scrub_journals(&db, &mut self.journal, self.client, &targets)?;
            let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
        Ok(Some(db))
    }
}

/// This session's journal, durable in its directory before anything is in it.
fn create_journal(root: &Path, dir: &Path) -> Result<ArchiveJournal, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("{stamp:020}-{}.jsonl", new_record_id());
    let mut options = OpenOptions::new();
    options.create_new(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(dir.join(&name)).map_err(describe)?;
    // A successful flush barrier must also survive loss of the new journal's directory entry.
    #[cfg(unix)]
    for dir in [dir, root] {
        File::open(dir)
            .and_then(|file| file.sync_all())
            .map_err(describe)?;
    }
    #[cfg(not(unix))]
    let _ = root;
    Ok(ArchiveJournal {
        file: Some(file),
        dir: dir.to_path_buf(),
        name,
        digest: Sha256::new(),
        previous: Vec::new(),
        ahead: false,
    })
}

fn journal_paths(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut journals: Vec<_> = fs::read_dir(dir)
        .map_err(describe)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    // v1 journal names were random. Creation time preserves session order;
    // all new names carry time, with metadata as compatibility fallback.
    journals.sort_by_key(|path| {
        let metadata = fs::metadata(path).ok();
        let stamp = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('-'))
            .and_then(|(s, _)| s.parse::<u128>().ok())
            .or_else(|| {
                metadata
                    .and_then(|m| m.created().or_else(|_| m.modified()).ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
            })
            .unwrap_or_default();
        (stamp, path.clone())
    });
    Ok(journals)
}

fn run_archive(
    root: Option<PathBuf>,
    rx: &mpsc::Receiver<Task>,
    replies: &mpsc::Sender<ArchiveReply>,
    client: &ArchiveClient,
    deferred: &mut VecDeque<Task>,
) -> Result<(), String> {
    let Some(root) = root else {
        let db = open_projection(None)?;
        return serve(db, None, rx, replies, client, deferred);
    };
    let dir = root.join("archive");
    private_dir(&dir).map_err(describe)?;
    remove_stale_scrub_files(&dir);
    let journals = journal_paths(&dir)?;
    let mut intake = Intake {
        rx,
        client,
        journal: create_journal(&root, &dir)?,
        backlog: VecDeque::new(),
        redactions: Vec::new(),
        appended: false,
        deferred,
    };
    let Some(mut db) = intake.index(&root, &journals)? else {
        // Quitting. What was received is in the journal, which the saved
        // manifest does not match, so the next start indexes it. An unused
        // journal is removed so as not to look like a change.
        intake.drain()?;
        let path = intake.journal.dir.join(&intake.journal.name);
        if let Some(file) = intake.journal.file.take() {
            if intake.appended {
                file.sync_data().map_err(describe)?;
            } else {
                drop(file);
                let _ = fs::remove_file(path);
            }
        }
        return Ok(());
    };
    let mut journal = Some(intake.journal);
    drain_redactions(&db, &mut journal, client)?;
    scrub_known_redactions(&db, &mut journal, client)?;
    if let Some(file) = journal.as_mut() {
        file.sync(&db)?;
    }
    // Replay may have stored a body that a later event redacted: its pages
    // must not stay behind in the write-ahead log.
    let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    for task in std::mem::take(deferred) {
        match task {
            task @ Task::Restore(..) => deferred.push_back(task),
            task => process_task(task, &mut db, &mut journal, replies, client)?,
        }
    }
    import_legacy(
        &root.join("logs"),
        &mut db,
        rx,
        replies,
        client,
        &mut journal,
        deferred,
    )?;
    serve(db, journal, rx, replies, client, deferred)
}

/// Work through the queue until the app quits.
fn serve(
    mut db: Connection,
    mut journal: Option<ArchiveJournal>,
    rx: &mpsc::Receiver<Task>,
    replies: &mpsc::Sender<ArchiveReply>,
    client: &ArchiveClient,
    deferred: &mut VecDeque<Task>,
) -> Result<(), String> {
    {
        let mut status = client.status.lock().unwrap();
        status.indexing = false;
        status.records = db
            .query_row("SELECT count(*) FROM records", [], |r| r.get::<_, i64>(0))
            .map_err(describe)? as usize;
    }
    loop {
        drain_redactions(&db, &mut journal, client)?;
        let task = if let Some(task) = deferred.pop_front() {
            Some(task)
        } else if client.stop.load(Ordering::SeqCst) {
            rx.try_recv().ok()
        } else {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(task) => Some(task),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        };
        let Some(task) = task else {
            break;
        };
        let Task::Event(event) = task else {
            process_task(task, &mut db, &mut journal, replies, client)?;
            continue;
        };
        // Events already waiting share this commit. A redaction ends the run:
        // it must be applied, and its checkpoint taken, outside a transaction.
        begin(&db)?;
        apply_event(event, &db, &mut journal, client)?;
        for _ in 1..BATCH {
            if !client.pending_redactions.lock().unwrap().is_empty() {
                break;
            }
            match deferred.pop_front().or_else(|| rx.try_recv().ok()) {
                Some(Task::Event(event)) => apply_event(event, &db, &mut journal, client)?,
                Some(other) => {
                    deferred.push_front(other);
                    break;
                }
                None => break,
            }
        }
        commit(&db)?;
    }
    drain_redactions(&db, &mut journal, client)?;
    if let Some(file) = journal.as_mut() {
        file.sync(&db)?;
        db.execute(
            "INSERT OR REPLACE INTO journal_manifest VALUES(?1,'closed')",
            [CLOSED_MARKER],
        )
        .map_err(describe)?;
    }
    Ok(())
}

fn purge_legacy_source(db: &Connection, source: &str) -> Result<(), String> {
    let ids: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT id FROM legacy_sources WHERE path=?1")
            .map_err(describe)?;
        stmt.query_map([source], |r| r.get(0))
            .map_err(describe)?
            .collect::<Result<_, _>>()
            .map_err(describe)?
    };
    for id in ids {
        delete_record(db, &id)?;
    }
    db.execute("DELETE FROM sources WHERE path=?1", [source])
        .map_err(describe)?;
    db.execute("DELETE FROM log_progress WHERE path=?1", [source])
        .map_err(describe)?;
    Ok(())
}

/// Whether two log paths name the same conversation's log: the same file in
/// the same network's folder, wherever the profile itself is.
fn same_log(a: &str, b: &str) -> bool {
    let name = |path: &str| {
        let mut parts = path.rsplit(['/', '\\']).map(str::to_owned);
        (parts.next(), parts.next())
    };
    name(a) == name(b)
}

/// Move archived messages logged on this very line to the file's present
/// identity. Restoring a backup, moving the profile or, on Linux, a restart
/// that renumbers the disks gives a log a new one; unrecognized, its lines
/// would be imported beside their messages, redacted text included (#475).
fn recognize_line(db: &Connection, line: &LogSpan, client: &ArchiveClient) -> Result<(), String> {
    let copies: Vec<(String, String, String)> = db
        .prepare_cached(
            "SELECT c.generation,c.id,r.data FROM text_copies c JOIN records r ON r.id=c.id
             WHERE c.offset=?1 AND c.len=?2 AND c.digest=?3",
        )
        .map_err(describe)?
        .query_map(
            params![line.offset as i64, line.len as i64, line.digest],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(describe)?
        .collect::<Result<_, _>>()
        .map_err(describe)?;
    let mut moved = Vec::new();
    for (generation, id, data) in copies {
        let copy: ArchiveRecord = serde_json::from_str(&data).map_err(describe)?;
        if copy.legacy {
            continue;
        }
        if generation == line.generation {
            return Ok(());
        }
        if copy
            .text_span
            .is_some_and(|span| same_log(&span.path, &line.path))
        {
            moved.push((generation, id, copy.redacted));
        }
    }
    for (generation, id, redacted) in moved {
        db.run(
            "UPDATE OR REPLACE text_copies SET generation=?1
             WHERE generation=?2 AND offset=?3 AND len=?4 AND digest=?5 AND id=?6",
            params![
                line.generation,
                generation,
                line.offset as i64,
                line.len as i64,
                line.digest,
                id
            ],
        )
        .map_err(describe)?;
        if redacted {
            client.note_redacted_lines(vec![(
                line.generation.clone(),
                line.offset,
                line.len,
                line.digest.clone(),
            )]);
        }
    }
    Ok(())
}

/// Whether a log that has not changed was imported beside its own messages by
/// a version that did not recognize them (#475). Asked once per log: the
/// progress row, which those versions did not keep, records the answer.
fn imported_twice(db: &Connection, source: &str, generation: &str) -> Result<bool, String> {
    let exists = |sql: &str| {
        db.one(sql, [source], |r| r.get::<_, bool>(0))
            .map_err(describe)
    };
    if exists("SELECT EXISTS(SELECT 1 FROM log_progress WHERE path=?1)")? {
        return Ok(false);
    }
    if exists(
        "SELECT EXISTS(SELECT 1 FROM legacy_sources s
           JOIN text_copies c ON c.id=s.id
           JOIN text_copies o ON o.offset=c.offset AND o.len=c.len
             AND o.digest=c.digest AND o.generation<>c.generation
           WHERE s.path=?1)",
    )? {
        return Ok(true);
    }
    // Nothing imported by this version yet, so growth still starts over.
    db.run(
        "INSERT INTO log_progress VALUES(?1,?2,0,?3)",
        params![source, generation, hex_digest(&Sha256::new())],
    )
    .map_err(describe)?;
    Ok(false)
}

fn import_legacy(
    log_dir: &Path,
    db: &mut Connection,
    rx: &mpsc::Receiver<Task>,
    reply: &mpsc::Sender<ArchiveReply>,
    client: &ArchiveClient,
    journal: &mut Option<ArchiveJournal>,
    deferred: &mut VecDeque<Task>,
) -> Result<(), String> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    if let Ok(networks) = fs::read_dir(log_dir) {
        for network in networks
            .filter_map(Result::ok)
            .filter(|n| n.file_type().is_ok_and(|k| k.is_dir()))
        {
            if let Ok(files) = fs::read_dir(network.path()) {
                for entry in files.filter_map(Result::ok).filter(|f| {
                    f.file_type().is_ok_and(|k| k.is_file())
                        && f.path().extension().is_some_and(|e| e == "log")
                }) {
                    paths.push((
                        entry.path(),
                        network.file_name().to_string_lossy().into_owned(),
                    ));
                }
            }
        }
    }
    paths.sort();
    // Counted across files, so that many short logs reach the queue too (#427).
    let mut count = 0usize;
    for (path, folder) in paths {
        if client.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let source = path.to_string_lossy().into_owned();
        seen.insert(source.clone());
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(_) => continue,
        };
        let metadata = file.metadata().map_err(describe)?;
        let generation = file_generation(&file).map_err(describe)?;
        let fingerprint = format!(
            "{generation}:{}:{:?}",
            metadata.len(),
            metadata.modified().ok()
        );
        let prior: Option<String> = db
            .query_row(
                "SELECT fingerprint FROM sources WHERE path=?1",
                [&source],
                |r| r.get(0),
            )
            .optional()
            .map_err(describe)?;
        if prior.as_deref() == Some(&fingerprint) && !imported_twice(db, &source, &generation)? {
            continue;
        }
        // A log that only grew keeps what was imported from it: hashing the
        // old part is far cheaper than importing it again. Anything else, a
        // rewrite, truncation or replacement, starts over (#459).
        let progress: Option<(String, i64, String)> = db
            .query_row(
                "SELECT generation,length,digest FROM log_progress WHERE path=?1",
                [&source],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(describe)?;
        let mut contents = DigestReader {
            file,
            digest: Sha256::new(),
        };
        let mut imported = 0u64;
        if let Some((known, length, digest)) = progress
            && known == generation
            && let Ok(length) = u64::try_from(length)
            && length <= metadata.len()
        {
            std::io::copy(&mut (&mut contents).take(length), &mut std::io::sink())
                .map_err(describe)?;
            if hex_digest(&contents.digest) == digest {
                imported = length;
            }
        }
        begin(db)?;
        if imported == 0 {
            contents.file.rewind().map_err(describe)?;
            contents.digest = Sha256::new();
            purge_legacy_source(db, &source)?;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let target = stem
            .rsplit_once('~')
            .map_or(stem.as_ref(), |(prefix, _)| prefix)
            .to_string();
        let conversation = ConversationKey {
            network: LogicalNetworkKey::Legacy { source: folder },
            target: target.clone(),
        };
        let mut reader = BufReader::new(contents);
        let mut offset = imported;
        while let Some((bytes, len, oversized)) = bounded_line(&mut reader).map_err(describe)? {
            if client.stop.load(Ordering::SeqCst) {
                return commit(db);
            }
            if oversized {
                client.status.lock().unwrap().error =
                    Some("An oversized legacy history line was skipped".into());
            } else {
                let line = String::from_utf8_lossy(&bytes);
                if let Some(message) =
                    super::logging::parse_log_line(line.trim_end_matches(['\r', '\n']))
                    && !super::commands::service_message_contains_credentials(
                        &target,
                        &message.content,
                    )
                {
                    let digest = line_digest(&bytes);
                    let id = line_record_id(&generation, offset, &bytes);
                    let mut record = ArchiveRecord::from_message(conversation.clone(), &message);
                    record.id = id.clone();
                    record.legacy = true;
                    record.received_at = None;
                    let span = LogSpan {
                        path: source.clone(),
                        generation: generation.clone(),
                        offset,
                        len,
                        digest,
                    };
                    recognize_line(db, &span, client)?;
                    record.text_span = Some(span);
                    project(
                        db,
                        &JournalEvent::Upsert {
                            record: Box::new(record),
                        },
                    )?;
                    // A structured copy may suppress this exact physical line.
                    db.execute("INSERT OR REPLACE INTO legacy_sources SELECT id,?1 FROM records WHERE id=?2",params![source,id]).map_err(describe)?;
                }
            }
            offset = offset.saturating_add(len);
            count += 1;
            if count.is_multiple_of(BATCH) {
                commit(db)?;
                begin(db)?;
            }
            if count.is_multiple_of(128) && deferred.len() < 4096 {
                commit(db)?;
                for _ in 0..32 {
                    match rx.try_recv() {
                        Ok(task @ Task::Restore(..)) => deferred.push_back(task),
                        Ok(task) => process_task(task, db, journal, reply, client)?,
                        Err(_) => break,
                    }
                }
                begin(db)?;
            }
        }
        let mut contents = reader.into_inner();
        // Only an end on a line boundary can be continued from: a partial line
        // would be imported again, whole, beside its first half.
        let mut last = *b"\n";
        if offset > 0 {
            contents
                .file
                .seek(std::io::SeekFrom::Start(offset - 1))
                .and_then(|_| contents.file.read_exact(&mut last))
                .map_err(describe)?;
        }
        if last == *b"\n" {
            db.execute(
                "INSERT OR REPLACE INTO log_progress VALUES(?1,?2,?3,?4)",
                params![
                    source,
                    generation,
                    offset as i64,
                    hex_digest(&contents.digest)
                ],
            )
        } else {
            // The next import starts over, which also drops the partial line.
            db.execute("DELETE FROM log_progress WHERE path=?1", [&source])
        }
        .map_err(describe)?;
        db.execute(
            "INSERT OR REPLACE INTO sources VALUES(?1,?2)",
            params![source, fingerprint],
        )
        .map_err(describe)?;
        commit(db)?;
    }
    let prior: Vec<String> = {
        let mut stmt = db.prepare("SELECT path FROM sources").map_err(describe)?;
        stmt.query_map([], |r| r.get(0))
            .map_err(describe)?
            .collect::<Result<_, _>>()
            .map_err(describe)?
    };
    begin(db)?;
    for source in prior {
        if !seen.contains(&source) {
            purge_legacy_source(db, &source)?;
        }
    }
    commit(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::identity::TransportEndpointKey;
    use super::*;
    fn conversation(target: &str) -> ConversationKey {
        ConversationKey {
            network: LogicalNetworkKey::Direct {
                endpoint: TransportEndpointKey::new("irc.example", 6697, true),
            },
            target: target.into(),
        }
    }
    fn record(target: &str, body: &str, msgid: &str) -> ArchiveRecord {
        let mut record = ArchiveRecord::from_message(
            conversation(target),
            &ChatMessage::new_fmt("alice", body, "short"),
        );
        record.msgid = Some(msgid.into());
        record
    }
    fn receive(service: &ArchiveService) -> ArchiveReply {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(reply) = service.poll().into_iter().next() {
                return reply;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    fn archive_search_is_scoped_and_literal_and_keeps_short_queries() {
        let service = ArchiveService::memory();
        service.client.upsert(record("#a", "hello % literal", "a"));
        service.client.upsert(record("#b", "other", "b"));
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        for text in ["hello", "%", "lo"] {
            let generation = service.client.search(SearchQuery {
                text: text.into(),
                target: Some("#a".into()),
                ..Default::default()
            });
            match receive(&service) {
                ArchiveReply::Search {
                    generation: g,
                    records,
                    ..
                } => {
                    assert_eq!(g, generation);
                    assert_eq!(records.len(), 1);
                    assert_eq!(records[0].body, "hello % literal");
                }
                _ => panic!("search failed"),
            }
        }
    }
    fn dated(target: &str, body: &str, msgid: &str, at: i64) -> ArchiveRecord {
        let mut row = record(target, body, msgid);
        row.received_at = Some(at);
        row
    }
    fn page(
        service: &ArchiveService,
        query: SearchQuery,
    ) -> (Vec<ArchiveRecord>, Option<SearchCursor>) {
        service.client.search(query);
        match receive(service) {
            ArchiveReply::Search { records, next, .. } => (records, next),
            _ => panic!("search failed"),
        }
    }
    #[test]
    fn search_paging_is_stable_when_newer_matches_arrive_between_pages() {
        let service = ArchiveService::memory();
        for index in 0..150 {
            service.client.upsert(dated(
                "#a",
                "needle",
                &format!("old{index}"),
                1_000 + index as i64,
            ));
        }
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        let query = SearchQuery {
            text: "needle".into(),
            ..Default::default()
        };
        let (first, next) = page(&service, query.clone());
        assert_eq!(first.len(), 100);
        assert!(next.is_some());
        for index in 0..5 {
            service.client.upsert(dated(
                "#a",
                "needle",
                &format!("new{index}"),
                5_000 + index as i64,
            ));
        }
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        let (second, next) = page(
            &service,
            SearchQuery {
                after: next,
                ..query
            },
        );
        assert!(next.is_none());
        let mut ids: Vec<_> = first.iter().chain(&second).map(|r| r.id.clone()).collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "a page repeated rows already shown");
        assert_eq!(second.len(), 50, "rows were skipped between pages");
    }
    #[test]
    fn search_paging_does_not_skip_rows_when_shown_rows_are_redacted() {
        let service = ArchiveService::memory();
        for index in 0..150 {
            service.client.upsert(dated(
                "#a",
                "needle",
                &format!("m{index}"),
                1_000 + index as i64,
            ));
        }
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        let query = SearchQuery {
            text: "needle".into(),
            ..Default::default()
        };
        let (first, next) = page(&service, query.clone());
        for row in first.iter().take(3) {
            service
                .client
                .redact(row.conversation.clone(), row.msgid.clone().unwrap());
        }
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        let (second, next) = page(
            &service,
            SearchQuery {
                after: next,
                ..query
            },
        );
        assert!(next.is_none());
        assert_eq!(second.len(), 50, "redaction shifted the next page");
    }
    #[test]
    fn redaction_before_creation_survives_replay_and_context() {
        let service = ArchiveService::memory();
        let record = record("#a", "secret body", "a");
        let reference = record.reference();
        service
            .client
            .redact(record.conversation.clone(), "a".into());
        service.client.upsert(record.clone());
        service.client.upsert(record);
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        service.client.search(SearchQuery {
            text: "secret".into(),
            ..Default::default()
        });
        assert!(matches!(receive(&service),ArchiveReply::Search{records,..}if records.is_empty()));
        service.client.context(reference, 50);
        assert!(
            matches!(receive(&service),ArchiveReply::Context{records,..}if records.len()==1&&records[0].redacted&&records[0].body.is_empty())
        );
    }

    #[test]
    fn redaction_during_queue_saturation_survives_a_restart() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let original = record("#a", "body that must stay redacted", "one");
        assert!(service.client.upsert(original.clone()));
        assert!(service.client.flush_barrier(Duration::from_secs(30)));

        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::channel();
        assert!(service.client.submit(Task::Pause(entered_tx, release_rx)));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..4096 {
            assert!(
                service
                    .client
                    .submit(Task::Search(u64::MAX, SearchQuery::default()))
            );
        }
        service
            .client
            .redact(original.conversation.clone(), "one".into());
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !service.client.flush_barrier(Duration::from_secs(1)) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        drop(service);

        let reopened = ArchiveService::open(&root.0);
        assert!(reopened.client.flush_barrier(Duration::from_secs(30)));
        reopened.client.context(original.reference(), 0);
        assert!(
            matches!(receive(&reopened), ArchiveReply::Context { records, .. }
            if records.len() == 1 && records[0].redacted && records[0].body.is_empty())
        );
    }

    fn scrub_leftovers(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "scrub"))
            .collect()
    }
    fn obstruct_scrub(journal: &Path) {
        OBSTRUCTED_SCRUBS
            .lock()
            .unwrap()
            .push(journal.to_path_buf());
    }
    fn clear_scrub_obstruction(journal: &Path) {
        OBSTRUCTED_SCRUBS
            .lock()
            .unwrap()
            .retain(|obstructed| obstructed != journal);
    }
    fn journal_files(root: &Scratch) -> Vec<PathBuf> {
        let mut files: Vec<_> = fs::read_dir(root.0.join("archive"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect();
        files.sort();
        files
    }
    fn journal_bytes(root: &Scratch) -> Vec<u8> {
        journal_files(root)
            .iter()
            .flat_map(|path| fs::read(path).unwrap())
            .collect()
    }
    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }
    fn synced(service: &ArchiveService) {
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
    }
    fn context_of(service: &ArchiveService, row: &ArchiveRecord) -> Vec<ArchiveRecord> {
        service.client.context(row.reference(), 0);
        match receive(service) {
            ArchiveReply::Context { records, .. } => records,
            _ => panic!("context failed"),
        }
    }

    #[test]
    fn redaction_removes_the_body_from_every_journal_file_and_keeps_the_tombstone() {
        let root = Scratch::new();
        let old_secret = record("#a", "hunter2-old-marker", "one");
        let survivor = record("#a", "survivor-marker", "two");
        let first = ArchiveService::open(&root.0);
        assert!(first.client.upsert(old_secret.clone()));
        assert!(first.client.upsert(survivor.clone()));
        synced(&first);
        drop(first);

        let second = ArchiveService::open(&root.0);
        let new_secret = record("#a", "hunter2-new-marker", "three");
        assert!(second.client.upsert(new_secret.clone()));
        synced(&second);
        assert!(contains(&journal_bytes(&root), "hunter2-old-marker"));
        assert!(contains(&journal_bytes(&root), "hunter2-new-marker"));
        assert_eq!(journal_files(&root).len(), 2);

        second
            .client
            .redact(old_secret.conversation.clone(), "one".into());
        second
            .client
            .redact(new_secret.conversation.clone(), "three".into());
        synced(&second);
        let bytes = journal_bytes(&root);
        assert!(!contains(&bytes, "hunter2-old-marker"));
        assert!(!contains(&bytes, "hunter2-new-marker"));
        assert!(contains(&bytes, "survivor-marker"));
        assert_eq!(
            bytes
                .windows(b"\"event\":\"redact\"".len())
                .filter(|window| *window == b"\"event\":\"redact\"")
                .count(),
            2,
            "the tombstones must stay in the journal"
        );

        // Appending after the active journal was rewritten must still work.
        assert!(
            second
                .client
                .upsert(record("#a", "after-scrub-marker", "four"))
        );
        synced(&second);
        drop(second);

        let reopened = ArchiveService::open(&root.0);
        synced(&reopened);
        for row in [&old_secret, &new_secret] {
            let found = context_of(&reopened, row);
            assert_eq!(found.len(), 1);
            assert!(found[0].redacted && found[0].body.is_empty());
        }
        reopened.client.search(SearchQuery::default());
        match receive(&reopened) {
            ArchiveReply::Search { records, .. } => {
                let mut bodies: Vec<_> = records.iter().map(|r| r.body.as_str()).collect();
                bodies.sort_unstable();
                assert_eq!(bodies, ["after-scrub-marker", "survivor-marker"]);
            }
            _ => panic!("search failed"),
        }
        let bytes = journal_bytes(&root);
        assert!(contains(&bytes, "after-scrub-marker"));
        assert!(!contains(&bytes, "hunter2"));
    }

    #[test]
    fn redaction_removes_a_chunked_large_body_and_leaves_other_large_records_intact() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let big = |marker: &str| format!("{marker}{}", "x".repeat(MAX_ARCHIVE_LINE + 4096));
        let secret = record("#a", &big("hunter2-big-marker"), "one");
        let other = record("#a", &big("keep-big-marker"), "two");
        assert!(service.client.upsert(secret.clone()));
        assert!(service.client.upsert(other.clone()));
        synced(&service);
        let before = journal_bytes(&root);
        assert!(contains(&before, "\"event\":\"chunk\""));
        service
            .client
            .redact(secret.conversation.clone(), "one".into());
        synced(&service);
        let after = journal_bytes(&root);
        assert!(
            after.len() < before.len() / 2 + 4096,
            "the secret's chunks must be replaced by a small redacted record"
        );
        drop(service);

        let reopened = ArchiveService::open(&root.0);
        synced(&reopened);
        let redacted = context_of(&reopened, &secret);
        assert!(redacted.len() == 1 && redacted[0].redacted && redacted[0].body.is_empty());
        let kept = context_of(&reopened, &other);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].body, other.body);
    }

    #[test]
    fn a_message_arriving_after_its_redaction_is_never_journaled_with_its_body() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let late = record("#a", "hunter2-late-marker", "one");
        service
            .client
            .redact(late.conversation.clone(), "one".into());
        synced(&service);
        assert!(service.client.upsert(late.clone()));
        synced(&service);
        assert!(!contains(&journal_bytes(&root), "hunter2-late-marker"));
        drop(service);
        let reopened = ArchiveService::open(&root.0);
        synced(&reopened);
        let found = context_of(&reopened, &late);
        assert!(found.len() == 1 && found[0].redacted && found[0].body.is_empty());
    }

    fn write_journal(path: &Path, events: &[JournalEvent]) {
        let mut journal = ArchiveJournal {
            file: Some(private_append(path).unwrap()),
            dir: path.parent().unwrap().to_path_buf(),
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            digest: Sha256::new(),
            previous: Vec::new(),
            ahead: false,
        };
        for event in events {
            journal.append(event).ok().unwrap();
        }
    }
    fn upsert(row: &ArchiveRecord) -> JournalEvent {
        JournalEvent::Upsert {
            record: Box::new(row.clone()),
        }
    }
    fn lines(bytes: &[u8]) -> Vec<Vec<u8>> {
        bytes
            .split_inclusive(|byte| *byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    }
    fn is_chunk(line: &[u8]) -> bool {
        contains(line, "\"event\":\"chunk\"")
    }

    #[test]
    fn scrubbing_changes_only_the_targeted_records_and_reports_the_new_digest() {
        let root = Scratch::new();
        let path = root.0.join("one.jsonl");
        let secret = record("#a", "hunter2-unit-marker", "one");
        let other = record("#a", "other body", "two");
        let big = record("#a", &"y".repeat(MAX_ARCHIVE_LINE + 100), "three");
        let big_secret = record("#a", &"z".repeat(MAX_ARCHIVE_LINE + 100), "four");
        write_journal(
            &path,
            &[
                upsert(&other),
                upsert(&secret),
                JournalEvent::Reaction {
                    conversation: other.conversation.clone(),
                    msgid: "two".into(),
                    actor: "bob".into(),
                    emoji: "+".into(),
                    present: true,
                },
                upsert(&big),
                upsert(&big_secret),
                JournalEvent::Redact {
                    conversation: secret.conversation.clone(),
                    msgid: "one".into(),
                },
            ],
        );
        // Lines this build cannot read are not its to alter or drop.
        let mut original = fs::read(&path).unwrap();
        original.extend_from_slice(b"not json\n\n{\"event\":\"future\"}\nno trailing newline");
        fs::write(&path, &original).unwrap();
        let before = lines(&original);

        let mut targets = ScrubTargets::default();
        targets.ids.insert(secret.id.clone());
        targets.ids.insert(big_secret.id.clone());
        let digest = scrub_journal_file(&path, &targets).unwrap().unwrap();
        let after_bytes = fs::read(&path).unwrap();
        assert_eq!(hex_digest(&digest), line_digest(&after_bytes));
        assert!(!contains(&after_bytes, "hunter2-unit-marker"));
        let after = lines(&after_bytes);

        // Both secrets collapse to one bodyless line each; everything else is
        // identical, byte for byte and in order.
        let chunks_before: Vec<_> = before.iter().filter(|l| is_chunk(l)).collect();
        let chunks_after: Vec<_> = after.iter().filter(|l| is_chunk(l)).collect();
        assert!(chunks_after.len() < chunks_before.len());
        assert!(
            chunks_before.starts_with(&chunks_after),
            "unrelated chunks changed"
        );
        let untouched = |lines: &[Vec<u8>]| -> Vec<Vec<u8>> {
            lines
                .iter()
                .filter(|line| {
                    !is_chunk(line)
                        && !contains(line, "hunter2-unit-marker")
                        && !contains(line, "\"redacted\":true")
                })
                .cloned()
                .collect()
        };
        assert_eq!(untouched(&before), untouched(&after));
        let rewritten: Vec<ArchiveRecord> = after
            .iter()
            .filter_map(|line| match serde_json::from_slice(line) {
                Ok(JournalLine::Event(JournalEvent::Upsert { record })) if record.redacted => {
                    Some(*record)
                }
                _ => None,
            })
            .collect();
        assert_eq!(rewritten.len(), 2);
        assert!(rewritten.iter().all(|row| row.body.is_empty()));
        assert!(
            rewritten
                .iter()
                .any(|row| row.msgid.as_deref() == Some("one"))
        );
        assert!(
            rewritten
                .iter()
                .any(|row| row.msgid.as_deref() == Some("four"))
        );

        // Nothing left to remove: a second pass leaves the file alone.
        assert!(scrub_journal_file(&path, &targets).unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap(), after_bytes);
        assert!(scrub_leftovers(path.parent().unwrap()).is_empty());
    }

    #[test]
    fn unrelated_journal_lines_are_never_parsed_or_rewritten() {
        let root = Scratch::new();
        let path = root.0.join("big.jsonl");
        let unrelated: Vec<_> = (0..500)
            .map(|index| {
                upsert(&record(
                    "#a",
                    &format!("body {index}"),
                    &format!("m{index}"),
                ))
            })
            .collect();
        write_journal(&path, &unrelated);
        let before = fs::read(&path).unwrap();

        let mut targets = ScrubTargets::default();
        targets.ids.insert(new_record_id());
        targets
            .msgids
            .insert("absent-msgid".into(), vec![conversation("#a")]);
        SCRUB_PARSES.with(|count| count.set(0));
        assert!(scrub_journal_file(&path, &targets).unwrap().is_none());
        assert_eq!(SCRUB_PARSES.with(|count| count.get()), 0);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(scrub_leftovers(path.parent().unwrap()).is_empty());

        // With one real target only the lines that mention it are parsed, and a
        // msgid needing JSON escapes is still found.
        let odd = record("#a", "hunter2-odd-marker", "q\"uote\\and\u{e9}\n");
        let mut events = unrelated;
        events.insert(250, upsert(&odd));
        write_journal(&root.0.join("two.jsonl"), &events);
        let mut targets = ScrubTargets::default();
        targets.ids.insert(odd.id.clone());
        targets
            .msgids
            .insert(odd.msgid.clone().unwrap(), vec![odd.conversation.clone()]);
        SCRUB_PARSES.with(|count| count.set(0));
        let digest = scrub_journal_file(&root.0.join("two.jsonl"), &targets)
            .unwrap()
            .unwrap();
        let parsed = SCRUB_PARSES.with(|count| count.get());
        assert!(parsed <= 2, "parsed {parsed} lines for one targeted record");
        let after = fs::read(root.0.join("two.jsonl")).unwrap();
        assert_eq!(hex_digest(&digest), line_digest(&after));
        assert!(!contains(&after, "hunter2-odd-marker"));
        assert_eq!(lines(&after).len(), 501);
    }

    #[test]
    fn unreadable_lines_mentioning_a_redacted_message_are_dropped_and_others_kept() {
        let root = Scratch::new();
        let path = root.0.join("torn.jsonl");
        let secret = record("#a", "hunter2-torn-marker", "one");
        let other = record("#a", "other body", "two");
        write_journal(&path, &[upsert(&other), upsert(&secret)]);
        let mut bytes = fs::read(&path).unwrap();
        // A torn copy of the secret's line (valid prefix, no end) and an
        // unreadable line that mentions nothing targeted.
        let secret_line = lines(&bytes).remove(1);
        bytes.extend_from_slice(&secret_line[..secret_line.len() - 20]);
        bytes.extend_from_slice(b"\n");
        bytes.extend_from_slice(b"garbage unrelated line\n");
        fs::write(&path, &bytes).unwrap();
        let before = lines(&bytes);

        let mut targets = ScrubTargets::default();
        targets.ids.insert(secret.id.clone());
        targets
            .msgids
            .insert("one".into(), vec![secret.conversation.clone()]);
        let digest = scrub_journal_file(&path, &targets).unwrap().unwrap();
        let after_bytes = fs::read(&path).unwrap();
        assert_eq!(hex_digest(&digest), line_digest(&after_bytes));
        assert!(!contains(&after_bytes, "hunter2-torn-marker"));
        let after = lines(&after_bytes);
        // other, bodyless secret, unrelated garbage; the torn copy is gone.
        assert_eq!(after.len(), 3);
        assert_eq!(after[0], before[0]);
        assert_eq!(after[2], before[3]);

        // A journal whose only mention is such a line is rewritten too.
        let torn_only = root.0.join("torn-only.jsonl");
        fs::write(&torn_only, &secret_line[..secret_line.len() - 20]).unwrap();
        assert!(scrub_journal_file(&torn_only, &targets).unwrap().is_some());
        assert!(fs::read(&torn_only).unwrap().is_empty());
    }

    #[test]
    fn a_repeated_scrub_failure_does_not_mark_the_journals_scrubbed() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let secret = record("#a", "hunter2-repeat-marker", "one");
        assert!(service.client.upsert(secret.clone()));
        synced(&service);
        let journal_path = journal_files(&root).remove(0);
        obstruct_scrub(&journal_path);
        service
            .client
            .redact(secret.conversation.clone(), "one".into());
        synced(&service);
        // The failure message the startup drain would already have set.
        let earlier = service.client.status().error;
        assert!(
            earlier
                .as_deref()
                .is_some_and(|e| e.contains("could not be erased"))
        );
        drop(service);

        let db = Connection::open(root.0.join("archive").join("index.sqlite3")).unwrap();
        let client = ArchiveClient::default();
        client.status.lock().unwrap().error = earlier;
        let mut journal = Some(ArchiveJournal {
            file: Some(OpenOptions::new().append(true).open(&journal_path).unwrap()),
            dir: journal_path.parent().unwrap().to_path_buf(),
            name: journal_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            digest: Sha256::new(),
            previous: Vec::new(),
            ahead: false,
        });
        // The obstruction is still there, so the same failure repeats.
        scrub_known_redactions(&db, &mut journal, &client).unwrap();
        let marked: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM journal_manifest WHERE id=?1)",
                [SCRUBBED_MARKER],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!marked, "a failed scrub was recorded as done (#401)");
        assert!(contains(
            &fs::read(&journal_path).unwrap(),
            "hunter2-repeat-marker"
        ));
        clear_scrub_obstruction(&journal_path);
    }

    #[test]
    fn a_failed_rewrite_leaves_the_journal_untouched_and_the_archive_running() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let secret = record("#a", "hunter2-failure-marker", "one");
        assert!(service.client.upsert(secret.clone()));
        synced(&service);
        let journal = journal_files(&root).remove(0);
        let before = fs::read(&journal).unwrap();
        obstruct_scrub(&journal);
        service
            .client
            .redact(secret.conversation.clone(), "one".into());
        synced(&service);
        let after = fs::read(&journal).unwrap();
        assert!(after.starts_with(&before));
        assert!(contains(&after, "hunter2-failure-marker"));
        assert!(contains(&after, "\"event\":\"redact\""));
        assert!(
            service
                .client
                .status()
                .error
                .is_some_and(|error| error.contains("could not be erased"))
        );
        // The archive still works, and still hides the message.
        assert!(service.client.upsert(record("#a", "later body", "two")));
        synced(&service);
        service.client.search(SearchQuery::default());
        assert!(matches!(
            receive(&service),
            ArchiveReply::Search { records, .. }
                if records.len() == 1 && records[0].body == "later body"
        ));
        drop(service);

        // The next start retries and, with the obstruction gone, erases it.
        clear_scrub_obstruction(&journal);
        let reopened = ArchiveService::open(&root.0);
        synced(&reopened);
        assert!(!contains(&journal_bytes(&root), "hunter2-failure-marker"));
        let found = context_of(&reopened, &secret);
        assert!(found.len() == 1 && found[0].redacted && found[0].body.is_empty());
    }

    #[test]
    fn an_interrupted_rewrite_is_ignored_and_cleaned_up_on_the_next_open() {
        let root = Scratch::new();
        let first = ArchiveService::open(&root.0);
        let kept = record("#a", "kept-marker", "one");
        assert!(first.client.upsert(kept.clone()));
        synced(&first);
        drop(first);
        let journal = journal_files(&root).remove(0);
        let original = fs::read(&journal).unwrap();
        // A crash after writing part of the replacement and before the rename,
        // over an hour ago; and another writer's copy that is still fresh.
        let stale = journal.with_extension(format!("jsonl.{}.scrub", new_record_id()));
        fs::write(&stale, b"{\"event\":\"upsert\",\"half written").unwrap();
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(SystemTime::now() - 2 * STALE_SCRUB_AGE)
            .unwrap();
        let live = journal.with_extension(format!("jsonl.{}.scrub", new_record_id()));
        fs::write(&live, b"another instance is writing this").unwrap();

        let reopened = ArchiveService::open(&root.0);
        synced(&reopened);
        assert!(!stale.exists());
        assert!(
            live.exists(),
            "a fresh copy may belong to a live rewrite (#417)"
        );
        assert_eq!(fs::read(&journal).unwrap(), original);
        let found = context_of(&reopened, &kept);
        assert!(found.len() == 1 && found[0].body == "kept-marker");
    }

    #[test]
    fn redactions_already_in_old_journals_are_erased_when_the_archive_opens() {
        let root = Scratch::new();
        let secret = record("#a", "hunter2-legacy-marker", "one");
        let dir = root.0.join("archive");
        fs::create_dir_all(&dir).unwrap();
        // A journal from before bodies were erased: the redaction sits beside it,
        // and a later copy of the message arrived after the redaction.
        write_journal(
            &dir.join("00000000000000000001-a.jsonl"),
            &[
                upsert(&secret),
                JournalEvent::Redact {
                    conversation: secret.conversation.clone(),
                    msgid: "one".into(),
                },
            ],
        );
        write_journal(
            &dir.join("00000000000000000002-b.jsonl"),
            &[upsert(&secret)],
        );
        let service = ArchiveService::open(&root.0);
        synced(&service);
        assert!(!contains(&journal_bytes(&root), "hunter2-legacy-marker"));
        let found = context_of(&service, &secret);
        assert!(found.len() == 1 && found[0].redacted && found[0].body.is_empty());
    }

    #[test]
    fn redacted_text_does_not_linger_in_the_search_database() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let secret = record("#a", "hunter2-sqlite-marker", "one");
        assert!(service.client.upsert(secret.clone()));
        synced(&service);
        service
            .client
            .redact(secret.conversation.clone(), "one".into());
        synced(&service);
        for name in ["index.sqlite3", "index.sqlite3-wal"] {
            if let Ok(bytes) = fs::read(root.0.join("archive").join(name)) {
                assert!(!contains(&bytes, "hunter2-sqlite-marker"), "{name}");
            }
        }
    }

    #[test]
    fn opening_an_older_index_purges_residue_from_earlier_deletes() {
        let root = Scratch::new();
        let path = root.0.join("index.sqlite3");
        let blobs = |db: &Connection| -> Vec<Vec<u8>> {
            let mut statement = db.prepare("SELECT block FROM record_search_data").unwrap();
            statement
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        {
            // An index written before #400: deletes leave their terms behind.
            let db = Connection::open(&path).unwrap();
            initialize(&db).unwrap();
            db.execute_batch(
                "INSERT INTO record_search(record_search, rank) VALUES('secure-delete', 0);
                INSERT INTO record_search(rowid,body_fold,sender_fold) VALUES(1,'0qzxjv7old','x');
                DELETE FROM record_search WHERE rowid=1;",
            )
            .unwrap();
            assert!(blobs(&db).iter().any(|block| contains(block, "0qz")));
        }
        let db = Connection::open(&path).unwrap();
        initialize(&db).unwrap();
        assert!(blobs(&db).iter().all(|block| !contains(block, "0qz")));
    }

    #[test]
    fn redacted_text_leaves_no_trigrams_in_the_search_segments() {
        // The trigram index never holds the body as one string: FTS5 stores
        // its terms in segment leaves, the first term of a leaf in full. A
        // plain DELETE only appends a tombstone and keeps those leaves, so a
        // redacted body stayed recoverable term by term (#400). The body's
        // smallest trigram ("0qz") sorts first, so it would be stored in
        // full; with FTS5 secure-delete it is gone after the redaction.
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let secret = record("#a", "0qzxjv7hunter2sqlitemarker", "one");
        assert!(service.client.upsert(secret.clone()));
        synced(&service);
        let db = Connection::open(root.0.join("archive").join("index.sqlite3")).unwrap();
        let blobs = |db: &Connection| -> Vec<Vec<u8>> {
            let mut statement = db.prepare("SELECT block FROM record_search_data").unwrap();
            statement
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert!(
            blobs(&db).iter().any(|block| contains(block, "0qz")),
            "the indexed body's first trigram is stored in a segment leaf"
        );
        let enabled: i64 = db
            .query_row(
                "SELECT v FROM record_search_config WHERE k='secure-delete'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(enabled, 1);

        service
            .client
            .redact(secret.conversation.clone(), "one".into());
        synced(&service);
        assert!(
            blobs(&db).iter().all(|block| !contains(block, "0qz")),
            "a redacted body's trigrams remain in the search segments"
        );
    }

    #[test]
    fn searches_and_contexts_have_independent_work_and_error_lanes() {
        let service = ArchiveService::memory();
        let row = record("#a", "matching row", "one");
        service.client.upsert(row.clone());
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::channel();
        service.client.submit(Task::Pause(entered_tx, release_rx));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let search_generation = service.client.search(SearchQuery::default());
        let context_generation = service.client.context(row.reference(), 0);
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut search = false;
        let mut context = false;
        while !(search && context) {
            for reply in service.poll() {
                match reply {
                    ArchiveReply::Search {
                        generation,
                        records,
                        ..
                    } if generation == search_generation => {
                        assert_eq!(records.len(), 1);
                        search = true;
                    }
                    ArchiveReply::Context {
                        generation,
                        records,
                        ..
                    } if generation == context_generation => {
                        assert_eq!(records.len(), 1);
                        context = true;
                    }
                    _ => panic!("unexpected reply"),
                }
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }

        let generation = service.client.context(row.reference(), 0);
        service.client.cancel_query();
        assert!(
            matches!(receive(&service), ArchiveReply::Context {generation:found,..} if generation == found)
        );
        let generation = service.client.search(SearchQuery::default());
        service.client.cancel_context();
        assert!(
            matches!(receive(&service), ArchiveReply::Search {generation:found,..} if generation == found)
        );

        let (tx, _rx) = mpsc::sync_channel(0);
        let full = ArchiveService {
            client: ArchiveClient {
                tx: Some(tx),
                available: Arc::new(AtomicBool::new(true)),
                ..Default::default()
            },
            replies: None,
            worker: None,
        };
        let search = full.client.search(SearchQuery::default());
        let context = full.client.context(row.reference(), 0);
        let replies = full.poll();
        assert_eq!(replies.len(), 2);
        assert!(
            replies.iter().any(
                |reply| matches!(reply,ArchiveReply::Error{generation,..}if *generation==search)
            )
        );
        assert!(replies.iter().any(
            |reply| matches!(reply,ArchiveReply::ContextError{generation,..}if *generation==context)
        ));
    }
    #[test]
    fn duplicate_msgid_and_echo_updates_keep_one_record() {
        let service = ArchiveService::memory();
        let first = record("#a", "hello", "a");
        let reference = first.reference();
        service.client.upsert(first.clone());
        let mut echo = first;
        echo.account = Some("alice-account".into());
        service.client.upsert(echo.clone());
        echo.id = new_record_id();
        service.client.upsert(echo.clone());
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        service.client.context(reference, 50);
        assert!(
            matches!(receive(&service),ArchiveReply::Context{records,..}if records.len()==1&&records[0].account.as_deref()==Some("alice-account"))
        );
        service.client.context(echo.reference(), 50);
        assert!(matches!(receive(&service),ArchiveReply::Context{records,..}if records.len()==1));
    }
    #[test]
    fn credential_service_content_never_enters_archive() {
        let service = ArchiveService::memory();
        assert!(
            !service
                .client
                .upsert(record("NickServ", "IDENTIFY dummy-password", "a"))
        );
        service.client.search(SearchQuery {
            ..Default::default()
        });
        assert!(matches!(receive(&service),ArchiveReply::Search{records,..}if records.is_empty()));
    }
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("linefeed-archive-{}", new_record_id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn log(&self, body: &[u8]) -> PathBuf {
            let dir = self.0.join("logs/network");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("#a.log");
            fs::write(&path, body).unwrap();
            path
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    /// Run with `cargo test --release --locked timed_archive_startup -- --ignored --nocapture`.
    /// How long a launch takes to finish indexing an archive that did not
    /// change, then one whose last session was not closed cleanly.
    #[test]
    #[ignore = "local benchmark, wall time depends on build and machine"]
    fn timed_archive_startup() {
        const ROWS: usize = 50_000;
        fn indexed(service: &ArchiveService) -> Duration {
            let start = std::time::Instant::now();
            while service.client.status().indexing {
                assert!(service.client.status().error.is_none());
                std::thread::sleep(Duration::from_millis(1));
            }
            start.elapsed()
        }
        fn close(mut service: ArchiveService) {
            assert!(service.client.flush_barrier(Duration::from_secs(600)));
            service.client.stop.store(true, Ordering::SeqCst);
            service.worker.take().unwrap().join().unwrap();
        }
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let start = std::time::Instant::now();
        for index in 0..ROWS {
            let row = dated(
                &format!("#room{}", index % 20),
                &format!("Update {index} for the release checklist, please check the build logs."),
                &format!("id{index}"),
                1_700_000_000_000 + index as i64 * 1000,
            );
            while !service.client.upsert(row.clone()) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        close(service);
        eprintln!("live indexing of {ROWS} messages: {:?}", start.elapsed());
        let service = ArchiveService::open(&root.0);
        eprintln!("unchanged launch: {:?}", indexed(&service));
        assert_eq!(service.client.status().records, ROWS);
        close(service);
        let journal = fs::read_dir(root.0.join("archive"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .max_by_key(|path| fs::metadata(path).unwrap().len())
            .unwrap();
        let mut extra = serde_json::to_vec(&JournalEvent::Upsert {
            record: Box::new(dated("#room0", "after the last flush", "late", 1)),
        })
        .unwrap();
        extra.push(b'\n');
        OpenOptions::new()
            .append(true)
            .open(journal)
            .unwrap()
            .write_all(&extra)
            .unwrap();
        Connection::open(root.0.join("archive").join("index.sqlite3"))
            .unwrap()
            .execute("DELETE FROM journal_manifest WHERE id=?1", [CLOSED_MARKER])
            .unwrap();
        let service = ArchiveService::open(&root.0);
        eprintln!("launch after an unclean exit: {:?}", indexed(&service));
        assert_eq!(service.client.status().records, ROWS + 1);
        close(service);
    }
    fn import(db: &mut Connection, root: &Path) {
        import_with(db, root, &ArchiveClient::default());
    }
    fn import_with(db: &mut Connection, root: &Path, client: &ArchiveClient) {
        let (_tx, rx) = mpsc::sync_channel(4);
        let (reply, _) = mpsc::channel();
        import_legacy(
            &root.join("logs"),
            db,
            &rx,
            &reply,
            client,
            &mut None,
            &mut VecDeque::new(),
        )
        .unwrap();
    }
    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db
    }
    fn all(db: &mut Connection) -> Vec<ArchiveRecord> {
        execute_search(db, &SearchQuery::default(), &ArchiveClient::default(), 0)
            .unwrap()
            .0
    }

    fn plan(db: &Connection, sql: &str) -> String {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let unbound = vec![rusqlite::types::Value::Null; stmt.parameter_count()];
        let steps: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(unbound), |row| row.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        steps.join("; ")
    }
    #[test]
    fn merging_and_purging_records_never_scan_the_copy_or_redirect_tables() {
        // One row per logged line: a scan per merged message is quadratic (#458).
        let db = test_db();
        for sql in [
            "DELETE FROM text_copies WHERE id=?1",
            "SELECT generation,offset,len,digest FROM text_copies WHERE id=?1",
            "UPDATE redirects SET survivor=?1 WHERE survivor=?2",
            "SELECT id FROM redirects WHERE survivor=?1",
        ] {
            let plan = plan(&db, sql);
            assert!(!plan.contains("SCAN"), "{sql}: {plan}");
        }
    }

    fn segments(db: &Connection) -> Vec<(i64, Vec<u8>)> {
        db.prepare("SELECT id,block FROM record_search_data ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
    #[test]
    fn metadata_updates_leave_the_search_row_alone() {
        // Rewriting an unchanged FTS row costs a secure delete each time (#460).
        let mut db = test_db();
        let mut row = record("#a", "unchanged search text", "one");
        let upsert = |db: &Connection, row: &ArchiveRecord| {
            project(
                db,
                &JournalEvent::Upsert {
                    record: Box::new(row.clone()),
                },
            )
            .unwrap();
        };
        upsert(&db, &row);
        let before = segments(&db);
        row.account = Some("alice".into());
        upsert(&db, &row);
        assert_eq!(segments(&db), before);
        row.body = "edited search text".into();
        upsert(&db, &row);
        assert_ne!(segments(&db), before);
        let found = |db: &mut Connection, text: &str| {
            let query = SearchQuery {
                text: text.into(),
                ..Default::default()
            };
            execute_search(db, &query, &ArchiveClient::default(), 0)
                .unwrap()
                .0
                .len()
        };
        assert_eq!(found(&mut db, "edited"), 1);
        assert_eq!(found(&mut db, "unchanged"), 0);
    }

    /// A change made behind the archive's back, visible only while the
    /// projection has not been rebuilt or replayed over.
    fn mark_index(root: &Scratch) {
        let db = Connection::open(root.0.join("archive").join("index.sqlite3")).unwrap();
        db.execute("UPDATE records SET sender_fold='only-in-the-index'", [])
            .unwrap();
    }
    fn marked(service: &ArchiveService) -> usize {
        page(
            service,
            SearchQuery {
                sender: "only-in-the-index".into(),
                ..Default::default()
            },
        )
        .0
        .len()
    }
    fn close(mut service: ArchiveService) {
        synced(&service);
        service.client.stop.store(true, Ordering::SeqCst);
        service.worker.take().unwrap().join().unwrap();
    }

    #[test]
    fn unchanged_journals_are_not_replayed_at_the_next_launch() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        assert!(service.client.upsert(record("#a", "kept", "one")));
        close(service);
        mark_index(&root);
        for _ in 0..2 {
            let service = ArchiveService::open(&root.0);
            synced(&service);
            assert_eq!(marked(&service), 1, "the journals were replayed again");
            close(service);
        }
    }

    #[test]
    fn a_journal_that_changed_rebuilds_the_index_once() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        assert!(service.client.upsert(record("#a", "flushed", "one")));
        close(service);
        mark_index(&root);
        let journal = journal_files(&root)
            .into_iter()
            .max_by_key(|path| fs::metadata(path).unwrap().len())
            .unwrap();
        let mut extra =
            serde_json::to_vec(&upsert(&record("#a", "after the last flush", "two"))).unwrap();
        extra.push(b'\n');
        OpenOptions::new()
            .append(true)
            .open(journal)
            .unwrap()
            .write_all(&extra)
            .unwrap();
        let service = ArchiveService::open(&root.0);
        synced(&service);
        assert_eq!(marked(&service), 0);
        assert_eq!(service.client.status().records, 2);
        let db = Connection::open(root.0.join("archive").join("index.sqlite3")).unwrap();
        let secure: i64 = db
            .query_row(
                "SELECT v FROM record_search_config WHERE k='secure-delete'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            secure, 1,
            "the recreated search table must keep secure delete"
        );
        let found = page(
            &service,
            SearchQuery {
                text: "flush".into(),
                ..Default::default()
            },
        );
        assert_eq!(found.0.len(), 2);
    }

    fn stall_indexing(root: &Scratch) {
        STALLED_INDEXING
            .lock()
            .unwrap()
            .push(root.0.join("archive"));
    }
    fn resume_indexing(root: &Scratch) {
        let dir = root.0.join("archive");
        STALLED_INDEXING
            .lock()
            .unwrap()
            .retain(|stalled| *stalled != dir);
    }
    fn wait_for_journal(root: &Scratch, needle: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !contains(&journal_bytes(root), needle) {
            assert!(
                std::time::Instant::now() < deadline,
                "{needle} was not journaled while indexing"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    /// Every file of the index, the write-ahead log included.
    fn index_bytes(root: &Scratch) -> Vec<u8> {
        ["index.sqlite3", "index.sqlite3-wal"]
            .iter()
            .flat_map(|name| fs::read(root.0.join("archive").join(name)).unwrap_or_default())
            .collect()
    }
    fn remove_index(root: &Scratch) {
        for name in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm"] {
            let _ = fs::remove_file(root.0.join("archive").join(name));
        }
    }

    #[test]
    fn work_arriving_while_indexing_survives_quitting_before_it_ends() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        assert!(service.client.upsert(record("#a", "older history", "old")));
        close(service);

        stall_indexing(&root);
        let service = ArchiveService::open(&root.0);
        // More than the queue holds: none of it may be turned away.
        for chunk in 0..5 {
            for index in 0..1000 {
                let id = format!("q{chunk}-{index}");
                assert!(
                    service
                        .client
                        .upsert(record("#a", &format!("queued {id}"), &id))
                );
            }
            wait_for_journal(&root, &format!("queued q{chunk}-999\""));
        }
        service.client.redact(conversation("#a"), "old".into());
        wait_for_journal(&root, "\"event\":\"redact\"");
        assert!(service.client.status().indexing);
        drop(service);
        resume_indexing(&root);

        let service = ArchiveService::open(&root.0);
        synced(&service);
        assert_eq!(service.client.status().records, 5001);
        let old = context_of(&service, &record("#a", "", "old"));
        assert!(old.len() == 1 && old[0].redacted);
        assert!(!contains(&journal_bytes(&root), "older history"));
        assert!(!contains(&index_bytes(&root), "older history"));
    }

    /// Every launch leaves a journal, most of them short: the queue must be
    /// looked at between them too, not only within a long one.
    #[test]
    fn replaying_many_short_journals_keeps_up_with_the_queue() {
        let root = Scratch::new();
        let dir = root.0.join("archive");
        private_dir(&dir).unwrap();
        for index in 0..5 {
            let mut journal = create_journal(&root.0, &dir).unwrap();
            let row = record("#a", "short", &format!("m{index}"));
            journal
                .append(&JournalEvent::Upsert {
                    record: Box::new(row),
                })
                .unwrap_or_else(|error| panic!("{}", error.message()));
        }
        let journals = journal_paths(&dir).unwrap();
        let client = ArchiveClient::default();
        client.redact(conversation("#a"), "m0".into());
        client.stop.store(true, Ordering::SeqCst);
        let (_tx, rx) = mpsc::sync_channel(4);
        let mut deferred = VecDeque::new();
        let mut intake = Intake {
            rx: &rx,
            client: &client,
            journal: create_journal(&root.0, &dir).unwrap(),
            backlog: VecDeque::new(),
            redactions: Vec::new(),
            appended: false,
            deferred: &mut deferred,
        };
        let finished = intake.replay(&test_db(), &journals).unwrap();
        assert!(!finished, "quitting waited for every journal");
        assert!(contains(&journal_bytes(&root), "\"event\":\"redact\""));
    }

    /// The manifest says that everything in the journals is in the index. It
    /// must not say so after a redaction that was journaled failed to index,
    /// or no later start would apply it.
    #[test]
    fn a_redaction_that_failed_to_index_is_replayed_at_the_next_start() {
        let root = Scratch::new();
        let dir = root.0.join("archive");
        let db = open_projection(Some(&root.0)).unwrap();
        db.execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON tombstones WHEN NEW.msgid='bad'
             BEGIN SELECT RAISE(ABORT,'disk full'); END",
        )
        .unwrap();
        let client = ArchiveClient::default();
        let mut journal = Some(create_journal(&root.0, &dir).unwrap());
        // Pending redactions have no order: try until some were applied
        // before the failing one.
        for round in 0..100 {
            for index in 0..4 {
                let id = format!("m{round}-{index}");
                let event = JournalEvent::Upsert {
                    record: Box::new(record("#a", "regretted", &id)),
                };
                apply_event(event, &db, &mut journal, &client).unwrap();
                client.redact(conversation("#a"), id);
            }
            client.redact(conversation("#a"), "bad".into());
            let before = client.pending_redactions.lock().unwrap().len();
            assert!(drain_redactions(&db, &mut journal, &client).is_err());
            if client.pending_redactions.lock().unwrap().len() < before {
                break;
            }
            assert!(round < 99, "the failing redaction always came first");
        }
        let sources: Vec<_> = journal_paths(&dir)
            .unwrap()
            .iter()
            .map(|path| {
                let digest = hash_journal(path, &mut || Ok(true)).unwrap().unwrap();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, digest)
            })
            .collect();
        let saved: Option<String> = db
            .query_row("SELECT digest FROM journal_manifest WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap();
        assert_ne!(
            saved,
            Some(journal_manifest(&sources).unwrap()),
            "the next start would replay nothing"
        );
    }

    #[test]
    fn bodies_journaled_while_indexing_are_erased_by_their_redaction() {
        for rebuild in [false, true] {
            let root = Scratch::new();
            let service = ArchiveService::open(&root.0);
            assert!(service.client.upsert(record("#a", "earlier", "old")));
            service.client.redact(conversation("#a"), "gone".into());
            close(service);
            if rebuild {
                remove_index(&root);
            }

            stall_indexing(&root);
            let service = ArchiveService::open(&root.0);
            // Redacted while indexing, and replayed after an earlier redaction.
            assert!(
                service
                    .client
                    .upsert(record("#a", "hunter2-while-indexing", "new"))
            );
            wait_for_journal(&root, "hunter2-while-indexing");
            service.client.redact(conversation("#a"), "new".into());
            assert!(
                service
                    .client
                    .upsert(record("#a", "hunter2-old-redaction", "gone"))
            );
            assert!(service.client.upsert(record("#a", "stays", "kept")));
            wait_for_journal(&root, "stays");
            resume_indexing(&root);
            synced(&service);
            assert_eq!(service.client.status().records, 4);
            for bytes in [journal_bytes(&root), index_bytes(&root)] {
                assert!(!contains(&bytes, "hunter2"), "rebuild={rebuild}");
            }
            assert!(contains(&journal_bytes(&root), "stays"));
            close(service);
        }
    }

    #[test]
    fn many_short_logs_still_leave_the_queue_serviced() {
        let root = Scratch::new();
        root.log(b"[12:00] <alice> one\n");
        for index in 0..200 {
            fs::write(
                root.0.join(format!("logs/network/#{index}.log")),
                b"[12:00] <alice> one\n[12:01] <alice> two\n",
            )
            .unwrap();
        }
        let mut db = test_db();
        let (tx, rx) = mpsc::sync_channel(4);
        let (reply, _) = mpsc::channel();
        let (flushed_tx, flushed) = mpsc::sync_channel(1);
        tx.send(Task::Flush(flushed_tx)).unwrap();
        import_legacy(
            &root.0.join("logs"),
            &mut db,
            &rx,
            &reply,
            &ArchiveClient::default(),
            &mut None,
            &mut VecDeque::new(),
        )
        .unwrap();
        assert_eq!(
            flushed.try_recv(),
            Ok(true),
            "no line count reached the queue"
        );
    }

    /// Overwrite the root page of the records table, which nothing at startup
    /// reads, leaving the schema and the manifest intact.
    fn damage_records(root: &Scratch) {
        let path = root.0.join("archive").join("index.sqlite3");
        let db = Connection::open(&path).unwrap();
        let number = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap() as usize;
        let page = number("PRAGMA page_size");
        let records = number("SELECT rootpage FROM sqlite_schema WHERE name='records'");
        drop(db);
        let mut bytes = fs::read(&path).unwrap();
        bytes[(records - 1) * page..records * page].fill(0xa5);
        fs::write(&path, bytes).unwrap();
    }
    fn archive_of(rows: usize) -> Scratch {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        for index in 0..rows {
            assert!(service.client.upsert(record(
                "#a",
                &format!("row {index}"),
                &index.to_string()
            )));
        }
        close(service);
        root
    }
    fn search_reply(service: &ArchiveService) -> ArchiveReply {
        service.client.search(SearchQuery::default());
        receive(service)
    }

    #[test]
    fn corruption_met_after_a_clean_shutdown_rebuilds_at_the_next_launch() {
        let root = archive_of(500);
        damage_records(&root);
        // No integrity pass after a clean shutdown (#464): the damage is only
        // met by the query that reads it, which asks for a rebuild.
        let service = ArchiveService::open(&root.0);
        assert!(matches!(search_reply(&service), ArchiveReply::Error { .. }));
        drop(service);
        let service = ArchiveService::open(&root.0);
        synced(&service);
        assert_eq!(service.client.status().records, 500);
        assert!(
            matches!(search_reply(&service), ArchiveReply::Search { records, .. } if records.len() == 100)
        );
    }

    #[test]
    fn an_unclean_shutdown_checks_the_index_before_using_it() {
        let root = archive_of(500);
        let db = Connection::open(root.0.join("archive").join("index.sqlite3")).unwrap();
        db.execute("DELETE FROM journal_manifest WHERE id=3", [])
            .unwrap();
        drop(db);
        damage_records(&root);
        let service = ArchiveService::open(&root.0);
        assert!(
            matches!(search_reply(&service), ArchiveReply::Search { records, .. } if records.len() == 100)
        );
    }

    #[test]
    fn appended_log_lines_are_imported_without_reading_the_log_again() {
        let root = Scratch::new();
        let path = root.log(b"[12:00] <alice> first\n");
        let mut db = test_db();
        let rows = |db: &Connection| -> Vec<(i64, String)> {
            db.prepare("SELECT seq,json_extract(data,'$.body') FROM records ORDER BY seq")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let append = |line: &[u8]| {
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(line)
                .unwrap();
        };
        import(&mut db, &root.0);
        let first = rows(&db)[0].clone();
        append(b"[12:01] <alice> second\n");
        import(&mut db, &root.0);
        assert_eq!(rows(&db).len(), 2);
        assert_eq!(rows(&db)[0], first, "the imported part was imported again");

        // The same length rewritten in place, then grown, is another log (#459).
        let text = fs::read_to_string(&path).unwrap().replace("first", "FIRST");
        fs::write(&path, text).unwrap();
        append(b"[12:02] <alice> thi");
        import(&mut db, &root.0);
        let bodies =
            |db: &Connection| -> Vec<String> { rows(db).into_iter().map(|row| row.1).collect() };
        assert_eq!(bodies(&db), ["FIRST", "second", "thi"]);
        // A line caught half written must not stay behind beside the whole one.
        append(b"rd\n");
        import(&mut db, &root.0);
        assert_eq!(bodies(&db), ["FIRST", "second", "third"]);
        // A copy that replaced the file, as rotation does.
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::write(
            &path,
            b"[13:00] <alice> rotated\n[13:01] <alice> more\n[13:02] <alice> yet more\n",
        )
        .unwrap();
        import(&mut db, &root.0);
        assert_eq!(bodies(&db), ["rotated", "more", "yet more"]);
    }

    /// Rows over two networks and conversations, with tied and unknown times.
    fn mixed_history(db: &Connection, rows: usize) -> Vec<ArchiveRecord> {
        let mut records = Vec::new();
        begin(db).unwrap();
        for index in 0..rows {
            let mut row = record(
                if index % 3 == 0 { "#b" } else { "#a" },
                &format!("message number {index}"),
                &format!("m{index}"),
            );
            if index % 5 == 0 {
                row.conversation.network = LogicalNetworkKey::Legacy {
                    source: "old.example".into(),
                };
            }
            row.sender = if index % 4 == 0 { "bob" } else { "alice" }.into();
            row.received_at = (index % 11 != 0).then_some(1_000 + (index * 7 % 97) as i64);
            project(
                db,
                &JournalEvent::Upsert {
                    record: Box::new(row.clone()),
                },
            )
            .unwrap();
            records.push(row);
        }
        commit(db).unwrap();
        records
    }

    #[test]
    fn context_reads_only_the_rows_around_its_message() {
        let mut db = test_db();
        let records = mixed_history(&db, 6000);
        let steps = Arc::new(AtomicU64::new(0));
        let counter = steps.clone();
        db.progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        let found = execute_context(&db, &records[3001].reference(), 5).unwrap();
        assert_eq!(found.len(), 11);
        // Sorting the conversation costs thousands of these (#461).
        let steps = steps.load(Ordering::Relaxed);
        assert!(steps < 40, "{steps}00 virtual machine steps");
    }

    #[test]
    fn history_queries_walk_a_time_index_without_sorting() {
        let db = test_db();
        let network = conversation("#a").network;
        for (query, index) in [
            (SearchQuery::default(), "record_time"),
            (
                SearchQuery {
                    network: Some(network.clone()),
                    after: Some((5, 5)),
                    ..Default::default()
                },
                "network_time",
            ),
            (
                SearchQuery {
                    network: Some(network),
                    target: Some("#a".into()),
                    text: "ab".into(),
                    ..Default::default()
                },
                "conversation_time",
            ),
        ] {
            let plan = plan(&db, &search_sql(&query).unwrap().0);
            assert!(plan.contains(index) && !plan.contains("TEMP"), "{plan}");
        }
        let context = plan(&db, &context_sql());
        assert!(
            context
                .matches("conversation_time (conversation=? AND")
                .count()
                == 2
                && !context.contains("TEMP"),
            "{context}"
        );
        let text = SearchQuery {
            text: "needle".into(),
            ..Default::default()
        };
        let plan = plan(&db, &search_sql(&text).unwrap().0);
        assert!(plan.starts_with("SCAN record_search"), "{plan}");
    }

    #[test]
    fn filtered_pages_and_context_keep_their_order_and_rows() {
        let mut db = test_db();
        let records = mixed_history(&db, 700);
        let time = |index: usize| records[index].received_at.unwrap_or(i64::MIN);
        // Newest first; among equal times, the one stored last.
        let mut order: Vec<usize> = (0..records.len()).collect();
        order.sort_by_key(|&index| std::cmp::Reverse((time(index), index)));
        let network = records[1].conversation.network.clone();
        let target = |name: &str| Some(name.to_string());
        let queries = [
            SearchQuery::default(),
            SearchQuery {
                network: Some(network.clone()),
                ..Default::default()
            },
            SearchQuery {
                network: Some(network.clone()),
                target: target("#a"),
                ..Default::default()
            },
            SearchQuery {
                target: target("#b"),
                sender: "Bob".into(),
                ..Default::default()
            },
            SearchQuery {
                target: target("#a"),
                target_also: vec!["#b".into()],
                text: "number 1".into(),
                ..Default::default()
            },
            SearchQuery {
                text: "r ".into(),
                from: Some(1_020),
                until: Some(1_060),
                ..Default::default()
            },
            SearchQuery {
                network_pattern: "OLD.".into(),
                until: Some(1_050),
                include_undated: true,
                ..Default::default()
            },
        ];
        for mut query in queries {
            let expected: Vec<&str> = order
                .iter()
                .map(|&index| (&records[index], records[index].received_at))
                .filter(|(row, at)| {
                    let targets = query.target.iter().chain(&query.target_also);
                    let dated = query.from.is_some() || query.until.is_some();
                    query
                        .network
                        .as_ref()
                        .is_none_or(|n| *n == row.conversation.network)
                        && (query.target.is_none()
                            || targets.into_iter().any(|t| *t == row.conversation.target))
                        && (query.sender.is_empty() || query.sender.to_lowercase() == row.sender)
                        && (query.text.is_empty() || row.body.contains(&query.text))
                        && (query.network_pattern.is_empty()
                            || row.conversation.network.storage_key().contains("old."))
                        && (!dated
                            || match *at {
                                Some(at) => {
                                    query.from.is_none_or(|from| at >= from)
                                        && query.until.is_none_or(|until| at < until)
                                }
                                None => query.include_undated,
                            })
                })
                .map(|(row, _)| row.body.as_str())
                .collect();
            assert!(!expected.is_empty(), "{query:?}");
            let mut shown = Vec::new();
            loop {
                let (page, next) =
                    execute_search(&mut db, &query, &ArchiveClient::default(), 0).unwrap();
                shown.extend(page.into_iter().map(|row| row.body));
                if next.is_none() {
                    break;
                }
                query.after = next;
            }
            assert_eq!(shown, expected, "{query:?}");
        }
        for center in [0, 1, 11, 350, 699] {
            let conversation = &records[center].conversation;
            let around: Vec<usize> = order
                .iter()
                .rev()
                .copied()
                .filter(|&index| records[index].conversation == *conversation)
                .collect();
            let at = around.iter().position(|&index| index == center).unwrap();
            let expected: Vec<&str> = around[at.saturating_sub(4)..(at + 5).min(around.len())]
                .iter()
                .map(|&index| records[index].body.as_str())
                .collect();
            let found = execute_context(&db, &records[center].reference(), 4).unwrap();
            let found: Vec<&str> = found.iter().map(|row| row.body.as_str()).collect();
            assert_eq!(found, expected, "context of row {center}");
        }
    }

    #[test]
    fn a_redaction_already_erased_is_not_journaled_again() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        assert!(service.client.upsert(record("#a", "erase me", "one")));
        service.client.redact(conversation("#a"), "one".into());
        close(service);
        // A server replays old redactions after every reconnect (#462).
        let service = ArchiveService::open(&root.0);
        synced(&service);
        let before = journal_bytes(&root).len();
        service.client.redact(conversation("#a"), "one".into());
        synced(&service);
        assert_eq!(journal_bytes(&root).len(), before);
        service.client.redact(conversation("#a"), "two".into());
        synced(&service);
        assert!(journal_bytes(&root).len() > before);
    }

    #[test]
    fn replayed_history_already_stored_is_not_journaled_again() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let mut row = record("#a", "said once", "one");
        row.server_time = Some("2026-01-02T03:04:05.000Z".into());
        row.received_at = Some(100);
        assert!(service.client.upsert(row.clone()));
        synced(&service);
        let stored = journal_bytes(&root).len();
        // The same history row, under the new ids a later session gives it.
        let mut replay = row.clone();
        replay.id = new_record_id();
        replay.received_at = Some(900);
        assert!(service.client.upsert(replay.clone()));
        assert!(service.client.upsert(row.clone()));
        synced(&service);
        assert_eq!(
            journal_bytes(&root).len(),
            stored,
            "an unchanged row was journaled"
        );
        assert_eq!(context_of(&service, &replay).len(), 1);
        // Anything new about it is kept.
        replay.account = Some("alice-account".into());
        assert!(service.client.upsert(replay.clone()));
        synced(&service);
        let with_account = journal_bytes(&root).len();
        assert!(with_account > stored);
        assert_eq!(
            context_of(&service, &replay)[0].account.as_deref(),
            Some("alice-account")
        );
        replay.reactions = vec![crate::gui::message_ui::ReactionGroup {
            emoji: "+1".into(),
            actors: vec!["bob".into()],
        }];
        assert!(service.client.upsert(replay.clone()));
        synced(&service);
        assert!(journal_bytes(&root).len() > with_account);
        assert_eq!(context_of(&service, &replay)[0].reactions.len(), 1);
    }

    /// One archived message per line of `body`, as if logged from the file at
    /// `path` under another file identity, as after restoring a backup.
    fn logged_under_another_identity(db: &Connection, path: &Path, body: &[u8]) {
        let mut offset = 0;
        for (n, line) in body.split_inclusive(|byte| *byte == b'\n').enumerate() {
            let text = String::from_utf8_lossy(line);
            let text = text.trim_end().rsplit_once("> ").unwrap().1;
            let mut saved = record("#a", text, &format!("m{n}"));
            saved.text_span = Some(LogSpan {
                path: format!(
                    "/elsewhere/logs/network/{}",
                    path.file_name().unwrap().display()
                ),
                generation: "unix:1:2:None".into(),
                offset,
                len: line.len() as u64,
                digest: line_digest(line),
            });
            offset += line.len() as u64;
            project(
                db,
                &JournalEvent::Upsert {
                    record: Box::new(saved),
                },
            )
            .unwrap();
        }
    }
    fn redact(db: &Connection, msgid: &str) {
        project(
            db,
            &JournalEvent::Redact {
                conversation: record("#a", "", "").conversation,
                msgid: msgid.into(),
            },
        )
        .unwrap();
    }

    #[test]
    fn a_log_restored_from_a_backup_is_not_imported_a_second_time() {
        let body = b"[12:00] <alice> plain\n[12:01] <alice> regretted\n";
        let root = Scratch::new();
        let path = root.log(body);
        let mut db = test_db();
        logged_under_another_identity(&db, &path, body);
        redact(&db, "m1");
        let client = ArchiveClient::default();
        import_with(&mut db, &root.0, &client);
        let found = all(&mut db);
        assert_eq!(
            found.iter().map(|r| r.body.as_str()).collect::<Vec<_>>(),
            ["plain"],
            "the restored log's lines are the archived ones"
        );
        // Scrollback read from the restored log is filtered by its own identity.
        let generation = file_generation(&File::open(&path).unwrap()).unwrap();
        let line = b"[12:01] <alice> regretted\n";
        let key = super::super::logging::line_record_id(&generation, 22, line);
        assert!(client.is_line_redacted(&key), "the line shows again");
        // The same line in another conversation's log is not a copy.
        fs::write(root.0.join("logs/network/#b.log"), body).unwrap();
        import(&mut db, &root.0);
        assert_eq!(all(&mut db).len(), 3);
    }

    #[test]
    fn duplicates_of_a_restored_log_already_imported_are_removed() {
        let body = b"[12:00] <alice> plain\n[12:01] <alice> regretted\n";
        let root = Scratch::new();
        let path = root.log(body);
        let mut db = test_db();
        import(&mut db, &root.0);
        // What v0.2.6 left: the log imported in full beside its messages, and
        // no record of how far.
        logged_under_another_identity(&db, &path, body);
        redact(&db, "m1");
        db.execute("DELETE FROM log_progress", []).unwrap();
        assert_eq!(all(&mut db).len(), 3);
        import(&mut db, &root.0);
        let found = all(&mut db);
        assert_eq!(
            found.iter().map(|r| r.body.as_str()).collect::<Vec<_>>(),
            ["plain"]
        );
    }

    #[test]
    fn exact_text_span_skips_only_physical_dual_copy_and_metadata_keeps_span() {
        let root = Scratch::new();
        let line = b"[12:00] <alice> repeat\n";
        let path = root.log(&[line.as_slice(), line.as_slice()].concat());
        let file = File::open(&path).unwrap();
        let mut db = test_db();
        let mut saved = record("#a", "repeat", "one");
        saved.received_at = Some(123);
        saved.text_span = Some(LogSpan {
            path: path.to_string_lossy().into_owned(),
            generation: file_generation(&file).unwrap(),
            offset: 0,
            len: line.len() as u64,
            digest: line_digest(line),
        });
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(saved.clone()),
            },
        )
        .unwrap();
        let mut echo = saved.clone();
        echo.received_at = Some(999);
        echo.text_span = None;
        echo.account = Some("alice".into());
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(echo),
            },
        )
        .unwrap();
        import(&mut db, &root.0);
        let found = all(&mut db);
        assert_eq!(found.len(), 2, "a genuine repeated line must remain");
        let structured = found.iter().find(|r| !r.legacy).unwrap();
        assert_eq!(structured.received_at, Some(123));
        assert!(structured.text_span.is_some());
        // The reverse order is possible when a live event arrives during import.
        let mut db2 = test_db();
        import(&mut db2, &root.0);
        assert_eq!(all(&mut db2).len(), 2);
        project(
            &db2,
            &JournalEvent::Upsert {
                record: Box::new(saved),
            },
        )
        .unwrap();
        assert_eq!(all(&mut db2).len(), 2);
    }
    #[test]
    fn legacy_rewrites_truncation_and_removal_invalidate_cached_rows() {
        let root = Scratch::new();
        let path = root.log(b"[12:00] <alice> old\n");
        let mut db = test_db();
        import(&mut db, &root.0);
        assert_eq!(all(&mut db)[0].body, "old");
        fs::write(&path, b"[12:00] <alice> newer\n").unwrap();
        import(&mut db, &root.0);
        assert_eq!(all(&mut db).len(), 1);
        assert_eq!(all(&mut db)[0].body, "newer");
        fs::write(&path, b"").unwrap();
        import(&mut db, &root.0);
        assert!(all(&mut db).is_empty());
        fs::write(&path, b"[12:00] <alice> return\n").unwrap();
        import(&mut db, &root.0);
        assert_eq!(all(&mut db).len(), 1);
        fs::remove_file(path).unwrap();
        import(&mut db, &root.0);
        assert!(all(&mut db).is_empty());
    }
    #[test]
    fn oversized_legacy_line_is_bounded_and_does_not_hide_following_line() {
        let root = Scratch::new();
        let mut bytes = vec![b'x'; MAX_ARCHIVE_LINE + 99];
        bytes.extend_from_slice(b"\n[12:00] <alice> retained  \n");
        root.log(&bytes);
        let mut db = test_db();
        import(&mut db, &root.0);
        let found = all(&mut db);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].body, "retained  ");
        let mut reader = BufReader::new(bytes.as_slice());
        let (kept, len, oversized) = bounded_line(&mut reader).unwrap().unwrap();
        assert!(oversized);
        assert!(kept.is_empty());
        assert_eq!(len as usize, MAX_ARCHIVE_LINE + 100);
    }
    #[test]
    fn local_row_merging_existing_server_id_redirects_all_old_references() {
        let mut db = test_db();
        let mut server = record("#a", "hello", "server");
        server.id = "server-row".into();
        let mut local = server.clone();
        local.id = "local-row".into();
        local.msgid = None;
        let old = local.reference();
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(server.clone()),
            },
        )
        .unwrap();
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(local.clone()),
            },
        )
        .unwrap();
        local.msgid = server.msgid;
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(local),
            },
        )
        .unwrap();
        assert_eq!(all(&mut db).len(), 1);
        assert_eq!(execute_context(&db, &old, 50).unwrap()[0].id, "server-row");
    }
    #[test]
    fn context_uses_monotonic_sequence_for_equal_times_and_restores_ignore_search_cancel() {
        let mut db = test_db();
        let mut first = record("#a", "first", "first");
        first.id = "z".into();
        first.received_at = Some(100);
        let mut second = record("#a", "second", "second");
        second.id = "a".into();
        second.received_at = Some(100);
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(first.clone()),
            },
        )
        .unwrap();
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(second),
            },
        )
        .unwrap();
        assert_eq!(
            execute_context(&db, &first.reference(), 50)
                .unwrap()
                .iter()
                .map(|r| r.body.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        let client = ArchiveClient::default();
        client.cancel_query();
        let (tx, rx) = mpsc::channel();
        process_task(
            Task::Restore(42, first.reference(), 50),
            &mut db,
            &mut None,
            &tx,
            &client,
        )
        .unwrap();
        assert!(
            matches!(rx.recv().unwrap(),ArchiveReply::Restored{token:42,records,..}if records.len()==2)
        );
    }
    #[test]
    fn corrupt_private_projection_rebuilds_from_journal_and_replays_in_creation_order() {
        let root = Scratch::new();
        let dir = root.0.join("archive");
        fs::create_dir(&dir).unwrap();
        let mut first = record("#a", "old", "one");
        first.id = "row".into();
        let mut bytes = serde_json::to_vec(&JournalEvent::Upsert {
            record: Box::new(first.clone()),
        })
        .unwrap();
        bytes.push(b'\n');
        fs::write(dir.join("zz-random.jsonl"), bytes).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        first.body = "new".into();
        let mut bytes = serde_json::to_vec(&JournalEvent::Upsert {
            record: Box::new(first),
        })
        .unwrap();
        bytes.push(b'\n');
        fs::write(dir.join("aa-random.jsonl"), bytes).unwrap();
        fs::write(dir.join("index.sqlite3"), b"corrupt cache").unwrap();
        let service = ArchiveService::open(&root.0);
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        service.client.search(SearchQuery::default());
        assert!(
            matches!(receive(&service),ArchiveReply::Search{records,..} if records.len()==1&&records[0].body=="new")
        );
        drop(service);
        // A second process/session rebuild path must retain the same projection.
        let reopened = ArchiveService::open(&root.0);
        assert!(reopened.client.flush_barrier(Duration::from_secs(30)));
        reopened.client.search(SearchQuery::default());
        assert!(
            matches!(receive(&reopened),ArchiveReply::Search{records,..} if records.len()==1&&records[0].body=="new")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dir.join("index.sqlite3"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn deleted_or_truncated_journal_does_not_leave_ghost_history_in_the_cache() {
        for removed in [true, false] {
            let root = Scratch::new();
            let service = ArchiveService::open(&root.0);
            assert!(
                service
                    .client
                    .upsert(record("#a", "removed history", "one"))
            );
            assert!(service.client.flush_barrier(Duration::from_secs(30)));
            drop(service);
            let journals: Vec<_> = fs::read_dir(root.0.join("archive"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
                .collect();
            assert_eq!(journals.len(), 1);
            if removed {
                fs::remove_file(&journals[0]).unwrap();
            } else {
                fs::write(&journals[0], b"").unwrap();
            }
            let reopened = ArchiveService::open(&root.0);
            assert!(reopened.client.flush_barrier(Duration::from_secs(30)));
            reopened.client.search(SearchQuery::default());
            assert!(
                matches!(receive(&reopened), ArchiveReply::Search { records, .. } if records.is_empty()),
                "projection retained a row after its only journal was removed={removed}"
            );
        }
    }

    #[test]
    fn accepted_escaped_message_survives_a_projection_rebuild() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        // Negotiated multiline payloads may be this large, and JSON escaping
        // makes the journal line much larger than the original message body.
        let body = "\\".repeat(MAX_ARCHIVE_LINE / 2 + 1024);
        assert!(service.client.upsert(record("#a", &body, "large")));
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        drop(service);
        for filename in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm"] {
            match fs::remove_file(root.0.join("archive").join(filename)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("remove projection: {error}"),
            }
        }
        let reopened = ArchiveService::open(&root.0);
        assert!(reopened.client.flush_barrier(Duration::from_secs(30)));
        reopened.client.search(SearchQuery::default());
        assert!(
            matches!(receive(&reopened), ArchiveReply::Search { records, .. }
            if records.len() == 1 && records[0].body == body)
        );
    }
    #[test]
    fn same_size_and_mtime_journal_replacement_invalidates_the_projection() {
        let root = Scratch::new();
        let mut old = record("#a", "old", "one");
        old.id = "a".repeat(32);
        let service = ArchiveService::open(&root.0);
        assert!(service.client.upsert(old.clone()));
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        drop(service);
        let path = fs::read_dir(root.0.join("archive"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .unwrap();
        let metadata = fs::metadata(&path).unwrap();
        old.id = "b".repeat(32);
        old.msgid = Some("two".into());
        old.body = "new".into();
        let mut bytes = serde_json::to_vec(&JournalEvent::Upsert {
            record: Box::new(old),
        })
        .unwrap();
        bytes.push(b'\n');
        assert_eq!(bytes.len() as u64, metadata.len());
        let mut file = File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        file.set_modified(metadata.modified().unwrap()).unwrap();
        drop(file);
        let reopened = ArchiveService::open(&root.0);
        assert!(reopened.client.flush_barrier(Duration::from_secs(30)));
        reopened.client.search(SearchQuery::default());
        assert!(
            matches!(receive(&reopened), ArchiveReply::Search { records, .. }
            if records.len() == 1 && records[0].body == "new")
        );
    }

    #[test]
    fn broken_large_frames_never_project_partial_messages() {
        let root = Scratch::new();
        let path = root.0.join("framed.jsonl");
        let mut journal = ArchiveJournal {
            file: Some(private_append(&path).unwrap()),
            dir: root.0.clone(),
            name: "framed.jsonl".into(),
            digest: Sha256::new(),
            previous: Vec::new(),
            ahead: false,
        };
        let event = JournalEvent::Upsert {
            record: Box::new(record(
                "#a",
                &"\\".repeat(MAX_ARCHIVE_LINE / 2 + 1024),
                "one",
            )),
        };
        assert!(journal.append(&event).is_ok());
        drop(journal);
        let original = fs::read(&path).unwrap();
        let lines: Vec<Vec<u8>> = original
            .split_inclusive(|byte| *byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect();
        assert!(lines.len() > 2);
        for mutation in 0..4 {
            let mut changed = lines.clone();
            match mutation {
                0 => {
                    changed.pop();
                }
                1 => {
                    changed.swap(0, 1);
                }
                2 => {
                    for line in &mut changed {
                        let mut frame: serde_json::Value = serde_json::from_slice(line).unwrap();
                        frame["sha256"] = serde_json::Value::String("0".repeat(64));
                        *line = serde_json::to_vec(&frame).unwrap();
                        line.push(b'\n');
                    }
                }
                _ => {
                    let mut frame: serde_json::Value = serde_json::from_slice(&changed[0]).unwrap();
                    frame["total"] = serde_json::json!(MAX_JOURNAL_RECORD + 1);
                    changed[0] = serde_json::to_vec(&frame).unwrap();
                    changed[0].push(b'\n');
                }
            }
            fs::write(&path, changed.concat()).unwrap();
            let mut db = test_db();
            let client = ArchiveClient::default();
            replay_journal(&path, &db, &client, &mut || Ok(true)).unwrap();
            assert!(
                all(&mut db).is_empty(),
                "mutation {mutation} produced a partial record"
            );
            assert!(client.status().error.is_some());
        }
    }

    #[test]
    fn an_entry_beyond_the_logical_limit_reports_failure_without_stopping_history() {
        let root = Scratch::new();
        let service = ArchiveService::open(&root.0);
        let body = "x".repeat(MAX_JOURNAL_RECORD);
        assert!(service.client.upsert(record("#a", &body, "too-large")));
        assert!(service.client.upsert(record("#a", "retained", "normal")));
        assert!(service.client.flush_barrier(Duration::from_secs(30)));
        assert!(
            service
                .client
                .status()
                .error
                .as_deref()
                .is_some_and(|error| error.contains("64 MiB"))
        );
        service.client.search(SearchQuery::default());
        assert!(
            matches!(receive(&service), ArchiveReply::Search { records, .. }
            if records.len() == 1 && records[0].body == "retained")
        );
    }

    #[test]
    fn network_pattern_is_bound_literal_and_reaction_removal_survives_late_upsert() {
        let mut db = test_db();
        let mut row = record("#a", "hi", "one");
        row.reactions = vec![super::super::message_ui::ReactionGroup {
            emoji: "ok".into(),
            actors: vec!["alice".into()],
        }];
        project(
            &db,
            &JournalEvent::Reaction {
                conversation: row.conversation.clone(),
                msgid: "one".into(),
                actor: "alice".into(),
                emoji: "ok".into(),
                present: false,
            },
        )
        .unwrap();
        project(
            &db,
            &JournalEvent::Upsert {
                record: Box::new(row),
            },
        )
        .unwrap();
        let client = ArchiveClient::default();
        let query = SearchQuery {
            network_pattern: "IRC.EXAMPLE".into(),
            ..Default::default()
        };
        let found = execute_search(&mut db, &query, &client, 0).unwrap().0;
        assert_eq!(found.len(), 1);
        assert!(found[0].reactions.is_empty());
        let query = SearchQuery {
            network_pattern: "' OR 1=1 --".into(),
            ..Default::default()
        };
        assert!(
            execute_search(&mut db, &query, &client, 0)
                .unwrap()
                .0
                .is_empty()
        );
    }
    #[test]
    fn live_redaction_masks_already_returned_and_inflight_results_before_worker_runs() {
        let client = ArchiveClient::default();
        let mut row = record("#a", "secret", "one");
        let reference = row.reference();
        client.redact(row.conversation.clone(), "one".into());
        assert!(client.is_redacted(&reference));
        client.apply_redactions(&mut row);
        assert!(row.redacted);
        assert!(row.body.is_empty());
        let other = record("#b", "untouched", "one");
        assert!(!client.is_redacted(&other.reference()));
    }
    #[test]
    fn context_neighbors_follow_time_when_history_arrives_after_live_rows() {
        let db = test_db();
        let mut reference = None;
        for (time, body) in [(300, "live"), (100, "old"), (200, "center")] {
            let mut row = record("#a", body, body);
            row.received_at = Some(time);
            if time == 200 {
                reference = Some(row.reference());
            }
            project(
                &db,
                &JournalEvent::Upsert {
                    record: Box::new(row),
                },
            )
            .unwrap();
        }
        let found = execute_context(&db, &reference.unwrap(), 1).unwrap();
        assert_eq!(
            found.iter().map(|r| r.body.as_str()).collect::<Vec<_>>(),
            ["old", "center", "live"]
        );
    }
    #[test]
    fn sqlite_scan_cancels_before_any_matching_row_is_produced() {
        let mut db = test_db();
        let client = ArchiveClient::default();
        client.cancel_query();
        let progress = QueryProgress::new(&mut db, &client, Some(0)).unwrap();
        let error=progress.0.query_row("WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<10000000) SELECT sum(n) FROM numbers",[],|r|r.get::<_,i64>(0)).unwrap_err();
        assert_eq!(
            error.sqlite_error().unwrap().extended_code.get(),
            rusqlite::ffi::SQLITE_INTERRUPT
        );
    }
    #[test]
    fn initial_import_defers_restore_until_late_anchor_has_been_indexed() {
        let root = Scratch::new();
        let mut bytes = Vec::new();
        let mut offset = 0;
        for index in 0..300 {
            if index == 299 {
                offset = bytes.len();
            }
            bytes.extend_from_slice(format!("[12:00] <alice> row{index}\n").as_bytes());
        }
        let path = root.log(&bytes);
        let last = &bytes[offset..];
        let generation = file_generation(&File::open(path).unwrap()).unwrap();
        let id = line_digest(
            format!("{generation}:{offset}:{}:{}", last.len(), line_digest(last)).as_bytes(),
        );
        let reference = MessageRef {
            conversation: ConversationKey {
                network: LogicalNetworkKey::Legacy {
                    source: "network".into(),
                },
                target: "#a".into(),
            },
            archive_id: Some(id),
            server_msgid: None,
            server_time: None,
        };
        let mut db = test_db();
        let (tx, rx) = mpsc::sync_channel(4);
        let (reply, responses) = mpsc::channel();
        let client = ArchiveClient::default();
        tx.send(Task::Restore(7, reference, 1)).unwrap();
        let mut deferred = VecDeque::new();
        import_legacy(
            &root.0.join("logs"),
            &mut db,
            &rx,
            &reply,
            &client,
            &mut None,
            &mut deferred,
        )
        .unwrap();
        assert_eq!(deferred.len(), 1);
        assert!(responses.try_recv().is_err());
        client.cancel_query();
        process_task(
            deferred.pop_front().unwrap(),
            &mut db,
            &mut None,
            &reply,
            &client,
        )
        .unwrap();
        assert!(
            matches!(responses.recv().unwrap(),ArchiveReply::Restored {token:7,records,..} if records.iter().any(|r|r.body=="row299"))
        );
    }
    #[test]
    fn redaction_by_live_message_key_masks_cached_pre_echo_row_without_retaining_all_rows() {
        let client = ArchiveClient::default();
        let mut row = record("#a", "pending text", "echo-id");
        let confirmed = row.reference();
        row.msgid = None;
        client.redact_reference(&confirmed);
        client.apply_redactions(&mut row);
        assert!(row.redacted);
        assert!(row.body.is_empty());
    }
    #[test]
    fn failed_startup_and_full_queue_complete_search_and_context_with_errors() {
        let root = Scratch::new();
        let path = root.0.join("not-a-directory");
        fs::write(&path, b"file").unwrap();
        let service = ArchiveService::open(&path);
        let generation = service.client.search(SearchQuery::default());
        assert!(matches!(receive(&service),ArchiveReply::Error {generation:g,..}if g==generation));
        assert!(!service.client.is_enabled());
        let generation = service
            .client
            .context(record("#a", "x", "x").reference(), 5);
        assert!(
            matches!(receive(&service),ArchiveReply::ContextError {generation:g,..}if g==generation)
        );
        let (tx, _rx) = mpsc::sync_channel(0);
        let full = ArchiveService {
            client: ArchiveClient {
                tx: Some(tx),
                available: Arc::new(AtomicBool::new(true)),
                ..Default::default()
            },
            replies: None,
            worker: None,
        };
        let generation = full.client.search(SearchQuery::default());
        assert!(matches!(receive(&full),ArchiveReply::Error{generation:g,..}if g==generation));
        let generation = full.client.context(record("#a", "x", "x").reference(), 5);
        assert!(
            matches!(receive(&full),ArchiveReply::ContextError{generation:g,..}if g==generation)
        );
    }

    #[test]
    fn active_journal_scrub_closes_rewrites_and_reopens_for_appends() {
        let root = Scratch::new();
        let dir = root.0.join("journals");
        fs::create_dir_all(&dir).unwrap();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS journal_manifest(name TEXT PRIMARY KEY, sha256 TEXT NOT NULL);",
        )
        .unwrap();
        let path = dir.join("active.jsonl");
        let secret_row = record("#a", "top-secret-body", "id-secret");
        let keep_row = record("#a", "public-body", "id-keep");
        let mut journal = ArchiveJournal {
            file: Some(private_append(&path).unwrap()),
            dir: dir.clone(),
            name: "active.jsonl".into(),
            digest: Sha256::new(),
            previous: Vec::new(),
            ahead: false,
        };
        assert!(journal.append(&upsert(&secret_row)).is_ok());
        assert!(journal.append(&upsert(&keep_row)).is_ok());
        let targets = ScrubTargets {
            ids: [secret_row.id.clone()].into_iter().collect(),
            msgids: Default::default(),
        };
        assert!(journal.scrub(&db, &targets).is_ok());
        assert!(journal.file.is_some());
        let after_row = record("#a", "after-scrub", "id-after");
        assert!(journal.append(&upsert(&after_row)).is_ok());
        journal.sync(&db).unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("top-secret-body"));
        assert!(contents.contains("public-body"));
        assert!(contents.contains("after-scrub"));
    }
}
