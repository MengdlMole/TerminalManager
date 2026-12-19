//! A clipboard snapshot kept only until delivery, confirmation or cancellation.
use std::{fmt, sync::Arc};

#[derive(Clone)]
pub struct Paste(Arc<str>);

impl fmt::Debug for Paste {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paste")
            .field("bytes", &self.0.len())
            .finish()
    }
}

impl Paste {
    pub fn new(mut text: String) -> Result<Option<Self>, String> {
        if text.len() > 1024 * 1024 {
            return Err("单次粘贴不能超过 1 MiB".into());
        }
        // Only literal text, tabs and line breaks belong in a clipboard paste.
        // Keep key events and tmctl send separate so Ctrl+C etc. still work.
        text.retain(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'));
        if text.is_empty() {
            return Ok(None);
        }
        if text.contains('\r') {
            text = text.replace("\r\n", "\n").replace('\r', "\n");
        }
        Ok(Some(Self(text.into())))
    }

    pub fn needs_confirmation(&self, bracketed: bool) -> bool {
        !bracketed && self.0.contains('\n')
    }

    pub fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn breaks(&self) -> usize {
        self.0.bytes().filter(|c| *c == b'\n').count()
    }

    pub fn encode(&self, bracketed: bool) -> String {
        if bracketed {
            format!("\x1b[200~{}\x1b[201~", self.0)
        } else {
            self.0.replace('\n', "\r")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newline_handling_depends_on_terminal_mode() {
        let p = Paste::new("a\r\nb\rc\n".into()).unwrap().unwrap();
        assert_eq!(p.breaks(), 3);
        assert!(p.needs_confirmation(false));
        assert!(!p.needs_confirmation(true));
        assert_eq!(p.encode(false), "a\rb\rc\r");
        assert_eq!(p.encode(true), "\x1b[200~a\nb\nc\n\x1b[201~");
        assert!(Paste::new("cmd\n".into())
            .unwrap()
            .unwrap()
            .needs_confirmation(false));
    }

    #[test]
    fn paste_cannot_embed_a_bracketed_end_marker_or_control_keys() {
        let p = Paste::new("中文\tsecret\x1b[201~\u{9b}201~\x03".into())
            .unwrap()
            .unwrap();
        assert!(!p.needs_confirmation(false));
        assert_eq!(p.encode(true), "\x1b[200~中文\tsecret[201~201~\x1b[201~");
        assert!(!format!("{p:?}").contains("secret"));
        assert!(Paste::new("\x00\x03\x1b\x7f".into()).unwrap().is_none());
        assert!(Paste::new("a".repeat(1024 * 1024 + 1)).is_err());
    }
}
