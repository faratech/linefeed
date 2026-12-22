//! Durable transactions for one canonical executable. Backups stay until a
//! healthy GUI launch; journal recovery inspects bytes, not just phase labels.
use super::platform;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    time::{Duration, Instant},
};

pub const MAX_BINARY: u64 = 128 * 1024 * 1024;
/// The same bound applies before publishing update state and when reading it.
pub(super) const MAX_JSON_STATE: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Paths {
    pub target: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    pub fn discover() -> io::Result<Self> {
        let target = fs::canonicalize(std::env::current_exe()?)?;
        let key = hex(&Sha256::digest(target.to_string_lossy().as_bytes()));
        let base = dirs::data_local_dir()
            .ok_or_else(|| io::Error::other("No user data directory"))?
            .join("linefeed");
        fs::create_dir_all(&base)?;
        let updates = base.join("updates");
        ensure_private_dir(&updates)?;
        let state = updates.join(&key[..24]);
        ensure_private_dir(&state)?;
        Ok(Self { target, state })
    }
    pub fn journal(&self) -> PathBuf {
        self.state.join("transaction.json")
    }
    pub fn run_lock(&self) -> io::Result<File> {
        lock_file(&self.state.join("running.lock"))
    }
    pub fn transaction_lock(&self) -> io::Result<File> {
        lock_file(&self.state.join("transaction.lock"))
    }
}

/// How private an updater directory must be on Unix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirPolicy {
    /// The per-user state directories: owner-only, always.
    Private,
    /// The staging directory beside the executable, which may sit on a
    /// filesystem that ignores chmod (vfat, exFAT, ntfs3, 9p, drvfs) and
    /// reports a fixed mode.
    Staging,
}

/// Whether a staging directory's mode is acceptable. `before` is the mode it
/// reported; `chmod` and `after` are the result of asking for 0700 and the
/// mode seen after that. Anyone-writable is refused outright: that is what
/// would let another account swap the binary. Read/execute bits for others
/// are tolerated only when the filesystem demonstrably ignores chmod (the
/// call is refused as unsupported, or succeeds and changes nothing). A
/// directory that is not ours is never acceptable.
#[cfg(unix)]
fn staging_mode_acceptable(
    owned_by_us: bool,
    before: u32,
    chmod: Result<(), io::ErrorKind>,
    after: Option<u32>,
) -> bool {
    if !owned_by_us || before & 0o022 != 0 {
        return false;
    }
    if before & 0o077 == 0 {
        return true;
    }
    match after {
        Some(mode) if mode & 0o022 != 0 => false,
        Some(mode) if mode & 0o077 == 0 => true,
        Some(_) => matches!(
            chmod,
            Ok(())
                | Err(io::ErrorKind::PermissionDenied
                    | io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput)
        ),
        None => false,
    }
}

pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    ensure_dir(path, DirPolicy::Private)
}

/// The staging directory next to the executable. Same checks as
/// `ensure_private_dir`, except for the mode on filesystems without chmod.
fn ensure_staging_dir(path: &Path) -> io::Result<()> {
    ensure_dir(path, DirPolicy::Staging)
}

fn ensure_dir(path: &Path, policy: DirPolicy) -> io::Result<()> {
    #[cfg(not(unix))]
    let _ = policy;
    match platform::private_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(io::Error::other(
                    "Update directory must be a real directory",
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(io::Error::other(
                        "Update directory cannot be a reparse point",
                    ));
                }
                // Repair directories created with the pre-0.1.3 OWNER RIGHTS
                // ACL. A non-elevated run cannot rewrite an Administrators-
                // owned directory, so say how to recover instead of failing
                // later with a bare "Access is denied".
                if let Err(e) = platform::secure_existing_dir(path) {
                    if e.kind() == io::ErrorKind::PermissionDenied {
                        return Err(io::Error::new(
                            e.kind(),
                            format!(
                                "Linefeed's update data at {} was created by a run as \
                                 administrator. Run Linefeed once as administrator to \
                                 repair it, or delete that folder.",
                                path.display()
                            ),
                        ));
                    }
                    tracing::warn!("Could not re-secure {}: {e}", path.display());
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let not_private =
                    || io::Error::other("Update directory is not private to this user");
                let owned_by_us = meta.uid() == unsafe { libc::geteuid() };
                if !owned_by_us {
                    return Err(not_private());
                }
                let before = meta.permissions().mode();
                if policy == DirPolicy::Private {
                    if before & 0o077 != 0 {
                        return Err(not_private());
                    }
                } else {
                    // Only a mode that is open to others for reading is worth
                    // probing: try to close it, and see whether that took.
                    let (chmod, after) = if before & 0o022 == 0 && before & 0o077 != 0 {
                        (
                            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                                .map_err(|e| e.kind()),
                            fs::symlink_metadata(path)
                                .ok()
                                .map(|meta| meta.permissions().mode()),
                        )
                    } else {
                        (Ok(()), Some(before))
                    };
                    if !staging_mode_acceptable(owned_by_us, before, chmod, after) {
                        if before & 0o022 != 0 {
                            return Err(io::Error::other(
                                "Update deferred: the staging directory next to the \
                                 program can be written to by other users",
                            ));
                        }
                        return Err(not_private());
                    }
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn nonce() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(hex(&bytes))
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn hash(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() > MAX_BINARY {
        return Err(io::Error::other("Executable exceeds update size limit"));
    }
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    Ok(hex(&digest.finalize()))
}

/// Re-verify the staged candidate immediately before it is trusted again.
/// The probe can run for up to 30s, so bytes checked before it may have been
/// swapped by the time replacement happens (issue #198). The bytes are pinned
/// by hash and already passed a strict check at download time, so a machine
/// that is offline at exit or install time must not defer the update just
/// because revocation data is unreachable (#273).
fn verify_candidate(tx: &Transaction) -> io::Result<()> {
    if hash(&tx.candidate())? != tx.new_hash {
        return Err(io::Error::other("Update bytes changed"));
    }
    platform::verify_signature(&tx.candidate(), platform::Revocation::TolerateUnavailable)
}

/// Erase the credential-bearing session snapshot and restart intent when an
/// armed/prepared transaction is abandoned or downgraded (issue #200).
fn scrub_session_snapshot(tx: &mut Transaction) {
    tx.restart = false;
    let _ = fs::remove_file(tx.snapshot());
}

pub fn new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
fn lock_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_JSON_STATE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_JSON_STATE {
        return Err(io::Error::other("Update state exceeds limit"));
    }
    serde_json::from_slice(&bytes).map_err(|_| io::Error::other("Invalid update state"))
}
/// Bound the encoded bytes, including JSON escapes, without first allocating
/// an arbitrarily large serialization of the user's drafts.
fn json_bytes(value: &impl Serialize) -> io::Result<Vec<u8>> {
    struct LimitedJson(Vec<u8>);
    impl Write for LimitedJson {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_JSON_STATE - self.0.len() {
                return Err(io::Error::other("Update state exceeds the 4 MiB limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = LimitedJson(Vec::new());
    serde_json::to_writer(&mut buffer, value).map_err(io::Error::other)?;
    Ok(buffer.0)
}

fn snapshot_bytes(snapshot: &crate::gui::UpdateSession) -> io::Result<Vec<u8>> {
    json_bytes(snapshot).map_err(|error| {
        io::Error::other(format!(
            "Cannot restart to update: the session snapshot exceeds the 4 MiB limit. \
             Save your unsent drafts elsewhere, shorten the input text, and try again. {error}"
        ))
    })
}

pub(super) fn validate_snapshot(snapshot: &crate::gui::UpdateSession) -> io::Result<()> {
    snapshot_bytes(snapshot).map(|_| ())
}

pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = json_bytes(value)?;
    write_json_bytes(path, &bytes)
}

fn write_json_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // The state directory is the updater's own, and an interrupted write of
    // an attempt's session snapshot leaves its credentials behind.
    if let Some(parent) = path.parent() {
        crate::persistence::remove_stale_temporaries(parent, "");
    }
    let tmp = path.with_extension(format!("{}.tmp", nonce()?));
    let result = (|| {
        let mut file = new_file(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        platform::sync_dir(path.parent().unwrap())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Phase {
    Staged,
    Prepared,
    Replaced,
    Healthy,
    RolledBack,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Transaction {
    pub paths: Paths,
    pub attempt: String,
    pub directory: PathBuf,
    pub version: String,
    pub old_hash: String,
    pub new_hash: String,
    pub phase: Phase,
    pub restart: bool,
    pub working_directory: PathBuf,
}
impl Transaction {
    pub fn candidate(&self) -> PathBuf {
        self.directory.join(if cfg!(windows) {
            "candidate.exe"
        } else {
            "candidate"
        })
    }
    pub fn backup(&self) -> PathBuf {
        self.directory.join("backup")
    }
    pub fn helper(&self) -> PathBuf {
        self.directory.join(if cfg!(windows) {
            "helper.exe"
        } else {
            "helper"
        })
    }
    pub fn snapshot(&self) -> PathBuf {
        self.paths
            .state
            .join(format!("{}.session.json", self.attempt))
    }
    pub fn save(&self) -> io::Result<()> {
        write_json(&self.paths.journal(), self)
    }
    /// Whether the attempt and staging directory are the ones this installation
    /// would have created. Anything derived from them is only safe to delete
    /// when this holds.
    fn validate_paths(&self) -> io::Result<()> {
        if self.attempt.len() != 32
            || !self.attempt.bytes().all(|b| b.is_ascii_hexdigit())
            || self.directory
                != self
                    .paths
                    .target
                    .parent()
                    .ok_or_else(|| io::Error::other("Invalid target"))?
                    .join(format!(".linefeed-update-{}", self.attempt))
        {
            return Err(io::Error::other("Invalid update transaction paths"));
        }
        Ok(())
    }
    pub fn validate(&self) -> io::Result<()> {
        self.validate_paths()?;
        ensure_staging_dir(&self.directory)?;
        if hash(&self.helper())? != self.old_hash {
            return Err(io::Error::other("Update helper changed"));
        }
        Ok(())
    }
}

/// Named inside every staging directory: records which installation owns it
/// and, while locked, that a live download is still using it.
const CLAIM: &str = "owner.lock";

/// Create a staging directory and claim it. The returned file keeps the claim
/// locked until dropped, so a download killed by an exit or crash can later be
/// told apart from one still in progress (#270). Where the filesystem cannot
/// lock, the directory stays unclaimed and is never swept.
pub fn stage_directory(paths: &Paths) -> io::Result<(String, PathBuf, File)> {
    let attempt = nonce()?;
    let directory = paths
        .target
        .parent()
        .ok_or_else(|| io::Error::other("Invalid executable location"))?
        .join(format!(".linefeed-update-{attempt}"));
    platform::private_dir(&directory).map_err(|_| {
        io::Error::other("Cannot update this location; download the release manually")
    })?;
    let claim = claim_directory(&directory, &paths.state, File::lock).inspect_err(|_| {
        let _ = fs::remove_dir_all(&directory);
    })?;
    Ok((attempt, directory, claim))
}

/// Lock the claim, then record `owner` in it. A sweep that landed between the
/// two steps the other way round would see this installation's owner on an
/// unlocked claim and delete a live download. The directory sits beside the
/// executable, which may be on NFS/SMB/FUSE/FAT where locking fails
/// (ENOLCK/ENOTSUP): the download then proceeds with the directory left
/// unclaimed, which no sweep ever removes - the safe direction.
fn claim_directory(
    directory: &Path,
    owner: &Path,
    lock: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<File> {
    let mut claim = new_file(&directory.join(CLAIM))?;
    match lock(&claim) {
        Ok(()) => claim.write_all(owner.to_string_lossy().as_bytes())?,
        Err(e) => tracing::warn!("Cannot lock update staging; it will not be reclaimed: {e}"),
    }
    Ok(claim)
}

/// Remove staging directories that downloads abandoned when the app exited or
/// crashed mid-download (#270). Only a directory carrying this installation's
/// claim with nothing holding its lock qualifies: the journal's own directory,
/// other installations' directories beside the same executable folder, and
/// directories from releases that predate claims are never touched. A damaged
/// journal skips the sweep because a directory may hold the only recovery copy.
fn sweep_orphans(paths: &Paths) {
    let keep = if paths.journal().exists() {
        match read_json::<Transaction>(&paths.journal()) {
            Ok(tx) => Some(tx.directory),
            Err(_) => return,
        }
    } else {
        None
    };
    let Some(Ok(entries)) = paths.target.parent().map(fs::read_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let attempt = name
            .to_str()
            .and_then(|name| name.strip_prefix(".linefeed-update-"));
        let is_nonce = |v: &str| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit());
        let is_staging = attempt.is_some_and(is_nonce);
        // What is left of a directory whose deletion was interrupted.
        let is_tombstone = attempt
            .and_then(|v| v.strip_suffix(TOMBSTONE))
            .is_some_and(is_nonce);
        // file_type() does not follow links, so a link is never swept.
        let is_directory = entry.file_type().is_ok_and(|t| t.is_dir());
        let path = entry.path();
        if is_directory && is_tombstone {
            // Only a directory found abandoned (or reset by the user) is ever
            // renamed to one, and `remove_tombstone` deletes its claim last, so
            // the claim is still there to prove that this one is ours. A name
            // alone proves nothing (#326).
            if abandoned(paths, &path) {
                remove_tombstone(&path);
            } else {
                // The leftover of a removal that finished the claim but not
                // the directory. Non-recursive: it only ever removes an empty
                // directory, which needs no proof of ownership.
                let _ = fs::remove_dir(&path);
            }
        } else if is_directory
            && is_staging
            && keep.as_ref() != Some(&path)
            && abandoned(paths, &path)
        {
            reap(&path);
        }
    }
}

const TOMBSTONE: &str = ".deleting";

/// Delete a directory that was found abandoned. The rename comes first and is
/// atomic: a crash while deleting a large download would otherwise leave a
/// remainder under the staging name, where nothing says it is abandoned. The
/// tombstone name is swept on its own, while the claim inside still proves it
/// is ours. Returns false if the rename failed (e.g. a running helper on
/// Windows) and the directory is left intact.
fn reap(directory: &Path) -> bool {
    let mut tombstone = directory.as_os_str().to_owned();
    tombstone.push(TOMBSTONE);
    let tombstone = PathBuf::from(tombstone);
    if fs::rename(directory, &tombstone).is_err() {
        return false;
    }
    remove_tombstone(&tombstone);
    true
}

/// Delete a tombstone's contents, then its claim, then the directory. The claim
/// goes last, and only once everything else is gone, so a deletion interrupted
/// or failing anywhere still leaves the proof of ownership a later sweep needs
/// to finish the job (#326).
fn remove_tombstone(tombstone: &Path) {
    remove_tombstone_with(tombstone, |path| {
        fs::remove_file(path).or_else(|_| fs::remove_dir_all(path))
    });
}

fn remove_tombstone_with(tombstone: &Path, remove: impl Fn(&Path) -> io::Result<()>) {
    let Ok(entries) = fs::read_dir(tombstone) else {
        return;
    };
    let mut emptied = true;
    for entry in entries {
        match entry {
            Ok(entry) if entry.file_name() == CLAIM => {}
            Ok(entry) => emptied &= remove(&entry.path()).is_ok(),
            Err(_) => emptied = false,
        }
    }
    if !emptied {
        return;
    }
    // A directory from a release that predates claims has none to remove.
    let claim_gone = match remove(&tombstone.join(CLAIM)) {
        Ok(()) => true,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    };
    if claim_gone {
        let _ = fs::remove_dir(tombstone);
    }
}

/// Whether `directory` carries this installation's claim and no live download
/// holds it. The claim is released before the caller removes the directory.
fn abandoned(paths: &Paths, directory: &Path) -> bool {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let Ok(mut claim) = options.open(directory.join(CLAIM)) else {
        return false;
    };
    let mut owner = String::new();
    claim.try_lock().is_ok()
        && claim.read_to_string(&mut owner).is_ok()
        && owner == paths.state.to_string_lossy()
}
pub fn executable_copy(source: &Path, destination: &Path) -> io::Result<()> {
    let mut from = File::open(source)?;
    let mut to = new_file(destination)?;
    io::copy(&mut from, &mut to)?;
    to.set_permissions(from.metadata()?.permissions())?;
    to.sync_all()
}

// Held by main until process exit. Helpers acquire an exclusive lock only
// after all running instances have released their shared locks.
pub struct Startup {
    /// None when the updater could not initialize (see `update_error`).
    pub paths: Option<Paths>,
    /// The shared run lock, held for the life of the process. Also taken
    /// (best effort) when the updater could not initialize.
    pub running: Option<File>,
    pub acknowledgment: Option<Transaction>,
    pub snapshot: Option<crate::gui::UpdateSession>,
    pub update_error: Option<String>,
}

/// How long a normal launch waits for another instance's update work before
/// opening degraded. Nothing is shown until startup returns, so this stays
/// short; a helper can hold the lock far longer.
const STARTUP_LOCK_WAIT: Duration = Duration::from_secs(5);

pub fn startup(supervised: Option<(PathBuf, String)>) -> io::Result<Startup> {
    startup_with(Paths::discover(), supervised, STARTUP_LOCK_WAIT)
}

/// A normal launch must open the app even when the updater cannot start
/// (unusable update directory, lock contention): disable installation and say
/// why in About. A supervised update launch still fails closed so the helper
/// rolls back (#272).
fn startup_with(
    discovered: io::Result<Paths>,
    supervised: Option<(PathBuf, String)>,
    lock_wait: Duration,
) -> io::Result<Startup> {
    let degraded = |error: io::Error, running: Option<File>| Startup {
        paths: None,
        running,
        acknowledgment: None,
        snapshot: None,
        update_error: Some(format!(
            "The updater could not start: {error}. Download a release manually."
        )),
    };
    let paths = match discovered {
        Ok(paths) => paths,
        Err(error) if supervised.is_none() => return Ok(degraded(error, None)),
        Err(error) => return Err(error),
    };
    match start_updater(paths.clone(), supervised.as_ref(), lock_wait) {
        // Even without a working updater this instance must not have its
        // executable replaced under it by another instance's helper, so still
        // take the shared run lock if that is possible without a long wait.
        Err(error) if supervised.is_none() => {
            let running = paths.run_lock().ok().filter(|running| {
                timed_lock(running, true, lock_wait.min(Duration::from_secs(1))).is_ok()
            });
            Ok(degraded(error, running))
        }
        result => result,
    }
}

fn start_updater(
    paths: Paths,
    supervised: Option<&(PathBuf, String)>,
    lock_wait: Duration,
) -> io::Result<Startup> {
    let lock = paths.transaction_lock()?;
    if supervised.is_none() {
        timed_lock(&lock, false, lock_wait)?;
    }
    let (acknowledgment, snapshot, update_error) = match recover_startup(&paths, supervised) {
        Ok((acknowledgment, snapshot)) => (acknowledgment, snapshot, None),
        // A manually replaced executable or damaged journal must not strand a
        // working app. Preserve all recovery files and disable installation.
        Err(error) if supervised.is_none() => (
            None,
            None,
            Some(format!(
                "Update recovery needs attention: {error}. Download a release manually."
            )),
        ),
        Err(error) => return Err(error),
    };
    if update_error.is_none() && supervised.is_none() {
        sweep_orphans(&paths);
    }
    let running = paths.run_lock()?;
    running.lock_shared()?;
    drop(lock);
    Ok(Startup {
        paths: Some(paths),
        running: Some(running),
        acknowledgment,
        snapshot,
        update_error,
    })
}

fn recover_startup(
    paths: &Paths,
    supervised: Option<&(PathBuf, String)>,
) -> io::Result<(Option<Transaction>, Option<crate::gui::UpdateSession>)> {
    let mut acknowledgment = None;
    let mut snapshot = None;
    if paths.journal().exists() {
        let mut tx: Transaction = read_json(&paths.journal())?;
        if tx.paths.target != paths.target || tx.paths.state != paths.state {
            // A moved or copied profile or data directory leaves a journal for
            // paths this installation cannot vouch for. When nothing in it
            // needs recovering it is stale, not damaged (#238).
            if supervised.is_none() && !matches!(tx.phase, Phase::Prepared | Phase::Replaced) {
                discard_foreign(paths, &tx)?;
                return Ok((None, None));
            }
            return Err(io::Error::other(
                "Update state belongs to another installation",
            ));
        }
        let own_hash = hash(&paths.target)?;
        let validation = tx.validate();
        // Staged, Healthy and RolledBack journals hold nothing to recover. One
        // that no longer names the installed executable (a manual or package-
        // manager upgrade) or whose staging is gone is stale, not damaged:
        // discard it instead of failing every launch (#238). Prepared and
        // Replaced journals may hold the only copy of the old executable, so
        // they keep failing closed below.
        if supervised.is_none()
            && !matches!(tx.phase, Phase::Prepared | Phase::Replaced)
            && (validation.is_err() || !names_installed(&tx, &own_hash))
        {
            discard_stale(paths, &tx)?;
            return Ok((None, None));
        }
        validation?;
        if let Some((journal, token)) = supervised {
            if *journal != paths.journal()
                || *token != tx.attempt
                || !matches!(tx.phase, Phase::Replaced | Phase::RolledBack)
                || own_hash
                    != *if tx.phase == Phase::RolledBack {
                        &tx.old_hash
                    } else {
                        &tx.new_hash
                    }
            {
                return Err(io::Error::other("Invalid supervised update launch"));
            }
        } else {
            if tx.phase == Phase::Replaced
                && tx.directory.join(ROLLBACK_MARKER).exists()
                && own_hash == tx.new_hash
            {
                finish_rollback(&mut tx)?;
                // Restored into this session below; a copy left on disk would
                // be restored a second time by the previous version.
                if tx.restart && tx.snapshot().exists() {
                    let snapshot = read_json(&tx.snapshot())?;
                    let _ = fs::remove_file(tx.snapshot());
                    return Ok((Some(tx), Some(snapshot)));
                }
            }
            // Recover an interrupted replacement before opening the GUI.
            reconcile(&mut tx)?;
            if tx.phase == Phase::Staged && (tx.restart || tx.snapshot().exists()) {
                scrub_session_snapshot(&mut tx);
                tx.save()?;
            }
        }
        if tx.restart
            && matches!(tx.phase, Phase::Replaced | Phase::RolledBack)
            && tx.snapshot().exists()
        {
            snapshot = Some(read_json(&tx.snapshot())?);
        }
        if matches!(tx.phase, Phase::Replaced | Phase::RolledBack) {
            acknowledgment = Some(tx);
        }
    } else if supervised.is_some() {
        return Err(io::Error::other("Missing update transaction"));
    }
    Ok((acknowledgment, snapshot))
}

/// Whether a journal in a non-recovery phase still describes the installed
/// executable.
fn names_installed(tx: &Transaction, installed: &str) -> bool {
    match tx.phase {
        Phase::Healthy => installed == tx.old_hash || installed == tx.new_hash,
        _ => installed == tx.old_hash,
    }
}

/// Drop a stale journal with its session snapshot and staging directory. Both
/// are derived from the journal, so they are only touched when the journal
/// names the paths this installation would have created. Directory removal is
/// best effort, as for a Healthy journal: Windows cannot delete a running
/// helper, and a leftover directory is collected on a later launch.
fn discard_stale(paths: &Paths, tx: &Transaction) -> io::Result<()> {
    if tx.validate_paths().is_ok() {
        let _ = fs::remove_file(tx.snapshot());
        let _ = fs::remove_dir_all(&tx.directory);
    }
    fs::remove_file(paths.journal())
}

/// Drop a spent journal recorded for other paths. Nothing it names can be
/// vouched for, so only the journal file goes, plus the snapshot of that
/// attempt in this installation's own state directory. A staging directory it
/// points to is never touched.
fn discard_foreign(paths: &Paths, tx: &Transaction) -> io::Result<()> {
    remove_own_snapshot(paths, &tx.attempt);
    fs::remove_file(paths.journal())
}

/// Remove the session snapshot of `attempt` from this installation's state
/// directory. The attempt comes from a file, so it must be a bare nonce.
fn remove_own_snapshot(paths: &Paths, attempt: &str) {
    if attempt.len() == 32 && attempt.bytes().all(|b| b.is_ascii_hexdigit()) {
        let _ = fs::remove_file(paths.state.join(format!("{attempt}.session.json")));
    }
}

/// The user's explicit way out of a recovery error. A journal that fails
/// closed (a Prepared or Replaced one that matches neither executable, or one
/// that cannot be read) is never cleared automatically, because it may hold the
/// only copy of the old executable. Once the user has installed a release
/// themselves, this discards it so the updater can start again on the next
/// launch (#238). Only a journal recorded for this installation vouches for its
/// staging directory, and that is removed only if it is a real directory at
/// the path this installation would have created: an unreadable or foreign
/// journal costs just its own file.
pub fn reset_recovery(paths: &Paths) -> io::Result<()> {
    reset_recovery_within(paths, Duration::from_secs(5))
}

fn reset_recovery_within(paths: &Paths, wait: Duration) -> io::Result<()> {
    let lock = paths.transaction_lock()?;
    timed_lock(&lock, false, wait)?;
    match read_json::<Transaction>(&paths.journal()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {}
        Ok(tx) => {
            let ours = tx.paths.target == paths.target && tx.paths.state == paths.state;
            if ours && tx.validate_paths().is_ok() {
                let _ = fs::remove_file(tx.snapshot());
                if is_real_dir(&tx.directory) && !reap(&tx.directory) {
                    let _ = fs::remove_dir_all(&tx.directory);
                }
            } else {
                remove_own_snapshot(paths, &tx.attempt);
            }
        }
    }
    match fs::remove_file(paths.journal()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A real directory, not a link or reparse point that leads somewhere else.
fn is_real_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir() && !meta.file_type().is_symlink()
}

pub fn timed_lock(file: &File, shared: bool, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let result = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match result {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "another Linefeed instance is busy updating",
                ));
            }
            Err(e) => return Err(io::Error::other(e)),
        }
    }
}

fn reconcile(tx: &mut Transaction) -> io::Result<()> {
    let target = hash(&tx.paths.target).ok();
    if target.as_deref() == Some(&tx.new_hash) {
        if matches!(tx.phase, Phase::Prepared | Phase::Replaced) {
            tx.phase = Phase::Replaced;
            tx.save()?;
        }
        return Ok(());
    }
    if target.as_deref() == Some(&tx.old_hash) {
        if matches!(tx.phase, Phase::Prepared | Phase::Replaced) {
            // A parent crash before the graceful-exit marker preserves a
            // completely staged candidate for the next actual exit.
            let downgraded = tx.phase == Phase::Prepared
                && !tx.backup().exists()
                && hash(&tx.candidate()).ok().as_deref() == Some(&tx.new_hash);
            tx.phase = if downgraded {
                Phase::Staged
            } else {
                Phase::RolledBack
            };
            if downgraded {
                scrub_session_snapshot(tx);
            }
            tx.save()?;
        }
        return Ok(());
    }
    // Never replace a newer installation that does not match this attempt.
    if target.is_some() {
        return Err(io::Error::other("Executable changed outside this update"));
    }
    if hash(&tx.backup()).ok().as_deref() != Some(&tx.old_hash) {
        return Err(io::Error::other("Update recovery backup is unavailable"));
    }
    fs::rename(tx.backup(), &tx.paths.target)?;
    platform::sync_dir(tx.paths.target.parent().unwrap())?;
    tx.phase = Phase::RolledBack;
    tx.save()
}

pub fn acknowledge(tx: &Transaction) -> io::Result<()> {
    let expected = if tx.phase == Phase::RolledBack {
        &tx.old_hash
    } else {
        &tx.new_hash
    };
    if hash(&std::env::current_exe()?)? != *expected {
        return Err(io::Error::other("Startup executable does not match update"));
    }
    write_json(
        &tx.directory.join("healthy.json"),
        &(tx.attempt.clone(), expected.clone()),
    )
}

pub struct Armed {
    pub child: Child,
    pub input: ChildStdin,
}
impl Armed {
    pub fn commit(mut self) {
        // This line is sent only after run_native returned successfully. EOF
        // without it (a crash) leaves the old installation untouched.
        let _ = self.input.write_all(b"apply\n");
        drop(self.input);
        // Reap the helper without blocking normal application shutdown.
        std::thread::spawn(move || {
            let _ = self.child.wait();
        });
    }
}

pub fn arm(mut tx: Transaction, snapshot: Option<&crate::gui::UpdateSession>) -> io::Result<Armed> {
    // Reject an unreadable handoff before changing restart intent, touching a
    // previous snapshot, or spawning the helper. Controller also checks this
    // before it asks the worker to prepare, so the current GUI stays running.
    let snapshot = snapshot.map(snapshot_bytes).transpose()?;
    let lock = tx.paths.transaction_lock()?;
    lock.try_lock().map_err(io::Error::other)?;
    let persisted: Transaction = read_json(&tx.paths.journal())?;
    if persisted.attempt != tx.attempt || persisted.phase != Phase::Staged {
        return Err(io::Error::other("Update is no longer ready"));
    }
    tx.validate()?;
    if hash(&tx.paths.target)? != tx.old_hash {
        return Err(io::Error::other("Update bytes changed"));
    }
    verify_candidate(&tx)?;
    tx.restart = snapshot.is_some();
    if let Some(snapshot) = snapshot {
        write_json_bytes(&tx.snapshot(), &snapshot)?;
    } else {
        // No restart was requested: drop any snapshot an abandoned arm left.
        let _ = fs::remove_file(tx.snapshot());
    }
    // Persist restart intent while still Staged. If spawning the helper fails,
    // the user can retry without leaving an orphaned Prepared transaction.
    tx.save()?;
    let _ = fs::remove_file(tx.directory.join("ready"));
    let mut command = Command::new(tx.helper());
    command
        .arg("--internal-update-helper")
        .arg(tx.paths.journal())
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    quiet(&mut command);
    let mut child = match spawn(&mut command) {
        Ok(child) => child,
        Err(error) => {
            scrub_session_snapshot(&mut tx);
            tx.phase = Phase::Staged;
            let _ = tx.save();
            return Err(error);
        }
    };
    let Some(input) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        scrub_session_snapshot(&mut tx);
        tx.phase = Phase::Staged;
        let _ = tx.save();
        return Err(io::Error::other("No helper input"));
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tx.directory.join("ready").exists() {
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            scrub_session_snapshot(&mut tx);
            tx.phase = Phase::Staged;
            tx.save()?;
            return Err(io::Error::other("Update helper could not start"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Re-hash after the helper-ready wait: bytes verified above could have
    // been swapped while the helper was starting (issue #198).
    if let Err(error) = verify_candidate(&tx) {
        let _ = child.kill();
        let _ = child.wait();
        scrub_session_snapshot(&mut tx);
        tx.phase = Phase::Staged;
        let _ = tx.save();
        return Err(error);
    }
    tx.phase = Phase::Prepared;
    tx.save()?;
    drop(lock);
    Ok(Armed { child, input })
}

/// `Command::spawn`, retrying briefly on ETXTBSY ("Text file busy"). An
/// executable written moments ago can still be open for writing in a child
/// that another thread forked and has not exec'd yet; that clears within
/// milliseconds.
fn spawn(command: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match command.spawn() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(unix))]
    command.spawn()
}

pub fn quiet(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn wait_child(child: &mut Child, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn early_mode() -> Option<io::Result<()>> {
    let args: Vec<_> = std::env::args_os().collect();
    match args.get(1)?.to_str()? {
        "--internal-update-probe" => Some((|| {
            if args.len() != 3 || args[2] != env!("CARGO_PKG_VERSION") {
                return Err(io::Error::other("Unexpected update version"));
            }
            Ok(())
        })()),
        "--internal-update-helper" => Some((|| {
            if args.len() != 4 {
                return Err(io::Error::other("Invalid helper arguments"));
            }
            let parent = args[3]
                .to_str()
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or_else(|| io::Error::other("Invalid parent process"))?;
            helper(Path::new(&args[2]), parent)
        })()),
        _ => None,
    }
}

pub fn supervised_args() -> io::Result<Option<(PathBuf, String)>> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|v| v == "--internal-update-launch") {
        if args.len() != 4 {
            return Err(io::Error::other("Invalid update launch arguments"));
        }
        return Ok(Some((
            PathBuf::from(&args[2]),
            args[3]
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid update token"))?
                .to_owned(),
        )));
    }
    Ok(None)
}

fn helper(journal: &Path, parent: u32) -> io::Result<()> {
    let mut tx: Transaction = read_json(journal)?;
    tx.validate()?;
    if journal != tx.paths.journal() || hash(&std::env::current_exe()?)? != tx.old_hash {
        return Err(io::Error::other("Invalid helper identity"));
    }
    #[cfg(windows)]
    let parent_handle = unsafe {
        windows::Win32::System::Threading::OpenProcess(
            windows::Win32::System::Threading::PROCESS_SYNCHRONIZE,
            false,
            parent,
        )
        .map_err(io::Error::other)?
    };
    #[cfg(not(windows))]
    let _ = parent;
    new_file(&tx.directory.join("ready"))?.sync_all()?;
    let mut input = Vec::new();
    io::stdin().take(16).read_to_end(&mut input)?;
    if input != b"apply\n" {
        return Ok(());
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::WaitForSingleObject,
        };
        let result = WaitForSingleObject(parent_handle, 30_000);
        let _ = CloseHandle(parent_handle);
        if result != WAIT_OBJECT_0 {
            return Err(io::Error::other("Parent did not exit"));
        }
    }
    let result = apply_transaction(&mut tx);
    if let Err(error) = &result {
        let _ = write_json(
            &tx.paths.state.join("result.json"),
            &format!("Update could not complete: {error}"),
        );
        relaunch_after_failure(&mut tx, journal)?;
    }
    result
}

/// A failure before replacement must reopen the old app when restart was
/// requested. All locks in apply_transaction have been released by now.
fn relaunch_after_failure(tx: &mut Transaction, journal: &Path) -> io::Result<()> {
    let recovery_lock = tx.paths.transaction_lock()?;
    timed_lock(&recovery_lock, false, Duration::from_secs(30))?;
    let latest: Option<Transaction> = read_json(journal).ok();
    if tx.restart
        && latest
            .as_ref()
            .is_some_and(|latest| latest.attempt == tx.attempt && latest.phase != Phase::Healthy)
        && hash(&tx.paths.target).ok().as_deref() == Some(&tx.old_hash)
    {
        tx.phase = Phase::RolledBack;
        tx.save()?;
        launch_fallback(tx)?;
    }
    Ok(())
}

/// Return an unreplaced transaction to Staged after the candidate failed
/// validation. When a restart was requested, keep that intent and its session
/// snapshot: `helper` reopens the old app with them (#239). Otherwise nothing
/// will consume the snapshot, so erase it (#200).
fn abandon_before_replace(tx: &mut Transaction) {
    if !tx.restart {
        scrub_session_snapshot(tx);
    }
    tx.phase = Phase::Staged;
}

fn apply_transaction(tx: &mut Transaction) -> io::Result<()> {
    apply_transaction_within(tx, Duration::from_secs(30))
}

fn apply_transaction_within(tx: &mut Transaction, running_wait: Duration) -> io::Result<()> {
    let transaction_lock = tx.paths.transaction_lock()?;
    timed_lock(&transaction_lock, false, Duration::from_secs(30))?;
    let running = tx.paths.run_lock()?;
    if timed_lock(&running, false, running_wait).is_err() {
        // The candidate is fine; it waits for the next exit. Relaunching the
        // old app would only get it marked Healthy and its staging deleted, and
        // on Windows the relaunch can exit at the single-instance mutex with the
        // snapshot still on disk. So no restart intent and no snapshot (#200).
        scrub_session_snapshot(tx);
        tx.phase = Phase::Staged;
        tx.save()?;
        return Err(io::Error::other(
            "Another instance is still running; update deferred",
        ));
    }
    let latest: Transaction = read_json(&tx.paths.journal())?;
    if latest.attempt != tx.attempt
        || latest.phase != Phase::Prepared
        || hash(&tx.paths.target)? != tx.old_hash
        || hash(&tx.candidate())? != tx.new_hash
    {
        return Err(io::Error::other("Update transaction changed"));
    }
    tx.phase = Phase::Prepared;
    platform::verify_signature(&tx.candidate(), platform::Revocation::TolerateUnavailable)?;
    // Check the embedded version and runtime dependencies before touching target.
    let mut probe = Command::new(tx.candidate());
    probe
        .arg("--internal-update-probe")
        .arg(&tx.version)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    quiet(&mut probe);
    if !wait_child(&mut spawn(&mut probe)?, Duration::from_secs(30))? {
        abandon_before_replace(tx);
        tx.save()?;
        write_json(&tx.paths.state.join("failed.json"), &tx.version)?;
        return Err(io::Error::other("Update validation failed"));
    }
    // The probe above may have run for 30s; re-hash (and re-verify the
    // Windows signature) immediately before replacement (issue #198).
    verify_candidate(tx)?;
    let (target, candidate, backup) = (tx.paths.target.clone(), tx.candidate(), tx.backup());
    let gave_up = retry_replacement(
        REPLACE_WINDOW,
        || {
            // A backup copy from an unsuccessful Unix attempt may exist.
            let _ = fs::remove_file(&backup);
            platform::replace(&target, &candidate, Some(&backup))
        },
        || {
            // ReplaceFileW can move the original to backup on failure.
            let target_hash = hash(&target).ok();
            if target_hash.as_deref() == Some(&tx.new_hash) {
                return Ok(AfterFailure::Settled);
            }
            if target_hash.as_deref() != Some(&tx.old_hash) {
                reconcile(tx)?;
            }
            Ok(if tx.phase == Phase::RolledBack {
                AfterFailure::GiveUp
            } else {
                AfterFailure::Retry
            })
        },
    )?;
    if let Some(e) = gave_up {
        if tx.phase != Phase::RolledBack {
            tx.phase = Phase::Staged;
            tx.save()?;
        }
        write_json(
            &tx.paths.state.join("result.json"),
            &format!("Update installation failed: {e}"),
        )?;
        if tx.restart {
            tx.phase = Phase::RolledBack;
            tx.save()?;
        }
        return Err(e);
    }
    tx.phase = Phase::Replaced;
    tx.save()?;
    // A failure an earlier attempt recorded (a deferral while another instance
    // ran, say) is stale now; the GUI started next must not report it (#324).
    // Taken only after the new phase is durable, so a crash before this point
    // keeps the message.
    let _ = fs::remove_file(tx.paths.state.join("result.json"));
    running.unlock()?;
    if tx.restart {
        let mut child = launch(tx).ok();
        let good = if let Some(child) = &mut child {
            wait_healthy(tx, child).unwrap_or(false)
        } else {
            false
        };
        if !good {
            if let Some(child) = &mut child {
                let _ = child.kill();
                let _ = child.wait();
            }
            timed_lock(&running, false, Duration::from_secs(30))?;
            rollback(tx)?;
            // The helper wrapper releases apply locks and relaunches the old
            // GUI once. Keeping fallback in one place prevents duplicate
            // launches when the old GUI also fails its startup acknowledgment.
            return Err(io::Error::other(
                "Update failed to start; the previous version was restored",
            ));
        } else {
            finish(tx)?;
        }
    } else {
        let mut probe = Command::new(&tx.paths.target);
        probe
            .arg("--internal-update-probe")
            .arg(&tx.version)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        quiet(&mut probe);
        let good = spawn(&mut probe)
            .and_then(|mut c| wait_child(&mut c, Duration::from_secs(30)))
            .unwrap_or(false);
        if !good {
            timed_lock(&running, false, Duration::from_secs(30))?;
            rollback(tx)?;
        }
    }
    Ok(())
}

fn launch(tx: &Transaction) -> io::Result<Child> {
    let mut command = Command::new(&tx.paths.target);
    command
        .arg("--internal-update-launch")
        .arg(tx.paths.journal())
        .arg(&tx.attempt)
        .current_dir(if tx.working_directory.is_dir() {
            &tx.working_directory
        } else {
            tx.paths.target.parent().unwrap()
        })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    quiet(&mut command);
    spawn(&mut command)
}
fn wait_healthy(tx: &Transaction, child: &mut Child) -> io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let expected = if tx.phase == Phase::RolledBack {
        &tx.old_hash
    } else {
        &tx.new_hash
    };
    loop {
        if let Ok((attempt, digest)) =
            read_json::<(String, String)>(&tx.directory.join("healthy.json"))
            && attempt == tx.attempt
            && digest == *expected
        {
            return Ok(true);
        }
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
/// How long the helper keeps trying to replace the executable. Antivirus and
/// indexers can hold a freshly written or just-run program open for a while,
/// failing a replacement that works moments later.
const REPLACE_WINDOW: Duration = Duration::from_secs(15);
/// The same for a rollback finished at startup: nothing is shown until startup
/// returns, and a failure is retried by the next launch.
const STARTUP_ROLLBACK_WINDOW: Duration = Duration::from_secs(2);

/// What a failed replacement attempt left behind.
enum AfterFailure {
    /// The wanted executable is in place after all.
    Settled,
    /// Another attempt may work.
    Retry,
    /// Retrying cannot help.
    GiveUp,
}

/// Run `replace` until it works or `window` has passed, letting `after_failure`
/// repair what a failed attempt left. Returns the last replacement error when
/// giving up; an error from `after_failure` ends the attempts at once.
fn retry_replacement(
    window: Duration,
    mut replace: impl FnMut() -> io::Result<()>,
    mut after_failure: impl FnMut() -> io::Result<AfterFailure>,
) -> io::Result<Option<io::Error>> {
    let deadline = Instant::now() + window;
    loop {
        let Err(error) = replace() else {
            return Ok(None);
        };
        match after_failure()? {
            AfterFailure::Settled => return Ok(None),
            AfterFailure::Retry if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            AfterFailure::Retry | AfterFailure::GiveUp => return Ok(Some(error)),
        }
    }
}

/// Present in the staging directory once a rollback has been decided, so that
/// one which could not finish is completed by a later start.
const ROLLBACK_MARKER: &str = "rollback";

fn replace_with_old(tx: &Transaction, target: &Path, backup: &Path) -> io::Result<()> {
    // Windows cannot delete a running image but can rename it, so give
    // ReplaceFileW somewhere to move the failed version. A rollback finished
    // at startup is replacing the very program that runs it.
    let failed = cfg!(windows).then(|| tx.directory.join("failed"));
    if let Some(failed) = &failed {
        let _ = fs::remove_file(failed);
    }
    platform::replace(target, backup, failed.as_deref())
}

fn rollback(tx: &mut Transaction) -> io::Result<()> {
    let files = tx.clone();
    rollback_with(tx, REPLACE_WINDOW, |target, backup| {
        replace_with_old(&files, target, backup)
    })
}

/// Put the previous executable back. The failed version is recorded before the
/// first attempt, so it is never installed again even if this cannot be done or
/// is interrupted, and the journal and backup stay for a later start to finish.
fn rollback_with(
    tx: &mut Transaction,
    window: Duration,
    mut replace: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let (target, backup) = (tx.paths.target.clone(), tx.backup());
    let changed = || io::Error::other("Rollback files changed");
    // A target that cannot be read at all may only be held open; one that
    // reads as something else is not ours to overwrite.
    let unexpected = |found: io::Result<String>| {
        found.is_ok_and(|found| found != tx.new_hash && found != tx.old_hash)
    };
    if hash(&target).is_ok_and(|found| found != tx.new_hash) || hash(&backup)? != tx.old_hash {
        return Err(changed());
    }
    let recorded = write_json(&tx.paths.state.join("failed.json"), &tx.version);
    // Best effort: without it only the automatic completion is lost.
    let _ = new_file(&tx.directory.join(ROLLBACK_MARKER));
    let gave_up = retry_replacement(
        window,
        || replace(&target, &backup),
        || {
            if unexpected(hash(&target)) {
                return Err(changed());
            }
            if hash(&target).ok().as_deref() == Some(&tx.old_hash) {
                return Ok(AfterFailure::Settled);
            }
            // ReplaceFileW can fail after moving the target away.
            if matches!(target.try_exists(), Ok(false)) && fs::rename(&backup, &target).is_ok() {
                return Ok(AfterFailure::Settled);
            }
            Ok(AfterFailure::Retry)
        },
    )?;
    if let Some(error) = gave_up {
        return Err(io::Error::other(format!(
            "the new version failed to start and the previous one could not be restored yet: \
             {error}. Start Linefeed again to finish restoring it"
        )));
    }
    platform::sync_dir(target.parent().unwrap())?;
    tx.phase = Phase::RolledBack;
    tx.save()?;
    write_json(
        &tx.paths.state.join("result.json"),
        &"Update failed to start; the previous version was restored",
    )?;
    recorded
}

/// Complete a rollback that the helper could not, before reconciliation can
/// take the still-installed failed version for a successful update. It fails
/// closed like other recovery errors, so the journal and backup survive for
/// the next start.
fn finish_rollback(tx: &mut Transaction) -> io::Result<()> {
    let running = tx.paths.run_lock()?;
    // Never replace the executable under another instance.
    timed_lock(&running, false, STARTUP_ROLLBACK_WINDOW)?;
    let files = tx.clone();
    rollback_with(tx, STARTUP_ROLLBACK_WINDOW, |target, backup| {
        replace_with_old(&files, target, backup)
    })?;
    write_json(
        &tx.paths.state.join("result.json"),
        &"The previous version has been restored because the update failed to start. \
          Restart Linefeed to use it.",
    )
}
fn launch_fallback(tx: &Transaction) -> io::Result<()> {
    let mut child = launch(tx)?;
    if wait_healthy(tx, &mut child)? {
        let mut tx = tx.clone();
        finish(&mut tx)?;
    }
    Ok(())
}
pub fn finish(tx: &mut Transaction) -> io::Result<()> {
    if tx.phase == Phase::Replaced
        && read_json::<String>(&tx.paths.state.join("failed.json"))
            .ok()
            .as_deref()
            == Some(&tx.version)
    {
        let _ = fs::remove_file(tx.paths.state.join("failed.json"));
    }
    let _ = fs::remove_file(tx.snapshot());
    tx.phase = Phase::Healthy;
    tx.save()?;
    let _ = fs::remove_file(tx.backup());
    // Windows cannot remove the helper while it is executing. The next normal
    // launch cleans the remaining directory after observing Healthy.
    Ok(())
}

pub fn confirm_startup(tx: &Transaction) -> io::Result<()> {
    acknowledge(tx)?;
    let lock = tx.paths.transaction_lock()?;
    if lock.try_lock().is_ok() {
        let latest: Transaction = read_json(&tx.paths.journal())?;
        if latest.attempt == tx.attempt
            && matches!(latest.phase, Phase::Replaced | Phase::RolledBack)
        {
            let mut latest = latest;
            finish(&mut latest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        tx: Transaction,
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("linefeed-update-test-{}", nonce().unwrap()));
            platform::private_dir(&root).unwrap();
            let paths = Paths {
                target: root.join("renamed app"),
                state: root.join("state"),
            };
            platform::private_dir(&paths.state).unwrap();
            fs::write(&paths.target, b"original executable").unwrap();
            let (attempt, directory, _claim) = stage_directory(&paths).unwrap();
            let tx = Transaction {
                paths,
                attempt,
                directory,
                version: "0.0.10".into(),
                old_hash: hex(&Sha256::digest(b"original executable")),
                new_hash: hex(&Sha256::digest(b"new executable")),
                phase: Phase::Staged,
                restart: false,
                working_directory: root.clone(),
            };
            fs::write(tx.candidate(), b"new executable").unwrap();
            fs::write(tx.helper(), b"original executable").unwrap();
            tx.save().unwrap();
            Self { tx, root }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn snapshot_with_size(size: usize) -> crate::gui::UpdateSession {
        let mut snapshot = crate::gui::UpdateSession::default();
        let overhead = serde_json::to_vec(&snapshot).unwrap().len();
        snapshot.set_input("x".repeat(size - overhead));
        assert_eq!(serde_json::to_vec(&snapshot).unwrap().len(), size);
        snapshot
    }

    #[test]
    fn writing_state_removes_stale_session_snapshot_temporaries() {
        let dir = std::env::temp_dir().join(format!("linefeed-state-{}", nonce().unwrap()));
        fs::create_dir(&dir).unwrap();
        let leftover = dir.join(format!("7.session.{}.tmp", nonce().unwrap()));
        fs::write(&leftover, b"{\"sasl_password\":\"hunter2\"}").unwrap();
        File::options()
            .write(true)
            .open(&leftover)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 3600))
            .unwrap();
        let fresh = dir.join(format!("8.session.{}.tmp", nonce().unwrap()));
        fs::write(&fresh, b"{}").unwrap();

        write_json(&dir.join("transaction.json"), &serde_json::json!({})).unwrap();

        assert!(
            !leftover.exists(),
            "a dead write's credentials stay on disk (#402)"
        );
        assert!(fresh.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_at_the_state_limit_round_trips_without_truncation() {
        let fixture = Fixture::new();
        let snapshot = snapshot_with_size(MAX_JSON_STATE);
        let bytes = snapshot_bytes(&snapshot).unwrap();
        assert_eq!(bytes.len(), MAX_JSON_STATE);
        write_json(&fixture.tx.snapshot(), &snapshot).unwrap();
        let restored: crate::gui::UpdateSession = read_json(&fixture.tx.snapshot()).unwrap();
        assert_eq!(restored.input(), snapshot.input());
    }

    #[test]
    fn oversized_state_is_rejected_before_publishing_or_replacing_a_file() {
        let fixture = Fixture::new();
        let path = fixture.tx.snapshot();
        write_json(&path, &crate::gui::UpdateSession::default()).unwrap();
        let original = fs::read(&path).unwrap();
        let files_before = fs::read_dir(&fixture.tx.paths.state).unwrap().count();
        let snapshot = snapshot_with_size(MAX_JSON_STATE + 1);
        assert!(snapshot_bytes(&snapshot).is_err());
        assert!(write_json(&path, &snapshot).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            fs::read_dir(&fixture.tx.paths.state).unwrap().count(),
            files_before
        );
    }

    #[test]
    fn snapshot_limit_counts_json_escapes_and_every_window_draft() {
        let mut snapshot = crate::gui::UpdateSession::default();
        // The plain text fits easily, but control characters cost six JSON
        // bytes each and occur in both the selected and per-window drafts.
        let draft = "\0".repeat(MAX_JSON_STATE / 10);
        snapshot.set_input(draft.clone());
        snapshot.set_drafts(vec![(None, draft)]);
        assert!(snapshot_bytes(&snapshot).is_err());

        snapshot.set_input("selected draft".into());
        snapshot.set_drafts(vec![
            (None, "selected draft".into()),
            (Some("#room".into()), "  other draft\t\0".into()),
        ]);
        let encoded = snapshot_bytes(&snapshot).unwrap();
        let mut restored: crate::gui::UpdateSession = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.input(), snapshot.input());
        assert_eq!(restored.take_drafts(), snapshot.take_drafts());
    }

    #[test]
    fn arming_an_oversized_snapshot_keeps_the_stage_and_previous_snapshot() {
        let fixture = Fixture::new();
        write_json(
            &fixture.tx.snapshot(),
            &crate::gui::UpdateSession::default(),
        )
        .unwrap();
        let original_snapshot = fs::read(fixture.tx.snapshot()).unwrap();
        let original_journal = fs::read(fixture.tx.paths.journal()).unwrap();
        let snapshot = snapshot_with_size(MAX_JSON_STATE + 1);
        // Hold the transaction lock to prove validation precedes even that
        // operation; this must return the actionable size error on Windows too,
        // where the fixture executable would fail signature verification.
        let lock = fixture.tx.paths.transaction_lock().unwrap();
        lock.lock().unwrap();
        let error = arm(fixture.tx.clone(), Some(&snapshot)).err().unwrap();
        assert!(error.to_string().contains("Save your unsent drafts"));
        assert_eq!(fs::read(fixture.tx.snapshot()).unwrap(), original_snapshot);
        assert_eq!(
            fs::read(fixture.tx.paths.journal()).unwrap(),
            original_journal
        );
        assert!(!fixture.tx.directory.join("ready").exists());
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        assert_eq!(hash(&fixture.tx.candidate()).unwrap(), fixture.tx.new_hash);
        drop(lock);
        fixture.tx.validate().unwrap();
        let journal: Transaction = read_json(&fixture.tx.paths.journal()).unwrap();
        assert!(journal.phase == Phase::Staged);
        assert!(!journal.restart);
    }

    #[test]
    fn replacement_keeps_complete_old_backup_and_complete_new_target() {
        let fixture = Fixture::new();
        let tx = &fixture.tx;
        platform::replace(&tx.paths.target, &tx.candidate(), Some(&tx.backup())).unwrap();
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.new_hash);
        assert_eq!(hash(&tx.backup()).unwrap(), tx.old_hash);
        assert!(!tx.candidate().exists());
    }
    #[test]
    fn interruption_before_apply_leaves_staged_candidate() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        tx.phase = Phase::Prepared;
        tx.save().unwrap();
        reconcile(tx).unwrap();
        assert!(tx.phase == Phase::Staged);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
        assert_eq!(hash(&tx.candidate()).unwrap(), tx.new_hash);
    }
    #[test]
    fn downgrade_to_staged_scrubs_session_snapshot() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        tx.phase = Phase::Prepared;
        tx.restart = true;
        tx.save().unwrap();
        write_json(&tx.snapshot(), &"unsent draft").unwrap();
        reconcile(tx).unwrap();
        assert!(tx.phase == Phase::Staged);
        assert!(!tx.restart);
        assert!(!tx.snapshot().exists());
    }
    #[test]
    fn tampered_candidate_fails_reverification() {
        let fixture = Fixture::new();
        if cfg!(windows) {
            // The fixture is not a signed executable: with matching bytes the
            // check gets as far as the signature stage and fails there.
            let error = verify_candidate(&fixture.tx).unwrap_err();
            assert!(error.to_string().contains("Windows signature"), "{error}");
        } else {
            verify_candidate(&fixture.tx).unwrap();
        }
        fs::write(fixture.tx.candidate(), b"swapped executable").unwrap();
        let error = verify_candidate(&fixture.tx).unwrap_err();
        assert_eq!(error.to_string(), "Update bytes changed");
    }
    #[cfg(unix)]
    #[test]
    fn failed_helper_start_scrubs_session_snapshot() {
        let fixture = Fixture::new();
        write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
        // The fixture helper is not executable, so spawning it fails.
        assert!(arm(fixture.tx.clone(), None).is_err());
        assert!(!fixture.tx.snapshot().exists());
    }
    #[test]
    fn interruption_after_replace_recovers_from_bytes_even_with_old_journal_phase() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        tx.phase = Phase::Prepared;
        tx.save().unwrap();
        platform::replace(&tx.paths.target, &tx.candidate(), Some(&tx.backup())).unwrap();
        let mut persisted: Transaction = read_json(&tx.paths.journal()).unwrap();
        reconcile(&mut persisted).unwrap();
        assert!(persisted.phase == Phase::Replaced);
        assert_eq!(hash(&persisted.backup()).unwrap(), persisted.old_hash);
    }
    #[test]
    fn partial_replacement_restores_missing_target_from_backup() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        tx.phase = Phase::Prepared;
        fs::rename(&tx.paths.target, tx.backup()).unwrap();
        reconcile(tx).unwrap();
        assert!(tx.phase == Phase::RolledBack);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
    }
    #[test]
    fn stale_generation_never_overwrites_external_newer_installation() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        tx.phase = Phase::Replaced;
        fs::write(tx.backup(), b"original executable").unwrap();
        fs::write(&tx.paths.target, b"a newer installation").unwrap();
        assert!(reconcile(tx).is_err());
        assert!(rollback(tx).is_err());
        assert_eq!(fs::read(&tx.paths.target).unwrap(), b"a newer installation");
    }
    #[test]
    fn startup_rejects_unrelated_executable_without_deleting_recovery_files() {
        // Prepared and Replaced journals can hold the only copy of the old
        // executable, so they keep failing closed.
        for phase in [Phase::Prepared, Phase::Replaced] {
            let mut fixture = Fixture::new();
            fixture.tx.phase = phase;
            fixture.tx.save().unwrap();
            fs::write(&fixture.tx.paths.target, b"manual installation").unwrap();
            assert!(recover_startup(&fixture.tx.paths, None).is_err());
            assert_eq!(
                fs::read(&fixture.tx.paths.target).unwrap(),
                b"manual installation"
            );
            assert!(fixture.tx.paths.journal().exists());
            assert!(fixture.tx.candidate().exists());
        }
    }
    #[test]
    fn spent_journals_for_a_replaced_executable_are_discarded_not_fatal() {
        // A manual or package-manager upgrade leaves a journal that matches
        // neither hash; with nothing to recover it must not disable the
        // updater on every launch (#238).
        for phase in [Phase::Staged, Phase::Healthy, Phase::RolledBack] {
            let mut fixture = Fixture::new();
            fixture.tx.phase = phase;
            fixture.tx.save().unwrap();
            write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
            fs::write(&fixture.tx.paths.target, b"a newer installation").unwrap();
            let (acknowledgment, snapshot) = recover_startup(&fixture.tx.paths, None).unwrap();
            assert!(acknowledgment.is_none() && snapshot.is_none());
            assert_eq!(
                fs::read(&fixture.tx.paths.target).unwrap(),
                b"a newer installation"
            );
            assert!(!fixture.tx.paths.journal().exists());
            assert!(!fixture.tx.directory.exists());
            assert!(!fixture.tx.snapshot().exists());
        }
    }
    #[test]
    fn journal_matching_the_installed_executable_is_kept() {
        for (phase, installed) in [
            (Phase::Staged, "old"),
            (Phase::RolledBack, "old"),
            (Phase::Healthy, "old"),
            (Phase::Healthy, "new"),
        ] {
            let mut fixture = Fixture::new();
            fixture.tx.phase = phase;
            fixture.tx.save().unwrap();
            if installed == "new" {
                fs::write(&fixture.tx.paths.target, b"new executable").unwrap();
            }
            recover_startup(&fixture.tx.paths, None).unwrap();
            assert!(fixture.tx.paths.journal().exists());
            assert!(fixture.tx.directory.exists());
        }
    }
    #[test]
    fn staged_journal_for_an_already_installed_candidate_is_discarded() {
        let fixture = Fixture::new();
        fs::write(&fixture.tx.paths.target, b"new executable").unwrap();
        recover_startup(&fixture.tx.paths, None).unwrap();
        assert!(!fixture.tx.paths.journal().exists());
    }
    #[test]
    fn staged_journal_whose_staging_was_deleted_is_discarded() {
        // The hidden staging directory was removed, or the helper quarantined,
        // so validate() can never pass again (#238).
        for remove_directory in [true, false] {
            let fixture = Fixture::new();
            if remove_directory {
                fs::remove_dir_all(&fixture.tx.directory).unwrap();
            } else {
                fs::remove_file(fixture.tx.helper()).unwrap();
            }
            recover_startup(&fixture.tx.paths, None).unwrap();
            assert!(!fixture.tx.paths.journal().exists());
            assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        }
        // A Replaced journal keeps failing closed: its backup lives there.
        let mut fixture = Fixture::new();
        fixture.tx.phase = Phase::Replaced;
        fixture.tx.save().unwrap();
        fs::remove_file(fixture.tx.helper()).unwrap();
        assert!(recover_startup(&fixture.tx.paths, None).is_err());
        assert!(fixture.tx.paths.journal().exists());
    }
    #[test]
    fn damaged_journal_paths_are_never_discarded() {
        let mut fixture = Fixture::new();
        let outside = fixture.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), b"data").unwrap();
        fixture.tx.directory = outside.clone();
        fixture.tx.save().unwrap();
        fs::write(&fixture.tx.paths.target, b"a newer installation").unwrap();
        let _ = recover_startup(&fixture.tx.paths, None);
        assert!(outside.join("precious").exists());
    }
    #[test]
    fn corrupt_journal_is_preserved_for_manual_recovery() {
        let fixture = Fixture::new();
        fs::write(fixture.tx.paths.journal(), b"invalid journal").unwrap();
        assert!(recover_startup(&fixture.tx.paths, None).is_err());
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        assert_eq!(
            fs::read(fixture.tx.paths.journal()).unwrap(),
            b"invalid journal"
        );
    }
    /// The fixture's journal as another profile would have recorded it: the
    /// same staging beside the same executable, but with its paths changed
    /// (moved or copied data directory, renamed executable).
    fn write_foreign_journal(fixture: &Fixture, phase: Phase, move_target: bool) {
        let mut foreign = fixture.tx.clone();
        foreign.phase = phase;
        if move_target {
            foreign.paths.target = fixture.root.join("moved app");
        } else {
            foreign.paths.state = fixture.root.join("old-profile-state");
        }
        write_json(&fixture.tx.paths.journal(), &foreign).unwrap();
    }
    #[test]
    fn spent_journal_recorded_for_other_paths_is_discarded_without_touching_its_directory() {
        // The data directory moved or was copied, so the journal names paths
        // this installation cannot vouch for. It is stale, not damaged (#238).
        for move_target in [false, true] {
            for phase in [Phase::Staged, Phase::Healthy, Phase::RolledBack] {
                let fixture = Fixture::new();
                write_foreign_journal(&fixture, phase, move_target);
                write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
                let (acknowledgment, snapshot) = recover_startup(&fixture.tx.paths, None).unwrap();
                assert!(acknowledgment.is_none() && snapshot.is_none());
                assert!(!fixture.tx.paths.journal().exists());
                // Only the journal file goes (and a snapshot of that attempt in
                // our own state directory); the directory it names is not ours
                // to delete.
                assert!(!fixture.tx.snapshot().exists());
                assert!(fixture.tx.directory.exists() && fixture.tx.candidate().exists());
                assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
            }
        }
    }
    #[test]
    fn live_journal_recorded_for_other_paths_still_fails_closed() {
        for phase in [Phase::Prepared, Phase::Replaced] {
            let fixture = Fixture::new();
            write_foreign_journal(&fixture, phase, false);
            assert!(recover_startup(&fixture.tx.paths, None).is_err());
            assert!(fixture.tx.paths.journal().exists());
            assert!(fixture.tx.directory.exists());
        }
    }
    #[test]
    fn supervised_launch_never_discards_a_journal_for_other_paths() {
        let fixture = Fixture::new();
        write_foreign_journal(&fixture, Phase::Staged, false);
        let supervised = (fixture.tx.paths.journal(), fixture.tx.attempt.clone());
        assert!(recover_startup(&fixture.tx.paths, Some(&supervised)).is_err());
        assert!(fixture.tx.paths.journal().exists());
    }
    fn lock_wait() -> Duration {
        Duration::from_millis(300)
    }
    #[test]
    fn reset_recovery_clears_a_fail_closed_journal_with_its_staging_and_snapshot() {
        // A newer release installed by hand leaves Prepared/Replaced journals
        // failing closed forever; the user's explicit reset is the way out (#238).
        for phase in [Phase::Prepared, Phase::Replaced] {
            let mut fixture = Fixture::new();
            fixture.tx.phase = phase;
            fixture.tx.save().unwrap();
            write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
            fs::write(&fixture.tx.paths.target, b"manual installation").unwrap();
            let paths = &fixture.tx.paths;
            assert!(recover_startup(paths, None).is_err());
            // Failing closed keeps every recovery file until the user resets.
            assert!(paths.journal().exists() && fixture.tx.directory.exists());

            reset_recovery_within(paths, lock_wait()).unwrap();
            assert!(!paths.journal().exists());
            assert!(!fixture.tx.directory.exists());
            assert!(!fixture.tx.snapshot().exists());
            assert_eq!(fs::read(&paths.target).unwrap(), b"manual installation");
            let (acknowledgment, snapshot) = recover_startup(paths, None).unwrap();
            assert!(acknowledgment.is_none() && snapshot.is_none());
            // Nothing left to reset is not an error.
            reset_recovery_within(paths, lock_wait()).unwrap();
        }
    }
    #[test]
    fn reset_recovery_of_an_unreadable_journal_removes_only_the_journal() {
        let fixture = Fixture::new();
        let paths = &fixture.tx.paths;
        fs::write(paths.journal(), b"invalid journal").unwrap();
        write_json(&paths.state.join("last-check.json"), &1u64).unwrap();
        assert!(recover_startup(paths, None).is_err());
        reset_recovery_within(paths, lock_wait()).unwrap();
        assert!(!paths.journal().exists());
        // Nothing in an unreadable journal can be trusted, so no staging
        // directory is removed on its say-so.
        assert!(fixture.tx.directory.exists());
        assert!(paths.state.join("last-check.json").exists());
        recover_startup(paths, None).unwrap();
    }
    #[test]
    fn reset_recovery_trusts_only_a_journal_recorded_for_this_installation() {
        // Another profile's journal, and one whose directory was edited to point
        // elsewhere: neither may delete what it names.
        let fixture = Fixture::new();
        let outside = fixture.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), b"data").unwrap();
        write_foreign_journal(&fixture, Phase::Prepared, false);
        reset_recovery_within(&fixture.tx.paths, lock_wait()).unwrap();
        assert!(!fixture.tx.paths.journal().exists());
        assert!(fixture.tx.directory.exists());

        let mut hostile = fixture.tx.clone();
        hostile.phase = Phase::Replaced;
        hostile.directory = outside.clone();
        hostile.save().unwrap();
        reset_recovery_within(&fixture.tx.paths, lock_wait()).unwrap();
        assert!(!fixture.tx.paths.journal().exists());
        assert!(outside.join("precious").exists());
    }
    #[cfg(unix)]
    #[test]
    fn reset_recovery_never_follows_a_symlinked_staging_directory() {
        let mut fixture = Fixture::new();
        let outside = fixture.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), b"data").unwrap();
        fs::remove_dir_all(&fixture.tx.directory).unwrap();
        std::os::unix::fs::symlink(&outside, &fixture.tx.directory).unwrap();
        fixture.tx.phase = Phase::Replaced;
        fixture.tx.save().unwrap();
        reset_recovery_within(&fixture.tx.paths, lock_wait()).unwrap();
        assert!(!fixture.tx.paths.journal().exists());
        assert!(outside.join("precious").exists());
    }
    #[test]
    fn reset_recovery_gives_up_while_another_instance_holds_the_transaction_lock() {
        let mut fixture = Fixture::new();
        fixture.tx.phase = Phase::Replaced;
        fixture.tx.save().unwrap();
        let held = fixture.tx.paths.transaction_lock().unwrap();
        held.lock().unwrap();
        let error = reset_recovery_within(&fixture.tx.paths, Duration::from_millis(100));
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(fixture.tx.paths.journal().exists() && fixture.tx.directory.exists());
    }
    /// Sweep until `directory` disappears: a handle another test's fork keeps
    /// alive for an instant can make a just-released claim look busy.
    fn swept_eventually(paths: &Paths, directory: &Path) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while directory.exists() && Instant::now() < deadline {
            sweep_orphans(paths);
            std::thread::sleep(Duration::from_millis(20));
        }
        !directory.exists()
    }
    #[test]
    fn staging_abandoned_by_an_interrupted_download_is_swept() {
        // A download killed mid-way (exit or crash) leaves its directory and a
        // partial file beside the executable (#270).
        let fixture = Fixture::new();
        let (_, orphan, claim) = stage_directory(&fixture.tx.paths).unwrap();
        fs::write(orphan.join("download.part"), vec![0u8; 4096]).unwrap();
        // While the download is alive its claim protects the directory.
        sweep_orphans(&fixture.tx.paths);
        assert!(orphan.join("download.part").exists());
        drop(claim);
        assert!(swept_eventually(&fixture.tx.paths, &orphan));
        // The staged update the journal points to is never swept.
        assert!(fixture.tx.directory.exists());
        fixture.tx.validate().unwrap();
    }
    #[test]
    fn startup_sweeps_abandoned_staging_but_not_after_a_damaged_journal() {
        let fixture = Fixture::new();
        let (_, orphan, claim) = stage_directory(&fixture.tx.paths).unwrap();
        drop(claim);
        let startup = startup_with(Ok(fixture.tx.paths.clone()), None, Duration::from_secs(1));
        assert!(startup.unwrap().update_error.is_none());
        assert!(swept_eventually(&fixture.tx.paths, &orphan));

        // A damaged journal means a staging directory may hold the only copy
        // of the old executable: nothing is deleted.
        let (_, kept, claim) = stage_directory(&fixture.tx.paths).unwrap();
        drop(claim);
        fs::write(fixture.tx.paths.journal(), b"invalid journal").unwrap();
        let startup = startup_with(Ok(fixture.tx.paths.clone()), None, Duration::from_secs(1));
        assert!(startup.unwrap().update_error.is_some());
        sweep_orphans(&fixture.tx.paths);
        assert!(kept.exists());
    }
    #[test]
    fn sweep_leaves_foreign_unclaimed_and_linked_directories_alone() {
        let fixture = Fixture::new();
        let paths = &fixture.tx.paths;
        let parent = paths.target.parent().unwrap();
        // Another installation beside the same folder (a renamed copy).
        let other = Paths {
            target: paths.target.clone(),
            state: fixture.root.join("other-state"),
        };
        let (_, foreign, claim) = stage_directory(&other).unwrap();
        drop(claim);
        // Not created by a claim-aware release: nothing says it is ours.
        let unclaimed = parent.join(format!(".linefeed-update-{}", nonce().unwrap()));
        platform::private_dir(&unclaimed).unwrap();
        // Not a staging name at all.
        let unrelated = parent.join(".linefeed-update-notes");
        platform::private_dir(&unrelated).unwrap();
        // A link to a claimed directory is never followed.
        let (_, target_dir, claim) = stage_directory(paths).unwrap();
        drop(claim);
        #[cfg(unix)]
        let link = {
            let link = parent.join(format!(".linefeed-update-{}", nonce().unwrap()));
            std::os::unix::fs::symlink(&target_dir, &link).unwrap();
            link
        };
        sweep_orphans(paths);
        for kept in [&foreign, &unclaimed, &unrelated] {
            assert!(kept.exists());
        }
        assert!(swept_eventually(paths, &target_dir));
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&link).is_ok());
    }
    #[test]
    fn claim_is_locked_before_the_owner_is_written() {
        // A sweep landing between the two would otherwise see this installation's
        // owner on an unlocked claim and delete a live download (#270).
        let fixture = Fixture::new();
        let directory = fixture.root.join("claimed");
        platform::private_dir(&directory).unwrap();
        let owner = fixture.tx.paths.state.clone();
        let mut at_lock = None;
        // Sizes, not contents: Windows locks are mandatory, so a second handle
        // cannot read the claim while it is held.
        let claim_len = || fs::metadata(directory.join(CLAIM)).unwrap().len();
        let claim = claim_directory(&directory, &owner, |file| {
            at_lock = Some(claim_len());
            file.lock()
        })
        .unwrap();
        assert_eq!(at_lock, Some(0));
        assert_eq!(claim_len(), owner.to_string_lossy().len() as u64);
        #[cfg(unix)]
        assert_eq!(
            fs::read(directory.join(CLAIM)).unwrap(),
            owner.to_string_lossy().as_bytes()
        );
        assert!(!abandoned(&fixture.tx.paths, &directory));
        drop(claim);
        // A handle another test's fork keeps alive for an instant can make a
        // just-released claim look busy.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !abandoned(&fixture.tx.paths, &directory) {
            assert!(Instant::now() < deadline, "claim was never released");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    #[test]
    fn download_continues_unclaimed_where_the_filesystem_cannot_lock() {
        // The staging directory sits beside the executable, which may be on
        // NFS/SMB/FUSE/FAT where locking is unsupported (ENOLCK/ENOTSUP). An
        // unclaimed directory is never swept, which is the safe direction.
        let fixture = Fixture::new();
        let directory = fixture.root.join("unlockable");
        platform::private_dir(&directory).unwrap();
        let claim = claim_directory(&directory, &fixture.tx.paths.state, |_| {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        })
        .unwrap();
        drop(claim);
        assert!(directory.exists());
        assert!(!abandoned(&fixture.tx.paths, &directory));
    }
    #[test]
    fn deletion_interrupted_midway_is_finished_by_the_next_sweep() {
        // A crash while deleting an abandoned directory must not strand the
        // remainder (up to 128 MiB) once its claim is gone (#270).
        let fixture = Fixture::new();
        let paths = &fixture.tx.paths;
        let parent = paths.target.parent().unwrap();
        let (attempt, orphan, claim) = stage_directory(paths).unwrap();
        drop(claim);
        fs::write(orphan.join("download.part"), vec![0u8; 4096]).unwrap();
        // reap() renames away from the staging name before deleting anything.
        let tombstone = parent.join(format!(".linefeed-update-{attempt}.deleting"));
        assert!(reap(&orphan));
        assert!(!orphan.exists() && !tombstone.exists());
        // What a crash right after the rename leaves behind: the claim that
        // proved ownership travels with the directory (#326).
        let (attempt, orphan, claim) = stage_directory(paths).unwrap();
        drop(claim);
        fs::write(orphan.join("download.part"), vec![0u8; 4096]).unwrap();
        let tombstone = parent.join(format!(".linefeed-update-{attempt}.deleting"));
        fs::rename(&orphan, &tombstone).unwrap();
        // Not a tombstone name, and a link is never followed.
        let unrelated = parent.join(".linefeed-update-notes.deleting");
        fs::create_dir(&unrelated).unwrap();
        #[cfg(unix)]
        let (outside, link) = {
            let outside = fixture.root.join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("precious"), b"data").unwrap();
            let link = parent.join(format!(".linefeed-update-{}.deleting", nonce().unwrap()));
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            (outside, link)
        };
        assert!(swept_eventually(paths, &tombstone));
        assert!(unrelated.exists());
        #[cfg(unix)]
        {
            assert!(outside.join("precious").exists());
            assert!(fs::symlink_metadata(&link).is_ok());
        }
    }
    #[test]
    fn sweep_never_deletes_a_deleting_directory_this_installation_did_not_claim() {
        // A tombstone is only ever made from a directory found abandoned, so
        // one is deleted only with the same proof a staging directory needs:
        // this installation's claim. A look-alike name proves nothing (#326).
        let fixture = Fixture::new();
        let paths = &fixture.tx.paths;
        let parent = paths.target.parent().unwrap();
        let tombstone = |attempt: &str| parent.join(format!(".linefeed-update-{attempt}.deleting"));

        // Created by hand, or from a release that predates claims: no claim.
        let unclaimed = tombstone(&nonce().unwrap());
        fs::create_dir(&unclaimed).unwrap();
        fs::write(unclaimed.join("important.txt"), b"user data").unwrap();

        // Another installation's abandoned download, beside the same folder.
        let other = Paths {
            target: paths.target.clone(),
            state: fixture.root.join("other-state"),
        };
        let (attempt, foreign, claim) = stage_directory(&other).unwrap();
        drop(claim);
        let foreign_tombstone = tombstone(&attempt);
        fs::rename(&foreign, &foreign_tombstone).unwrap();

        // This installation's own interrupted removal is still finished.
        let (attempt, ours, claim) = stage_directory(paths).unwrap();
        drop(claim);
        fs::write(ours.join("download.part"), vec![0u8; 4096]).unwrap();
        let own_tombstone = tombstone(&attempt);
        fs::rename(&ours, &own_tombstone).unwrap();

        assert!(swept_eventually(paths, &own_tombstone));
        assert!(unclaimed.join("important.txt").exists());
        assert!(foreign_tombstone.join(CLAIM).exists());
    }
    #[test]
    fn sweep_removes_an_emptied_deleting_directory_whose_claim_is_already_gone() {
        // The claim is deleted last; if the process died or the directory
        // removal failed right after (an antivirus handle on Windows), an empty
        // claimless tombstone remains and would never prove ownership. Removing
        // an empty directory needs no proof, and removes nothing but itself.
        let fixture = Fixture::new();
        let paths = &fixture.tx.paths;
        let parent = paths.target.parent().unwrap();
        let tombstone = |attempt: &str| parent.join(format!(".linefeed-update-{attempt}.deleting"));
        let emptied = tombstone(&nonce().unwrap());
        fs::create_dir(&emptied).unwrap();
        // Anything left in a claimless one still says it is not ours to delete.
        let occupied = tombstone(&nonce().unwrap());
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("notes.txt"), b"user data").unwrap();
        // Nor is a non-empty directory with a similar name, or an empty
        // directory that is not a tombstone at all.
        let unrelated = parent.join(".linefeed-update-notes");
        fs::create_dir(&unrelated).unwrap();

        sweep_orphans(paths);
        assert!(!emptied.exists());
        assert!(occupied.join("notes.txt").exists());
        assert!(unrelated.exists());
    }
    #[test]
    fn tombstone_removal_deletes_the_claim_last_and_only_when_nothing_else_remains() {
        // The claim is what lets a later sweep finish an interrupted removal, so
        // no interruption or failure may take it before the rest is gone (#326).
        let fixture = Fixture::new();
        let (_, directory, claim) = stage_directory(&fixture.tx.paths).unwrap();
        drop(claim);
        fs::write(directory.join("download.part"), b"partial").unwrap();
        fs::create_dir(directory.join("nested")).unwrap();
        fs::write(directory.join("nested").join("file"), b"x").unwrap();
        let removed = std::cell::RefCell::new(Vec::new());
        let real = |path: &Path| fs::remove_file(path).or_else(|_| fs::remove_dir_all(path));

        // One entry cannot be removed: the claim and the directory stay.
        remove_tombstone_with(&directory, |path| {
            if path.ends_with("download.part") {
                return Err(io::Error::other("in use"));
            }
            removed
                .borrow_mut()
                .push(path.file_name().unwrap().to_owned());
            real(path)
        });
        assert!(directory.join(CLAIM).exists() && directory.join("download.part").exists());
        assert!(!removed.borrow().iter().any(|name| name == CLAIM));

        // Everything removable: the claim goes after every other entry. (The
        // nested directory went on the first pass.)
        removed.borrow_mut().clear();
        remove_tombstone_with(&directory, |path| {
            removed
                .borrow_mut()
                .push(path.file_name().unwrap().to_owned());
            real(path)
        });
        assert!(!directory.exists());
        let order = removed.borrow();
        assert_eq!(order.len(), 2);
        assert_eq!(order[0], "download.part");
        assert_eq!(order[1], CLAIM);
    }
    #[test]
    fn reaping_a_directory_without_a_claim_still_removes_it() {
        // Staging from a release that predates claims, discarded by the user's
        // reset, has no claim to remove last.
        let fixture = Fixture::new();
        let (_, directory, claim) = stage_directory(&fixture.tx.paths).unwrap();
        drop(claim);
        fs::remove_file(directory.join(CLAIM)).unwrap();
        fs::write(directory.join("candidate"), b"bytes").unwrap();
        assert!(reap(&directory));
        assert!(!directory.exists());
        let mut tombstone = directory.into_os_string();
        tombstone.push(TOMBSTONE);
        assert!(!Path::new(&tombstone).exists());
    }
    #[test]
    fn updater_infrastructure_failure_does_not_stop_a_normal_launch() {
        // e.g. a 0755 or foreign-owned update directory (#272).
        let failure = || {
            Err(io::Error::other(
                "Update directory is not private to this user",
            ))
        };
        let startup = startup_with(failure(), None, Duration::from_secs(1)).unwrap();
        assert!(startup.paths.is_none() && startup.running.is_none());
        assert!(startup.update_error.unwrap().contains("not private"));
        // A supervised update launch still fails closed so the helper rolls back.
        let supervised = Some((PathBuf::from("transaction.json"), "token".to_owned()));
        assert!(startup_with(failure(), supervised, Duration::from_secs(1)).is_err());
    }
    #[test]
    fn busy_transaction_lock_does_not_stop_a_normal_launch() {
        let fixture = Fixture::new();
        let held = fixture.tx.paths.transaction_lock().unwrap();
        held.lock().unwrap();
        let paths = fixture.tx.paths.clone();
        let startup = startup_with(Ok(paths), None, Duration::from_millis(200)).unwrap();
        assert!(startup.paths.is_none());
        assert!(startup.update_error.is_some());
    }
    #[test]
    fn degraded_launch_still_holds_the_shared_run_lock() {
        // Without it another instance's helper could replace the executable
        // under this one (#272).
        let fixture = Fixture::new();
        let held = fixture.tx.paths.transaction_lock().unwrap();
        held.lock().unwrap();
        let paths = fixture.tx.paths.clone();
        let startup = startup_with(Ok(paths), None, Duration::from_millis(200)).unwrap();
        assert!(startup.paths.is_none() && startup.running.is_some());
        let helper = fixture.tx.paths.run_lock().unwrap();
        assert!(matches!(
            helper.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(startup);
    }
    #[test]
    fn degraded_launch_does_not_wait_forever_for_the_run_lock() {
        // A helper mid-replacement holds both locks exclusively; the app opens
        // anyway, unprotected only for as long as that takes.
        let fixture = Fixture::new();
        let transaction = fixture.tx.paths.transaction_lock().unwrap();
        transaction.lock().unwrap();
        let run = fixture.tx.paths.run_lock().unwrap();
        run.lock().unwrap();
        let started = Instant::now();
        let paths = fixture.tx.paths.clone();
        let startup = startup_with(Ok(paths), None, Duration::from_millis(200)).unwrap();
        assert!(startup.paths.is_none() && startup.running.is_none());
        assert!(startup.update_error.is_some());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    #[test]
    fn healthy_startup_keeps_the_updater_and_holds_no_transaction_lock() {
        let fixture = Fixture::new();
        let paths = fixture.tx.paths.clone();
        let startup = startup_with(Ok(paths.clone()), None, Duration::from_secs(1)).unwrap();
        assert!(startup.paths.is_some() && startup.running.is_some());
        assert!(startup.update_error.is_none());
        // A concurrently forked child (other tests spawn probes) can briefly
        // keep the closed handle's lock alive, so wait rather than try once.
        timed_lock(
            &paths.transaction_lock().unwrap(),
            false,
            Duration::from_secs(5),
        )
        .unwrap();
    }
    #[test]
    fn rollback_preserves_snapshot_and_suppresses_failed_version() {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        write_json(&tx.snapshot(), &"unsent text").unwrap();
        platform::replace(&tx.paths.target, &tx.candidate(), Some(&tx.backup())).unwrap();
        tx.phase = Phase::Replaced;
        tx.save().unwrap();
        rollback(tx).unwrap();
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
        assert_eq!(read_json::<String>(&tx.snapshot()).unwrap(), "unsent text");
        assert_eq!(
            read_json::<String>(&tx.paths.state.join("failed.json")).unwrap(),
            tx.version
        );
        finish(tx).unwrap();
        assert!(!tx.snapshot().exists());
        assert!(tx.paths.state.join("failed.json").exists());
    }
    /// A fixture whose new executable is installed and waiting to be undone.
    fn installed_fixture() -> Fixture {
        let mut fixture = Fixture::new();
        let tx = &mut fixture.tx;
        platform::replace(&tx.paths.target, &tx.candidate(), Some(&tx.backup())).unwrap();
        tx.phase = Phase::Replaced;
        tx.save().unwrap();
        fixture
    }
    fn held_open() -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, "held open by a scanner")
    }
    #[test]
    fn rollback_retries_while_the_new_executable_is_held_open() {
        let mut fixture = installed_fixture();
        let tx = &mut fixture.tx;
        let mut failures = 2;
        rollback_with(tx, Duration::from_secs(10), |target, backup| {
            if failures > 0 {
                failures -= 1;
                return Err(held_open());
            }
            platform::replace(target, backup, None)
        })
        .unwrap();
        assert!(tx.phase == Phase::RolledBack);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
    }
    #[test]
    fn rollback_that_cannot_finish_records_the_failure_and_a_later_start_completes_it() {
        let mut fixture = installed_fixture();
        let tx = &mut fixture.tx;
        tx.restart = true;
        tx.save().unwrap();
        write_json(&tx.snapshot(), &crate::gui::UpdateSession::default()).unwrap();
        let error = rollback_with(tx, Duration::from_millis(300), |_, _| Err(held_open()));
        assert!(error.is_err());
        assert_eq!(
            read_json::<String>(&tx.paths.state.join("failed.json")).ok(),
            Some(tx.version.clone())
        );
        // Nothing needed to finish the job is gone.
        assert_eq!(hash(&tx.backup()).unwrap(), tx.old_hash);
        let journal: Transaction = read_json(&tx.paths.journal()).unwrap();
        assert!(journal.phase == Phase::Replaced);

        let (acknowledgment, snapshot) = recover_startup(&tx.paths, None).unwrap();
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
        assert!(acknowledgment.unwrap().phase == Phase::RolledBack);
        // Handed to this session, and not left to be restored twice.
        assert!(snapshot.is_some());
        assert!(!tx.snapshot().exists());
    }
    #[test]
    fn rollback_restores_a_target_that_a_partial_replacement_moved_away() {
        let mut fixture = installed_fixture();
        let tx = &mut fixture.tx;
        rollback_with(tx, Duration::from_secs(10), |target, _| {
            fs::remove_file(target)?;
            Err(held_open())
        })
        .unwrap();
        assert!(tx.phase == Phase::RolledBack);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
    }
    #[test]
    fn running_instance_locks_block_apply_until_every_instance_exits() {
        let fixture = Fixture::new();
        let first = fixture.tx.paths.run_lock().unwrap();
        let second = fixture.tx.paths.run_lock().unwrap();
        let helper = fixture.tx.paths.run_lock().unwrap();
        first.lock_shared().unwrap();
        second.lock_shared().unwrap();
        assert!(matches!(
            helper.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        first.unlock().unwrap();
        assert!(matches!(
            helper.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        second.unlock().unwrap();
        helper.try_lock().unwrap();
    }
    #[test]
    fn invalid_helper_and_escaped_staging_paths_are_rejected() {
        let mut fixture = Fixture::new();
        fixture.tx.validate().unwrap();
        fs::write(fixture.tx.helper(), b"changed helper").unwrap();
        assert!(fixture.tx.validate().is_err());
        fixture.tx.directory = fixture.root.clone();
        assert!(fixture.tx.validate().is_err());
    }
    #[test]
    fn journal_rewrites_remain_valid_and_do_not_leave_temporary_files() {
        let fixture = Fixture::new();
        let path = fixture.tx.paths.state.join("record.json");
        for value in 0..10 {
            write_json(&path, &value).unwrap();
            assert_eq!(read_json::<u32>(&path).unwrap(), value);
        }
        assert!(
            !fs::read_dir(&fixture.tx.paths.state).unwrap().any(|e| e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "tmp"))
        );
    }
    /// Write an executable script and close it before anything runs it, so a
    /// still-open write handle never makes the exec fail with ETXTBSY. (A child
    /// forked by another test thread may briefly hold a copy of it; `spawn`
    /// retries that.)
    #[cfg(unix)]
    fn write_script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let mut file = File::create(path).unwrap();
        file.write_all(body.as_bytes()).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o700))
            .unwrap();
        file.sync_all().unwrap();
    }
    #[cfg(unix)]
    fn probe_fixture(success: bool) -> Fixture {
        let mut fixture = Fixture::new();
        let code = if success {
            "#!/bin/sh\nif [ \"$1\" = --internal-update-probe ] && [ \"$2\" = 0.0.10 ]; then exit 0; fi\nexit 1\n"
        } else {
            "#!/bin/sh\nexit 1\n"
        };
        write_script(&fixture.tx.candidate(), code);
        fixture.tx.new_hash = hash(&fixture.tx.candidate()).unwrap();
        fixture.tx.phase = Phase::Prepared;
        fixture.tx.save().unwrap();
        fixture
    }
    #[cfg(unix)]
    #[test]
    fn ordinary_exit_applies_runnable_candidate_and_retains_backup_for_gui_startup() {
        let mut fixture = probe_fixture(true);
        apply_transaction(&mut fixture.tx).unwrap();
        assert!(fixture.tx.phase == Phase::Replaced);
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.new_hash);
        assert_eq!(hash(&fixture.tx.backup()).unwrap(), fixture.tx.old_hash);
    }
    #[cfg(unix)]
    #[test]
    fn candidate_swapped_during_probe_is_never_installed() {
        let mut fixture = probe_fixture(true);
        let script =
            "#!/bin/sh\nprintf 'tampered executable' > \"$0.tmp\"\nmv \"$0.tmp\" \"$0\"\nexit 0\n";
        write_script(&fixture.tx.candidate(), script);
        fixture.tx.new_hash = hash(&fixture.tx.candidate()).unwrap();
        fixture.tx.save().unwrap();
        assert!(apply_transaction(&mut fixture.tx).is_err());
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        assert!(!fixture.tx.backup().exists());
    }
    #[cfg(unix)]
    #[test]
    fn failing_candidate_probe_never_replaces_original() {
        let mut fixture = probe_fixture(false);
        assert!(apply_transaction(&mut fixture.tx).is_err());
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        assert!(!fixture.tx.backup().exists());
        assert_eq!(
            read_json::<String>(&fixture.tx.paths.state.join("failed.json")).unwrap(),
            fixture.tx.version
        );
    }
    #[cfg(unix)]
    #[test]
    fn failed_probe_after_restart_request_reopens_old_app_with_its_session() {
        let mut fixture = probe_fixture(false);
        let tx = &mut fixture.tx;
        // Stand-in for the old app. At launch it records its arguments and
        // what the supervised startup would read (the journal and the session
        // snapshot), then confirms startup like a healthy GUI would.
        let seen = |name: &str| fixture.root.join(name);
        let healthy = tx.directory.join("healthy.json");
        let old_app = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args}'\ncp '{snapshot}' '{snapshot_seen}'\n\
             cp '{journal}' '{journal_seen}'\ncp '{ready}' '{healthy}.tmp' && mv '{healthy}.tmp' '{healthy}'\n",
            args = seen("args").display(),
            snapshot = tx.snapshot().display(),
            snapshot_seen = seen("snapshot-seen").display(),
            journal = tx.paths.journal().display(),
            journal_seen = seen("journal-seen").display(),
            ready = seen("healthy-ready").display(),
            healthy = healthy.display(),
        );
        for path in [tx.paths.target.clone(), tx.helper()] {
            write_script(&path, &old_app);
        }
        tx.old_hash = hash(&tx.paths.target).unwrap();
        tx.restart = true;
        write_json(&tx.snapshot(), &"unsent draft").unwrap();
        tx.save().unwrap();
        // The confirmation the relaunch waits for, published by the old app only
        // once it has captured what it was handed.
        write_json(
            &seen("healthy-ready"),
            &(tx.attempt.clone(), tx.old_hash.clone()),
        )
        .unwrap();

        assert!(apply_transaction(tx).is_err());
        // The candidate never replaced anything, but the user asked to restart:
        // the snapshot and intent survive so the old app can be reopened (#239).
        assert!(tx.restart);
        assert!(tx.snapshot().exists());
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);

        relaunch_after_failure(tx, &tx.paths.journal()).unwrap();
        let args = fs::read_to_string(seen("args")).unwrap();
        let journal_path = tx.paths.journal();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "--internal-update-launch",
                journal_path.to_str().unwrap(),
                &tx.attempt
            ]
        );
        // The relaunched app found its session snapshot and a journal saying to
        // restore it, exactly what recover_startup hands to the GUI.
        assert_eq!(
            read_json::<String>(&seen("snapshot-seen")).unwrap(),
            "unsent draft"
        );
        let launched: Transaction = read_json(&seen("journal-seen")).unwrap();
        assert!(launched.phase == Phase::RolledBack && launched.restart);
        assert_eq!(launched.attempt, tx.attempt);
        let journal: Transaction = read_json(&tx.paths.journal()).unwrap();
        assert!(journal.phase == Phase::Healthy);
        assert!(!tx.snapshot().exists());
    }
    #[cfg(unix)]
    #[test]
    fn spawn_waits_out_an_executable_that_is_still_open_for_writing() {
        let fixture = Fixture::new();
        let script = fixture.root.join("script");
        write_script(&script, "#!/bin/sh\nexit 0\n");
        // Exec fails with ETXTBSY while any handle open for writing exists.
        let writer = OpenOptions::new().write(true).open(&script).unwrap();
        let busy = Command::new(&script).spawn();
        if !matches!(&busy, Err(e) if e.raw_os_error() == Some(libc::ETXTBSY)) {
            if let Ok(mut child) = busy {
                let _ = child.wait();
            }
            return; // this filesystem does not enforce it
        }
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(writer);
        });
        let mut child = spawn(&mut Command::new(&script)).unwrap();
        assert!(child.wait().unwrap().success());
        closer.join().unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn deferred_update_with_another_instance_running_stays_staged_and_erases_the_snapshot() {
        // Unlike a failed probe, nothing is wrong with the candidate: it must
        // stay staged for the next exit, not be relaunched around and lost to
        // the Healthy cleanup (#239).
        let mut fixture = probe_fixture(true);
        let tx = &mut fixture.tx;
        tx.restart = true;
        write_json(&tx.snapshot(), &"unsent draft").unwrap();
        tx.save().unwrap();
        let other_instance = tx.paths.run_lock().unwrap();
        other_instance.lock_shared().unwrap();

        let error = apply_transaction_within(tx, Duration::from_millis(200)).unwrap_err();
        assert!(error.to_string().contains("update deferred"));
        assert!(!tx.restart && tx.phase == Phase::Staged);
        assert!(!tx.snapshot().exists());
        let journal: Transaction = read_json(&tx.paths.journal()).unwrap();
        assert!(journal.phase == Phase::Staged && !journal.restart);

        // The helper's follow-up has nothing to reopen.
        relaunch_after_failure(tx, &tx.paths.journal()).unwrap();
        let journal: Transaction = read_json(&tx.paths.journal()).unwrap();
        assert!(journal.phase == Phase::Staged);
        assert_eq!(hash(&tx.candidate()).unwrap(), tx.new_hash);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.old_hash);
    }
    #[cfg(unix)]
    #[test]
    fn a_deferral_recorded_earlier_is_not_reported_after_a_later_install_succeeds() {
        // Instance A's helper defers because instance B is still running and
        // records why; B's own helper then installs the update. The next GUI
        // runs the new version and must not announce a failure (#324).
        let mut fixture = probe_fixture(true);
        let tx = &mut fixture.tx;
        let result = tx.paths.state.join("result.json");
        let other_instance = tx.paths.run_lock().unwrap();
        other_instance.lock_shared().unwrap();
        let error = apply_transaction_within(tx, Duration::from_millis(200)).unwrap_err();
        // What `helper` records for any failure, deferral included.
        write_json(&result, &format!("Update could not complete: {error}")).unwrap();
        assert!(tx.phase == Phase::Staged && result.exists());

        // B exits and arms; its helper succeeds.
        other_instance.unlock().unwrap();
        tx.phase = Phase::Prepared;
        tx.save().unwrap();
        apply_transaction(tx).unwrap();
        assert!(tx.phase == Phase::Replaced);
        assert_eq!(hash(&tx.paths.target).unwrap(), tx.new_hash);
        assert!(!result.exists());
    }
    #[cfg(unix)]
    #[test]
    fn failed_probe_without_restart_request_erases_the_snapshot() {
        let mut fixture = probe_fixture(false);
        write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
        assert!(apply_transaction(&mut fixture.tx).is_err());
        assert!(!fixture.tx.restart);
        assert!(!fixture.tx.snapshot().exists());
        assert!(fixture.tx.phase == Phase::Staged);
    }
    #[cfg(unix)]
    #[test]
    fn candidate_gui_failure_rolls_back_and_keeps_unsent_snapshot() {
        let mut fixture = probe_fixture(true);
        fixture.tx.restart = true;
        write_json(&fixture.tx.snapshot(), &"unsent draft").unwrap();
        fixture.tx.save().unwrap();
        // Apply reports the failure before the helper wrapper relaunches the
        // old GUI, allowing inspection of the preserved recovery files.
        assert!(apply_transaction(&mut fixture.tx).is_err());
        assert!(fixture.tx.phase == Phase::RolledBack);
        assert_eq!(hash(&fixture.tx.paths.target).unwrap(), fixture.tx.old_hash);
        assert_eq!(
            read_json::<String>(&fixture.tx.snapshot()).unwrap(),
            "unsent draft"
        );
    }
    #[cfg(unix)]
    #[test]
    fn staging_and_snapshot_are_private_and_symlink_directories_are_rejected() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let fixture = Fixture::new();
        write_json(&fixture.tx.snapshot(), &"private").unwrap();
        assert_eq!(
            fs::metadata(&fixture.tx.directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(fixture.tx.snapshot())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let link = fixture.root.join("link");
        symlink(&fixture.tx.directory, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn staging_directory_tolerates_read_only_modes_only_where_chmod_is_ignored() {
        use std::io::ErrorKind::{NotFound, PermissionDenied, Unsupported};
        // Private stays acceptable without any probing.
        assert!(staging_mode_acceptable(
            true,
            0o40700,
            Ok(()),
            Some(0o40700)
        ));
        // Group/other writable is never acceptable, whatever chmod said: that
        // is the binary-swap risk.
        for before in [0o40777, 0o40775, 0o40757, 0o40722] {
            assert!(!staging_mode_acceptable(true, before, Ok(()), Some(before)));
            assert!(!staging_mode_acceptable(
                true,
                before,
                Err(PermissionDenied),
                Some(before)
            ));
            assert!(!staging_mode_acceptable(
                true,
                before,
                Ok(()),
                Some(0o40700)
            ));
        }
        // Read/execute for others on a filesystem that ignores chmod: either
        // the call is refused as unsupported or it succeeds and changes
        // nothing.
        assert!(staging_mode_acceptable(
            true,
            0o40755,
            Ok(()),
            Some(0o40755)
        ));
        assert!(staging_mode_acceptable(
            true,
            0o40755,
            Err(PermissionDenied),
            Some(0o40755)
        ));
        assert!(staging_mode_acceptable(
            true,
            0o40755,
            Err(Unsupported),
            Some(0o40755)
        ));
        assert!(staging_mode_acceptable(
            true,
            0o40755,
            Err(io::ErrorKind::InvalidInput),
            Some(0o40755)
        ));
        // A real filesystem that took the chmod is private afterwards.
        assert!(staging_mode_acceptable(
            true,
            0o40755,
            Ok(()),
            Some(0o40700)
        ));
        // Any other failure, or a directory we cannot re-stat, is refused.
        assert!(!staging_mode_acceptable(
            true,
            0o40755,
            Err(NotFound),
            Some(0o40755)
        ));
        assert!(!staging_mode_acceptable(true, 0o40755, Ok(()), None));
        // A directory owned by someone else is refused whatever its mode or
        // chmod said (EPERM is what chmod returns for another user's files).
        for before in [0o40700, 0o40755] {
            assert!(!staging_mode_acceptable(
                false,
                before,
                Err(PermissionDenied),
                Some(before)
            ));
            assert!(!staging_mode_acceptable(
                false,
                before,
                Ok(()),
                Some(before)
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn staged_update_stays_valid_when_the_staging_directory_is_group_readable() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new();
        // chmod works here, so the directory is closed again rather than
        // merely tolerated.
        fs::set_permissions(&fixture.tx.directory, fs::Permissions::from_mode(0o755)).unwrap();
        fixture.tx.validate().unwrap();
        assert_eq!(
            fs::metadata(&fixture.tx.directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        // Writable by others is refused outright and left alone.
        fs::set_permissions(&fixture.tx.directory, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(fixture.tx.validate().is_err());
        assert_eq!(
            fs::metadata(&fixture.tx.directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o770
        );
        // The per-user state directory is still strict.
        fs::set_permissions(&fixture.tx.paths.state, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_dir(&fixture.tx.paths.state).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn unsigned_windows_candidate_is_rejected() {
        let fixture = Fixture::new();
        assert!(
            platform::verify_signature(&fixture.tx.candidate(), platform::Revocation::Strict)
                .is_err()
        );
        // An unsigned file is not a revocation problem: tolerance must not help it.
        assert!(
            platform::verify_signature(
                &fixture.tx.candidate(),
                platform::Revocation::TolerateUnavailable
            )
            .is_err()
        );
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "Requires LINEFEED_SIGNED_FIXTURE pointing to a dual-signed release"]
    fn real_windows_release_has_both_expected_publishers() {
        let path = std::env::var_os("LINEFEED_SIGNED_FIXTURE").expect("signed fixture");
        platform::verify_signature(Path::new(&path), platform::Revocation::Strict).unwrap();
    }
}
