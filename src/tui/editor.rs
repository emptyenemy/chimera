//! A byte index at a char boundary allows inexpensive edits to large lists.
//! Undo stores just the replacement, not a copy of the entire document.
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Buffer {
    pub text: String,
    pub cursor: usize,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
}
struct Edit {
    at: usize,
    removed: String,
    added: String,
}

impl Buffer {
    pub fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            text,
            ..Default::default()
        }
    }
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }
    fn start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }
    fn end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }
    pub fn position(&self) -> (usize, usize) {
        (
            self.text[..self.cursor]
                .bytes()
                .filter(|b| *b == b'\n')
                .count(),
            self.text[self.start()..self.cursor].width(),
        )
    }
    fn vertical(&mut self, down: bool) {
        let col = self.text[self.start()..self.cursor].chars().count();
        let start = if down {
            if self.end() == self.text.len() {
                return;
            }
            self.end() + 1
        } else {
            if self.start() == 0 {
                return;
            }
            self.text[..self.start() - 1]
                .rfind('\n')
                .map_or(0, |i| i + 1)
        };
        self.cursor = start
            + self.text[start..]
                .chars()
                .take_while(|c| *c != '\n')
                .take(col)
                .map(char::len_utf8)
                .sum::<usize>();
    }
    fn replace(&mut self, at: usize, end: usize, s: &str) {
        if at == end && s.is_empty() {
            return;
        }
        let removed = self.text[at..end].to_owned();
        self.text.replace_range(at..end, s);
        self.cursor = at + s.len();
        self.redo.clear();
        if self.undo.len() >= 500 {
            self.undo.remove(0);
        }
        self.undo.push(Edit {
            at,
            removed,
            added: s.to_owned(),
        });
    }
    pub fn insert(&mut self, s: &str) {
        self.replace(self.cursor, self.cursor, s)
    }
    pub fn key(&mut self, key: KeyEvent, multiline: bool, height: usize) {
        let ctrl = key.modifiers.contains(M::CONTROL);
        match key.code {
            K::Char('z') if ctrl => {
                if let Some(e) = self.undo.pop() {
                    self.text
                        .replace_range(e.at..e.at + e.added.len(), &e.removed);
                    self.cursor = e.at + e.removed.len();
                    self.redo.push(e)
                }
            }
            K::Char('y') if ctrl => {
                if let Some(e) = self.redo.pop() {
                    self.text
                        .replace_range(e.at..e.at + e.removed.len(), &e.added);
                    self.cursor = e.at + e.added.len();
                    self.undo.push(e)
                }
            }
            K::Char('a') if ctrl => self.cursor = self.start(),
            K::Char('e') if ctrl => self.cursor = self.end(),
            K::Char('u') if ctrl => self.replace(self.start(), self.cursor, ""),
            K::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            K::Left => self.cursor = self.previous(),
            K::Right => self.cursor = self.next(),
            K::Home => self.cursor = if ctrl { 0 } else { self.start() },
            K::End => self.cursor = if ctrl { self.text.len() } else { self.end() },
            K::Backspace => self.replace(self.previous(), self.cursor, ""),
            K::Delete => self.replace(self.cursor, self.next(), ""),
            K::Enter if multiline => self.insert("\n"),
            K::Tab if multiline => self.insert("    "),
            K::Down | K::Up if multiline => self.vertical(key.code == K::Down),
            K::PageDown | K::PageUp if multiline => {
                for _ in 0..height {
                    self.vertical(key.code == K::PageDown)
                }
            }
            _ => {}
        }
    }
}

pub(super) fn canonical(input: &str) -> String {
    format!("{}\n", input.replace("\r\n", "\n").trim_end_matches('\n'))
}

pub(super) struct Draft {
    pub buffer: Buffer,
    pub baseline: String,
    pub saving: bool,
    pub pending: Option<String>,
    pub closing: bool,
}
impl Draft {
    pub fn new(text: &str) -> Self {
        let text = text.replace("\r\n", "\n");
        Self {
            buffer: Buffer {
                text: text.clone(),
                ..Default::default()
            },
            baseline: text,
            saving: false,
            pending: None,
            closing: false,
        }
    }
    pub fn dirty(&self) -> bool {
        // Both the loader and paste handler normalize newlines before editing.
        // The renderer calls this on every keystroke, even for large lists.
        self.buffer.text.trim_end_matches('\n') != self.baseline.trim_end_matches('\n')
    }
    pub fn save(&mut self) -> Option<(String, String)> {
        if self.saving {
            self.pending = Some(canonical(&self.buffer.text));
            return None;
        }
        if !self.dirty() {
            return None;
        }
        self.saving = true;
        Some((canonical(&self.buffer.text), self.baseline.clone()))
    }
    // Acknowledgements may arrive after further edits. Never copy a saved
    // snapshot back over the live input.
    pub fn acknowledge(&mut self, snapshot: String) -> Option<(String, String)> {
        self.baseline = snapshot;
        self.saving = false;
        if let Some(text) = self.pending.take().filter(|s| s != &self.baseline) {
            self.saving = true;
            return Some((text, self.baseline.clone()));
        }
        None
    }
    pub fn failed(&mut self) {
        self.saving = false;
        self.pending = None;
        self.closing = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_multiline_undo() {
        let mut b = Buffer::new("one\nсайт".into());
        for k in [K::Backspace, K::Up, K::Enter, K::Char('я')] {
            b.key(KeyEvent::new(k, M::NONE), true, 1)
        }
        assert_eq!(b.text, "one\nя\nсай");
        b.key(KeyEvent::new(K::Char('z'), M::CONTROL), true, 1);
        assert_eq!(b.text, "one\n\nсай");
        b.key(KeyEvent::new(K::Char('y'), M::CONTROL), true, 1);
        assert_eq!(b.position(), (1, 1));
    }
    #[test]
    fn concurrent_saves_coalesce_and_preserve_newer_edits() {
        let mut d = Draft::new("a\r\n");
        d.buffer.insert("1");
        let (one, prior) = d.save().unwrap();
        assert_eq!(prior, "a\n");
        for s in ["2", "3"] {
            d.buffer.insert(s);
            assert!(d.save().is_none())
        }
        d.buffer.insert("4");
        let (next, prior) = d.acknowledge(one).unwrap();
        assert_eq!((next.as_str(), prior.as_str()), ("123a\n", "1a\n"));
        assert!(d.acknowledge(next).is_none());
        assert!(d.dirty());
        d.save();
        d.closing = true;
        d.failed();
        assert!(!d.closing);
        assert_eq!(d.save().unwrap().0, "1234a\n");
    }
}
