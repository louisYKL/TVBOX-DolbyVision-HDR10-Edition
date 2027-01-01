//! Bounded, UI-owned form drafts. Passwords never enter render DTOs or Debug
//! output; remote filling is not submission. JSON storage remains on the worker.

use crate::ui::InputKind;
use crate::ui_scene::{FormField, FormScene};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormKind {
    Subscription,
    WebDav,
}
impl FormKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Subscription => "配置地址",
            Self::WebDav => "WebDAV 设置",
        }
    }
    pub fn fields(self) -> &'static [InputKind] {
        match self {
            Self::Subscription => &[InputKind::Subscription, InputKind::LiveUrl],
            Self::WebDav => &[
                InputKind::WebDavBase,
                InputKind::WebDavUser,
                InputKind::WebDavPassword,
            ],
        }
    }
    pub fn for_input(kind: InputKind) -> Option<Self> {
        match kind {
            InputKind::Subscription | InputKind::LiveUrl => Some(Self::Subscription),
            InputKind::WebDavBase | InputKind::WebDavUser | InputKind::WebDavPassword => {
                Some(Self::WebDav)
            }
            _ => None,
        }
    }
}
pub(crate) fn remote_field(kind: InputKind) -> bool {
    FormKind::for_input(kind).is_some()
}
pub(crate) fn input_max_length(kind: InputKind) -> usize {
    match kind {
        InputKind::Search => 512,
        InputKind::SubtitleUrl => 8192,
        InputKind::SubtitleSearch => 512,
        _ => crate::management::REMOTE_INPUT_MAX_UNITS,
    }
}
pub(crate) fn character_length(kind: InputKind, character: char) -> usize {
    if remote_field(kind) {
        character.len_utf16()
    } else {
        character.len_utf8()
    }
}
#[derive(Clone)]
pub(crate) struct Editor {
    pub kind: InputKind,
    pub text: String,
    pub length: usize,
}
impl Editor {
    pub fn new(kind: InputKind, text: String) -> Self {
        let length = if remote_field(kind) {
            crate::management::remote_input_units(&text)
        } else {
            Some(text.len())
        };
        if let Some(length) = length.filter(|length| *length <= input_max_length(kind)) {
            return Self { kind, text, length };
        }
        let max = input_max_length(kind);
        let mut result = String::new();
        let mut length = 0;
        for character in text.chars() {
            let amount = character_length(kind, character);
            if length + amount > max {
                break;
            }
            result.push(character);
            length += amount;
        }
        Self {
            kind,
            text: result,
            length,
        }
    }
    pub fn fill(&mut self, text: String) -> bool {
        let length = if remote_field(self.kind) {
            let Some(units) = crate::management::remote_input_units(&text) else {
                return false;
            };
            units
        } else {
            text.len()
        };
        if length > input_max_length(self.kind) {
            return false;
        }
        self.text = text;
        self.length = length;
        true
    }
    pub fn type_text(&mut self, character: char) {
        let amount = character_length(self.kind, character);
        if !character.is_control() && self.length + amount <= input_max_length(self.kind) {
            self.text.push(character);
            self.length += amount;
        }
    }
    pub fn erase(&mut self) {
        if let Some(character) = self.text.pop() {
            self.length -= character_length(self.kind, character);
        }
    }
    pub fn clear(&mut self) {
        self.text.clear();
        self.length = 0;
    }
}
#[derive(Clone)]
pub struct FormConfig {
    pub kind: FormKind,
    pub values: Vec<String>,
    pub active: usize,
}
impl std::fmt::Debug for FormConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormConfig")
            .field("kind", &self.kind)
            .field("fields", &self.values.len())
            .field("active", &self.active)
            .finish()
    }
}
impl FormConfig {
    pub fn validate(&self) -> bool {
        self.values.len() == self.kind.fields().len()
            && self.active < self.values.len()
            && self
                .values
                .iter()
                .all(|value| crate::management::remote_input_units(value).is_some())
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        self.values.iter().map(String::capacity).fold(
            std::mem::size_of::<Self>()
                .saturating_add(self.values.capacity() * std::mem::size_of::<String>()),
            usize::saturating_add,
        )
    }
}
#[derive(Clone)]
pub(crate) struct FormState {
    pub kind: FormKind,
    pub fields: Vec<Editor>,
    pub active: usize,
    pub editing: bool,
}
impl FormState {
    pub fn new(config: FormConfig) -> Option<Self> {
        if !config.validate() {
            return None;
        }
        Some(Self {
            kind: config.kind,
            fields: config
                .kind
                .fields()
                .iter()
                .copied()
                .zip(config.values)
                .map(|(kind, text)| Editor::new(kind, text))
                .collect(),
            active: config.active,
            editing: false,
        })
    }
    pub fn fill(&mut self, kind: InputKind, value: String) -> bool {
        let Some(field) = self.fields.iter_mut().find(|field| field.kind == kind) else {
            return false;
        };
        field.fill(value)
    }
    pub fn active_editor(&mut self) -> Option<&mut Editor> {
        if !self.editing {
            return None;
        }
        self.fields.get_mut(self.active)
    }
    pub fn value(&self, index: usize) -> Option<&str> {
        self.fields.get(index).map(|field| field.text.as_str())
    }
    pub fn scene(&self) -> FormScene {
        fn tail(value: &str) -> String {
            let start = value
                .char_indices()
                .rev()
                .nth(159)
                .map_or(0, |(index, _)| index);
            value[start..].to_owned()
        }
        FormScene {
            kind: self.kind,
            active_field: self.active,
            editing: self.editing,
            remote_address: String::new(),
            fields: self
                .fields
                .iter()
                .map(|field| {
                    let (label, hint) = match field.kind {
                        InputKind::Subscription => ("点播", "请输入配置地址"),
                        InputKind::LiveUrl => ("直播", "请输入直播地址"),
                        InputKind::WebDavBase => ("地址", "IP、域名或完整 WebDAV 地址"),
                        InputKind::WebDavUser => ("用户名", "WebDAV 用户名"),
                        InputKind::WebDavPassword => ("密码", "WebDAV 密码"),
                        // FormState is normally built only from the kinds returned by
                        // FormKind::fields.  Keep rendering total when a persisted or
                        // future action carries another InputKind so a malformed
                        // state cannot terminate the activity.
                        _ => ("输入", "请输入内容"),
                    };
                    let masked = field.kind == InputKind::WebDavPassword;
                    FormField {
                        label: label.into(),
                        hint: hint.into(),
                        masked,
                        value: if masked {
                            "•".repeat(field.text.chars().take(160).count())
                        } else {
                            tail(&field.text)
                        },
                    }
                })
                .collect(),
        }
    }
    pub fn retained_bytes(&self) -> usize {
        self.fields.iter().map(|field| field.text.capacity()).fold(
            std::mem::size_of::<Self>()
                .saturating_add(self.fields.capacity() * std::mem::size_of::<Editor>()),
            usize::saturating_add,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_field_fills_never_change_active_editor_or_submit() {
        let mut form = FormState::new(FormConfig {
            kind: FormKind::Subscription,
            values: vec!["saved config".into(), "saved live".into()],
            active: 0,
        })
        .unwrap();
        assert!(form.fill(InputKind::LiveUrl, "live draft".into()));
        assert!(form.fill(InputKind::Subscription, "config draft".into()));
        assert_eq!(form.active, 0);
        assert!(!form.editing);
        assert_eq!(form.value(0), Some("config draft"));
        assert_eq!(form.value(1), Some("live draft"));
        assert!(!form.fill(InputKind::WebDavBase, "wrong field".into()));
    }
    #[test]
    fn complete_unicode_password_stays_private_and_rendering_is_bounded() {
        let password = "🎬".repeat(crate::management::REMOTE_INPUT_MAX_UNITS / 2);
        let config = FormConfig {
            kind: FormKind::WebDav,
            values: vec!["host".into(), " user ".into(), password.clone()],
            active: 2,
        };
        assert!(!format!("{config:?}").contains("🎬"));
        let mut form = FormState::new(config).unwrap();
        assert_eq!(form.value(2), Some(password.as_str()));
        assert!(!form.fill(InputKind::WebDavPassword, format!("{password}x")));
        assert_eq!(form.value(2), Some(password.as_str()));
        let scene = form.scene();
        assert_eq!(scene.fields[2].value.chars().count(), 160);
        assert!(scene.fields[2].value.chars().all(|c| c == '•'));
        assert!(scene.fields[2].masked);
        assert!(form.fill(InputKind::WebDavPassword, String::new()));
        assert!(form.scene().fields[2].value.is_empty());
    }
    #[test]
    fn form_configuration_rejects_wrong_field_count_or_oversized_values() {
        for values in [
            vec![],
            vec!["x".into()],
            vec!["x".into(), "x".repeat(65_537)],
        ] {
            assert!(FormState::new(FormConfig {
                kind: FormKind::Subscription,
                values,
                active: 0
            })
            .is_none());
        }
    }
}
