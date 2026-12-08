//! When to pass clipboard text to the other side.
//!
//! Each side watches its own clipboard and sends text when it changes, and
//! puts the other side's text on its clipboard. Putting text there is itself
//! a change, which must not be sent back, or the two would echo forever.

/// The longest text passed on, in bytes. Bigger copies stay local.
pub const MAX_TEXT_LEN: usize = 1024 * 1024;

/// What one side knows about the text the two clipboards last agreed on.
#[derive(Debug, Default)]
pub struct ClipboardSync {
    last: Option<String>,
}

impl ClipboardSync {
    /// Starts with the clipboard as it is, so what was copied before the
    /// session began is not sent.
    pub fn new(current: Option<String>) -> Self {
        Self { last: current }
    }

    /// The local clipboard has `text`. Returns it if the other side should
    /// get it.
    pub fn local(&mut self, text: String) -> Option<String> {
        if self.last.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last = Some(text.clone());
        (!text.is_empty() && text.len() <= MAX_TEXT_LEN).then_some(text)
    }

    /// The other side sent `text`. Returns it if the local clipboard should
    /// be set to it.
    pub fn remote(&mut self, text: String) -> Option<String> {
        if self.last.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last = Some(text.clone());
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_the_other_side_is_not_sent_back() {
        let mut sync = ClipboardSync::new(None);
        assert_eq!(sync.remote("hello".into()), Some("hello".into()));
        // Setting the clipboard shows up as a local change.
        assert_eq!(sync.local("hello".into()), None);
    }

    #[test]
    fn a_local_copy_is_sent_once() {
        let mut sync = ClipboardSync::new(Some("old".into()));
        assert_eq!(sync.local("old".into()), None);
        assert_eq!(sync.local("new".into()), Some("new".into()));
        assert_eq!(sync.local("new".into()), None);
        // The other side echoing it back changes nothing.
        assert_eq!(sync.remote("new".into()), None);
    }

    #[test]
    fn empty_or_huge_text_stays_local() {
        let mut sync = ClipboardSync::new(None);
        assert_eq!(sync.local(String::new()), None);
        assert_eq!(sync.local("x".repeat(MAX_TEXT_LEN + 1)), None);
        assert_eq!(sync.local("x".into()), Some("x".into()));
    }
}
