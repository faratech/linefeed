//! Chat logging manager for persistent message history

use super::helpers::{days_to_ymd, local_utc_offset_secs};
use super::types::ChatMessage;
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

/// Maximum simultaneously open log file handles. Long sessions across many
/// channels/queries/networks would otherwise accumulate one FD per distinct
/// target for the process lifetime; reopening in append mode is cheap.
const MAX_OPEN_LOG_WRITERS: usize = 32;

/// Longest readable log file name prefix in bytes; with the `~<16 hex>.log`
/// suffix it leaves comfortable room under the common 255-byte name limit.
const MAX_LOG_NAME_PREFIX_BYTES: usize = 200;

struct CachedWriter {
    writer: std::io::BufWriter<File>,
    identity: same_file::Handle,
    last_used: std::time::Instant,
    generation: String,
    logical_offset: u64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct LogSpan {
    pub path: String,
    pub generation: String,
    pub offset: u64,
    pub len: u64,
    pub digest: String,
}

pub(crate) fn line_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn line_record_id(generation: &str, offset: u64, bytes: &[u8]) -> String {
    physical_line_id(generation, offset, bytes.len() as u64, &line_digest(bytes))
}

/// The id `line_record_id` gives a line, from the physical span the archive
/// stores for it. Scrollback rebuilt from a text log keys its rows this way.
pub(crate) fn span_record_id(span: &LogSpan) -> String {
    physical_line_id(&span.generation, span.offset, span.len, &span.digest)
}

fn physical_line_id(generation: &str, offset: u64, len: u64, digest: &str) -> String {
    line_digest(format!("{generation}:{offset}:{len}:{digest}").as_bytes())
}

pub(crate) fn file_generation(file: &File) -> std::io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(format!(
            "unix:{}:{}:{:?}",
            metadata.dev(),
            metadata.ino(),
            metadata.created().ok()
        ))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(std::io::Error::other)?;
        Ok(format!(
            "windows:{}:{}:{}:{}:{}",
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(format!("created:{:?}", file.metadata()?.created()?))
    }
}

/// Manages chat logging to disk
pub struct LogManager {
    log_dir: PathBuf,
    enabled: bool,
    /// Cache of open append writers, keyed by file path, so we don't re-open the
    /// file (and re-create its directory) on every logged line. LRU-capped.
    writers: std::cell::RefCell<std::collections::HashMap<PathBuf, CachedWriter>>,
}

/// What an attempt to make a log directory or file owner-only amounted to.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrivateMode {
    /// The target is owner-only.
    Private,
    /// The filesystem demonstrably ignores chmod (vfat, exFAT, some FUSE and
    /// network mounts): there is no private mode to be had.
    Unenforceable,
    /// chmod failed for another reason.
    Failed,
}

/// Decide the outcome from what `chmod` returned and the mode a re-stat shows
/// afterwards. A non-private mode is tolerated only when we own the target
/// (EPERM is also what chmod says for another user's file, which must stay
/// an error) and the filesystem shows it ignores chmod: the call was refused
/// as unsupported (EPERM, ENOTSUP, EINVAL), or it succeeded and the mode did
/// not change.
#[cfg(unix)]
pub(super) fn private_mode_verdict(
    chmod: Result<(), std::io::ErrorKind>,
    mode_after: Option<u32>,
    owned_by_us: bool,
) -> PrivateMode {
    use std::io::ErrorKind;
    match (chmod, mode_after) {
        (_, Some(mode)) if mode & 0o077 == 0 => PrivateMode::Private,
        _ if !owned_by_us => PrivateMode::Failed,
        (Ok(()), Some(_)) => PrivateMode::Unenforceable,
        (
            Err(ErrorKind::PermissionDenied | ErrorKind::Unsupported | ErrorKind::InvalidInput),
            _,
        ) => PrivateMode::Unenforceable,
        _ => PrivateMode::Failed,
    }
}

/// Apply `private_mode_verdict` to a finished chmod and its re-stat. A
/// filesystem without chmod is accepted with one warning per process;
/// anything else is the chmod error.
#[cfg(unix)]
pub(super) fn settle_private_mode(
    path: &std::path::Path,
    chmod: std::io::Result<()>,
    mode_after: std::io::Result<u32>,
    owned_by_us: bool,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    let verdict = private_mode_verdict(
        chmod.as_ref().map(|_| ()).map_err(std::io::Error::kind),
        mode_after.as_ref().ok().copied(),
        owned_by_us,
    );
    match verdict {
        PrivateMode::Private => Ok(()),
        PrivateMode::Unenforceable => {
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "{} cannot be made private to this user: its filesystem ignores chmod. \
                     History stays on this filesystem without owner-only permissions.",
                    path.display()
                );
            }
            Ok(())
        }
        PrivateMode::Failed => chmod.and(mode_after.map(|_| ())).and_then(|()| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} is not private and is not owned by this user",
                    path.display()
                ),
            ))
        }),
    }
}

/// Make a directory owner-only (0700), tolerating filesystems without chmod.
#[cfg(unix)]
pub(super) fn tighten_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let chmod = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    let meta = fs::metadata(path);
    let owned = meta
        .as_ref()
        .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() });
    settle_private_mode(
        path,
        chmod,
        meta.map(|meta| meta.permissions().mode()),
        owned,
    )
}

/// Make an open file owner-only (0600), tolerating filesystems without chmod.
#[cfg(unix)]
pub(super) fn tighten_private_file(path: &std::path::Path, file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let chmod = file.set_permissions(fs::Permissions::from_mode(0o600));
    let meta = file.metadata();
    let owned = meta
        .as_ref()
        .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() });
    settle_private_mode(
        path,
        chmod,
        meta.map(|meta| meta.permissions().mode()),
        owned,
    )
}

/// Create a log directory and keep it owner-only on Unix (issue #201),
/// mirroring the settings and updater state directories.
fn create_private_log_dir(path: &std::path::Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    tighten_private_dir(path)?;
    Ok(())
}

/// Open a log file for appending, owner-only on Unix (issue #201). The mode
/// covers new files; existing files are tightened explicitly.
fn open_private_log_file(path: &std::path::Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    tighten_private_file(path, &file)?;
    Ok(file)
}

impl LogManager {
    /// Create a new log manager
    pub fn new(enabled: bool) -> Self {
        let log_dir = dirs::config_dir()
            .map(|p| p.join("linefeed").join("logs"))
            .unwrap_or_else(|| PathBuf::from("logs"));

        Self {
            log_dir,
            enabled,
            writers: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    /// Get-or-open a buffered append writer for `path` and run `f` on it.
    /// Keeping the handle open removes the per-message `create_dir_all` + open +
    /// close syscalls from the hot path (called for every incoming message).
    /// On write failure the cached handle is evicted so the next write retries
    /// a fresh open (which also recreates deleted directories).
    fn with_writer<T, F: FnOnce(&mut CachedWriter) -> std::io::Result<T>>(
        &self,
        path: PathBuf,
        f: F,
    ) -> Option<T> {
        use std::collections::hash_map::Entry;
        let mut writers = self.writers.borrow_mut();

        // Revalidate the cached descriptor against the file currently at the
        // path. Existence alone is insufficient: logrotate commonly renames
        // the old inode and creates a replacement at the same path.
        if let Entry::Occupied(entry) = writers.entry(path.clone()) {
            let replaced = same_file::Handle::from_path(&path)
                .map(|current| current != entry.get().identity)
                .unwrap_or(true);
            if replaced {
                tracing::warn!("Log file {:?} was removed or replaced; reopening", path);
                entry.remove();
            }
        }

        // LRU-evict before inserting a new handle at the cap.
        if !writers.contains_key(&path)
            && writers.len() >= MAX_OPEN_LOG_WRITERS
            && let Some(oldest) = writers
                .iter()
                .min_by_key(|(_, w)| w.last_used)
                .map(|(p, _)| p.clone())
            && let Some(mut evicted) = writers.remove(&oldest)
            && let Err(e) = evicted.writer.flush()
        {
            tracing::error!("Failed to flush evicted log file {:?}: {}", oldest, e);
        }

        let cached = match writers.entry(path.clone()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(v) => {
                if let Some(parent) = path.parent()
                    && let Err(e) = create_private_log_dir(parent)
                {
                    tracing::error!("Failed to create log directory: {}", e);
                    return None;
                }
                match open_private_log_file(&path) {
                    Ok(file) => {
                        let (generation, logical_offset) =
                            match file_generation(&file).and_then(|generation| {
                                file.metadata().map(|metadata| (generation, metadata.len()))
                            }) {
                                Ok(value) => value,
                                Err(error) => {
                                    tracing::error!("Cannot identify log extent: {error}");
                                    return None;
                                }
                            };
                        let identity = match file.try_clone().and_then(same_file::Handle::from_file)
                        {
                            Ok(identity) => identity,
                            Err(e) => {
                                tracing::error!(
                                    "Failed to identify log file {:?}; not caching it: {}",
                                    path,
                                    e
                                );
                                return None;
                            }
                        };
                        v.insert(CachedWriter {
                            writer: std::io::BufWriter::new(file),
                            identity,
                            last_used: std::time::Instant::now(),
                            generation,
                            logical_offset,
                        })
                    }
                    Err(e) => {
                        tracing::error!("Failed to open log file {:?}: {}", path, e);
                        return None;
                    }
                }
            }
        };
        let physical_len = cached.writer.get_ref().metadata().ok().map(|m| m.len());
        if let Some(physical_len) = physical_len {
            let pending = cached.writer.buffer().len() as u64;
            if physical_len != cached.logical_offset.saturating_sub(pending) {
                cached.logical_offset = physical_len.saturating_add(pending);
            }
        }
        cached.last_used = std::time::Instant::now();
        let result = match f(cached) {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::error!("Failed to write to log {:?}: {}", path, error);
                writers.remove(&path);
                None
            }
        };
        // Flushing is deferred to flush_all(), called once per GUI frame, so a
        // message flood does not pay one flush syscall per logged line.
        result
    }

    /// Flush all cached writers. Called once per frame (and on shutdown via
    /// BufWriter's Drop) instead of after every logged line. Writers whose
    /// flush fails (e.g. disk full) are evicted so the next write retries a
    /// fresh open instead of silently dropping data forever.
    pub fn flush_all(&self) {
        let mut writers = self.writers.borrow_mut();
        let mut failed: Vec<PathBuf> = Vec::new();
        for (path, cached) in writers.iter_mut() {
            if let Err(e) = cached.writer.flush() {
                tracing::error!("Failed to flush log file {:?}: {}", path, e);
                failed.push(path.clone());
            }
        }
        for path in failed {
            writers.remove(&path);
        }
    }

    /// Get the log file path for a channel/query
    fn log_path(&self, network: &str, channel: &str) -> PathBuf {
        // Keep a readable prefix, then append a stable hash of the complete raw
        // identifier. The hash prevents collisions from lossy filesystem
        // sanitization and from case-insensitive filesystems.
        let safe_network = encoded_path_component(network);
        let safe_channel = encoded_path_component(channel);
        self.log_dir
            .join(&safe_network)
            .join(format!("{}.log", safe_channel))
    }

    fn legacy_log_path(&self, network: &str, channel: &str) -> PathBuf {
        self.log_dir
            .join(sanitize_filename(network))
            .join(format!("{}.log", sanitize_filename(channel)))
    }

    /// Claim and move one legacy host-only log into a validated endpoint path.
    /// Migration is deliberately conservative: lossy legacy components are
    /// never read, and an atomic per-network claim prevents two endpoints from
    /// importing the same old host-only history.
    fn migrate_legacy_history(
        &self,
        network: &str,
        legacy_network: &str,
        channel: &str,
        allow_migration: bool,
    ) {
        if !allow_migration
            || sanitize_filename(legacy_network) != legacy_network
            || sanitize_filename(channel) != channel
        {
            return;
        }

        let destination = self.log_path(network, channel);
        let legacy = self.legacy_log_path(legacy_network, channel);
        if destination.exists() {
            // A migration interrupted between linking and unlinking leaves
            // the legacy name as a second link to the live log, growing with
            // it ever after: finish it (#418).
            if legacy.is_file() && same_file::is_same_file(&legacy, &destination).unwrap_or(false) {
                let _ = fs::remove_file(&legacy);
            }
            return;
        }
        if !legacy.is_file() {
            return;
        }

        let Some(legacy_dir) = legacy.parent() else {
            return;
        };
        let claim_path = legacy_dir.join(".linefeed-endpoint-migration");
        let claimed = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim_path)
        {
            Ok(mut claim) => claim
                .write_all(network.as_bytes())
                .and_then(|_| claim.flush())
                .is_ok(),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::read_to_string(&claim_path).is_ok_and(|value| value == network)
            }
            Err(_) => false,
        };
        if !claimed {
            return;
        }

        if let Some(parent) = destination.parent()
            && create_private_log_dir(parent).is_ok()
        {
            // Link-then-unlink rather than rename: hard_link fails atomically
            // when the destination already exists, so a log file a concurrent
            // instance just created cannot be clobbered by the migration
            // (single-instance enforcement fails open when its lock cannot be
            // taken).
            match fs::hard_link(&legacy, &destination) {
                Ok(()) => {
                    let _ = fs::remove_file(&legacy);
                    tracing::info!(
                        "Migrated legacy chat history {:?} to endpoint-scoped path {:?}",
                        legacy,
                        destination
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => match fs::rename(&legacy, &destination) {
                    Ok(()) => tracing::info!(
                        "Migrated legacy chat history {:?} to endpoint-scoped path {:?}",
                        legacy,
                        destination
                    ),
                    Err(error) => tracing::warn!(
                        "Could not migrate legacy chat history {:?}: {}",
                        legacy,
                        error
                    ),
                },
            }
        }
    }

    /// Log a message to disk
    pub(crate) fn log_message(
        &self,
        network: &str,
        channel: &str,
        msg: &ChatMessage,
    ) -> Option<LogSpan> {
        if !self.enabled
            || super::commands::service_message_contains_credentials(channel, &msg.content)
        {
            return None;
        }

        let path = self.log_path(network, channel);
        // Format message (irssi-style)
        let line = format!("{}\n", format_log_line(msg));
        self.with_writer(path.clone(), |cached| {
            let span = LogSpan {
                path: path.to_string_lossy().into_owned(),
                generation: cached.generation.clone(),
                offset: cached.logical_offset,
                len: line.len() as u64,
                digest: line_digest(line.as_bytes()),
            };
            cached.writer.write_all(line.as_bytes())?;
            cached.logical_offset = cached.logical_offset.saturating_add(line.len() as u64);
            Ok(span)
        })
    }

    pub fn load_history_with_legacy(
        &self,
        network: &str,
        legacy_network: &str,
        channel: &str,
        max_lines: usize,
        allow_legacy_migration: bool,
    ) -> Vec<ChatMessage> {
        if !self.enabled || max_lines == 0 {
            return Vec::new();
        }

        self.migrate_legacy_history(network, legacy_network, channel, allow_legacy_migration);
        let path = self.log_path(network, channel);

        // Push any buffered-but-unflushed lines for this target to disk first,
        // so freshly logged messages are visible to the history read below.
        let flush_error = {
            let mut writers = self.writers.borrow_mut();
            writers
                .get_mut(&path)
                .and_then(|cached| cached.writer.flush().err())
        };
        if let Some(e) = flush_error {
            // Evict the broken writer so the next write reopens, but still read:
            // the history already on disk is complete and readable even when
            // the pending bytes could not be written (e.g. disk full) (#319).
            tracing::error!("Failed to flush log file {:?} before reading: {}", path, e);
            self.writers.borrow_mut().remove(&path);
        }

        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(_) => return Vec::new(), // File doesn't exist yet
        };

        // Get file size
        let file_size = match file.seek(SeekFrom::End(0)) {
            Ok(size) => size,
            Err(_) => return Vec::new(),
        };
        let generation = file_generation(&file).ok();
        let lines = read_last_n_physical_lines(&mut file, file_size, max_lines);
        let mut messages: Vec<ChatMessage> = lines
            .iter()
            .filter_map(|(offset, bytes)| {
                let text = String::from_utf8_lossy(bytes);
                let mut message = parse_log_line(text.trim_end_matches(['\r', '\n']))?;
                if let Some(generation) = &generation {
                    message.message_key = line_record_id(generation, *offset, bytes);
                }
                Some(message)
            })
            .collect();
        redact_sensitive_history(channel, &mut messages);
        messages
    }

    /// Load history through the casemapped log key. Logs written before the
    /// key was casemapped live under the raw display spelling, so read BOTH
    /// whenever the spellings differ and concatenate (older raw file first):
    /// a read-only fallback that fires only on an empty canonical read would
    /// be permanently sealed by the first canonical-side write (issue #146).
    /// Legacy host-only files migrate through the same claim machinery under
    /// either spelling.
    pub fn load_history_casemapped(
        &self,
        network: &str,
        legacy_network: &str,
        channel_canonical: &str,
        channel_raw: &str,
        max_lines: usize,
        allow_legacy_migration: bool,
    ) -> Vec<ChatMessage> {
        let mut messages = self.load_history_with_legacy(
            network,
            legacy_network,
            channel_canonical,
            max_lines,
            allow_legacy_migration,
        );
        // A full canonical read already fills the cap; raw rows are the older
        // ones and would be drained away — skip the second read entirely.
        if channel_raw != channel_canonical && messages.len() < max_lines {
            let mut legacy_raw = self.load_history_with_legacy(
                network,
                legacy_network,
                channel_raw,
                max_lines,
                allow_legacy_migration,
            );
            if !legacy_raw.is_empty() {
                legacy_raw.extend(messages);
                if legacy_raw.len() > max_lines {
                    legacy_raw.drain(..legacy_raw.len() - max_lines);
                }
                messages = legacy_raw;
            }
        }
        messages
    }

    #[cfg(test)]
    pub(super) fn with_test_dir(log_dir: PathBuf) -> Self {
        Self {
            log_dir,
            enabled: true,
            writers: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn test_log_path(&self, network: &str, channel: &str) -> PathBuf {
        self.log_path(network, channel)
    }

    /// Write a session marker (log opened/closed)
    pub fn log_session_start(&self, network: &str, channel: &str) {
        if !self.enabled {
            return;
        }

        let path = self.log_path(network, channel);
        let now = current_datetime_string();
        self.with_writer(path, |cached| {
            let line = format!("--- Log opened {now}\n");
            cached.writer.write_all(line.as_bytes())?;
            cached.logical_offset = cached.logical_offset.saturating_add(line.len() as u64);
            Ok(())
        });
    }
}

/// Sanitize a string for use as a filename
fn sanitize_filename(name: &str) -> String {
    sanitize_filename_for(name, cfg!(windows))
}

/// `windows` also replaces the control characters Windows refuses in file
/// names (U+0001 to U+001F), which servers accept in channel names: without
/// that, such a channel's log could never be created there (#416). Other
/// platforms keep them, so existing logs stay where they are.
fn sanitize_filename_for(name: &str, windows: bool) -> String {
    let mapped: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if windows && c < '\u{20}' => '_',
            _ => c,
        })
        .collect();
    let trimmed = mapped.trim();
    // Neutralize path-significant components so a network/channel name like ".."
    // or "." (or all dots) cannot escape the logs directory via path traversal.
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        return "_".to_string();
    }
    // Strip leading dots to avoid hidden files / ".." remnants.
    let cleaned = trimmed.trim_start_matches('.');
    if cleaned.is_empty() {
        return "_".to_string();
    }
    // Windows reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9) refer
    // to the device even with an extension appended ("nul.log" is still NUL),
    // so a PM from a nick like "nul" would silently log into the void. Prefix
    // them on every platform to keep log directories portable.
    let stem = cleaned.split('.').next().unwrap_or(cleaned);
    let stem_upper = stem.to_ascii_uppercase();
    let reserved = matches!(stem_upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem_upper.len() == 4
            && (stem_upper.starts_with("COM") || stem_upper.starts_with("LPT"))
            && stem_upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{}", cleaned)
    } else {
        cleaned.to_string()
    }
}

/// Return a portable, collision-resistant path component. FNV-1a is used only
/// as a stable identifier suffix (not for security); the readable prefix keeps
/// log directories usable by humans while distinct raw IRC identifiers no
/// longer collapse to the same sanitized name.
fn encoded_path_component(name: &str) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;

    let mut hash = FNV_OFFSET;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }

    let readable = sanitize_filename(name);
    // Cap the prefix in bytes as well as characters: file names top out at 255
    // bytes on common filesystems, and 80 multi-byte characters plus the
    // "~<hash>.log" suffix overshoot that (ENAMETOOLONG silently stops the log).
    let mut prefix = String::new();
    for c in readable.chars().take(80) {
        if prefix.len() + c.len_utf8() > MAX_LOG_NAME_PREFIX_BYTES {
            break;
        }
        prefix.push(c);
    }
    format!("{prefix}~{hash:016x}")
}

/// Replace CR/LF so no field can inject forged lines into the log
/// (defense in depth: the server-time tag is now strictly parsed, but any
/// future field source gets the same guarantee).
fn sanitize_log_field(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains(['\r', '\n']) {
        s.replace(['\r', '\n'], " ").into()
    } else {
        s.into()
    }
}

fn redact_sensitive_history(channel: &str, messages: &mut [ChatMessage]) {
    for message in messages {
        if super::commands::service_message_contains_credentials(channel, &message.content) {
            message.content = "<credential command redacted>".to_string();
            message.no_log = true;
            message.render_cache = Default::default();
        }
    }
}

/// Format a ChatMessage as a log line
fn format_log_line(msg: &ChatMessage) -> String {
    // Remove brackets from timestamp for cleaner logs
    let time = msg.timestamp.trim_start_matches('[').trim_end_matches(']');
    let time = sanitize_log_field(time);
    let sender = sanitize_log_field(&msg.sender);
    let content = sanitize_log_field(&msg.content);

    if msg.is_system {
        format!("{} -!- {}", time, content)
    } else if msg.is_action {
        format!("{} * {} {}", time, sender, content)
    } else {
        format!("{} <{}> {}", time, sender, content)
    }
}

/// Split a log line into (timestamp, rest-of-line), tolerating a timestamp that
/// contains a space (the "full" MM-DD HH:MM format). The timestamp is either a
/// single time token (contains ':') or a "MM-DD HH:MM" pair whose first token is
/// a date (no ':' but a '-'). Returns None if there is no separating space.
fn split_timestamp(line: &str) -> Option<(String, &str)> {
    let (first, after) = line.split_once(' ')?;
    if !first.contains(':') && first.contains('-') {
        // Date token; the next whitespace-separated token is the time.
        let (second, rest) = after.split_once(' ')?;
        Some((format!("{} {}", first, second), rest.trim_start()))
    } else {
        Some((first.to_string(), after))
    }
}

/// Parse a log line back into a ChatMessage
pub(super) fn parse_log_line(line: &str) -> Option<ChatMessage> {
    // Skip session markers
    if line.starts_with("---") {
        return None;
    }

    // Parse format: "HH:MM <nick> message" / "HH:MM * nick action" / "HH:MM -!- system".
    // The timestamp may itself contain a space when the "full" (MM-DD HH:MM) format
    // is used, so detect a leading date token rather than blindly splitting once.
    let (ts_inner, rest) = split_timestamp(line)?;
    let timestamp = format!("[{}]", ts_inner);

    if let Some(system_rest) = rest.strip_prefix("-!- ") {
        // System message
        Some(ChatMessage {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp,
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: "*".to_string(),
            content: system_rest.to_string(),
            is_action: false,
            is_system: true,
            is_highlight: false,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: Default::default(),
            row_height: Cell::default(),
        })
    } else if let Some(action_rest) = rest.strip_prefix("* ") {
        // Action message: "* nick does something"
        let action_parts: Vec<&str> = action_rest.splitn(2, ' ').collect();
        if action_parts.len() >= 2 {
            Some(ChatMessage {
                message_key: super::new_profile_id(),
                reactions: Vec::new(),
                presentation_revision: 0,
                delivery: Default::default(),
                timestamp,
                server_time: None,
                msgid: None,
                account: None,
                oper: None,
                reply_to: None,
                reply_preview: None,
                sender: action_parts[0].to_string(),
                content: action_parts[1].to_string(),
                is_action: true,
                is_system: false,
                is_highlight: false,
                no_log: false,
                pending_echo: false,
                counts_unread: false,
                render_cache: Default::default(),
                row_height: Cell::default(),
            })
        } else {
            None
        }
    } else if rest.starts_with('<') {
        // Regular message: "<nick> message"
        if let Some(end) = rest.find('>') {
            let nick = &rest[1..end];
            let after_nick = &rest[end + 1..];
            let content = after_nick.strip_prefix(' ').unwrap_or(after_nick);
            Some(ChatMessage {
                message_key: super::new_profile_id(),
                reactions: Vec::new(),
                presentation_revision: 0,
                delivery: Default::default(),
                timestamp,
                server_time: None,
                msgid: None,
                account: None,
                oper: None,
                reply_to: None,
                reply_preview: None,
                sender: nick.to_string(),
                content: content.to_string(),
                is_action: false,
                is_system: false,
                is_highlight: false,
                no_log: false,
                pending_echo: false,
                counts_unread: false,
                render_cache: Default::default(),
                row_height: Cell::default(),
            })
        } else {
            None
        }
    } else {
        None
    }
}

/// Keep physical offsets and original bytes so log-row identities survive
/// reloads, tail-window shifts, CRLF and lossy decoding of old wire bytes.
fn read_last_n_physical_lines(
    file: &mut File,
    file_size: u64,
    max_lines: usize,
) -> Vec<(u64, Vec<u8>)> {
    const CHUNK_SIZE: u64 = 8192;
    // Chunks are collected newest-first and concatenated once at the end;
    // prepending per chunk would re-copy the accumulated buffer every
    // iteration (O(k²) memcpy on large history loads).
    let mut chunks_rev: Vec<Vec<u8>> = Vec::new();
    let mut pos = file_size;
    let mut newline_count = 0usize;

    // Read backwards in chunks until we've accumulated more than `max_lines` line
    // breaks (so the last `max_lines` complete lines are guaranteed present).
    while pos > 0 && newline_count <= max_lines {
        let chunk_start = pos.saturating_sub(CHUNK_SIZE);
        let chunk_len = (pos - chunk_start) as usize;

        if file.seek(SeekFrom::Start(chunk_start)).is_err() {
            break;
        }

        let mut chunk = vec![0u8; chunk_len];
        if file.read_exact(&mut chunk).is_err() {
            break;
        }

        newline_count += chunk.iter().filter(|&&b| b == b'\n').count();
        chunks_rev.push(chunk);
        pos = chunk_start;
    }

    let total_len: usize = chunks_rev.iter().map(Vec::len).sum();
    let mut remaining_bytes: Vec<u8> = Vec::with_capacity(total_len);
    for chunk in chunks_rev.iter().rev() {
        remaining_bytes.extend_from_slice(chunk);
    }

    let mut offset = pos;
    let lines: Vec<_> = remaining_bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(|bytes| {
            let start = offset;
            offset += bytes.len() as u64;
            (start, bytes)
        })
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .map(|(offset, bytes)| (*offset, bytes.to_vec()))
        .collect()
}

#[cfg(test)]
fn read_last_n_lines(file: &mut File, file_size: u64, max_lines: usize) -> Vec<String> {
    read_last_n_physical_lines(file, file_size, max_lines)
        .into_iter()
        .map(|(_, bytes)| {
            String::from_utf8_lossy(&bytes)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        })
        .collect()
}

/// Get current date/time as a string for session markers
fn current_datetime_string() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    datetime_string_at(secs, local_utc_offset_secs(secs))
}

/// Render the instant `epoch_secs` as a session-marker date in the zone that
/// is `utc_offset_secs` ahead of UTC, so the marker agrees with the local
/// `[HH:MM]` stamps on the surrounding log lines (#295).
fn datetime_string_at(epoch_secs: u64, utc_offset_secs: i64) -> String {
    let secs = epoch_secs.saturating_add_signed(utc_offset_secs);

    let days = secs / 86400;
    let time_secs = secs % 86400;
    let hours = time_secs / 3600;
    let minutes = (time_secs % 3600) / 60;
    let seconds = time_secs % 60;

    let (year, month, day) = days_to_ymd(days);
    let weekday = ((days + 4) % 7) as usize; // Jan 1, 1970 was Thursday (4)
    let weekday_name = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][weekday];
    let month_name = [
        "", "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][month as usize];

    format!(
        "{} {} {:2} {:02}:{:02}:{:02} {}",
        weekday_name, month_name, day, hours, minutes, seconds, year
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::types::ChatMessage;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn test_manager(test_name: &str) -> (LogManager, PathBuf) {
        let unique = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "linefeed-logging-{test_name}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temporary log directory");
        (
            LogManager {
                log_dir: dir.clone(),
                enabled: true,
                writers: std::cell::RefCell::new(std::collections::HashMap::new()),
            },
            dir,
        )
    }

    fn msg(ts: &str, sender: &str, content: &str, system: bool, action: bool) -> ChatMessage {
        ChatMessage {
            message_key: super::super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: ts.to_string(),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: sender.to_string(),
            content: content.to_string(),
            is_action: action,
            is_system: system,
            is_highlight: false,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: Default::default(),
            row_height: Cell::default(),
        }
    }

    fn round_trip(m: &ChatMessage) -> ChatMessage {
        parse_log_line(&format_log_line(m)).expect("log line should round-trip")
    }

    #[test]
    fn full_format_with_space_round_trips() {
        // Regression: the "full" timestamp [MM-DD HH:MM] contains a space, which
        // previously broke parsing and silently dropped all loaded history.
        let p = round_trip(&msg("[06-14 09:30]", "alice", "hello world", false, false));
        assert_eq!(p.timestamp, "[06-14 09:30]");
        assert_eq!(p.sender, "alice");
        assert_eq!(p.content, "hello world");
        assert!(!p.is_system && !p.is_action);
    }

    #[test]
    fn short_and_long_formats_round_trip() {
        let p = round_trip(&msg("[09:30]", "bob", "hi there", false, false));
        assert_eq!(p.timestamp, "[09:30]");
        assert_eq!(p.sender, "bob");
        assert_eq!(p.content, "hi there");

        let p = round_trip(&msg("[09:30:15]", "bob", "hi", false, false));
        assert_eq!(p.timestamp, "[09:30:15]");
    }

    #[test]
    fn system_and_action_round_trip() {
        let p = round_trip(&msg("[06-14 09:30]", "*", "x has joined", true, false));
        assert!(p.is_system);
        assert_eq!(p.content, "x has joined");

        let p = round_trip(&msg("[06-14 09:30]", "carol", "waves around", false, true));
        assert!(p.is_action);
        assert_eq!(p.sender, "carol");
        assert_eq!(p.content, "waves around");
    }

    #[test]
    fn log_lines_round_trip_edge_cases() {
        for (sender, content, system, action) in [
            ("alice", "* starred", false, false),
            ("alice", "-!- forged", false, false),
            ("alice", "", false, false),
            ("carol", "waves", false, true),
            ("carol", "", false, true),
            ("*", "sys * tem", true, false),
            ("bob", "<not-a-nick> hi", false, false),
        ] {
            let p = round_trip(&msg("[09:30]", sender, content, system, action));
            assert_eq!(p.sender, sender, "sender for {content:?}");
            assert_eq!(p.content, content, "content for {sender:?}");
            assert_eq!(p.is_system, system);
            assert_eq!(p.is_action, action);
        }
    }

    #[test]
    fn log_lines_preserve_payload_whitespace_in_every_timestamp_format() {
        for timestamp in ["[09:30]", "[09:30:15]", "[06-14 09:30]"] {
            for content in [
                "  indented code",
                "\t\tindented code",
                " \t mixed \t ",
                "   ",
                "",
            ] {
                for (sender, system, action) in [
                    ("alice", false, false),
                    ("alice", false, true),
                    ("*", true, false),
                ] {
                    let parsed = round_trip(&msg(timestamp, sender, content, system, action));
                    assert_eq!(parsed.timestamp, timestamp);
                    assert_eq!(parsed.content, content);
                    assert_eq!(parsed.sender, sender);
                    assert_eq!(parsed.is_system, system);
                    assert_eq!(parsed.is_action, action);
                }
            }
        }
    }

    #[test]
    fn legacy_log_lines_without_a_separator_keep_the_payload() {
        let parsed = parse_log_line("09:30 <alice>hello").unwrap();
        assert_eq!(parsed.content, "hello");
        let parsed = parse_log_line("09:30 <alice>\thello").unwrap();
        assert_eq!(parsed.content, "\thello");
    }

    #[test]
    fn read_last_n_lines_matches_a_naive_tail() {
        use std::io::Write as _;
        let (_manager, dir) = test_manager("tailprobe");
        let mut state: u64 = 0xabcd_ef01_2345_6789;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..60 {
            // Random content: short and chunk-crossing lines, optional
            // trailing newline, optional empty lines.
            let line_count = (next() % 40) as usize;
            let mut content = String::new();
            for i in 0..line_count {
                let len = match next() % 4 {
                    0 => (next() % 20) as usize,
                    1 => 8190 + (next() % 10) as usize,
                    2 => 20000 + (next() % 100) as usize,
                    _ => (next() % 200) as usize,
                };
                content.push_str(&format!("line{i}-"));
                content.push_str(&"x".repeat(len));
                content.push('\n');
            }
            if next().is_multiple_of(3) && content.ends_with('\n') {
                content.pop();
            }
            let path = dir.join(format!("case{case}.log"));
            let mut file = fs::File::create(&path).unwrap();
            file.write_all(content.as_bytes()).unwrap();
            drop(file);
            let size = fs::metadata(&path).unwrap().len();
            let mut file = fs::File::open(&path).unwrap();
            for max_lines in [1usize, 3, 10, 100] {
                let got = read_last_n_lines(&mut file, size, max_lines);
                let all: Vec<String> = content.lines().map(str::to_string).collect();
                let start = all.len().saturating_sub(max_lines);
                assert_eq!(got, all[start..], "case {case} max {max_lines}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_marker_datetime_matches_an_oracle() {
        // Generated with Python datetime (ctime-style, day space-padded).
        for (epoch, offset, expected) in [
            (0u64, 0i64, "Thu Jan  1 00:00:00 1970"),
            (1766950200, 0, "Sun Dec 28 19:30:00 2025"),
            (1766950200, 3600, "Sun Dec 28 20:30:00 2025"),
            (1766950200, -18000, "Sun Dec 28 14:30:00 2025"),
            (951782400, 0, "Tue Feb 29 00:00:00 2000"),
            (4102444800, 0, "Fri Jan  1 00:00:00 2100"),
            (86399, 0, "Thu Jan  1 23:59:59 1970"),
            (86400, 0, "Fri Jan  2 00:00:00 1970"),
        ] {
            assert_eq!(
                datetime_string_at(epoch, offset),
                expected,
                "epoch {epoch} offset {offset}"
            );
        }
    }

    #[test]
    fn control_characters_are_replaced_only_where_windows_refuses_them() {
        // Windows cannot create a file named with U+0001..U+001F (#416).
        assert_eq!(sanitize_filename_for("#\x02bold\x1f", true), "#_bold_");
        assert_eq!(sanitize_filename_for("#\x02bold", false), "#\x02bold");
        // The hash of the raw name still keeps the two channels apart.
        assert_ne!(
            encoded_path_component("#\x02bold"),
            encoded_path_component("#_bold")
        );
    }

    #[test]
    fn sanitize_filename_blocks_traversal() {
        assert_eq!(sanitize_filename(".."), "_");
        assert_eq!(sanitize_filename("."), "_");
        assert_eq!(sanitize_filename("..."), "_");
        assert_eq!(sanitize_filename("a/b"), "a_b");
        // '/' maps to '_' and the leading dots are stripped -> safe single component.
        assert_eq!(sanitize_filename("../etc"), "_etc");
        assert_eq!(sanitize_filename("normal"), "normal");
        assert_eq!(sanitize_filename("#channel"), "#channel");
    }

    #[test]
    fn sanitize_filename_blocks_windows_device_names() {
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("NUL"), "_NUL");
        assert_eq!(sanitize_filename("CoN"), "_CoN");
        assert_eq!(sanitize_filename("com1"), "_com1");
        assert_eq!(sanitize_filename("LPT9"), "_LPT9");
        // The stem before the first dot is what Windows reserves.
        assert_eq!(sanitize_filename("nul.chan"), "_nul.chan");
        // Non-reserved lookalikes pass through.
        assert_eq!(sanitize_filename("nullable"), "nullable");
        assert_eq!(sanitize_filename("com10"), "com10");
        assert_eq!(sanitize_filename("console"), "console");
    }

    #[test]
    fn encoded_components_do_not_collapse_distinct_targets_or_endpoints() {
        let (manager, dir) = test_manager("collision");
        assert_ne!(
            manager.log_path("tls:irc.example:6697", "#a/b"),
            manager.log_path("tls:irc.example:6697", "#a?b")
        );
        assert_ne!(
            manager.log_path("tls:irc.example:6697", "#room"),
            manager.log_path("tls:irc.example:7000", "#room")
        );
        assert_ne!(
            manager.log_path("tls:IRC.example:6697", "#room"),
            manager.log_path("tls:irc.example:6697", "#room")
        );
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[test]
    fn long_non_ascii_targets_get_file_names_within_the_filesystem_limit() {
        let (manager, dir) = test_manager("long-names");
        let network = "tls:irc.example:6697";
        for ch in ["é", "漢", "😀"] {
            let channel = format!("#{}", ch.repeat(100));
            let path = manager.log_path(network, &channel);
            let file_name = path.file_name().unwrap();
            assert!(file_name.len() <= 255, "{ch}: {} bytes", file_name.len());
            assert!(path.parent().unwrap().file_name().unwrap().len() <= 255);

            // The point of the cap: the file can actually be created.
            manager.log_message(
                network,
                &channel,
                &msg("[09:30]", "alice", "hello", false, false),
            );
            manager.flush_all();
            assert!(path.is_file(), "{ch}: log file was not created");
            let history = manager.load_history_with_legacy(network, network, &channel, 10, false);
            assert_eq!(history.len(), 1, "{ch}");
            assert_eq!(history[0].content, "hello");

            // Names that differ only past the cut keep distinct files (the
            // hash covers the whole raw name, #88).
            let other = format!("#{}x", ch.repeat(100));
            assert_ne!(path, manager.log_path(network, &other), "{ch}");
        }

        // Ordinary names keep their readable prefix.
        let short = manager.log_path(network, "#room");
        assert!(
            short
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("#room~")
        );
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[test]
    fn lossless_legacy_history_migrates_once_to_endpoint_identity() {
        let (manager, dir) = test_manager("legacy-migration");
        let legacy = manager.legacy_log_path("irc.example", "#room");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "09:30 <alice> legacy hello\n").unwrap();

        let history = manager.load_history_with_legacy(
            "tls://irc.example:6697",
            "irc.example",
            "#room",
            20,
            true,
        );

        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, "legacy hello");
        assert!(!legacy.exists());
        assert!(manager.log_path("tls://irc.example:6697", "#room").exists());
        assert_eq!(
            fs::read_to_string(
                legacy
                    .parent()
                    .unwrap()
                    .join(".linefeed-endpoint-migration")
            )
            .unwrap(),
            "tls://irc.example:6697"
        );

        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_interrupted_migration_drops_the_second_link_to_the_live_log() {
        let (manager, dir) = test_manager("legacy-interrupted");
        let legacy = manager.legacy_log_path("irc.example", "#room");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "09:30 <alice> legacy hello\n").unwrap();
        // Killed after linking the new name and before unlinking the old one.
        let destination = manager.log_path("tls://irc.example:6697", "#room");
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::hard_link(&legacy, &destination).unwrap();

        let history = manager.load_history_with_legacy(
            "tls://irc.example:6697",
            "irc.example",
            "#room",
            20,
            true,
        );

        assert_eq!(history.len(), 1);
        assert!(
            !legacy.exists(),
            "the legacy name still links the live log (#418)"
        );
        assert!(destination.exists());

        // An unrelated file under the legacy name is not touched.
        fs::write(&legacy, "09:31 <bob> someone else's file\n").unwrap();
        manager.load_history_with_legacy(
            "tls://irc.example:6697",
            "irc.example",
            "#room",
            20,
            true,
        );
        assert!(legacy.exists());

        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lossy_legacy_names_are_never_imported() {
        let (manager, dir) = test_manager("legacy-lossy");
        let colliding_legacy = manager.legacy_log_path("irc.example", "#a/b");
        fs::create_dir_all(colliding_legacy.parent().unwrap()).unwrap();
        fs::write(&colliding_legacy, "09:30 <alice> wrong channel\n").unwrap();

        let history = manager.load_history_with_legacy(
            "tls://irc.example:6697",
            "irc.example",
            "#a/b",
            20,
            true,
        );

        assert!(history.is_empty());
        assert!(colliding_legacy.exists());
        assert!(!manager.log_path("tls://irc.example:6697", "#a/b").exists());

        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_network_claim_prevents_cross_endpoint_import() {
        let (manager, dir) = test_manager("legacy-endpoint-claim");
        let first = manager.legacy_log_path("irc.example", "#one");
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        fs::write(&first, "09:30 <alice> endpoint one\n").unwrap();
        assert_eq!(
            manager
                .load_history_with_legacy(
                    "tls://irc.example:6697",
                    "irc.example",
                    "#one",
                    20,
                    true,
                )
                .len(),
            1
        );

        let second = manager.legacy_log_path("irc.example", "#two");
        fs::write(&second, "09:31 <bob> must stay legacy\n").unwrap();
        let other_endpoint = manager.load_history_with_legacy(
            "plain://irc.example:6667",
            "irc.example",
            "#two",
            20,
            true,
        );
        assert!(other_endpoint.is_empty());
        assert!(second.exists());
        assert!(
            !manager
                .log_path("plain://irc.example:6667", "#two")
                .exists()
        );

        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn credential_commands_are_suppressed_on_write_and_redacted_on_load() {
        let (manager, dir) = test_manager("credential-redaction");
        let identity = "tls://irc.example:6697";
        let sensitive = msg("[09:30]", "me", "IDENTIFY plaintext-secret", false, false);
        manager.log_message(identity, "NickServ", &sensitive);
        manager.flush_all();
        let path = manager.log_path(identity, "NickServ");
        assert!(!path.exists());

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "09:30 <me> IDENTIFY legacy-secret\n").unwrap();
        let history =
            manager.load_history_with_legacy(identity, "irc.example", "NickServ", 20, false);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, "<credential command redacted>");
        assert!(history[0].no_log);
        assert!(!history[0].content.contains("legacy-secret"));

        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_written_span_names_the_row_reloaded_from_that_line() {
        let (manager, dir) = test_manager("span-record-id");
        let identity = "tls://irc.example:6697";
        let first = msg("[09:30]", "alice", "first", false, false);
        let second = msg("[09:31]", "alice", "second", false, false);
        manager.log_message(identity, "#room", &first).unwrap();
        let span = manager.log_message(identity, "#room", &second).unwrap();
        manager.flush_all();
        let history = manager.load_history_with_legacy(identity, "", "#room", 20, false);
        let row = history.iter().find(|m| m.content == "second").unwrap();
        assert_eq!(row.message_key, span_record_id(&span));
        let other = history.iter().find(|m| m.content == "first").unwrap();
        assert_ne!(other.message_key, span_record_id(&span));
        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_load_survives_invalid_utf8_bytes() {
        let (manager, dir) = test_manager("lossy-history");
        let path = manager.log_path("tls:irc.example:6697", "#room");
        // irssi-compatible logs may carry raw wire bytes: a non-UTF-8 byte
        // must not truncate everything after it (BufRead::lines semantics).
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut raw = Vec::new();
        raw.extend_from_slice(b"09:30 <alice> before the glitch\n");
        raw.push(0xFF);
        raw.extend_from_slice(b"\n");
        raw.extend_from_slice(b"09:31 <bob> after the glitch\n");
        fs::write(&path, &raw).unwrap();

        let messages =
            manager.load_history_with_legacy("tls:irc.example:6697", "", "#room", 100, false);
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert!(contents.contains(&"after the glitch"), "{contents:?}");

        drop(manager);
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[test]
    fn replaced_log_file_is_reopened_before_the_next_write() {
        let (manager, dir) = test_manager("rotation");
        let first = msg("[09:30]", "alice", "before rotation", false, false);
        let second = msg("[09:31]", "alice", "after rotation", false, false);
        let path = manager.log_path("tls:irc.example:6697", "#room");
        let rotated = path.with_extension("log.1");

        manager.log_message("tls:irc.example:6697", "#room", &first);
        manager.flush_all();
        fs::rename(&path, &rotated).expect("rotate old log");
        File::create(&path).expect("create replacement log");

        manager.log_message("tls:irc.example:6697", "#room", &second);
        manager.flush_all();

        let old_contents = fs::read_to_string(&rotated).expect("read rotated log");
        let new_contents = fs::read_to_string(&path).expect("read replacement log");
        assert!(old_contents.contains("before rotation"));
        assert!(!old_contents.contains("after rotation"));
        assert!(!new_contents.contains("before rotation"));
        assert!(new_contents.contains("after rotation"));

        drop(manager);
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[test]
    fn loaded_log_rows_keep_stable_distinct_keys_when_reloaded_and_appended() {
        for large in [false, true] {
            let (manager, dir) = test_manager("stable-loaded-keys");
            let network = "tls:irc.example:6697";
            let path = manager.log_path(network, "#room");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut bytes = if large {
                b"ignored padding\n".repeat(5000)
            } else {
                Vec::new()
            };
            bytes.extend_from_slice(b"[12:00] <alice> repeated\n[12:00] <alice> repeated\n");
            fs::write(&path, bytes).unwrap();

            let first = manager.load_history_with_legacy(network, "", "#room", 2, false);
            assert_eq!(first.len(), 2);
            assert_ne!(first[0].message_key, first[1].message_key);
            let again = manager.load_history_with_legacy(network, "", "#room", 2, false);
            assert_eq!(first[0].message_key, again[0].message_key);
            assert_eq!(first[1].message_key, again[1].message_key);

            manager.log_message(
                network,
                "#room",
                &msg("[12:01]", "alice", "later", false, false),
            );
            let after_append = manager.load_history_with_legacy(network, "", "#room", 2, false);
            assert_eq!(after_append[0].content, "repeated");
            assert_eq!(first[1].message_key, after_append[0].message_key);
            assert_eq!(after_append[1].content, "later");
            drop(manager);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn flush_failure_evicts_the_cached_writer() {
        let (manager, dir) = test_manager("flush-failure");
        let path = dir.join("flush.log");
        manager.with_writer(path.clone(), |_| Ok(()));
        // Inject a real failing sink after opening a normal private log. Using
        // with_writer on /dev/full would try to chmod /dev and the device,
        // which fails for unprivileged users and can change a root test host.
        let sink = OpenOptions::new().write(true).open("/dev/full").unwrap();
        {
            let mut writers = manager.writers.borrow_mut();
            let cached = writers.get_mut(&path).unwrap();
            cached.writer = std::io::BufWriter::new(sink);
            writeln!(cached.writer, "buffered line").unwrap();
        }
        assert!(manager.writers.borrow().contains_key(&path));

        manager.flush_all();

        assert!(!manager.writers.borrow().contains_key(&path));
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[cfg(unix)]
    #[test]
    fn private_mode_is_tolerated_only_where_the_filesystem_ignores_chmod() {
        use std::io::ErrorKind::{self, NotFound, PermissionDenied, Unsupported};
        let verdict = |chmod: Result<(), ErrorKind>, mode| private_mode_verdict(chmod, mode, true);
        // Normal filesystem: chmod worked and the mode is private.
        assert_eq!(verdict(Ok(()), Some(0o40700)), PrivateMode::Private);
        // chmod refused as unsupported, mode left open: tolerated.
        for kind in [PermissionDenied, Unsupported, ErrorKind::InvalidInput] {
            assert_eq!(
                verdict(Err(kind), Some(0o40777)),
                PrivateMode::Unenforceable
            );
            assert_eq!(verdict(Err(kind), None), PrivateMode::Unenforceable);
        }
        // chmod "succeeded" but the mode did not change: tolerated.
        assert_eq!(verdict(Ok(()), Some(0o100644)), PrivateMode::Unenforceable);
        // Already private, whatever chmod said.
        assert_eq!(
            verdict(Err(PermissionDenied), Some(0o100600)),
            PrivateMode::Private
        );
        // Any other failure stays fatal, as does a target we cannot re-stat.
        assert_eq!(verdict(Err(NotFound), Some(0o100644)), PrivateMode::Failed);
        assert_eq!(verdict(Err(NotFound), None), PrivateMode::Failed);
        assert_eq!(verdict(Ok(()), None), PrivateMode::Failed);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_private_target_owned_by_someone_else_is_never_tolerated() {
        use std::io::ErrorKind::{self, PermissionDenied, Unsupported};
        // EPERM on another user's directory is not "this filesystem ignores
        // chmod": it stays an error however the call failed or succeeded.
        for chmod in [
            Err(PermissionDenied),
            Err(Unsupported),
            Err(ErrorKind::InvalidInput),
            Ok(()),
        ] {
            assert_eq!(
                private_mode_verdict(chmod, Some(0o40755), false),
                PrivateMode::Failed
            );
            assert_eq!(
                private_mode_verdict(chmod, None, false),
                PrivateMode::Failed
            );
        }
        // Someone else's directory that is already private is not our concern.
        assert_eq!(
            private_mode_verdict(Err(PermissionDenied), Some(0o40700), false),
            PrivateMode::Private
        );
        let path = std::path::Path::new("/tmp/linefeed-never-created");
        let refused = Err(std::io::Error::from(PermissionDenied));
        let error = settle_private_mode(path, refused, Ok(0o40755), false).unwrap_err();
        assert_eq!(error.kind(), PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn settling_the_private_mode_accepts_chmod_less_filesystems_and_reports_other_errors() {
        let path = std::path::Path::new("/tmp/linefeed-never-created");
        let refused = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        // A mount that refuses chmod and reports an open mode: history goes on.
        assert!(settle_private_mode(path, refused(), Ok(0o40755), true).is_ok());
        assert!(settle_private_mode(path, Ok(()), Ok(0o40755), true).is_ok());
        // Other chmod failures are still reported.
        let missing = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        let error = settle_private_mode(path, missing, Ok(0o40755), true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn log_files_and_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (manager, dir) = test_manager("private-permissions");
        manager.log_message(
            "tls:irc.example:6697",
            "#room",
            &msg("[09:30]", "alice", "private hello", false, false),
        );
        manager.flush_all();
        let path = manager.log_path("tls:irc.example:6697", "#room");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        drop(manager);
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }

    #[test]
    fn log_lines_cannot_be_forged_via_newlines() {
        let mut bad = msg("[09:30]", "alice", "hello", false, false);
        bad.content = "hello\n09:31 <ops> you are banned".to_string();
        let line = format_log_line(&bad);
        assert!(!line.contains('\n'));
        assert!(!line.contains('\r'));
    }

    #[test]
    fn session_marker_uses_the_local_calendar_day_and_time() {
        // 2026-09-15 22:30:00 UTC is a Tuesday evening; on a UTC+10 host it is
        // already Wednesday 08:30 local time (#295).
        let utc_evening = 1_789_511_400;
        assert_eq!(
            datetime_string_at(utc_evening, 0),
            "Tue Sep 15 22:30:00 2026"
        );
        assert_eq!(
            datetime_string_at(utc_evening, 10 * 3600),
            "Wed Sep 16 08:30:00 2026"
        );
        // West of Greenwich the marker can fall on the previous day.
        assert_eq!(
            datetime_string_at(utc_evening - 20 * 3600, -5 * 3600),
            "Mon Sep 14 21:30:00 2026"
        );
    }

    #[test]
    fn session_marker_clock_matches_message_timestamps_in_this_zone() {
        let secs = 1_789_511_400;
        let marker = datetime_string_at(secs, local_utc_offset_secs(secs));
        let line_stamp = crate::gui::helpers::epoch_time_formatted(secs, "long");
        // "[HH:MM:SS]" in the log line must be the marker's clock.
        let clock = line_stamp.trim_matches(|c| c == '[' || c == ']');
        assert!(
            marker.contains(&format!(" {clock} ")),
            "{marker} vs {line_stamp}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_pre_history_flush_still_returns_the_history_already_on_disk() {
        let (manager, dir) = test_manager("flush-failure-history");
        let network = "tls:irc.example:6697";
        manager.log_message(
            network,
            "#room",
            &msg("[09:30]", "alice", "older line one", false, false),
        );
        manager.log_message(
            network,
            "#room",
            &msg("[09:31]", "bob", "older line two", false, false),
        );
        manager.flush_all();

        // The disk is now full: the writer for this log holds pending bytes it
        // cannot flush. Reading the file needs no free space (#319).
        let path = manager.log_path(network, "#room");
        let identity = same_file::Handle::from_path(&path).unwrap();
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let mut writer = std::io::BufWriter::new(full);
        writeln!(writer, "pending line that cannot be flushed").unwrap();
        manager.writers.borrow_mut().insert(
            path.clone(),
            CachedWriter {
                writer,
                identity,
                last_used: std::time::Instant::now(),
                generation: "fixture".into(),
                logical_offset: 0,
            },
        );

        let history = manager.load_history_with_legacy(network, network, "#room", 10, false);

        let contents: Vec<&str> = history.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, ["older line one", "older line two"]);
        // The broken writer is still evicted so the next write reopens.
        assert!(!manager.writers.borrow().contains_key(&path));
        drop(manager);
        fs::remove_dir_all(dir).expect("remove temporary log directory");
    }
    #[test]
    fn archive_spans_follow_buffered_lines_and_rotation_without_content_deduplication() {
        let (manager, dir) = test_manager("archive-spans");
        let network = "tls:irc.example:6697";
        let row = msg("[12:00]", "alice", "repeat", false, false);
        let first = manager.log_message(network, "#room", &row).unwrap();
        let second = manager.log_message(network, "#room", &row).unwrap();
        assert_eq!(first.offset, 0);
        assert_eq!(second.offset, first.len);
        assert_eq!(first.digest, second.digest);
        manager.flush_all();
        let path = PathBuf::from(&first.path);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(line_digest(&bytes[..first.len as usize]), first.digest);
        let rotated = path.with_extension("old");
        fs::rename(&path, &rotated).unwrap();
        fs::write(&path, b"").unwrap();
        let third = manager.log_message(network, "#room", &row).unwrap();
        assert_eq!(third.offset, 0);
        assert_ne!(third.generation, first.generation);
        manager.flush_all();
        drop(manager);
        fs::remove_dir_all(dir).unwrap();
    }
}
