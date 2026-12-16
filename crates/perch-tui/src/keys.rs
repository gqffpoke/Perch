//! Contextual bindings and grapheme-wise single-line editing.
use crate::{Options, document::clean};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const BINDINGS: &[(&str, &str)] = &[
    ("h", "left"),
    ("Left", "left"),
    ("l", "right"),
    ("Right", "right"),
    ("j", "move_next"),
    ("Down", "move_next"),
    ("k", "move_previous"),
    ("Up", "move_previous"),
    ("gg", "first"),
    ("G", "last"),
    ("Home", "first"),
    ("End", "last"),
    ("Ctrl+d", "half_down"),
    ("Ctrl+u", "half_up"),
    ("PageDown", "page_down"),
    ("PageUp", "page_up"),
    ("Tab", "next_pane"),
    ("Shift+Tab", "previous_pane"),
    ("1", "feeds"),
    ("2", "articles"),
    ("3", "preview"),
    ("?", "help"),
    ("F1", "help"),
    (":", "command"),
    ("Ctrl+p", "palette"),
    ("/", "filter"),
    ("Ctrl+f", "search"),
    (",", "settings"),
    ("u", "undo"),
    ("Ctrl+r", "redo"),
    ("Ctrl+l", "redraw"),
    ("Esc", "back"),
    ("q", "quit"),
    ("Ctrl+c", "cancel"),
    ("Enter", "reader"),
    ("o", "open"),
    ("O", "open_next"),
    ("m", "toggle_read"),
    ("M", "read_next"),
    ("*", "star"),
    ("b", "later"),
    ("B", "later_next"),
    ("x", "hide"),
    ("X", "hide_read_next"),
    ("i", "details"),
    ("n", "next_unread"),
    ("N", "previous_unread"),
    ("]", "next_feed"),
    ("[", "previous_feed"),
    ("}", "next_update"),
    ("{", "previous_update"),
    ("Space", "select"),
    ("v", "visual"),
    ("Ctrl+a", "select_all"),
    ("ar", "list_read"),
    ("au", "list_unread"),
    ("ao", "older_read"),
    ("af", "feed_read"),
    ("aA", "all_read"),
    ("aa", "select_all"),
    ("gu", "unread"),
    ("gs", "starred"),
    ("gl", "read_later"),
    ("gh", "hidden"),
    ("gn", "notifications"),
    ("gd", "diagnostics"),
    ("gr", "rules"),
    ("fa", "feed_add"),
    ("fe", "feed_edit"),
    ("fd", "feed_remove"),
    ("fp", "feed_pause"),
    ("fm", "feed_move"),
    ("fn", "folder_add"),
    ("fr", "folder_rename"),
    ("fi", "feed_info"),
    ("fs", "feed_settings"),
    ("ff", "feed_search"),
    ("f*", "feed_pin"),
    ("rr", "update_current"),
    ("ra", "update_all"),
    ("rd", "update_due"),
    ("rf", "update_force"),
    ("re", "update_retry"),
    ("rc", "update_cancel"),
    ("R", "reload_list"),
    ("F5", "update_current"),
    ("sf", "sort_fetched"),
    ("sp", "sort_published"),
    ("su", "sort_updated"),
    ("ss", "sort_score"),
    ("st", "sort_title"),
    ("sn", "sort_feed"),
    ("sr", "reverse"),
    ("zf", "sidebar"),
    ("zp", "preview_toggle"),
    ("zz", "maximize"),
    ("zl", "layout"),
    ("zc", "density"),
    ("zu", "hide_empty"),
    ("zs", "status"),
    ("zh", "hints"),
    ("z=", "reset_width"),
    ("z+", "wider"),
    ("z-", "narrower"),
    ("yy", "copy_url"),
    ("yt", "copy_title"),
    ("ym", "copy_markdown"),
    ("yb", "copy_body"),
    ("yf", "copy_feed"),
    ("ya", "copy_selection"),
    ("yM", "copy_selection_markdown"),
    ("tt", "tag_select"),
    ("ta", "tag_add"),
    ("td", "tag_remove"),
    ("te", "tag_edit"),
    ("tn", "tag_new"),
    ("tf", "tag_filter"),
    ("tm", "tags"),
    ("Shift+F10", "context_menu"),
    ("F2", "mouse"),
    ("F6", "backups"),
    ("F7", "import"),
    ("F8", "backup_create"),
    ("Delete", "delete"),
    ("ga", "all"),
    ("ge", "updated"),
    ("gc", "archived"),
];
pub(crate) const READER: &[(&str, &str)] = &[
    ("Space", "page_down"),
    ("J", "open_next_reader"),
    ("K", "open_previous_reader"),
    ("/", "find"),
    ("l", "links"),
    ("Left", "code_left"),
    ("Right", "code_right"),
    ("h", "code_left"),
    ("I", "images"),
    ("y", "copy_selection_text"),
    ("q", "back"),
    ("Enter", "back"),
];
pub(crate) const EXTRA: &[&str] = &[
    "import",
    "reload",
    "backups",
    "backup_create",
    "backup_restore",
    "feed_set",
    "feed_apply_move",
    "reset",
    "images",
    "links",
    "config_set",
    "rule_test",
    "rule_apply",
    "confirm",
    "forget",
    "mouse",
    "theme",
    "read",
    "unread_article",
    "tag_filter",
];

pub(crate) fn key(e: KeyEvent) -> String {
    let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
    let alt = e.modifiers.contains(KeyModifiers::ALT);
    let shift = e.modifiers.contains(KeyModifiers::SHIFT);
    let code = match e.code {
        KeyCode::Char(' ') => "Space".into(),
        KeyCode::Char(c) if ctrl => c.to_ascii_lowercase().to_string(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::BackTab => return "Shift+Tab".into(),
        c => format!("{c:?}"),
    };
    let mut name = String::new();
    if ctrl {
        name.push_str("Ctrl+");
    }
    if alt {
        name.push_str("Alt+");
    }
    if shift && !matches!(e.code, KeyCode::Char(_)) {
        name.push_str("Shift+");
    }
    name + &code
}

pub(crate) fn command(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return Some(s.to_owned());
    }
    let mut s = value.get("command")?.as_str()?.to_owned();
    if let Some(args) = value.get("args").and_then(Value::as_array) {
        for arg in args {
            s.push(' ');
            s.push_str(arg.as_str()?);
        }
    }
    Some(s)
}
/// Custom overlays for text-input and modal contexts. Do not give global
/// shortcuts precedence over data entry such as typing a single letter.
pub(crate) fn modal_has_prefix(opt: &Options, context: &str, key: &str) -> bool {
    opt.keymap
        .get(context)
        .and_then(Value::as_object)
        .is_some_and(|m| m.keys().any(|k| k.len() > key.len() && k.starts_with(key)))
}

pub(crate) fn modal_binding(opt: &Options, context: &str, key: &str) -> Option<Vec<String>> {
    let value = opt.keymap.get(context)?.get(key)?;
    Some(match value.as_array() {
        Some(seq) => seq.iter().filter_map(command).collect(),
        None => command(value)
            .into_iter()
            .filter(|s| s != "unbind")
            .collect(),
    })
}
pub(crate) type Table = std::collections::BTreeMap<String, Vec<String>>;

pub(crate) struct Tables([[Table; 3]; 3]);
impl Tables {
    pub fn new(options: &Options) -> Self {
        Self(std::array::from_fn(|mode| {
            std::array::from_fn(|pane| {
                layered(
                    options,
                    ["feeds", "articles", "preview"][pane],
                    ["", "visual", "reader"][mode],
                )
            })
        }))
    }
    pub fn table(&self, pane: usize, mode: usize) -> &Table {
        &self.0[mode][pane]
    }
}

#[cfg(test)]
fn bindings(opt: &Options, ctx: &str) -> Table {
    let pane = match ctx {
        "feeds" | "articles" | "preview" => ctx,
        _ => "articles",
    };
    layered(opt, pane, if pane == ctx { "" } else { ctx })
}
fn layered(opt: &Options, pane: &str, mode: &str) -> Table {
    let mut map = std::collections::BTreeMap::new();
    for (key, action) in BINDINGS {
        map.insert((*key).into(), vec![(*action).to_string()]);
    }
    if mode == "reader" {
        for key in ["1", "2", "3"] {
            map.remove(key);
        }
        for (key, action) in READER {
            map.insert((*key).into(), vec![(*action).to_string()]);
        }
    }
    for ctx in ["global", "normal", pane, mode] {
        if let Some(keys) = opt.keymap.get(ctx).and_then(Value::as_object) {
            for (k, v) in keys {
                let actions: Vec<_> = if let Some(seq) = v.as_array() {
                    seq.iter().filter_map(command).collect()
                } else {
                    command(v).into_iter().collect()
                };
                if actions.first().is_some_and(|a| a == "unbind") {
                    map.remove(k);
                } else if !actions.is_empty() {
                    map.insert(k.clone(), actions);
                }
            }
        }
    }
    map
}

pub(crate) const EDITOR_MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default)]
pub(crate) struct Editor {
    pub value: String,
    /// UTF-8 byte boundary, never an arbitrary terminal column.
    pub pos: usize,
}
impl Editor {
    pub fn from(value: String) -> Self {
        Self {
            pos: value.len(),
            value,
        }
    }
    pub fn insert(&mut self, text: &str) {
        let txt = clean(text);
        if self.value.len() + txt.len() > EDITOR_MAX_BYTES {
            return;
        }
        self.value.insert_str(self.pos, &txt);
        self.pos += txt.len();
        // A composition can join a character on the right (e.g. ZWJ).
        self.pos = self
            .value
            .grapheme_indices(true)
            .find(|(i, _)| *i >= self.pos)
            .map_or(self.value.len(), |(i, _)| i);
    }
    pub fn edit(&mut self, key: KeyEvent) -> bool {
        let prev = self.value[..self.pos]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.pos
            + self.value[self.pos..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        match key.code {
            KeyCode::Left => self.pos = prev,
            KeyCode::Right => self.pos = next,
            KeyCode::Home => self.pos = 0,
            KeyCode::End => self.pos = self.value.len(),
            KeyCode::Backspace => {
                self.value.drain(prev..self.pos);
                self.pos = prev;
            }
            KeyCode::Delete => {
                self.value.drain(self.pos..next);
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(&c.to_string())
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn honors_context_and_unbind() {
        let o = Options {
            keymap: serde_json::json!({"global":{"m":"unbind"},"articles":{"Alt+s":[{"command":"star"},{"command":"move_next"}]}}),
            ..Default::default()
        };
        let map = bindings(&o, "articles");
        assert!(!map.contains_key("m"));
        assert_eq!(map["Alt+s"], ["star", "move_next"]);
        assert_eq!(bindings(&o, "reader")["Space"], ["page_down"]);
    }
    #[test]
    fn ime_and_grapheme_backspace() {
        let mut e = Editor::default();
        e.insert("日本語e\u{301}🧑‍💻");
        let back = KeyEvent::from(KeyCode::Backspace);
        e.edit(back);
        assert_eq!(e.value, "日本語e\u{301}");
        e.edit(back);
        assert_eq!(e.value, "日本語");
    }
}
