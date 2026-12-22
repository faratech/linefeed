//! In-memory conversation history. Index entries use a monotonically advancing
//! slot so dropping the oldest row never renumbers the remaining messages.
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};

use super::identity::MessageRef;
use super::message_ui::MessageDelivery;
use super::{ChatMessage, formatting::strip_irc_formatting, truncate_chars};

/// Revisions are unique across histories, so replacing one (`replace_history`,
/// a rebuild) never brings back a number an older cache was built from.
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default)]
pub(crate) struct Scrollback {
    rows: VecDeque<ChatMessage>,
    head: usize,
    by_key: HashMap<String, usize>,
    by_server_id: HashMap<String, usize>,
    replies: HashMap<String, HashSet<usize>>,
    /// Moves on every change to the rows; zero is the empty history.
    revision: u64,
}

// Read-only access keeps structural changes and the indexes together.
impl Deref for Scrollback {
    type Target = VecDeque<ChatMessage>;
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl From<VecDeque<ChatMessage>> for Scrollback {
    fn from(rows: VecDeque<ChatMessage>) -> Self {
        let mut history = Self {
            rows,
            ..Default::default()
        };
        history.reindex();
        history.touch();
        for id in history.replies.keys().cloned().collect::<Vec<_>>() {
            history.refresh_replies(&id);
        }
        history
    }
}

impl From<Vec<ChatMessage>> for Scrollback {
    fn from(rows: Vec<ChatMessage>) -> Self {
        VecDeque::from(rows).into()
    }
}

impl Scrollback {
    /// What anything worked out from the rows is keyed by.
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    fn touch(&mut self) {
        self.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn take_rows(&mut self) -> VecDeque<ChatMessage> {
        std::mem::take(self).rows
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn extend(&mut self, messages: impl IntoIterator<Item = ChatMessage>) {
        for message in messages {
            self.push_back(message);
        }
    }

    /// Only for transport bookkeeping that leaves identities and replies intact.
    pub(super) fn delivery_rows_mut(&mut self) -> impl Iterator<Item = &mut ChatMessage> {
        self.touch();
        self.rows.iter_mut()
    }

    pub(super) fn key_position(&self, key: &str) -> Option<usize> {
        self.by_key
            .get(key)
            .map(|slot| slot.wrapping_sub(self.head))
    }

    pub(super) fn server_position(&self, id: &str) -> Option<usize> {
        self.by_server_id
            .get(id)
            .map(|slot| slot.wrapping_sub(self.head))
    }

    pub(super) fn position(&self, reference: &MessageRef) -> Option<usize> {
        reference
            .archive_id
            .as_deref()
            .and_then(|key| self.key_position(key))
            .or_else(|| {
                reference
                    .server_msgid
                    .as_deref()
                    .and_then(|id| self.server_position(id))
            })
    }

    pub(super) fn reaction_target(&mut self, id: &str) -> Option<&mut ChatMessage> {
        let index = self.server_position(id)?;
        self.touch();
        self.rows.get_mut(index)
    }

    fn index_row(&mut self, index: usize) {
        let slot = self.head.wrapping_add(index);
        let row = &self.rows[index];
        self.by_key.insert(row.message_key.clone(), slot);
        if let Some(id) = &row.msgid {
            self.by_server_id.insert(id.clone(), slot);
        }
        if let Some(parent) = &row.reply_to {
            self.replies.entry(parent.clone()).or_default().insert(slot);
        }
    }

    fn reindex(&mut self) {
        self.head = 0;
        self.by_key.clear();
        self.by_server_id.clear();
        self.replies.clear();
        for index in 0..self.rows.len() {
            self.index_row(index);
        }
    }

    fn forget_reply(&mut self, parent: &str, slot: usize) {
        if let Some(children) = self.replies.get_mut(parent) {
            children.remove(&slot);
            if children.is_empty() {
                self.replies.remove(parent);
            }
        }
    }

    fn preview(&self, parent: &str) -> Option<String> {
        let message = self.rows.get(self.server_position(parent)?)?;
        if message.is_system {
            return None;
        }
        let text = strip_irc_formatting(&message.content).replace('\n', " ");
        Some(format!("{}: {}", message.sender, truncate_chars(&text, 80)))
    }

    fn set_preview(row: &mut ChatMessage, preview: Option<&str>) {
        if row.reply_preview.as_deref() != preview {
            row.reply_preview = preview.map(str::to_owned);
            row.presentation_revision = row.presentation_revision.wrapping_add(1);
        }
    }

    fn refresh_replies(&mut self, id: &str) {
        let Some(children) = self.replies.get(id) else {
            return;
        };
        let preview = self.preview(id);
        for &slot in children {
            Self::set_preview(
                &mut self.rows[slot.wrapping_sub(self.head)],
                preview.as_deref(),
            );
        }
    }

    fn resolve_row(&mut self, index: usize) {
        if let Some(id) = &self.rows[index].reply_to {
            let preview = self.preview(id);
            Self::set_preview(&mut self.rows[index], preview.as_deref());
        } else {
            Self::set_preview(&mut self.rows[index], None);
        }
        if let Some(id) = &self.rows[index].msgid
            && self.replies.contains_key(id)
        {
            self.refresh_replies(&id.clone());
        }
    }

    pub(super) fn push_back(&mut self, row: ChatMessage) {
        let index = self.rows.len();
        self.rows.push_back(row);
        self.touch();
        self.index_row(index);
        self.resolve_row(index);
    }

    #[cfg(test)]
    pub(super) fn push_front(&mut self, row: ChatMessage) {
        self.head = self.head.wrapping_sub(1);
        self.rows.push_front(row);
        self.touch();
        self.index_row(0);
        self.resolve_row(0);
    }

    pub(super) fn pop_front(&mut self) {
        let Some(row) = self.rows.pop_front() else {
            return;
        };
        self.touch();
        if let Some(parent) = &row.reply_to {
            self.forget_reply(parent, self.head);
        }
        if self.by_key.get(&row.message_key) == Some(&self.head) {
            self.by_key.remove(&row.message_key);
        }
        if let Some(id) = &row.msgid
            && self.by_server_id.get(id) == Some(&self.head)
        {
            self.by_server_id.remove(id);
        }
        self.head = self.head.wrapping_add(1);
        if let Some(id) = &row.msgid {
            self.refresh_replies(id);
        }
    }

    pub(super) fn confirm_echo(&mut self, index: usize, echoed: &ChatMessage) {
        self.touch();
        if let Some(parent) = self.rows[index].reply_to.take() {
            self.forget_reply(&parent, self.head.wrapping_add(index));
        }
        let local = &mut self.rows[index];
        local.pending_echo = false;
        local.delivery = MessageDelivery::Confirmed;
        local.timestamp.clone_from(&echoed.timestamp);
        local.server_time.clone_from(&echoed.server_time);
        local.msgid.clone_from(&echoed.msgid);
        local.account.clone_from(&echoed.account);
        local.oper.clone_from(&echoed.oper);
        local.reply_to.clone_from(&echoed.reply_to);
        local.presentation_revision = local.presentation_revision.wrapping_add(1);
        self.index_row(index);
        self.resolve_row(index);
    }

    /// A middle deletion moves row positions. Rebuild the map once, then
    /// invalidate only the replies whose parent has gone away.
    pub(super) fn redact(&mut self, id: &str) {
        self.rows.retain(|row| row.msgid.as_deref() != Some(id));
        self.reindex();
        self.touch();
        self.refresh_replies(id);
    }

    pub(super) fn retain(&mut self, keep: impl FnMut(&ChatMessage) -> bool) {
        let before = self.rows.len();
        self.rows.retain(keep);
        if self.rows.len() != before {
            *self = self.take_rows().into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, parent: Option<&str>) -> ChatMessage {
        ChatMessage::new_fmt("bob", id, "short")
            .with_irc_metadata(None, Some(id.to_owned()), None)
            .with_reply_to(parent.map(str::to_owned))
    }

    #[test]
    fn rolling_history_only_tracks_retained_rows_and_their_replies() {
        let mut messages = Scrollback::default();
        messages.push_back(row("first", None));
        messages.push_back(row("second", Some("first")));
        messages.push_back(row("third", Some("second")));
        assert_eq!(messages[1].reply_preview.as_deref(), Some("bob: first"));
        let key = messages[1].message_key.clone();
        let revision = messages[2].presentation_revision;
        messages.pop_front();
        assert_eq!(messages.server_position("first"), None);
        assert_eq!(messages.key_position(&key), Some(0));
        assert_eq!(messages[0].reply_preview, None);
        assert_eq!(messages[1].presentation_revision, revision);
        messages.push_back(row("first", None));
        assert_eq!(messages[0].reply_preview.as_deref(), Some("bob: first"));
        messages.pop_front();
        assert_eq!(messages[0].reply_preview, None);
        assert!(!messages.replies.contains_key("first"));
        assert_eq!(messages.key_position(&key), None);
        for n in 0..2000 {
            messages.push_back(row(&n.to_string(), Some("unknown")));
            messages.pop_front();
        }
        assert_eq!(messages.by_key.len(), 2);
        assert_eq!(messages.by_server_id.len(), 2);
        assert_eq!(messages.replies.len(), 1);
        assert_eq!(messages.replies["unknown"].len(), 2);
        messages.clear();
        assert!(
            messages.by_key.is_empty()
                && messages.by_server_id.is_empty()
                && messages.replies.is_empty()
        );
    }

    #[test]
    fn bulk_restore_and_removal_keep_references_and_previews_in_sync() {
        let mut rows = Scrollback::from(vec![
            row("child", Some("later")),
            row("later", None),
            row("other", Some("child")),
        ]);
        assert_eq!(rows[0].reply_preview.as_deref(), Some("bob: later"));
        rows.redact("later");
        assert_eq!(rows[0].reply_preview, None);
        assert_eq!(rows.server_position("other"), Some(1));
        assert_eq!(rows[1].reply_preview.as_deref(), Some("bob: child"));
        rows.retain(|row| row.msgid.as_deref() != Some("child"));
        assert_eq!(rows.server_position("other"), Some(0));
        assert_eq!(rows[0].reply_preview, None);
    }
}
