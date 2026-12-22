//! Core types for the IRC GUI

use super::formatting::{RenderSegment, layout_irc_text, strip_irc_formatting};
use super::helpers::current_time_formatted;
use crate::irc::client::SaslMechanism;
use precis_profiles::{UsernameCaseMapped, precis_core::profile::Profile};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

thread_local! {
    /// `ChatMessage::system` is used throughout GUI, command, and top-level
    /// lifecycle code. Keep its configured format on the GUI thread so every
    /// local/system message follows the user's setting without global test
    /// races or threading a format argument through every call site.
    static DEFAULT_SYSTEM_TIMESTAMP_FORMAT: Cell<u8> = const { Cell::new(0) };
}

/// Sort column for channel list
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ChannelListSort {
    #[default]
    Channel,
    Users,
    Topic,
}

/// Sort direction
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SortDirection {
    #[default]
    Ascending,
    Descending,
}

/// Server favorite for quick connect
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ServerFavorite {
    #[serde(default)]
    pub(crate) upload_settings: super::uploads::UploadSettings,
    pub name: String,         // Display name (e.g., "Libera Chat")
    pub host: String,         // Server host
    pub port: String,         // Server port
    pub use_tls: bool,        // Use TLS
    pub password: String,     // Server password (if any)
    pub nickname: String,     // Nick to use (empty = use default)
    pub auto_join: String,    // Channels to auto-join (comma-separated)
    pub auto_perform: String, // Commands to run on connect (newline-separated)
    // SASL authentication
    #[serde(default)]
    pub sasl_username: String,
    #[serde(default)]
    pub sasl_password: String,
    #[serde(default)]
    pub sasl_mechanism: SaslMechanism,
    #[serde(default)]
    pub sasl_required: bool,
    #[serde(default)]
    pub(crate) bouncer: Option<super::bouncer::BouncerBinding>,
    #[serde(default)]
    pub tls_client_cert_path: String,
    #[serde(default)]
    pub tls_client_key_path: String,
    // Connection details that were previously dropped when saving a favorite
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub realname: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
    /// IRCv3 draft/pre-away value sent before registration completes.
    #[serde(default)]
    pub pre_away_message: String,
    /// Nefarious draft/persistence profile attached during registration.
    #[serde(default)]
    pub persistence_profile: String,
    /// Stable identity of this network profile (random hex, assigned on
    /// load when missing). Window layout and running sessions refer to it.
    #[serde(default)]
    pub id: String,
    /// Connect to this network when Linefeed starts.
    #[serde(default)]
    pub auto_connect: bool,
}

/// Persistent settings
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub(crate) upload_settings: super::uploads::UploadSettings,
    pub server_host: String,
    pub server_port: String,
    pub use_tls: bool,
    pub accept_invalid_certs: bool,
    pub nickname: String,
    pub username: String,
    pub realname: String,
    pub password: String,
    pub auto_join_channels: String,
    pub set_invisible: bool,
    pub minimize_to_tray: bool,
    pub automatic_updates: bool,
    pub resume_workspace: bool,
    pub auto_reconnect: bool,
    pub notifications_enabled: bool,
    pub attention: super::attention::AttentionSettings,
    pub ignore_list: Vec<String>,
    pub server_favorites: Vec<ServerFavorite>,
    pub auto_perform: String,
    pub pre_away_message: String,
    pub persistence_profile: String,
    // Auto-away settings
    pub auto_away_enabled: bool,
    pub auto_away_minutes: u32,
    pub auto_away_message: String,
    // SASL authentication
    pub sasl_username: String,
    pub sasl_password: String,
    pub sasl_mechanism: SaslMechanism,
    pub sasl_required: bool,
    pub(crate) bouncer: Option<super::bouncer::BouncerBinding>,
    pub tls_client_cert_path: String,
    pub tls_client_key_path: String,
    // Logging
    pub logging_enabled: bool,
    pub logging_load_history: bool,
    pub logging_history_lines: usize,
    // Display
    pub timestamp_format: String, // "short" = HH:MM, "long" = HH:MM:SS, "full" = MM-DD HH:MM
    pub hide_join_part: bool,
    pub font_size: f32,
    pub(crate) theme: super::theme::ThemeChoice,
    pub(crate) density: super::theme::Density,
    pub(crate) message_font: super::theme::MessageFont,
    /// Give each nickname its own colour in message rows.
    pub color_nicks: bool,
    pub max_scrollback: usize,
    // Privacy
    pub ctcp_replies_enabled: bool,
    // Highlights
    pub highlight_words: String, // comma-separated
    // Connection
    pub reconnect_delay_secs: u32,
    pub max_reconnect_attempts: u32,
    // Custom messages
    pub quit_message: String,
    pub part_message: String,
    // Channel list
    pub list_min_users: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            upload_settings: Default::default(),
            server_host: "irc.afternet.org".to_string(),
            server_port: "6697".to_string(),
            use_tls: true,
            accept_invalid_certs: false,
            nickname: String::new(),
            username: "linefeed".to_string(),
            realname: "Linefeed".to_string(),
            password: String::new(),
            auto_join_channels: String::new(),
            set_invisible: true,
            minimize_to_tray: false,
            automatic_updates: true,
            resume_workspace: true,
            auto_reconnect: true,
            notifications_enabled: true,
            attention: super::attention::AttentionSettings::default(),
            ignore_list: Vec::new(),
            server_favorites: Vec::new(),
            auto_perform: String::new(),
            pre_away_message: String::new(),
            persistence_profile: String::new(),
            auto_away_enabled: false,
            auto_away_minutes: 10,
            auto_away_message: "Auto-away".to_string(),
            sasl_username: String::new(),
            sasl_password: String::new(),
            sasl_mechanism: SaslMechanism::Auto,
            sasl_required: false,
            bouncer: None,
            tls_client_cert_path: String::new(),
            tls_client_key_path: String::new(),
            logging_enabled: true,
            logging_load_history: true,
            logging_history_lines: 1000,
            // Display
            timestamp_format: "short".to_string(),
            hide_join_part: false,
            font_size: super::theme::DEFAULT_FONT_SIZE,
            theme: Default::default(),
            density: Default::default(),
            message_font: Default::default(),
            color_nicks: true,
            max_scrollback: 1000,
            // Privacy
            ctcp_replies_enabled: true,
            // Highlights
            highlight_words: String::new(),
            // Connection
            reconnect_delay_secs: 5,
            max_reconnect_attempts: 10,
            // Custom messages
            quit_message: "Linefeed".to_string(),
            part_message: String::new(),
            // Channel list
            list_min_users: 0,
        }
    }
}

impl Settings {
    /// The display choices, as the theme applies them.
    pub(crate) fn display(&self) -> super::theme::DisplayPrefs {
        super::theme::DisplayPrefs {
            theme: self.theme,
            density: self.density,
            message_font: self.message_font,
            font_size: self.font_size,
            color_nicks: self.color_nicks,
        }
    }

    pub(crate) fn set_display(&mut self, display: super::theme::DisplayPrefs) {
        self.theme = display.theme;
        self.density = display.density;
        self.message_font = display.message_font;
        self.font_size = display.font_size;
        self.color_nicks = display.color_nicks;
    }

    fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|p| p.join("linefeed").join("settings.json"))
    }

    /// Read the settings file without any fallback: `Ok(None)` when there is
    /// none yet, `Err` when it exists but cannot be read or decoded.
    fn try_load_from(path: &std::path::Path) -> std::io::Result<Option<Self>> {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // Bytes that are not UTF-8 (e.g. a UTF-16 re-save) are as unusable as
        // malformed JSON: both are `InvalidData`.
        serde_json::from_slice(crate::persistence::strip_utf8_bom(&data))
            .map(Some)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    }

    /// The one place that decides what an unreadable file means. A missing
    /// file is a fresh start. A file that is not valid UTF-8 or not valid
    /// settings JSON is moved aside to a unique `.bak` and replaced by
    /// defaults (`true`: saving can no longer lose anything). Any other read
    /// failure, or a failed move, yields defaults that must not be saved
    /// over the file (`false`).
    pub(crate) fn load_or_quarantine_from(path: &std::path::Path) -> (Self, bool) {
        match Self::try_load_from(path) {
            Ok(Some(settings)) => {
                tracing::info!("Loaded settings from {:?}", path);
                (settings, true)
            }
            Ok(None) => (Self::default(), true),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                tracing::error!("Failed to parse settings file {:?}: {}", path, error);
                match crate::persistence::quarantine(path) {
                    Ok(backup) => {
                        tracing::warn!("Unreadable settings file backed up to {:?}", backup);
                        (Self::default(), true)
                    }
                    Err(error) => {
                        tracing::error!(
                            "Failed to back up settings, so none will be saved: {error}"
                        );
                        (Self::default(), false)
                    }
                }
            }
            Err(error) => {
                tracing::error!("Failed to read settings file {:?}: {}", path, error);
                (Self::default(), false)
            }
        }
    }

    /// Load the persisted settings. The flag says whether saving over the
    /// file is safe (see `load_or_quarantine_from`).
    pub fn load_checked() -> (Self, bool) {
        match Self::config_path() {
            Some(path) => Self::load_or_quarantine_from(&path),
            None => (Self::default(), true),
        }
    }

    pub fn load() -> Self {
        Self::load_checked().0
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
            // The directory holds plaintext credentials (settings and logs);
            // keep it private on multi-user systems.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let data = match serde_json::to_string_pretty(self) {
            Ok(data) => data,
            Err(e) => {
                tracing::error!("Failed to serialize settings: {}", e);
                return;
            }
        };
        match crate::persistence::write_private_atomic(&path, data.as_bytes()) {
            Ok(_) => tracing::debug!("Saved settings to {:?}", path),
            Err(e) => {
                tracing::error!("Failed to save settings: {}", e);
            }
        }
    }
}

/// Cached scrollback row height for one message, valid for one layout key
/// (a hash of everything but the content width that shapes a row). A zero
/// height means "never measured".
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RowHeightEntry {
    pub key: u64,
    pub height: f32,
    /// The content width the row was measured at.
    pub width: f32,
    /// The height also holds at any content width of at least this: nothing
    /// in the row wrapped. Infinite for a row that wrapped (#465).
    pub fit_width: f32,
}

/// A chat message with metadata
#[derive(Debug, Clone)]
pub struct ChatMessage {
    /// Stable identity retained through echo reconciliation and archival.
    pub message_key: String,
    pub reactions: Vec<super::message_ui::ReactionGroup>,
    pub presentation_revision: u64,
    pub(crate) delivery: super::message_ui::MessageDelivery,
    pub timestamp: String,
    /// Canonical IRCv3 `time` tag retained for ordering and MARKREAD.
    pub server_time: Option<String>,
    /// Stable IRCv3 message identity retained for replay deduplication and REDACT.
    pub msgid: Option<String>,
    /// Authenticated sender identity from the IRCv3 `account` tag.
    pub account: Option<String>,
    /// Operator name from Nefarious `draft/oper-tag`.
    pub oper: Option<String>,
    /// Referenced message ID from `+reply` / legacy `+draft/reply`.
    pub reply_to: Option<String>,
    pub(crate) reply_preview: Option<String>,
    pub sender: String,
    pub content: String,
    pub is_action: bool,
    pub is_system: bool,
    pub is_highlight: bool,
    /// Display-only message (e.g. /lastlog results, /help): excluded from the
    /// on-disk chat log and from /lastlog searches so search output does not
    /// pollute history or match itself on repeated searches.
    pub no_log: bool,
    /// A row this session just sent that an `echo-message` echo has yet to
    /// confirm. Only such rows are paired with an echo: a row loaded from the
    /// local log looks identical (no msgid, no server-time) and must never be
    /// stamped by a new message's echo.
    pub pending_echo: bool,
    /// This row added one to its conversation's unread count. Rows that do
    /// not count (joins, quits, nick, topic and mode changes) sit among the
    /// unread ones, so they are skipped when locating them (#406).
    pub counts_unread: bool,
    /// Parsed formatting + URL segments, computed lazily on first render.
    /// Content never changes after construction, so the cache never invalidates.
    pub render_cache: OnceCell<Vec<RenderSegment>>,
    /// Measured scrollback row height, lazily filled by the virtualized
    /// message list and invalidated whenever the layout key changes.
    pub row_height: Cell<RowHeightEntry>,
}

impl ChatMessage {
    pub fn configure_default_timestamp_format(format: &str) {
        let code = match format {
            "long" => 1,
            "full" => 2,
            _ => 0,
        };
        DEFAULT_SYSTEM_TIMESTAMP_FORMAT.set(code);
    }

    fn default_timestamp_format() -> &'static str {
        DEFAULT_SYSTEM_TIMESTAMP_FORMAT.with(|format| match format.get() {
            1 => "long",
            2 => "full",
            _ => "short",
        })
    }

    /// Render-ready segments for this message, parsed once and cached.
    pub fn render_segments(&self) -> &[RenderSegment] {
        self.render_cache
            .get_or_init(|| layout_irc_text(&self.content))
    }

    /// Mark this message as display-only (not logged, not searchable).
    pub fn without_logging(mut self) -> Self {
        self.no_log = true;
        self
    }

    pub fn new_fmt(sender: &str, content: &str, format: &str) -> Self {
        Self {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: current_time_formatted(format),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: sender.to_string(),
            content: content.to_string(),
            is_action: false,
            is_system: false,
            is_highlight: false,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: OnceCell::new(),
            row_height: Cell::default(),
        }
    }

    pub fn system(content: &str) -> Self {
        Self::system_fmt(content, Self::default_timestamp_format())
    }

    pub fn system_fmt(content: &str, format: &str) -> Self {
        Self {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: current_time_formatted(format),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: "*".to_string(),
            content: content.to_string(),
            is_action: false,
            is_system: true,
            is_highlight: false,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: OnceCell::new(),
            row_height: Cell::default(),
        }
    }

    pub fn action_fmt(sender: &str, content: &str, format: &str) -> Self {
        Self {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: current_time_formatted(format),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: sender.to_string(),
            content: content.to_string(),
            is_action: true,
            is_system: false,
            is_highlight: false,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: OnceCell::new(),
            row_height: Cell::default(),
        }
    }

    pub fn highlighted_fmt(sender: &str, content: &str, format: &str) -> Self {
        Self {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: current_time_formatted(format),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: sender.to_string(),
            content: content.to_string(),
            is_action: false,
            is_system: false,
            is_highlight: true,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: OnceCell::new(),
            row_height: Cell::default(),
        }
    }

    pub fn action_highlighted_fmt(sender: &str, content: &str, format: &str) -> Self {
        Self {
            message_key: super::new_profile_id(),
            reactions: Vec::new(),
            presentation_revision: 0,
            delivery: Default::default(),
            timestamp: current_time_formatted(format),
            server_time: None,
            msgid: None,
            account: None,
            oper: None,
            reply_to: None,
            reply_preview: None,
            sender: sender.to_string(),
            content: content.to_string(),
            is_action: true,
            is_system: false,
            is_highlight: true,
            no_log: false,
            pending_echo: false,
            counts_unread: false,
            render_cache: OnceCell::new(),
            row_height: Cell::default(),
        }
    }

    /// Override timestamp with server-provided time (IRCv3 server-time)
    /// If server_time is Some, use it; otherwise keep existing timestamp
    pub fn with_server_time(mut self, server_time: Option<String>) -> Self {
        if let Some(time) = server_time {
            self.timestamp = time;
        }
        self
    }

    pub fn with_irc_metadata(
        mut self,
        server_time: Option<String>,
        msgid: Option<String>,
        account: Option<String>,
    ) -> Self {
        self.server_time = server_time;
        self.msgid = msgid;
        self.account = account;
        self
    }

    /// Mark this as a row we just sent, awaiting its `echo-message` echo.
    pub fn with_pending_echo(mut self) -> Self {
        self.pending_echo = true;
        self
    }

    pub fn with_oper(mut self, oper: Option<String>) -> Self {
        self.oper = oper;
        self
    }

    pub fn with_reply_to(mut self, reply_to: Option<String>) -> Self {
        self.reply_to = reply_to;
        self
    }
}

/// User mode in a channel (determines prefix and sort order)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UserMode {
    Owner,  // ~
    Admin,  // &
    Op,     // @
    HalfOp, // %
    Voice,  // +
    Normal,
}

impl UserMode {
    fn mode_letter(self) -> Option<char> {
        match self {
            UserMode::Owner => Some('q'),
            UserMode::Admin => Some('a'),
            UserMode::Op => Some('o'),
            UserMode::HalfOp => Some('h'),
            UserMode::Voice => Some('v'),
            UserMode::Normal => None,
        }
    }

    pub fn from_mode_letter(c: char) -> Option<Self> {
        match c {
            'q' => Some(UserMode::Owner),
            'a' => Some(UserMode::Admin),
            'o' => Some(UserMode::Op),
            'h' => Some(UserMode::HalfOp),
            'v' => Some(UserMode::Voice),
            _ => None,
        }
    }

    pub fn prefix(&self) -> &'static str {
        match self {
            UserMode::Owner => "~",
            UserMode::Admin => "&",
            UserMode::Op => "@",
            UserMode::HalfOp => "%",
            UserMode::Voice => "+",
            UserMode::Normal => "",
        }
    }
}

/// IRC identifier case folding advertised by ISUPPORT CASEMAPPING.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaseMapping {
    Ascii,
    StrictRfc1459,
    #[default]
    Rfc1459,
    /// Unicode identifier comparison requested by `UTF8MAPPING=rfc8265`.
    Utf8Rfc8265,
}

#[cfg(test)]
thread_local! {
    /// PRECIS enforcement is the costly fold; tests count it to keep list
    /// maintenance linear.
    static PRECIS_CANONICALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl CaseMapping {
    /// Fold one character under the ASCII-based IRC mappings. Shared by
    /// `canonicalize` and `eq` so the two can never disagree.
    fn fold_char(self, c: char) -> char {
        match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            '[' if self != CaseMapping::Ascii => '{',
            ']' if self != CaseMapping::Ascii => '}',
            '\\' if self != CaseMapping::Ascii => '|',
            '^' if self == CaseMapping::Rfc1459 => '~',
            other => other,
        }
    }

    /// Produce a stable key for an IRC nickname or channel. IRC casemapping is
    /// deliberately ASCII-only; Unicode text outside the IRC identifier range
    /// must not acquire locale- or Unicode-dependent equivalences.
    pub fn canonicalize(self, value: &str) -> String {
        if self == CaseMapping::Utf8Rfc8265 {
            #[cfg(test)]
            PRECIS_CANONICALIZATIONS.with(|calls| calls.set(calls.get() + 1));
            // Invalid PRECIS input must remain distinct instead of being folded
            // into another identifier. Servers should not emit it, but ASCII
            // folding is a deterministic and conservative fallback.
            return UsernameCaseMapped::new()
                .enforce(value)
                .map(|value| value.into_owned())
                .unwrap_or_else(|_| value.to_ascii_lowercase());
        }
        value.chars().map(|c| self.fold_char(c)).collect()
    }

    /// Fold free text, such as a message, so that a casemapped nick or
    /// highlight word can be found in it. The ASCII mappings fold per
    /// character, exactly like `canonicalize`. The rfc8265 profile rejects
    /// spaces, so a whole message would fall back to ASCII folding and never
    /// match a nick like `Élodie`: it is folded word by word instead, and a
    /// word the profile rejects is lowercased (#412).
    pub fn fold_text(self, text: &str) -> String {
        if self != CaseMapping::Utf8Rfc8265 {
            return self.canonicalize(text);
        }
        let mut folded = String::with_capacity(text.len());
        let mut rest = text;
        while !rest.is_empty() {
            let word_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let (word, tail) = rest.split_at(word_len);
            if !word.is_empty() {
                match UsernameCaseMapped::new().enforce(word) {
                    Ok(word) => folded.push_str(&word),
                    Err(_) => folded.push_str(&word.to_lowercase()),
                }
            }
            let space_len = tail
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(tail.len());
            folded.push_str(&tail[..space_len]);
            rest = &tail[space_len..];
        }
        folded
    }

    /// Ordering equivalent to comparing the two `canonicalize` outputs,
    /// without allocating in the ASCII-based mappings: folding is per
    /// character and independent, so comparing folded character streams
    /// gives the same order as comparing the folded strings. Used to sort
    /// tab and user lists that are rebuilt every frame.
    pub fn cmp_canonical(self, left: &str, right: &str) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        if self == CaseMapping::Utf8Rfc8265 {
            return self.canonicalize(left).cmp(&self.canonicalize(right));
        }
        let mut left_chars = left.chars().map(|c| self.fold_char(c));
        let mut right_chars = right.chars().map(|c| self.fold_char(c));
        loop {
            match (left_chars.next(), right_chars.next()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some(a), Some(b)) => match a.cmp(&b) {
                    Ordering::Equal => continue,
                    other => return other,
                },
            }
        }
    }

    /// Compare two identifiers without building canonical keys: the ASCII
    /// mappings fold on the fly, so a comparison allocates nothing.
    pub fn eq(self, left: &str, right: &str) -> bool {
        if self == CaseMapping::Utf8Rfc8265 {
            // PRECIS enforcement has no streaming form.
            return self.canonicalize(left) == self.canonicalize(right);
        }
        left.chars()
            .map(|c| self.fold_char(c))
            .eq(right.chars().map(|c| self.fold_char(c)))
    }
}

/// Server-advertised IRC support that affects routing and user prefixes.
#[derive(Debug, Clone)]
pub struct NetworkSupport {
    /// Complete, case-normalized ISUPPORT state. `None` represents a flag
    /// token and `Some` contains the value after `=`.
    pub isupport: HashMap<String, Option<String>>,
    pub case_mapping: CaseMapping,
    pub channel_types: String,
    pub user_prefixes: String,
    /// Mode letters corresponding position-wise to `user_prefixes`
    /// (from ISUPPORT `PREFIX=(modes)symbols`).
    pub prefix_modes: String,
    /// ISUPPORT CHANMODES groups. They decide which channel modes consume a
    /// parameter, which is essential to keep MODE parameters aligned:
    /// type A (lists; parameter in both directions), type B (parameter in both
    /// directions), type C (parameter only when set), type D (never).
    pub chanmodes_a: String,
    pub chanmodes_b: String,
    pub chanmodes_c: String,
    pub status_prefixes: String,
    pub history_reference_types: String,
    pub history_limit: Option<usize>,
    pub history_retention_secs: Option<u64>,
    pub nick_len: Option<usize>,
    pub channel_len: Option<usize>,
    pub topic_len: Option<usize>,
    pub away_len: Option<usize>,
    pub kick_len: Option<usize>,
    pub monitor_limit: Option<usize>,
    pub watch_limit: Option<usize>,
    pub silence_limit: Option<usize>,
    pub whox: bool,
    pub elist: String,
    pub safelist: bool,
    pub line_len: Option<usize>,
    pub client_tag_deny: Option<String>,
    pub bot_mode: Option<char>,
    pub except_mode: Option<char>,
    pub invex_mode: Option<char>,
    pub extban: Option<String>,
    pub network_name: Option<String>,
    pub utf8_only: bool,
    pub account_required: bool,
    pub multiline_max_bytes: Option<usize>,
    pub multiline_max_lines: Option<usize>,
}

impl Default for NetworkSupport {
    fn default() -> Self {
        Self {
            isupport: HashMap::new(),
            case_mapping: CaseMapping::Rfc1459,
            channel_types: "#&+!".to_string(),
            user_prefixes: "~&@%+".to_string(),
            prefix_modes: "qaohv".to_string(),
            chanmodes_a: "beI".to_string(),
            chanmodes_b: "k".to_string(),
            chanmodes_c: "l".to_string(),
            status_prefixes: "@%+".to_string(),
            history_reference_types: String::new(),
            history_limit: None,
            history_retention_secs: None,
            nick_len: None,
            channel_len: None,
            topic_len: None,
            away_len: None,
            kick_len: None,
            monitor_limit: None,
            watch_limit: None,
            silence_limit: None,
            whox: false,
            elist: String::new(),
            safelist: false,
            line_len: None,
            client_tag_deny: None,
            bot_mode: None,
            except_mode: None,
            invex_mode: None,
            extban: None,
            network_name: None,
            utf8_only: false,
            account_required: false,
            multiline_max_bytes: None,
            multiline_max_lines: None,
        }
    }
}

impl NetworkSupport {
    pub fn has_isupport(&self, name: &str) -> bool {
        self.isupport.contains_key(&name.to_ascii_uppercase())
    }

    pub fn canonicalize(&self, value: &str) -> String {
        if self.case_mapping == CaseMapping::Utf8Rfc8265
            && let Some((first, rest)) = value
                .char_indices()
                .next()
                .filter(|(_, first)| self.channel_types.contains(*first))
                .map(|(index, first)| (first, &value[index + first.len_utf8()..]))
        {
            return format!("{first}{}", self.case_mapping.canonicalize(rest));
        }
        self.case_mapping.canonicalize(value)
    }

    /// See `CaseMapping::fold_text`.
    pub fn fold_text(&self, text: &str) -> String {
        self.case_mapping.fold_text(text)
    }

    /// `canonicalize` ordering without the allocation, for sorting. The
    /// UTF-8 mapping keeps the allocating comparison because of its
    /// channel-prefix preservation (see `canonicalize`).
    pub fn cmp_canonical(&self, left: &str, right: &str) -> std::cmp::Ordering {
        if self.case_mapping == CaseMapping::Utf8Rfc8265 {
            return self.canonicalize(left).cmp(&self.canonicalize(right));
        }
        self.case_mapping.cmp_canonical(left, right)
    }

    pub fn identifiers_equal(&self, left: &str, right: &str) -> bool {
        self.canonicalize(left) == self.canonicalize(right)
    }

    pub fn is_channel(&self, name: &str) -> bool {
        name.chars()
            .next()
            .is_some_and(|c| self.channel_types.contains(c))
    }

    /// Split all advertised status prefixes from a NAMES token. With the
    /// IRCv3 multi-prefix capability a user can carry several prefixes (for
    /// example `@+alice`), all of which must survive later MODE changes.
    pub fn parse_prefixed_nick<'a>(&self, token: &'a str) -> (&'a str, Vec<char>) {
        let mut end = 0;
        let mut modes = Vec::new();
        for (idx, c) in token.char_indices() {
            let Some(prefix_idx) = self.user_prefixes.chars().position(|p| p == c) else {
                break;
            };
            end = idx + c.len_utf8();
            if let Some(letter) = self.prefix_modes.chars().nth(prefix_idx)
                && !modes.contains(&letter)
            {
                modes.push(letter);
            }
        }
        (&token[end..], modes)
    }
}

/// CTCP replies answered per `CTCP_REPLY_WINDOW`. Anyone in a channel can
/// trigger a reply by a single message, so unbounded answering lets one
/// flooder (or many nicks at once) get the client disconnected for excess
/// flood and fingerprint it with VERSION.
pub const CTCP_REPLY_BURST: usize = 5;
pub const CTCP_REPLY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtcpReplyDecision {
    Reply,
    /// Over budget. `first` is set for the first refusal of an over-budget
    /// spell, so the user hears about a flood once rather than per request.
    Suppress {
        first: bool,
    },
}

/// Sliding-window budget for automatic CTCP replies.
#[derive(Debug, Default)]
pub struct CtcpReplyLimiter {
    answered: VecDeque<std::time::Instant>,
    flood_announced: bool,
}

impl CtcpReplyLimiter {
    pub fn check(&mut self, now: std::time::Instant) -> CtcpReplyDecision {
        while self
            .answered
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= CTCP_REPLY_WINDOW)
        {
            self.answered.pop_front();
        }
        if self.answered.len() < CTCP_REPLY_BURST {
            self.answered.push_back(now);
            self.flood_announced = false;
            CtcpReplyDecision::Reply
        } else {
            let first = !self.flood_announced;
            self.flood_announced = true;
            CtcpReplyDecision::Suppress { first }
        }
    }
}

/// Ban list entry
#[derive(Debug, Clone)]
pub struct BanEntry {
    pub mask: String,
    pub set_by: String,
    pub set_time: u64,
    /// `mask` folded under the channel's CASEMAPPING, so matching entries is a
    /// plain comparison (PRECIS folding is too costly to repeat per entry).
    key: String,
}

/// Refresh the entry with the same canonical `key`, or append a new one.
fn upsert_keyed_entry(
    entries: &mut Vec<BanEntry>,
    key: String,
    mask: String,
    set_by: String,
    set_time: u64,
) {
    match entries.iter_mut().find(|entry| entry.key == key) {
        Some(entry) => {
            entry.set_by = set_by;
            entry.set_time = set_time;
        }
        None => entries.push(BanEntry {
            mask,
            set_by,
            set_time,
            key,
        }),
    }
}

/// A user in a channel with mode and away status
#[derive(Debug, Clone)]
pub struct ChannelUser {
    pub nick: String,
    pub mode: UserMode,
    mode_letters: Vec<char>,
    display_prefix: String,
    rank: usize,
    pub away: Option<String>, // None = not away, Some(msg) = away with message
    pub account: Option<String>, // IRCv3 account name
    pub realname: Option<String>, // IRCv3 extended-join / setname value
    pub username: Option<String>,
    pub hostname: Option<String>,
    pub bot: bool,
}

/// Identity and presence data shared across every channel membership and
/// retained for MONITOR/WATCH users who do not share a channel with us.
#[derive(Debug, Clone, Default)]
pub struct KnownUser {
    pub nick: String,
    pub username: Option<String>,
    pub hostname: Option<String>,
    pub account: Option<String>,
    pub realname: Option<String>,
    pub away: Option<String>,
    pub bot: bool,
    pub online: bool,
}

impl ChannelUser {
    pub fn new(nick: String, mode: UserMode) -> Self {
        let mode_letter = mode.mode_letter();
        Self {
            nick,
            mode,
            mode_letters: mode_letter.into_iter().collect(),
            display_prefix: mode.prefix().to_string(),
            rank: match mode {
                UserMode::Owner => 0,
                UserMode::Admin => 1,
                UserMode::Op => 2,
                UserMode::HalfOp => 3,
                UserMode::Voice => 4,
                UserMode::Normal => usize::MAX,
            },
            away: None,
            account: None,
            realname: None,
            username: None,
            hostname: None,
            bot: false,
        }
    }

    pub fn is_away(&self) -> bool {
        self.away.is_some()
    }

    #[cfg(test)]
    pub fn has_mode(&self, mode: UserMode) -> bool {
        if mode == UserMode::Normal {
            self.mode_letters.is_empty()
        } else {
            mode.mode_letter()
                .is_some_and(|letter| self.mode_letters.contains(&letter))
        }
    }

    pub fn prefix(&self) -> &str {
        &self.display_prefix
    }

    fn add_status_mode(&mut self, letter: char, modes: &str, prefixes: &str) {
        if !self.mode_letters.contains(&letter) {
            self.mode_letters.push(letter);
        }
        self.refresh_display_mode(modes, prefixes);
    }

    fn remove_status_mode(&mut self, letter: char, modes: &str, prefixes: &str) {
        self.mode_letters.retain(|existing| *existing != letter);
        self.refresh_display_mode(modes, prefixes);
    }

    fn refresh_display_mode(&mut self, modes: &str, prefixes: &str) {
        let selected = modes
            .chars()
            .enumerate()
            .find(|(_, letter)| self.mode_letters.contains(letter));
        if let Some((rank, letter)) = selected {
            self.rank = rank;
            self.display_prefix = prefixes
                .chars()
                .nth(rank)
                .map(String::from)
                .unwrap_or_default();
            // The top letter sets rank and prefix; the role (the people
            // list's group) is the highest letter that names one, so an
            // extra top mode (`PREFIX=(Yqaohv)`) does not hide +o (#414).
            self.mode = UserMode::from_mode_letter(letter)
                .or_else(|| {
                    modes
                        .chars()
                        .filter(|letter| self.mode_letters.contains(letter))
                        .find_map(UserMode::from_mode_letter)
                })
                .unwrap_or(UserMode::Normal);
        } else {
            self.rank = usize::MAX;
            self.display_prefix.clear();
            self.mode = UserMode::Normal;
        }
    }
}

/// How many departed users' identities a channel remembers.
const MAX_DEPARTED_IDENTITIES: usize = 64;

/// `Channel::first_unread_index` and `unread_mentions`, with what they were
/// worked out from.
#[derive(Clone, Copy, Debug)]
struct UnreadSummary {
    unread: usize,
    revision: u64,
    first: Option<usize>,
    mentions: usize,
}

/// An IRC channel with users and messages
#[derive(Debug, Clone)]
pub struct Channel {
    pub topic: Option<String>,
    pub topic_set_by: Option<String>,
    pub topic_set_time: Option<u64>,
    pub modes: String,            // Channel modes like "+nt"
    pub mode_params: Vec<String>, // Mode parameters (limit, key, etc.)
    pub created: Option<u64>,     // Channel creation timestamp
    /// Private so that every change passes `users_changed`; read through
    /// `users()`.
    users: Vec<ChannelUser>,
    pub(crate) messages: super::scrollback::Scrollback,
    pub unread: usize,
    /// The last answer to "where do the unread rows start", which the
    /// sidebar asks of every conversation on every frame (#466).
    unread_cache: Cell<Option<UnreadSummary>>,
    /// Rows of requested history allowed above the scrollback limit (#450).
    pub(crate) history_overflow: usize,
    pub key: Option<String>, // Channel key for auto-rejoin
    pub bans: Vec<BanEntry>,
    pub ban_list_complete: bool,
    /// Server-defined CHANMODES type-A lists, keyed by mode letter. The
    /// dedicated ban fields remain for settings compatibility and common UI.
    pub mode_lists: HashMap<char, Vec<BanEntry>>,
    pub mode_lists_complete: HashSet<char>,
    /// Lists whose server listing has begun but not yet reached its end
    /// marker; the next entry of a list not in here starts a fresh listing.
    mode_lists_receiving: HashSet<char>,
    pub read_marker: Option<String>,
    /// Whether chat history (from server or local log) has been loaded for this target.
    pub history_loaded: bool,
    /// Whether the local user is currently a member. Query windows are not
    /// channels and therefore leave this false without affecting sends.
    pub joined: bool,
    case_mapping: CaseMapping,
    prefix_modes: String,
    prefix_symbols: String,
    /// Canonical nick key -> position in `users`, so lookups cost one hash
    /// instead of a case-mapped scan. `users` is only mutated inside
    /// `Channel`, which keeps this in step with every reorder.
    user_index: HashMap<String, usize>,
    /// Derived from `users`; cleared by `users_changed`.
    people_index: std::cell::OnceCell<PeopleIndex>,
    names_snapshot: Option<Vec<ChannelUser>>,
    /// Canonical nick key -> position in `names_snapshot`.
    names_index: HashMap<String, usize>,
    mode_parameters: HashMap<char, String>,
    /// `(nick, username, hostname)` of users who recently left, newest last.
    /// A ban set from the user list is `*!user@host`, which only this can
    /// connect back to the nick once the user is gone (#369).
    departed: VecDeque<(String, String, String)>,
}

/// One row of a channel's people list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PeopleRow {
    /// The heading of a role with how many people hold it.
    Group { label: &'static str, count: usize },
    /// A person, by position in the channel's `users`.
    Person(usize),
}

/// The people list's rows and what the header says about them, worked out
/// from the user list once and kept until that list changes.
#[derive(Debug, Clone, Default)]
struct PeopleIndex {
    rows: Vec<PeopleRow>,
    away: usize,
}

impl PeopleIndex {
    /// Each role that has someone, highest first, headed by its name and
    /// count, then its people in the user list's order.
    fn of(users: &[ChannelUser]) -> Self {
        const GROUPS: [(UserMode, &str); 6] = [
            (UserMode::Owner, "Owners"),
            (UserMode::Admin, "Admins"),
            (UserMode::Op, "Operators"),
            (UserMode::HalfOp, "Half-ops"),
            (UserMode::Voice, "Voiced"),
            (UserMode::Normal, "Members"),
        ];
        let mut members: [Vec<usize>; 6] = Default::default();
        let mut away = 0;
        for (position, user) in users.iter().enumerate() {
            if let Some(group) = GROUPS.iter().position(|(mode, _)| *mode == user.mode) {
                members[group].push(position);
            }
            away += user.is_away() as usize;
        }
        let mut rows = Vec::with_capacity(users.len() + GROUPS.len());
        for ((_, label), people) in GROUPS.iter().zip(members) {
            if people.is_empty() {
                continue;
            }
            rows.push(PeopleRow::Group {
                label,
                count: people.len(),
            });
            rows.extend(people.into_iter().map(PeopleRow::Person));
        }
        Self { rows, away }
    }
}

impl Channel {
    fn people(&self) -> &PeopleIndex {
        self.people_index
            .get_or_init(|| PeopleIndex::of(&self.users))
    }

    /// Everyone in the channel, highest role first, then by nickname.
    pub(crate) fn users(&self) -> &[ChannelUser] {
        &self.users
    }

    /// The members of a channel that is being merged into another.
    pub(crate) fn into_users(self) -> Vec<ChannelUser> {
        self.users
    }

    /// The people list as rows, grouped by role. Built when first asked for
    /// after the user list changed, not on every frame.
    pub(crate) fn people_rows(&self) -> &[PeopleRow] {
        &self.people().rows
    }

    /// Every change to `users` goes through here, so what was worked out
    /// from the old list is dropped.
    fn users_changed(&mut self) {
        self.people_index.take();
    }

    /// Where the unread rows start: the oldest of the newest `unread` rows
    /// that counted toward it. Rows that never counted (joins, quits, nick,
    /// topic and mode changes) sit among them, so a plain count back from
    /// the newest row drifted (#406). `Some(0)` when the counted rows were
    /// trimmed away with old scrollback.
    pub(crate) fn first_unread_index(&self) -> Option<usize> {
        self.unread_summary().first
    }

    /// How many of the unread messages mention the user.
    pub(crate) fn unread_mentions(&self) -> usize {
        self.unread_summary().mentions
    }

    /// Both answers from one pass, reused until the count or the rows change.
    fn unread_summary(&self) -> UnreadSummary {
        let revision = self.messages.revision();
        if let Some(cached) = self.unread_cache.get()
            && cached.unread == self.unread
            && cached.revision == revision
        {
            return cached;
        }
        let mut summary = UnreadSummary {
            unread: self.unread,
            revision,
            first: None,
            mentions: 0,
        };
        if self.unread > 0 {
            summary.first = Some(0);
            let mut remaining = self.unread;
            for (index, message) in self.messages.iter().enumerate().rev() {
                if message.counts_unread {
                    summary.mentions += usize::from(message.is_highlight);
                    remaining -= 1;
                    if remaining == 0 {
                        summary.first = Some(index);
                        break;
                    }
                }
            }
        }
        self.unread_cache.set(Some(summary));
        summary
    }

    /// How many rows after `position` counted as unread.
    pub(crate) fn unread_rows_after(&self, position: usize) -> usize {
        self.messages
            .iter()
            .skip(position + 1)
            .filter(|message| message.counts_unread)
            .count()
    }

    pub fn new() -> Self {
        Self {
            topic: None,
            topic_set_by: None,
            topic_set_time: None,
            modes: String::new(),
            mode_params: Vec::new(),
            created: None,
            users: Vec::new(),
            messages: Default::default(),
            unread: 0,
            unread_cache: Cell::new(None),
            history_overflow: 0,
            key: None,
            bans: Vec::new(),
            ban_list_complete: false,
            mode_lists: HashMap::new(),
            mode_lists_complete: HashSet::new(),
            mode_lists_receiving: HashSet::new(),
            read_marker: None,
            history_loaded: false,
            joined: false,
            case_mapping: CaseMapping::Rfc1459,
            prefix_modes: "qaohv".to_string(),
            prefix_symbols: "~&@%+".to_string(),
            user_index: HashMap::new(),
            people_index: std::cell::OnceCell::new(),
            names_snapshot: None,
            names_index: HashMap::new(),
            mode_parameters: HashMap::new(),
            departed: VecDeque::new(),
        }
    }

    pub fn set_case_mapping(&mut self, case_mapping: CaseMapping) {
        if self.case_mapping == case_mapping {
            return;
        }
        self.case_mapping = case_mapping;
        // Sort order and both lookup indexes are derived from the mapping.
        self.sort_users();
        self.rebuild_names_index();
        self.rekey_mode_lists();
    }

    /// Replace the topic together with its attribution so a stale setter or
    /// time never outlives the topic it described. An empty topic means none.
    pub fn set_topic(
        &mut self,
        topic: Option<String>,
        set_by: Option<String>,
        set_time: Option<u64>,
    ) {
        self.topic = topic.filter(|topic| !topic.is_empty());
        if self.topic.is_some() {
            self.topic_set_by = set_by;
            self.topic_set_time = set_time;
        } else {
            self.topic_set_by = None;
            self.topic_set_time = None;
        }
    }

    pub fn set_prefix_schema(&mut self, modes: &str, symbols: &str) {
        if modes.chars().count() != symbols.chars().count() || symbols.is_empty() {
            return;
        }
        self.prefix_modes = modes.to_string();
        self.prefix_symbols = symbols.to_string();
        for user in &mut self.users {
            user.refresh_display_mode(&self.prefix_modes, &self.prefix_symbols);
        }
        self.users_changed();
        if let Some(snapshot) = &mut self.names_snapshot {
            for user in snapshot {
                user.refresh_display_mode(&self.prefix_modes, &self.prefix_symbols);
            }
        }
        self.sort_users();
    }

    /// Record one entry of a server list reply (367, 346, 348, 728). The first
    /// entry of a listing replaces whatever an earlier listing left behind, so
    /// an entry another op removed while we were away does not linger; the
    /// rest of the listing accumulates. `complete_mode_list` ends the listing.
    pub fn record_mode_list_reply(
        &mut self,
        mode: char,
        mask: String,
        set_by: String,
        set_time: u64,
    ) {
        if self.mode_lists_receiving.insert(mode) {
            self.clear_mode_list(mode);
        }
        // The mask is folded once and shared by both stored lists.
        let key = self.case_mapping.canonicalize(&mask);
        if mode == 'b' {
            // Overlapping requests can list the same mask twice; a re-listed
            // ban replaces its earlier entry instead of duplicating it.
            upsert_keyed_entry(
                &mut self.bans,
                key.clone(),
                mask.clone(),
                set_by.clone(),
                set_time,
            );
        }
        let entries = self.mode_lists.entry(mode).or_default();
        upsert_keyed_entry(entries, key, mask, set_by, set_time);
    }

    /// Re-fold the stored masks after the network's CASEMAPPING changed.
    fn rekey_mode_lists(&mut self) {
        let mapping = self.case_mapping;
        for entry in self
            .bans
            .iter_mut()
            .chain(self.mode_lists.values_mut().flatten())
        {
            entry.key = mapping.canonicalize(&entry.mask);
        }
    }

    /// Mark a list fully received. An end marker with no entries before it is
    /// the server saying the list is empty, which also supersedes our copy.
    pub fn complete_mode_list(&mut self, mode: char) {
        if !self.mode_lists_receiving.remove(&mode) {
            self.clear_mode_list(mode);
        }
        self.mode_lists_complete.insert(mode);
    }

    /// Forget listings that will never reach their end marker (the connection
    /// is gone), so the next listing starts fresh instead of continuing them.
    pub fn abandon_mode_list_bursts(&mut self) {
        self.mode_lists_receiving.clear();
    }

    fn clear_mode_list(&mut self, mode: char) {
        self.mode_lists.remove(&mode);
        if mode == 'b' {
            self.bans.clear();
        }
    }

    pub fn apply_mode_list_change(&mut self, sign: char, mode: char, mask: &str, setter: &str) {
        // Masks match under the network's CASEMAPPING, like nicks and channels.
        let key = self.case_mapping.canonicalize(mask);
        if sign == '+' {
            let entries = self.mode_lists.entry(mode).or_default();
            upsert_keyed_entry(
                entries,
                key.clone(),
                mask.to_string(),
                setter.to_string(),
                0,
            );
            if mode == 'b' && !self.bans.iter().any(|entry| entry.key == key) {
                self.bans.push(BanEntry {
                    mask: mask.to_string(),
                    set_by: setter.to_string(),
                    set_time: 0,
                    key,
                });
            }
        } else {
            if let Some(entries) = self.mode_lists.get_mut(&mode) {
                entries.retain(|entry| entry.key != key);
            }
            if mode == 'b' {
                self.bans.retain(|entry| entry.key != key);
            }
        }
    }

    pub fn add_user(&mut self, nick: &str, mode: UserMode) {
        self.add_user_with_prefixes(nick, mode, "~&@%+");
    }

    /// Merge colliding conversations in one user-list rebuild. Identity fields
    /// and status modes must survive even when the oldest tab was unjoined.
    pub(crate) fn merge_users(&mut self, users: Vec<ChannelUser>) {
        for user in users {
            if let Some(existing) = self.get_user_mut(&user.nick) {
                for mode in user.mode_letters {
                    if !existing.mode_letters.contains(&mode) {
                        existing.mode_letters.push(mode);
                    }
                }
                if existing.username.is_none() {
                    existing.username = user.username;
                }
                if existing.hostname.is_none() {
                    existing.hostname = user.hostname;
                }
                if existing.account.is_none() {
                    existing.account = user.account;
                }
                if existing.realname.is_none() {
                    existing.realname = user.realname;
                }
                if existing.away.is_none() {
                    existing.away = user.away;
                }
                existing.bot |= user.bot;
            } else {
                self.users.push(user);
            }
        }
        for user in &mut self.users {
            user.refresh_display_mode(&self.prefix_modes, &self.prefix_symbols);
        }
        self.sort_users();
    }

    pub(crate) fn merge_metadata_from(&mut self, other: &Self) {
        if self.topic.is_none() {
            self.topic = other.topic.clone();
            self.topic_set_by = other.topic_set_by.clone();
            self.topic_set_time = other.topic_set_time;
        }
        if self.key.is_none() {
            self.key = other.key.clone();
        }
        if self.created.is_none() {
            self.created = other.created;
        }
        for mode in other
            .modes
            .chars()
            .filter(|mode| !matches!(mode, '+' | '-'))
        {
            if !self.modes.contains(mode) {
                self.apply_channel_mode(
                    '+',
                    mode,
                    other.mode_parameters.get(&mode).map(String::as_str),
                );
            }
        }
        for (mode, entries) in &other.mode_lists {
            let list = self.mode_lists.entry(*mode).or_default();
            for entry in entries {
                if !list
                    .iter()
                    .any(|existing| self.case_mapping.eq(&existing.mask, &entry.mask))
                {
                    list.push(entry.clone());
                }
            }
        }
        for entry in &other.bans {
            if !self
                .bans
                .iter()
                .any(|existing| self.case_mapping.eq(&existing.mask, &entry.mask))
            {
                self.bans.push(entry.clone());
            }
        }
        self.mode_lists_complete.extend(&other.mode_lists_complete);
        self.ban_list_complete |= other.ban_list_complete;
        if self.read_marker < other.read_marker {
            self.read_marker.clone_from(&other.read_marker);
        }
    }

    pub fn add_user_with_prefixes(&mut self, nick: &str, mode: UserMode, prefixes: &str) {
        let clean_nick = nick.trim_start_matches(|c| prefixes.contains(c));
        // Ignore tokens that are only mode prefixes (e.g. a stray "@"): they would
        // otherwise insert a blank-nick, unremovable user into the list.
        if clean_nick.is_empty() {
            return;
        }
        let letters: Vec<char> = mode.mode_letter().into_iter().collect();
        let key = self.case_mapping.canonicalize(clean_nick);
        if let Some(pos) = self.user_index.get(&key).copied() {
            if !letters.is_empty() {
                self.users_changed();
                for letter in &letters {
                    self.users[pos].add_status_mode(
                        *letter,
                        &self.prefix_modes,
                        &self.prefix_symbols,
                    );
                }
                self.reposition_user(clean_nick);
            }
        } else {
            let mut user = ChannelUser::new(clean_nick.to_string(), UserMode::Normal);
            for letter in &letters {
                user.add_status_mode(*letter, &self.prefix_modes, &self.prefix_symbols);
            }
            self.insert_user_sorted(key, user);
        }

        // A JOIN can interleave with a multi-line NAMES response. Mirror that
        // membership into the pending snapshot so it is not lost at 366.
        self.snapshot_add(clean_nick, &letters);
    }

    /// Insert `user` at the position that keeps `users` ordered by
    /// (rank, case-mapped nick): a binary search plus one shift, not a re-sort
    /// of the whole list, so JOIN storms on a big channel stay cheap.
    fn insert_user_sorted(&mut self, key: String, user: ChannelUser) {
        let mapping = self.case_mapping;
        let pos = self.users.partition_point(|existing| {
            existing.rank < user.rank
                || (existing.rank == user.rank && mapping.canonicalize(&existing.nick) < key)
        });
        for slot in self.user_index.values_mut() {
            if *slot >= pos {
                *slot += 1;
            }
        }
        self.users.insert(pos, user);
        self.user_index.insert(key, pos);
        self.users_changed();
    }

    fn remove_user_at(&mut self, pos: usize) -> ChannelUser {
        self.users_changed();
        let user = self.users.remove(pos);
        self.user_index
            .remove(&self.case_mapping.canonicalize(&user.nick));
        for slot in self.user_index.values_mut() {
            if *slot > pos {
                *slot -= 1;
            }
        }
        user
    }

    /// Move one user to where its current rank and nick belong.
    fn reposition_user(&mut self, nick: &str) {
        if let Some(pos) = self.user_position(nick) {
            let user = self.remove_user_at(pos);
            let key = self.case_mapping.canonicalize(&user.nick);
            self.insert_user_sorted(key, user);
        }
    }

    fn user_position(&self, nick: &str) -> Option<usize> {
        self.user_index
            .get(&self.case_mapping.canonicalize(nick))
            .copied()
    }

    /// The pending-NAMES copy of a user, if a burst is in progress.
    fn snapshot_user_mut(&mut self, nick: &str) -> Option<&mut ChannelUser> {
        let snapshot = self.names_snapshot.as_mut()?;
        let slot = *self
            .names_index
            .get(&self.case_mapping.canonicalize(nick))?;
        snapshot.get_mut(slot)
    }

    /// Add or update a user in the pending NAMES snapshot.
    fn snapshot_add(&mut self, nick: &str, modes: &[char]) {
        let Some(snapshot) = self.names_snapshot.as_mut() else {
            return;
        };
        let key = self.case_mapping.canonicalize(nick);
        let slot = match self.names_index.get(&key).copied() {
            Some(slot) => slot,
            None => {
                snapshot.push(ChannelUser::new(nick.to_string(), UserMode::Normal));
                self.names_index.insert(key, snapshot.len() - 1);
                snapshot.len() - 1
            }
        };
        for mode in modes {
            snapshot[slot].add_status_mode(*mode, &self.prefix_modes, &self.prefix_symbols);
        }
    }

    fn snapshot_remove(&mut self, nick: &str) {
        let Some(snapshot) = self.names_snapshot.as_mut() else {
            return;
        };
        let Some(slot) = self
            .names_index
            .remove(&self.case_mapping.canonicalize(nick))
        else {
            return;
        };
        // Snapshot order is irrelevant (366 sorts), so fill the hole with the
        // last entry and repoint that entry's index.
        snapshot.swap_remove(slot);
        if let Some(moved) = snapshot.get(slot) {
            self.names_index
                .insert(self.case_mapping.canonicalize(&moved.nick), slot);
        }
    }

    fn snapshot_rename(&mut self, old_nick: &str, new_nick: &str) {
        if self.names_snapshot.is_none() {
            return;
        }
        let old_key = self.case_mapping.canonicalize(old_nick);
        let new_key = self.case_mapping.canonicalize(new_nick);
        let Some(slot) = self.names_index.get(&old_key).copied() else {
            return;
        };
        if old_key != new_key && self.names_index.contains_key(&new_key) {
            // The new nick is already present: drop the old entry rather than
            // duplicating a member.
            self.snapshot_remove(old_nick);
            return;
        }
        if let Some(snapshot) = self.names_snapshot.as_mut() {
            snapshot[slot].nick = new_nick.to_string();
        }
        self.names_index.remove(&old_key);
        self.names_index.insert(new_key, slot);
    }

    /// Re-key the pending NAMES snapshot after the case mapping changed.
    /// Nicks that now collapse to one key are the same member, so keep only
    /// the highest-ranked of them, as `sort_users` does for the visible list:
    /// an entry left in the snapshot but out of the index could no longer be
    /// reached by a PART, MODE or NICK and would come back at 366 as a ghost.
    fn rebuild_names_index(&mut self) {
        self.names_index.clear();
        let Some(snapshot) = self.names_snapshot.take() else {
            return;
        };
        let mapping = self.case_mapping;
        let mut keyed: Vec<(String, ChannelUser)> = snapshot
            .into_iter()
            .map(|user| (mapping.canonicalize(&user.nick), user))
            .collect();
        // Stable, so equal ranks keep the order they were streamed in.
        keyed.sort_by_key(|(_, user)| user.rank);
        let mut deduped = Vec::with_capacity(keyed.len());
        for (key, user) in keyed {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.names_index.entry(key) {
                slot.insert(deduped.len());
                deduped.push(user);
            }
        }
        self.names_snapshot = Some(deduped);
    }

    /// Start an authoritative NAMES snapshot. The visible membership is left
    /// untouched until RPL_ENDOFNAMES, avoiding partial-list flicker.
    pub fn begin_user_burst(&mut self) {
        // A burst that never reaches RPL_ENDOFNAMES is dropped by the events
        // that end it (`abandon_user_burst` on disconnect or reconnect, our
        // own JOIN, PART or KICK), never by elapsed time: a network stall in
        // the middle of one reply must not discard the names already
        // received.
        if self.names_snapshot.is_none() {
            self.names_snapshot = Some(Vec::new());
            self.names_index.clear();
        }
    }

    /// Drop a NAMES burst that will never reach RPL_ENDOFNAMES (its
    /// connection is gone, or we joined or left the channel). Without this
    /// the next 353 would be appended to the dead burst and its names
    /// resurrected as ghost members at 366.
    pub fn abandon_user_burst(&mut self) {
        self.names_snapshot = None;
        self.names_index.clear();
    }

    /// Insert a user into the pending NAMES snapshot. Used while streaming a
    /// burst, where a per-insert visible-list sort would make a large join
    /// O(N²·logN). The caller must invoke `finish_user_burst` at 366.
    #[cfg(test)]
    pub fn add_user_burst_modes(&mut self, clean_nick: &str, modes: &[UserMode]) {
        let letters: Vec<char> = modes.iter().filter_map(|mode| mode.mode_letter()).collect();
        self.add_user_burst_status_modes(clean_nick, &letters);
    }

    pub fn add_user_burst_status_modes(&mut self, clean_nick: &str, modes: &[char]) {
        if clean_nick.is_empty() {
            return;
        }
        self.begin_user_burst();
        self.snapshot_add(clean_nick, modes);
    }

    /// Atomically replace membership with the authoritative NAMES snapshot,
    /// preserving IRCv3 metadata for users who are still present.
    pub fn finish_user_burst(&mut self) {
        let Some(mut snapshot) = self.names_snapshot.take() else {
            return;
        };
        self.names_index = HashMap::new();
        for fresh in &mut snapshot {
            if let Some(previous) = self.user_position(&fresh.nick).map(|pos| &self.users[pos]) {
                fresh.away = previous.away.clone();
                fresh.account = previous.account.clone();
                fresh.realname = previous.realname.clone();
                fresh.username = previous.username.clone();
                fresh.hostname = previous.hostname.clone();
                fresh.bot = previous.bot;
            }
        }
        self.users = snapshot;
        self.sort_users();
    }

    pub fn add_user_status_mode(&mut self, nick: &str, mode: char) {
        let modes = self.prefix_modes.clone();
        let symbols = self.prefix_symbols.clone();
        if let Some(user) = self.get_user_mut(nick) {
            user.add_status_mode(mode, &modes, &symbols);
        }
        if let Some(user) = self.snapshot_user_mut(nick) {
            user.add_status_mode(mode, &modes, &symbols);
        }
        self.reposition_user(nick);
    }

    #[cfg(test)]
    pub fn remove_user_mode(&mut self, nick: &str, mode: UserMode) {
        let Some(mode) = mode.mode_letter() else {
            return;
        };
        self.remove_user_status_mode(nick, mode);
    }

    pub fn remove_user_status_mode(&mut self, nick: &str, mode: char) {
        let modes = self.prefix_modes.clone();
        let symbols = self.prefix_symbols.clone();
        if let Some(user) = self.get_user_mut(nick) {
            user.remove_status_mode(mode, &modes, &symbols);
        }
        if let Some(user) = self.snapshot_user_mut(nick) {
            user.remove_status_mode(mode, &modes, &symbols);
        }
        self.reposition_user(nick);
    }

    pub fn apply_channel_mode_flag(&mut self, sign: char, mode: char) {
        if sign == '+' {
            if !self.modes.contains(mode) {
                if self.modes.starts_with('+') {
                    self.modes.push(mode);
                } else {
                    self.modes = format!("+{}", mode);
                }
            }
        } else if sign == '-' {
            self.modes.retain(|c| c != mode);
            if self.modes == "+" {
                self.modes.clear();
            }
        }
        if sign == '-' {
            self.mode_parameters.remove(&mode);
        }
        self.rebuild_mode_params();
    }

    pub fn apply_channel_mode(&mut self, sign: char, mode: char, parameter: Option<&str>) {
        if sign == '+' {
            if let Some(parameter) = parameter {
                self.mode_parameters.insert(mode, parameter.to_string());
                // The key a rejoin must present follows the channel's +k.
                if mode == 'k' {
                    self.key = Some(parameter.to_string());
                }
            }
        } else if sign == '-' {
            self.mode_parameters.remove(&mode);
            if mode == 'k' {
                self.key = None;
            }
        }
        self.apply_channel_mode_flag(sign, mode);
    }

    pub fn set_channel_modes_from_reply(
        &mut self,
        modes: &str,
        params: &[String],
        support: &NetworkSupport,
    ) {
        self.modes.clear();
        self.mode_params.clear();
        self.mode_parameters.clear();
        let known_key = self.key.clone();
        let mut sign = '+';
        let mut param_idx = 0;
        for mode in modes.chars() {
            match mode {
                '+' | '-' => sign = mode,
                mode => {
                    // CHANMODES list modes (type A: bans, exceptions, invite
                    // masks) always take a parameter, in either direction.
                    let takes_parameter = support.chanmodes_a.contains(mode)
                        || support.chanmodes_b.contains(mode)
                        || (sign == '+' && support.chanmodes_c.contains(mode));
                    let parameter = if takes_parameter {
                        let value = params.get(param_idx).map(String::as_str);
                        if value.is_some() {
                            param_idx += 1;
                        }
                        value
                    } else {
                        None
                    };
                    self.apply_channel_mode(sign, mode, parameter);
                }
            }
        }
        // Servers that hide the key from non-operators answer `+k *` (or
        // InspIRCd's `+k <key>`); the placeholder is not a key and must not
        // displace the one we hold.
        match self.mode_parameters.get(&'k').map(String::as_str) {
            Some("*" | "<key>") => self.key = known_key,
            // The reply is the complete mode set of a channel we are in: with
            // no +k, a key kept from an earlier visit is stale, and a rejoin
            // or /cycle would present it.
            None if self.joined => self.key = None,
            _ => {}
        }
        self.rebuild_mode_params();
    }

    fn rebuild_mode_params(&mut self) {
        self.mode_params = self
            .modes
            .chars()
            .filter(|c| *c != '+' && *c != '-')
            .filter_map(|mode| self.mode_parameters.get(&mode).cloned())
            .collect();
    }

    pub fn remove_user(&mut self, nick: &str) {
        if let Some(pos) = self.user_position(nick) {
            let user = self.remove_user_at(pos);
            if let (Some(username), Some(hostname)) = (user.username, user.hostname) {
                self.remember_departed(user.nick, username, hostname);
            }
        }
        self.snapshot_remove(nick);
    }

    fn remember_departed(&mut self, nick: String, username: String, hostname: String) {
        let mapping = self.case_mapping;
        self.departed
            .retain(|(known, _, _)| !mapping.eq(known, &nick));
        self.departed.push_back((nick, username, hostname));
        while self.departed.len() > MAX_DEPARTED_IDENTITIES {
            self.departed.pop_front();
        }
    }

    /// The `(username, hostname)` a user who has since left had, if known.
    pub fn departed_identity(&self, nick: &str) -> Option<(&str, &str)> {
        self.departed
            .iter()
            .rev()
            .find(|(known, _, _)| self.case_mapping.eq(known, nick))
            .map(|(_, username, hostname)| (username.as_str(), hostname.as_str()))
    }

    pub fn clear_users(&mut self) {
        self.departed.clear();
        self.users.clear();
        self.users_changed();
        self.user_index.clear();
        self.names_snapshot = None;
        self.names_index.clear();
    }

    pub fn rename_user(&mut self, old_nick: &str, new_nick: &str) {
        // If the target nick already exists as a different user, drop the old entry
        // rather than creating a duplicate (can happen with out-of-order NICK/JOIN).
        // A pure case change of the same nick still falls through to the rename.
        let target_exists =
            !self.case_mapping.eq(old_nick, new_nick) && self.user_position(new_nick).is_some();
        if let Some(pos) = self.user_position(old_nick) {
            let mut user = self.remove_user_at(pos);
            if !target_exists {
                user.nick = new_nick.to_string();
                let key = self.case_mapping.canonicalize(new_nick);
                self.insert_user_sorted(key, user);
            }
        }
        self.snapshot_rename(old_nick, new_nick);
    }

    /// Append a message, trimming the scrollback to at most `max` messages.
    /// Used by callers that push directly to `messages` (e.g. Quit/Nick loops
    /// over all channels) so they respect the same cap as add_message_to_channel.
    /// Append `msg`, dropping the oldest rows beyond `max`. A message whose
    /// msgid is already here is a duplicate and is not added: returns
    /// whether it was.
    pub fn push_trimmed(&mut self, msg: ChatMessage, max: usize) -> bool {
        if msg
            .msgid
            .as_ref()
            .is_some_and(|id| self.messages.server_position(id).is_some())
        {
            return false;
        }
        self.messages.push_back(msg);
        // Requested history gives its extra room back a row at a time, so
        // what is being read does not vanish with the next line (#450).
        self.history_overflow = self.history_overflow.saturating_sub(1);
        if max > 0 {
            let limit = max.saturating_add(self.history_overflow);
            while self.messages.len() > limit {
                self.messages.pop_front();
            }
        }
        true
    }

    pub(crate) fn replace_history(&mut self, mut rows: VecDeque<ChatMessage>, max: usize) {
        if max > 0 && rows.len() > max {
            rows.drain(..rows.len() - max);
        }
        self.messages = rows.into();
    }

    pub fn redact_message(&mut self, msgid: &str) -> bool {
        let Some(position) = self.messages.server_position(msgid) else {
            return false;
        };
        // counts_unread remembers whether a row originally counted, even
        // after reading it. Only a row in the still-unread tail can reduce it.
        if self.messages[position].counts_unread
            && self
                .first_unread_index()
                .is_some_and(|first| position >= first)
        {
            self.unread -= 1;
        }
        self.messages.redact(msgid);
        true
    }

    pub fn has_user(&self, nick: &str) -> bool {
        self.get_user(nick).is_some()
    }

    pub fn get_user(&self, nick: &str) -> Option<&ChannelUser> {
        self.user_position(nick).map(|pos| &self.users[pos])
    }

    fn get_user_mut(&mut self, nick: &str) -> Option<&mut ChannelUser> {
        let pos = self.user_position(nick)?;
        // The caller may change the mode or the away state.
        self.users_changed();
        self.users.get_mut(pos)
    }

    fn sort_users(&mut self) {
        // Decorate-sort-undecorate: canonicalizing inside the comparator would
        // allocate two Strings per comparison; computing each key once makes
        // this one allocation per user regardless of list size. The keys then
        // become the lookup index, so no second pass is needed.
        self.users_changed();
        let mapping = self.case_mapping;
        let users = std::mem::take(&mut self.users);
        let mut keyed: Vec<(usize, String, ChannelUser)> = users
            .into_iter()
            .map(|user| {
                let key = mapping.canonicalize(&user.nick);
                (user.rank, key, user)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        self.user_index.clear();
        self.users = Vec::with_capacity(keyed.len());
        for (_, key, user) in keyed {
            // Nicks that collapse to one key (a changed case mapping) are the
            // same member: keep the first, highest-ranked entry.
            if let std::collections::hash_map::Entry::Vacant(slot) = self.user_index.entry(key) {
                slot.insert(self.users.len());
                self.users.push(user);
            }
        }
    }

    /// IRCv3 away-notify: update user's away status
    #[cfg(test)]
    pub fn set_user_away(&mut self, nick: &str, away_msg: Option<String>) {
        if let Some(user) = self.get_user_mut(nick) {
            user.away = away_msg.clone();
        }
        if let Some(user) = self.snapshot_user_mut(nick) {
            user.away = away_msg;
        }
    }

    /// IRCv3 account-notify: update user's logged-in account
    pub fn set_user_account(&mut self, nick: &str, account: Option<String>) {
        if let Some(user) = self.get_user_mut(nick) {
            user.account = account.clone();
        }
        if let Some(user) = self.snapshot_user_mut(nick) {
            user.account = account;
        }
    }

    /// IRCv3 extended-join / setname: retain the user's current real name.
    pub fn set_user_realname(&mut self, nick: &str, realname: Option<String>) {
        if let Some(user) = self.get_user_mut(nick) {
            user.realname = realname.clone();
        }
        if let Some(user) = self.snapshot_user_mut(nick) {
            user.realname = realname;
        }
    }

    #[cfg(test)]
    pub fn apply_user_identity(&mut self, identity: &KnownUser) {
        let key = self.case_mapping.canonicalize(&identity.nick);
        self.apply_folded_identity(identity, self.case_mapping, &key);
    }

    /// `key` is the nick already folded under `mapping`, so that telling
    /// every conversation about one user folds it once, not once each (#469).
    pub(crate) fn apply_folded_identity(
        &mut self,
        identity: &KnownUser,
        mapping: CaseMapping,
        key: &str,
    ) {
        fn copy_identity(user: &mut ChannelUser, identity: &KnownUser) {
            user.username = identity.username.clone();
            user.hostname = identity.hostname.clone();
            user.account = identity.account.clone();
            user.realname = identity.realname.clone();
            user.away = identity.away.clone();
            user.bot = identity.bot;
        }

        // One key serves both lookups; this runs once per channel for every
        // NAMES/WHO/WHOX entry, so it must not scan the user list.
        let folded;
        let key = if self.case_mapping == mapping {
            key
        } else {
            folded = self.case_mapping.canonicalize(&identity.nick);
            &folded
        };
        if let Some(pos) = self.user_index.get(key).copied() {
            copy_identity(&mut self.users[pos], identity);
            self.users_changed();
        }
        if let Some(snapshot) = self.names_snapshot.as_mut()
            && let Some(slot) = self.names_index.get(key).copied()
        {
            copy_identity(&mut snapshot[slot], identity);
        }
    }

    /// Get count of away users
    pub fn away_count(&self) -> usize {
        self.people().away
    }
}

/// Entry in the channel list dialog. Derived keys (lowercase name, stripped
/// topic) are computed once at insert so filtering and sorting up to 50k rows
/// is allocation-free.
#[derive(Debug, Clone)]
pub struct ChannelListEntry {
    pub name: String,
    pub user_count: usize,
    /// Lowercased name, for filtering and sorting.
    pub name_lower: String,
    /// Topic with IRC formatting stripped, for display.
    pub topic_clean: String,
    /// Lowercased stripped topic, for filtering and sorting.
    pub topic_lower: String,
}

impl ChannelListEntry {
    pub fn new(name: String, user_count: usize, topic: String) -> Self {
        let name_lower = name.to_lowercase();
        let topic_clean = strip_irc_formatting(&topic);
        let topic_lower = topic_clean.to_lowercase();
        Self {
            name,
            user_count,
            name_lower,
            topic_clean,
            topic_lower,
        }
    }
}

/// Tab completion state
#[derive(Debug, Clone)]
pub struct TabCompletion {
    pub matches: Vec<String>,
    pub index: usize,
    /// Input before the original token being completed.
    pub base: String,
    /// Text appended after each candidate (`": "` for a leading nick, a
    /// single space for commands and other nick positions).
    pub suffix: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people(channel: &Channel) -> Vec<String> {
        channel
            .people_rows()
            .iter()
            .map(|row| match row {
                PeopleRow::Group { label, count } => format!("[{label} {count}]"),
                PeopleRow::Person(index) => channel.users[*index].nick.clone(),
            })
            .collect()
    }

    #[test]
    fn the_people_index_follows_every_change_to_the_user_list() {
        fn check(channel: &Channel, step: &str) {
            assert_eq!(
                channel.people_rows(),
                PeopleIndex::of(&channel.users).rows.as_slice(),
                "after {step}"
            );
            assert_eq!(
                channel.away_count(),
                channel.users.iter().filter(|user| user.is_away()).count(),
                "away count after {step}"
            );
        }
        let mut channel = Channel::new();
        check(&channel, "nothing");
        channel.add_user("bob", UserMode::Op);
        check(&channel, "add_user");
        channel.add_user("carol", UserMode::Normal);
        channel.add_user("dave", UserMode::Normal);
        check(&channel, "more users");
        channel.add_user_status_mode("carol", 'v');
        check(&channel, "add_user_status_mode");
        channel.remove_user_status_mode("carol", 'v');
        check(&channel, "remove_user_status_mode");
        channel.remove_user_mode("bob", UserMode::Op);
        check(&channel, "remove_user_mode");
        channel.set_user_away("carol", Some("gone".into()));
        check(&channel, "set_user_away");
        assert_eq!(channel.away_count(), 1);
        channel.rename_user("carol", "carla");
        check(&channel, "rename_user");
        channel.remove_user("bob");
        check(&channel, "remove_user");
        channel.merge_users(vec![ChannelUser::new("erin".into(), UserMode::Voice)]);
        check(&channel, "merge_users");
        channel.set_prefix_schema("qaohv", "~&@%+");
        check(&channel, "set_prefix_schema");
        channel.apply_user_identity(&KnownUser {
            nick: "erin".into(),
            username: Some("e".into()),
            hostname: Some("host".into()),
            account: None,
            realname: None,
            away: Some("lunch".into()),
            bot: false,
            online: true,
        });
        check(&channel, "apply_user_identity");
        channel.begin_user_burst();
        channel.add_user_burst_modes("zed", &[UserMode::Owner]);
        channel.finish_user_burst();
        check(&channel, "a NAMES burst");
        channel.clear_users();
        check(&channel, "clear_users");
        assert!(channel.people_rows().is_empty());
    }

    #[test]
    fn the_people_index_is_built_once_until_the_users_change() {
        let mut channel = Channel::new();
        channel.add_user("bob", UserMode::Op);
        let built = channel.people_rows().as_ptr();
        assert_eq!(built, channel.people_rows().as_ptr(), "reused, not rebuilt");
        assert_eq!(channel.away_count(), 0);
        assert_eq!(built, channel.people_rows().as_ptr());
        channel.add_user("carol", UserMode::Normal);
        assert_eq!(
            people(&channel),
            ["[Operators 1]", "bob", "[Members 1]", "carol"]
        );
    }

    /// What the cached pair should be, counted from scratch.
    fn counted(channel: &Channel) -> (Option<usize>, usize) {
        let mut remaining = channel.unread;
        let mut first = (remaining > 0).then_some(0);
        let mut mentions = 0;
        for (index, row) in channel.messages.iter().enumerate().rev() {
            if remaining > 0 && row.counts_unread {
                mentions += usize::from(row.is_highlight);
                remaining -= 1;
                if remaining == 0 {
                    first = Some(index);
                }
            }
        }
        (first, mentions)
    }

    #[test]
    fn the_unread_cache_follows_every_change_to_the_rows() {
        fn row(id: &str, highlight: bool) -> ChatMessage {
            let mut row = ChatMessage::new_fmt("bob", id, "short").with_irc_metadata(
                None,
                Some(id.to_owned()),
                None,
            );
            row.counts_unread = true;
            row.is_highlight = highlight;
            row
        }
        fn check(channel: &Channel, how: &str) {
            let cached = (channel.first_unread_index(), channel.unread_mentions());
            assert_eq!(cached, counted(channel), "{how}");
        }
        let mut channel = Channel::new();
        channel.unread = 2;
        check(&channel, "empty");
        channel.messages.push_back(row("a", true));
        check(&channel, "push_back");
        channel.messages.push_back(row("b", false));
        channel.messages.push_back(row("c", true));
        check(&channel, "more rows");
        channel.unread = 3;
        check(&channel, "unread count");
        channel.messages.push_front(row("z", true));
        check(&channel, "push_front");
        channel.messages.pop_front();
        check(&channel, "pop_front");
        channel.messages.extend([row("d", true)]);
        check(&channel, "extend");
        channel.push_trimmed(row("e", false), 3);
        check(&channel, "push_trimmed");
        for message in channel.messages.delivery_rows_mut() {
            message.is_highlight = !message.is_highlight;
        }
        check(&channel, "delivery_rows_mut");
        let target = channel.messages.back().unwrap().msgid.clone().unwrap();
        channel
            .messages
            .reaction_target(&target)
            .unwrap()
            .is_highlight ^= true;
        check(&channel, "reaction_target");
        let mut echoed = row("echo", false);
        echoed.content = "echo".into();
        channel.messages.confirm_echo(0, &echoed);
        check(&channel, "confirm_echo");
        channel.redact_message("echo");
        check(&channel, "redact");
        channel
            .messages
            .retain(|row| row.msgid.as_deref() != Some("d"));
        check(&channel, "retain");
        // Same length, different rows: a replacement must not reuse an answer.
        channel.unread = 1;
        channel.replace_history([row("f", true)].into(), 100);
        check(&channel, "replace_history");
        channel.replace_history([row("g", false)].into(), 100);
        check(&channel, "replace_history again");
        channel.messages = vec![row("h", true), row("i", false)].into();
        check(&channel, "assigned");
        channel.messages.take_rows();
        check(&channel, "take_rows");
        channel.messages.push_back(row("j", true));
        check(&channel, "after take_rows");
        channel.messages.clear();
        check(&channel, "clear");
    }

    /// Only requested history may stand above the limit (#450). A tab that is
    /// over it because the user lowered the limit is trimmed at once.
    #[test]
    fn lowering_the_scrollback_limit_trims_a_long_tab_at_the_next_message() {
        let mut channel = Channel::new();
        let row = |text: &str| ChatMessage::new_fmt("bob", text, "short");
        for line in 0..1000 {
            channel.push_trimmed(row(&format!("line {line}")), 1000);
        }
        channel.push_trimmed(row("next"), 100);
        assert_eq!(channel.messages.len(), 100);
        assert_eq!(channel.messages.back().unwrap().content, "next");
    }

    #[test]
    fn people_rows_group_by_role_with_counts_and_skip_empty_groups() {
        let mut channel = Channel::new();
        channel.add_user("erin", UserMode::Normal);
        channel.add_user("carol", UserMode::Voice);
        channel.add_user("bob", UserMode::Op);
        channel.add_user("dave", UserMode::Voice);
        assert_eq!(
            people(&channel),
            [
                "[Operators 1]",
                "bob",
                "[Voiced 2]",
                "carol",
                "dave",
                "[Members 1]",
                "erin"
            ]
        );
        channel.add_user("zed", UserMode::Owner);
        channel.add_user("amy", UserMode::Admin);
        channel.add_user("hal", UserMode::HalfOp);
        assert_eq!(
            people(&channel)
                .into_iter()
                .filter(|row| row.starts_with('['))
                .collect::<Vec<_>>(),
            [
                "[Owners 1]",
                "[Admins 1]",
                "[Operators 1]",
                "[Half-ops 1]",
                "[Voiced 2]",
                "[Members 1]"
            ]
        );
        assert!(Channel::new().people_rows().is_empty());
    }

    #[test]
    fn people_rows_keep_the_channel_order_inside_a_group() {
        let mut channel = Channel::new();
        for nick in ["mallory", "alice", "Bob", "zoe"] {
            channel.add_user(nick, UserMode::Normal);
        }
        let listed: Vec<String> = channel.users.iter().map(|user| user.nick.clone()).collect();
        let grouped: Vec<String> = people(&channel).into_iter().skip(1).collect();
        assert_eq!(grouped, listed);
    }

    #[test]
    fn unread_mentions_counts_highlights_among_the_unread_tail_only() {
        let mut channel = Channel::new();
        for (index, text) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
            let mut message = ChatMessage::new_fmt("bob", text, "short");
            message.is_highlight = index == 0 || index == 4;
            message.counts_unread = true;
            channel.messages.push_back(message);
        }
        channel.unread = 3;
        assert_eq!(channel.unread_mentions(), 1);
        channel.unread = 5;
        assert_eq!(channel.unread_mentions(), 2);
        channel.unread = 0;
        assert_eq!(channel.unread_mentions(), 0);
        // A count larger than the scrollback (trimmed history) is not a panic.
        channel.unread = 50;
        assert_eq!(channel.unread_mentions(), 2);
    }

    #[test]
    fn settings_saved_by_0_1_9_load_with_the_new_display_defaults() {
        use crate::gui::theme::{Density, MessageFont, ThemeChoice};
        let s: Settings =
            serde_json::from_str(r#"{"font_size":14.0,"timestamp_format":"full"}"#).unwrap();
        assert_eq!(
            (s.theme, s.density, s.message_font, s.color_nicks),
            (
                ThemeChoice::Dark,
                Density::Comfortable,
                MessageFont::Proportional,
                true
            )
        );
        assert_eq!(s.font_size, 14.0);
        assert_eq!(Settings::default().font_size, 15.0);
        let display = Settings::default().display();
        assert_eq!(display.font_size, 15.0);
        assert!(display.color_nicks);
    }

    #[test]
    fn display_choices_round_trip_through_settings_json() {
        use crate::gui::theme::{Density, MessageFont, ThemeChoice};
        let s = Settings {
            theme: ThemeChoice::System,
            density: Density::Compact,
            message_font: MessageFont::Monospace,
            color_nicks: false,
            ..Settings::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""theme":"system""#), "{json}");
        assert!(json.contains(r#""density":"compact""#), "{json}");
        assert!(json.contains(r#""message_font":"monospace""#), "{json}");
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.display(), s.display());
    }

    #[test]
    fn default_system_timestamp_uses_configured_format() {
        ChatMessage::configure_default_timestamp_format("long");
        let long = ChatMessage::system("long");
        assert_eq!(long.timestamp.len(), "[00:00:00]".len());

        ChatMessage::configure_default_timestamp_format("full");
        let full = ChatMessage::system("full");
        assert_eq!(full.timestamp.len(), "[00-00 00:00]".len());

        ChatMessage::configure_default_timestamp_format("short");
    }

    #[test]
    fn departed_identities_are_remembered_case_insensitively_and_bounded() {
        let mut ch = Channel::new();
        let identify = |ch: &mut Channel, nick: &str, host: &str| {
            ch.add_user(nick, UserMode::Normal);
            ch.apply_user_identity(&KnownUser {
                nick: nick.into(),
                username: Some("~u".into()),
                hostname: Some(host.into()),
                ..KnownUser::default()
            });
        };
        identify(&mut ch, "Alice", "a.example");
        // A user whose identity was never learned leaves no record.
        ch.add_user("mystery", UserMode::Normal);
        ch.remove_user("alice");
        ch.remove_user("mystery");
        assert_eq!(ch.departed_identity("ALICE"), Some(("~u", "a.example")));
        assert_eq!(ch.departed_identity("mystery"), None);

        // Leaving again refreshes the record rather than duplicating it.
        identify(&mut ch, "alice", "b.example");
        ch.remove_user("alice");
        assert_eq!(ch.departed_identity("alice"), Some(("~u", "b.example")));
        assert_eq!(ch.departed.len(), 1);

        // Only the newest MAX_DEPARTED_IDENTITIES are kept.
        for i in 0..MAX_DEPARTED_IDENTITIES {
            let nick = format!("n{i}");
            identify(&mut ch, &nick, "h.example");
            ch.remove_user(&nick);
        }
        assert_eq!(ch.departed.len(), MAX_DEPARTED_IDENTITIES);
        assert_eq!(ch.departed_identity("alice"), None, "oldest was evicted");
        assert!(ch.departed_identity("n0").is_some());

        // Forgotten when the channel's membership is cleared.
        ch.clear_users();
        assert_eq!(ch.departed_identity("n0"), None);
    }

    #[test]
    fn a_stall_inside_one_names_reply_keeps_the_earlier_names() {
        let mut ch = Channel::new();
        ch.begin_user_burst();
        ch.add_user_burst_modes("alice", &[UserMode::Normal]);
        ch.add_user_burst_modes("bob", &[UserMode::Normal]);
        // The link stalls; no timer may discard what already arrived.
        ch.begin_user_burst();
        ch.add_user_burst_modes("carol", &[UserMode::Normal]);
        ch.finish_user_burst();

        let mut nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        nicks.sort_unstable();
        assert_eq!(nicks, vec!["alice", "bob", "carol"]);
    }

    #[test]
    fn an_abandoned_names_burst_never_leaks_into_the_next_one() {
        let mut ch = Channel::new();
        ch.begin_user_burst();
        ch.add_user_burst_modes("ghost", &[UserMode::Normal]);
        // The connection ended before RPL_ENDOFNAMES.
        ch.abandon_user_burst();
        ch.begin_user_burst();
        ch.add_user_burst_modes("alice", &[UserMode::Normal]);
        ch.finish_user_burst();
        let nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        assert_eq!(nicks, vec!["alice"]);

        // Being removed from the channel drops a pending burst as well.
        ch.begin_user_burst();
        ch.add_user_burst_modes("late", &[UserMode::Normal]);
        ch.clear_users();
        ch.begin_user_burst();
        ch.add_user_burst_modes("bob", &[UserMode::Normal]);
        ch.finish_user_burst();
        let nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        assert_eq!(nicks, vec!["bob"]);
    }

    #[test]
    fn user_burst_dedups_and_sorts_once() {
        let mut ch = Channel::new();
        ch.add_user("zed", UserMode::Normal);
        ch.set_user_away("zed", Some("afk".to_string()));
        // A NAMES refresh streams in, including a duplicate of the existing user.
        ch.add_user_burst_modes("alice", &[UserMode::Op]);
        ch.add_user_burst_modes("ZED", &[UserMode::Normal]);
        ch.add_user_burst_modes("bob", &[UserMode::Normal]);
        ch.finish_user_burst();

        let nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        assert_eq!(nicks, vec!["alice", "bob", "ZED"]);
        // Fresh NAMES spelling/modes win, while compatible metadata survives.
        assert!(ch.get_user("zed").unwrap().is_away());
    }

    #[test]
    fn names_snapshot_replaces_stale_membership() {
        let mut ch = Channel::new();
        ch.add_user("alice", UserMode::Op);
        ch.add_user("bob", UserMode::Voice);
        ch.set_user_account("alice", Some("account".to_string()));
        ch.set_user_realname("alice", Some("Alice Example".to_string()));

        ch.begin_user_burst();
        ch.add_user_burst_modes("Alice", &[UserMode::Voice]);
        ch.finish_user_burst();

        assert_eq!(ch.users.len(), 1);
        let alice = ch.get_user("ALICE").unwrap();
        assert_eq!(alice.mode, UserMode::Voice);
        assert_eq!(alice.account.as_deref(), Some("account"));
        assert_eq!(alice.realname.as_deref(), Some("Alice Example"));
        assert!(!ch.has_user("bob"));
    }

    #[test]
    fn names_snapshot_reconciles_interleaved_membership_events() {
        let mut ch = Channel::new();
        ch.add_user("stale", UserMode::Normal);
        ch.begin_user_burst();
        ch.add_user_burst_modes("alice", &[UserMode::Normal]);
        ch.add_user_burst_modes("bob", &[UserMode::Normal]);

        ch.remove_user("bob");
        ch.add_user("carol", UserMode::Voice);
        ch.finish_user_burst();

        assert!(ch.has_user("alice"));
        assert!(ch.has_user("carol"));
        assert!(!ch.has_user("bob"));
        assert!(!ch.has_user("stale"));
    }

    #[test]
    fn simultaneous_membership_modes_survive_individual_changes() {
        let support = NetworkSupport::default();
        let (nick, modes) = support.parse_prefixed_nick("@+alice");
        let mut ch = Channel::new();
        ch.add_user_burst_status_modes(nick, &modes);
        ch.finish_user_burst();

        let alice = ch.get_user("alice").unwrap();
        assert!(alice.has_mode(UserMode::Op));
        assert!(alice.has_mode(UserMode::Voice));
        assert_eq!(alice.mode, UserMode::Op);

        ch.remove_user_mode("alice", UserMode::Voice);
        let alice = ch.get_user("alice").unwrap();
        assert!(alice.has_mode(UserMode::Op));
        assert!(!alice.has_mode(UserMode::Voice));
        assert_eq!(alice.mode, UserMode::Op);
    }

    #[test]
    fn live_parameter_modes_stay_aligned() {
        let support = NetworkSupport::default();
        let mut ch = Channel::new();
        ch.set_channel_modes_from_reply("+ntk", &["oldkey".to_string()], &support);
        assert_eq!(ch.modes, "+ntk");
        assert_eq!(ch.mode_params, ["oldkey"]);

        ch.apply_channel_mode('-', 'k', Some("oldkey"));
        assert_eq!(ch.modes, "+nt");
        assert!(ch.mode_params.is_empty());

        ch.apply_channel_mode('+', 'l', Some("50"));
        assert_eq!(ch.modes, "+ntl");
        assert_eq!(ch.mode_params, ["50"]);
        ch.apply_channel_mode('-', 'l', None);
        assert_eq!(ch.modes, "+nt");
        assert!(ch.mode_params.is_empty());
    }

    #[test]
    fn channel_mode_reply_consumes_type_a_list_parameters() {
        let support = NetworkSupport::default();
        let mut ch = Channel::new();

        // 324 <me> #chan +tnk <key> — type B k takes a param, then rebuild.
        ch.set_channel_modes_from_reply("+ntk", &["secret".to_string()], &support);
        assert_eq!(ch.modes, "+ntk");
        assert_eq!(ch.mode_params, ["secret"]);

        // Type A modes (b: bans) take a parameter in either direction; a
        // following type D mode must not steal the ban mask as its own param.
        ch.set_channel_modes_from_reply(
            "+bk-m",
            &["*!bad@host".to_string(), "secret2".to_string()],
            &support,
        );
        // ("+bkm": the -m half is not representable in the positive-modes
        // string, matching how live MODE changes are tracked.)
        assert_eq!(ch.modes, "+bk");
        assert_eq!(ch.mode_params, ["*!bad@host", "secret2"]);

        // Removing a ban consumes its parameter too; without type-A handling
        // the mask would be misattributed to a later mode or dropped.
        ch.set_channel_modes_from_reply(
            "-b+k",
            &["*!gone@host".to_string(), "newkey".to_string()],
            &support,
        );
        assert_eq!(ch.modes, "+k");
        assert_eq!(
            ch.mode_parameters.get(&'k').map(String::as_str),
            Some("newkey")
        );
    }

    #[test]
    fn mode_list_masks_are_compared_under_the_networks_casemapping() {
        let masks =
            |ch: &Channel| -> Vec<String> { ch.bans.iter().map(|ban| ban.mask.clone()).collect() };
        let list_masks = |ch: &Channel| -> Vec<String> {
            ch.mode_lists[&'b']
                .iter()
                .map(|ban| ban.mask.clone())
                .collect()
        };

        // RFC1459 folds [ ] \ ^ onto { } | ~, so these are the same mask.
        let mut ch = Channel::new();
        ch.record_mode_list_reply('b', "[troll]!*@*".into(), "op".into(), 1);
        ch.complete_mode_list('b');
        ch.apply_mode_list_change('+', 'b', "{troll}!*@*", "other");
        assert_eq!(masks(&ch), ["[troll]!*@*"]);
        assert_eq!(list_masks(&ch), ["[troll]!*@*"]);
        ch.record_mode_list_reply('b', "{TROLL}!*@*".into(), "op".into(), 2);
        ch.record_mode_list_reply('b', "[Troll]!*@*".into(), "op".into(), 3);
        assert_eq!(masks(&ch), ["{TROLL}!*@*"]);
        assert_eq!(list_masks(&ch), ["{TROLL}!*@*"]);
        assert_eq!(ch.bans[0].set_time, 3);

        // The removal names the other spelling and still finds the entry.
        let mut ch = Channel::new();
        ch.apply_mode_list_change('+', 'b', "[troll]!*@*", "op");
        ch.apply_mode_list_change('-', 'b', "{troll}!*@*", "op");
        assert!(masks(&ch).is_empty());
        assert!(list_masks(&ch).is_empty());

        // CASEMAPPING=ascii keeps them distinct.
        let mut ch = Channel::new();
        ch.set_case_mapping(CaseMapping::Ascii);
        ch.apply_mode_list_change('+', 'b', "[troll]!*@*", "op");
        ch.apply_mode_list_change('+', 'b', "{troll}!*@*", "op");
        assert_eq!(masks(&ch), ["[troll]!*@*", "{troll}!*@*"]);
        ch.apply_mode_list_change('-', 'b', "{TROLL}!*@*", "op");
        assert_eq!(masks(&ch), ["[troll]!*@*"]);

        // A CASEMAPPING announced after masks were stored re-folds them.
        let mut ch = Channel::new();
        ch.apply_mode_list_change('+', 'b', "[troll]!*@*", "op");
        ch.set_case_mapping(CaseMapping::Ascii);
        ch.apply_mode_list_change('-', 'b', "{troll}!*@*", "op");
        assert_eq!(masks(&ch), ["[troll]!*@*"]);
        assert_eq!(list_masks(&ch), ["[troll]!*@*"]);
        ch.set_case_mapping(CaseMapping::Rfc1459);
        ch.apply_mode_list_change('-', 'b', "{TROLL}!*@*", "op");
        assert!(masks(&ch).is_empty());
    }

    #[test]
    fn large_utf8_mapped_mode_lists_fold_each_mask_a_bounded_number_of_times() {
        const ENTRIES: usize = 500;
        let mut ch = Channel::new();
        ch.set_case_mapping(CaseMapping::Utf8Rfc8265);
        PRECIS_CANONICALIZATIONS.with(|calls| calls.set(0));

        for i in 0..ENTRIES {
            ch.record_mode_list_reply('b', format!("Nick{i}!*@host{i}"), "op".into(), 1);
        }
        // Re-listed masks, spelled differently, still merge.
        ch.record_mode_list_reply('b', "NICK7!*@HOST7".into(), "other".into(), 2);
        ch.apply_mode_list_change('+', 'b', "nick8!*@host8", "op");
        ch.apply_mode_list_change('-', 'b', "NICK9!*@HOST9", "op");
        ch.complete_mode_list('b');

        assert_eq!(ch.bans.len(), ENTRIES - 1);
        assert_eq!(ch.mode_lists[&'b'].len(), ENTRIES - 1);
        assert_eq!(ch.bans[7].set_by, "other");
        let folds = PRECIS_CANONICALIZATIONS.with(|calls| calls.get());
        // One fold per incoming mask (shared by both stored lists), not one per
        // stored entry: 500 entries once cost over half a second.
        assert!(
            folds <= 2 * ENTRIES,
            "{folds} PRECIS foldings for {ENTRIES} masks"
        );
    }

    #[test]
    fn ctcp_reply_budget_refills_as_the_window_slides() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut limiter = CtcpReplyLimiter::default();
        for _ in 0..CTCP_REPLY_BURST {
            assert_eq!(limiter.check(start), CtcpReplyDecision::Reply);
        }
        // Over budget: announced once, then silent.
        let later = start + Duration::from_secs(1);
        assert_eq!(
            limiter.check(later),
            CtcpReplyDecision::Suppress { first: true }
        );
        assert_eq!(
            limiter.check(later),
            CtcpReplyDecision::Suppress { first: false }
        );
        // Requests that arrive while over budget do not extend the penalty.
        assert_eq!(
            limiter.check(start + CTCP_REPLY_WINDOW - Duration::from_millis(1)),
            CtcpReplyDecision::Suppress { first: false }
        );
        let reopened = start + CTCP_REPLY_WINDOW;
        for _ in 0..CTCP_REPLY_BURST {
            assert_eq!(limiter.check(reopened), CtcpReplyDecision::Reply);
        }
        // A later flood is announced afresh.
        assert_eq!(
            limiter.check(reopened),
            CtcpReplyDecision::Suppress { first: true }
        );
    }

    #[test]
    fn irc_case_mappings_fold_only_their_advertised_equivalences() {
        assert!(CaseMapping::Rfc1459.eq("[Nick]\\^", "{nick}|~"));
        assert!(CaseMapping::StrictRfc1459.eq("[Nick]\\", "{nick}|"));
        assert!(!CaseMapping::StrictRfc1459.eq("nick^", "nick~"));
        assert!(!CaseMapping::Ascii.eq("[nick]", "{nick}"));
        assert!(CaseMapping::Ascii.eq("Alice", "alice"));
    }

    #[test]
    fn case_mapping_eq_agrees_with_canonical_keys() {
        let samples = [
            "", "alice", "ALICE", "Alice[1]", "alice{1}", "a\\b", "a|b", "n^ick", "n~ick", "Ünï",
            "ÜNÏ", "#Chan", "#chan",
        ];
        for mapping in [
            CaseMapping::Ascii,
            CaseMapping::StrictRfc1459,
            CaseMapping::Rfc1459,
            CaseMapping::Utf8Rfc8265,
        ] {
            for left in samples {
                for right in samples {
                    assert_eq!(
                        mapping.eq(left, right),
                        mapping.canonicalize(left) == mapping.canonicalize(right),
                        "{mapping:?}: {left:?} vs {right:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn cmp_canonical_agrees_with_canonical_key_order() {
        let samples = [
            "", "a", "A", "alice", "ALICE", "Alice[1]", "alice{1}", "a\\b", "a|b", "n^ick",
            "n~ick", "Ünï", "ÜNÏ", "#Chan", "#chan", "##", "#a", "z", "Z}", "éclair", "Éclair",
        ];
        for mapping in [
            CaseMapping::Ascii,
            CaseMapping::StrictRfc1459,
            CaseMapping::Rfc1459,
            CaseMapping::Utf8Rfc8265,
        ] {
            let support = NetworkSupport {
                case_mapping: mapping,
                ..NetworkSupport::default()
            };
            for left in samples {
                for right in samples {
                    let expected = support.canonicalize(left).cmp(&support.canonicalize(right));
                    assert_eq!(
                        support.cmp_canonical(left, right),
                        expected,
                        "{mapping:?}: {left:?} vs {right:?}"
                    );
                    assert_eq!(
                        mapping.cmp_canonical(left, right),
                        mapping.canonicalize(left).cmp(&mapping.canonicalize(right)),
                        "{mapping:?}: {left:?} vs {right:?}"
                    );
                }
            }
        }
    }

    /// The visible list must stay sorted by (rank, case-mapped nick) and every
    /// member must be reachable through the case-insensitive lookup.
    fn assert_users_sorted_and_findable(ch: &Channel) {
        let mapping = ch.case_mapping;
        let keys: Vec<(usize, String)> = ch
            .users
            .iter()
            .map(|u| (u.rank, mapping.canonicalize(&u.nick)))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted, "users must stay sorted");
        assert_eq!(
            ch.user_index.len(),
            ch.users.len(),
            "index must cover users"
        );
        for (pos, user) in ch.users.iter().enumerate() {
            assert_eq!(
                ch.user_index.get(&mapping.canonicalize(&user.nick)),
                Some(&pos)
            );
            let found = ch.get_user(&user.nick.to_uppercase());
            assert_eq!(found.map(|u| u.nick.as_str()), Some(user.nick.as_str()));
        }
    }

    #[test]
    fn burst_snapshot_tracks_interleaved_removals_and_renames() {
        let mut ch = Channel::new();
        ch.begin_user_burst();
        for nick in ["a", "b", "c", "d", "e"] {
            ch.add_user_burst_modes(nick, &[]);
        }
        // Removing from the middle moves the last entry into its slot; later
        // lookups must still reach every entry.
        ch.remove_user("b");
        ch.rename_user("e", "E2");
        // Renaming onto an existing member drops the old entry.
        ch.rename_user("c", "D");
        ch.add_user_status_mode("A", 'o');
        ch.set_user_account("e2", Some("acct".to_string()));
        ch.finish_user_burst();

        let nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        assert_eq!(nicks, ["a", "d", "E2"]);
        assert_eq!(ch.get_user("a").unwrap().mode, UserMode::Op);
        assert_eq!(ch.get_user("e2").unwrap().account.as_deref(), Some("acct"));
        assert_users_sorted_and_findable(&ch);
    }

    #[test]
    fn membership_changes_keep_the_list_sorted_and_findable() {
        let mut ch = Channel::new();
        for nick in ["delta", "Alpha", "charlie", "Bravo"] {
            ch.add_user(nick, UserMode::Normal);
        }
        ch.add_user("echo", UserMode::Op);
        ch.add_user("Foxtrot", UserMode::Voice);
        assert_users_sorted_and_findable(&ch);
        let nicks: Vec<&str> = ch.users.iter().map(|u| u.nick.as_str()).collect();
        assert_eq!(
            nicks,
            ["echo", "Foxtrot", "Alpha", "Bravo", "charlie", "delta"]
        );

        ch.rename_user("charlie", "Zulu");
        assert_users_sorted_and_findable(&ch);
        assert!(ch.has_user("zulu") && !ch.has_user("charlie"));

        // Renaming onto an existing member drops the old entry.
        ch.rename_user("Bravo", "DELTA");
        assert_users_sorted_and_findable(&ch);
        assert!(!ch.has_user("bravo"));
        assert_eq!(ch.users.len(), 5);

        ch.remove_user("ALPHA");
        ch.add_user_status_mode("zulu", 'o');
        assert_users_sorted_and_findable(&ch);
        assert_eq!(ch.users[0].nick, "echo");
        assert_eq!(ch.users[1].nick, "Zulu");

        // A changed case mapping changes which nicks are the same member.
        ch.add_user("Nick[1]", UserMode::Normal);
        assert!(ch.has_user("nick{1}"));
        ch.set_case_mapping(CaseMapping::Ascii);
        assert!(ch.has_user("nick[1]"));
        assert!(!ch.has_user("nick{1}"));
        assert_users_sorted_and_findable(&ch);
    }

    #[test]
    fn random_membership_ops_keep_the_index_consistent() {
        let nicks = [
            "alpha", "Bravo", "charlie", "Delta", "echo", "Foxtrot", "golf", "Hotel", "Nick[1]",
            "nick{1}", "Zulu", "yankee",
        ];
        let modes = [
            UserMode::Normal,
            UserMode::Voice,
            UserMode::HalfOp,
            UserMode::Op,
            UserMode::Admin,
            UserMode::Owner,
        ];
        let mut state: u64 = 0x0bad_5eed_0bad_5eed;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut ch = Channel::new();
        for step in 0..3000 {
            let nick = nicks[(next() as usize) % nicks.len()];
            match next() % 8 {
                0 => ch.add_user(nick, modes[(next() as usize) % modes.len()]),
                1 => ch.remove_user(nick),
                2 => {
                    let new_nick = nicks[(next() as usize) % nicks.len()];
                    ch.rename_user(nick, new_nick);
                }
                3 => {
                    ch.add_user_status_mode(nick, ['q', 'a', 'o', 'h', 'v'][(next() as usize) % 5])
                }
                4 => ch.remove_user_status_mode(
                    nick,
                    ['q', 'a', 'o', 'h', 'v'][(next() as usize) % 5],
                ),
                5 => {
                    ch.begin_user_burst();
                    for _ in 0..3 {
                        let n = nicks[(next() as usize) % nicks.len()];
                        ch.add_user_burst_modes(n, &[modes[(next() as usize) % modes.len()]]);
                    }
                    ch.finish_user_burst();
                }
                6 => ch.set_case_mapping(match next() % 3 {
                    0 => CaseMapping::Ascii,
                    1 => CaseMapping::StrictRfc1459,
                    _ => CaseMapping::Rfc1459,
                }),
                _ => ch.clear_users(),
            }
            assert_users_sorted_and_findable(&ch);
            let _ = step;
        }
    }

    #[test]
    fn case_mapping_change_mid_burst_leaves_no_ghost_in_the_snapshot() {
        let mut ch = Channel::new();
        ch.set_case_mapping(CaseMapping::Ascii);
        ch.begin_user_burst();
        // Distinct under ASCII folding...
        ch.add_user_burst_modes("Nick[1]", &[UserMode::Normal]);
        ch.add_user_burst_modes("Nick{1}", &[UserMode::Op]);
        ch.add_user_burst_modes("other", &[UserMode::Normal]);
        // ...the same member once the network turns out to fold rfc1459.
        ch.set_case_mapping(CaseMapping::Rfc1459);

        // The member parts mid-burst: every copy of it must go with it, or
        // the one that was unreachable by lookup resurrects at 366.
        ch.remove_user("NICK[1]");
        ch.finish_user_burst();

        let nicks: Vec<&str> = ch.users.iter().map(|user| user.nick.as_str()).collect();
        assert_eq!(nicks, ["other"], "a parted member came back as a ghost");
    }

    #[test]
    fn case_mapping_change_mid_burst_keeps_the_best_ranked_duplicate() {
        let mut ch = Channel::new();
        ch.set_case_mapping(CaseMapping::Ascii);
        ch.begin_user_burst();
        ch.add_user_burst_modes("Nick[1]", &[UserMode::Normal]);
        ch.add_user_burst_modes("Nick{1}", &[UserMode::Op]);
        ch.set_case_mapping(CaseMapping::Rfc1459);
        ch.finish_user_burst();

        // Same choice sort_users makes for the visible list.
        assert_eq!(ch.users.len(), 1);
        assert_eq!(ch.users[0].nick, "Nick{1}");
        assert_eq!(ch.users[0].mode, UserMode::Op);
    }

    #[test]
    fn ten_thousand_user_burst_and_identity_updates_are_not_quadratic() {
        const USERS: usize = 10_000;
        let started = std::time::Instant::now();
        let mut ch = Channel::new();
        ch.begin_user_burst();
        for i in 0..USERS {
            let modes: &[char] = if i % 50 == 0 { &['o'] } else { &[] };
            ch.add_user_burst_status_modes(&format!("User{i}"), modes);
        }
        // A later 353 naming the same members (different case) merges into
        // the snapshot instead of duplicating them.
        for i in (0..USERS).step_by(2) {
            ch.add_user_burst_status_modes(&format!("USER{i}"), &['v']);
        }
        ch.finish_user_burst();
        assert_eq!(ch.users.len(), USERS);

        // WHO/WHOX-style identity propagation: one lookup per reply.
        for i in 0..USERS {
            ch.apply_user_identity(&KnownUser {
                nick: format!("user{i}"),
                username: Some(format!("u{i}")),
                account: Some(format!("acct{i}")),
                ..KnownUser::default()
            });
        }
        // A refresh keeps the identity of members who are still present.
        ch.begin_user_burst();
        for i in 0..USERS {
            ch.add_user_burst_status_modes(&format!("user{i}"), &[]);
        }
        ch.finish_user_burst();
        assert_eq!(ch.users.len(), USERS);
        assert_eq!(
            ch.get_user("USER4242").unwrap().account.as_deref(),
            Some("acct4242")
        );

        // A JOIN/QUIT storm against the full list.
        for i in 0..1_000 {
            ch.add_user(&format!("late{i}"), UserMode::Normal);
        }
        for i in 0..1_000 {
            ch.remove_user(&format!("LATE{i}"));
        }
        assert_eq!(ch.users.len(), USERS);
        assert_users_sorted_and_findable(&ch);

        // Quadratic scans with two allocations per comparison take minutes
        // here; the linear path takes well under a second even in a debug
        // build. The bound is deliberately generous for slow CI machines.
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "10k-user workload took {elapsed:?}"
        );
    }

    #[test]
    fn push_trimmed_caps_scrollback() {
        let mut ch = Channel::new();
        for i in 0..10 {
            ch.push_trimmed(ChatMessage::system(&format!("m{}", i)), 5);
        }
        assert_eq!(ch.messages.len(), 5);
        assert_eq!(ch.messages.front().unwrap().content, "m5");
        assert_eq!(ch.messages.back().unwrap().content, "m9");
    }

    #[test]
    fn channel_list_entry_precomputes_keys() {
        let e = ChannelListEntry::new("#Rust".into(), 42, "\x0304Hot\x03 topic".into());
        assert_eq!(e.name_lower, "#rust");
        assert_eq!(e.topic_clean, "Hot topic");
        assert_eq!(e.topic_lower, "hot topic");
    }

    #[test]
    fn try_load_tells_a_missing_file_from_an_unreadable_one() {
        let dir = std::env::temp_dir().join(format!("linefeed-try-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // No file yet: not an error.
        let path = dir.join("settings.json");
        assert!(Settings::try_load_from(&path).unwrap().is_none());

        // A valid file parses.
        std::fs::write(
            &path,
            r#"{"server_host":"irc.example","server_port":"6667"}"#,
        )
        .unwrap();
        let loaded = Settings::try_load_from(&path).unwrap().unwrap();
        assert_eq!(loaded.server_host, "irc.example");

        // A torn file is an error, not defaults.
        std::fs::write(&path, r#"{"server_host":"irc.exa"#).unwrap();
        assert!(Settings::try_load_from(&path).is_err());

        // So is a path that cannot be read as a file.
        let unreadable = dir.join("is-a-directory");
        std::fs::create_dir_all(&unreadable).unwrap();
        assert!(Settings::try_load_from(&unreadable).is_err());

        std::fs::remove_dir_all(dir).unwrap();
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("linefeed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn undecodable_settings_are_quarantined_not_overwritten() {
        let dir = scratch_dir("settings-utf16");
        let path = dir.join("settings.json");
        // UTF-16LE with a BOM, as Notepad's "Unicode" save or PowerShell 5
        // `Out-File` writes it.
        let original: Vec<u8> = vec![0xFF, 0xFE, b'{', 0, b'}', 0];
        std::fs::write(&path, &original).unwrap();

        let (settings, writable) = Settings::load_or_quarantine_from(&path);

        assert!(writable);
        assert_eq!(settings.server_host, Settings::default().server_host);
        assert!(!path.exists(), "the unreadable file is moved aside");
        assert_eq!(
            std::fs::read(dir.join("settings.json.bak")).unwrap(),
            original
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_utf8_bom_prefixed_settings_file_loads_and_is_not_quarantined() {
        let dir = scratch_dir("settings-bom");
        let path = dir.join("settings.json");
        // PowerShell 5 `Out-File -Encoding utf8` writes a BOM.
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(br#"{"server_host":"irc.bom.example"}"#);
        std::fs::write(&path, &bytes).unwrap();

        let (settings, writable) = Settings::load_or_quarantine_from(&path);

        assert!(writable);
        assert_eq!(settings.server_host, "irc.bom.example");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "file left in place");
        assert!(!dir.join("settings.json.bak").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quarantine_never_clobbers_an_earlier_backup() {
        let dir = scratch_dir("settings-quarantine");
        let path = dir.join("settings.json");
        let corrupt: [&[u8]; 3] = [b"{\"server_host\":", b"\xff\xfe broken", b"{{"];
        for (n, content) in corrupt.into_iter().enumerate() {
            std::fs::write(&path, content).unwrap();
            let (_, writable) = Settings::load_or_quarantine_from(&path);
            assert!(writable, "attempt {n}");
            assert!(!path.exists());
        }
        let mut backups: Vec<Vec<u8>> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
            .collect();
        backups.sort();
        let mut expected: Vec<Vec<u8>> = corrupt.iter().map(|bytes| bytes.to_vec()).collect();
        expected.sort();
        assert_eq!(backups, expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_or_quarantine_keeps_good_missing_and_unreadable_files() {
        let dir = scratch_dir("settings-load-kinds");
        let path = dir.join("settings.json");

        let (settings, writable) = Settings::load_or_quarantine_from(&path);
        assert!(writable);
        assert_eq!(settings.server_host, Settings::default().server_host);

        std::fs::write(&path, r#"{"server_host":"irc.example"}"#).unwrap();
        let (settings, writable) = Settings::load_or_quarantine_from(&path);
        assert!(writable);
        assert_eq!(settings.server_host, "irc.example");
        assert!(path.exists());

        // A read failure that is not corruption (a directory) must not be
        // written over and is not moved aside.
        let directory = dir.join("settings-dir");
        std::fs::create_dir_all(&directory).unwrap();
        let (_, writable) = Settings::load_or_quarantine_from(&directory);
        assert!(!writable);
        assert!(directory.is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
