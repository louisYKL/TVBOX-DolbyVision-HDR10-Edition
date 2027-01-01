//! Raw address histories stay on the UI/service owners; the renderer receives
//! only a bounded single-line projection. Selecting/deleting are explicit actions.
use crate::ui::InputKind;
use crate::ui_scene::AddressHistoryScene;

pub const MAX_ADDRESS_HISTORY: usize = 30;
pub const VISIBLE_ADDRESS_HISTORY: usize = 6;

pub fn valid_kind(kind: InputKind) -> bool {
    matches!(kind, InputKind::Subscription | InputKind::LiveUrl)
}
pub fn title(kind: InputKind) -> &'static str {
    if kind == InputKind::LiveUrl {
        "直播历史配置"
    } else {
        "历史配置列表"
    }
}
#[derive(Clone)]
pub struct AddressHistoryConfig {
    pub kind: InputKind,
    pub values: Vec<String>,
    pub selected: usize,
}
impl std::fmt::Debug for AddressHistoryConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressHistoryConfig")
            .field("kind", &self.kind)
            .field("count", &self.values.len())
            .field("selected", &self.selected)
            .finish()
    }
}
impl AddressHistoryConfig {
    pub fn validate(&self) -> bool {
        valid_kind(self.kind)
            && !self.values.is_empty()
            && self.values.len() <= MAX_ADDRESS_HISTORY
            && self.selected < self.values.len()
            && self
                .values
                .iter()
                .all(|value| !value.is_empty() && value.len() <= 8192)
            && self
                .values
                .iter()
                .enumerate()
                .all(|(index, value)| !self.values[..index].contains(value))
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
pub(crate) struct AddressHistoryState {
    pub config: AddressHistoryConfig,
    pub focus_row: usize,
}
impl AddressHistoryState {
    pub fn new(config: AddressHistoryConfig) -> Option<Self> {
        config.validate().then_some(Self {
            focus_row: config.selected,
            config,
        })
    }
    pub fn value(&self, index: usize) -> Option<&str> {
        self.config.values.get(index).map(String::as_str)
    }
    pub fn scene(&self) -> AddressHistoryScene {
        fn middle(value: &str) -> String {
            if value.chars().take(161).count() <= 160 {
                return value.to_owned();
            }
            let end = value
                .char_indices()
                .rev()
                .nth(86)
                .map(|(index, _)| index)
                .unwrap_or(0);
            let mut text = value.chars().take(72).collect::<String>();
            text.push('…');
            text.push_str(&value[end..]);
            text
        }
        AddressHistoryScene {
            kind: self.config.kind,
            selected: self.config.selected,
            values: self
                .config
                .values
                .iter()
                .map(|value| middle(value))
                .collect(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_values_stay_private_while_middle_ellipsis_is_unicode_safe() {
        let value = format!("https://example.test/{}?end", "🎬".repeat(400));
        let state = AddressHistoryState::new(AddressHistoryConfig {
            kind: InputKind::Subscription,
            selected: 0,
            values: vec![value.clone()],
        })
        .unwrap();
        assert_eq!(state.value(0), Some(value.as_str()));
        assert!(!format!("{:?}", state.config).contains("example.test"));
        let scene = state.scene();
        assert_eq!(scene.values[0].chars().count(), 160);
        assert!(scene.values[0].starts_with("https://example.test/"));
        assert!(scene.values[0].contains('…'));
        assert!(scene.values[0].ends_with("?end"));
    }
    #[test]
    fn history_configuration_is_bounded_unique_and_has_a_valid_selection() {
        for config in [
            AddressHistoryConfig {
                kind: InputKind::WebDavUser,
                selected: 0,
                values: vec!["x".into()],
            },
            AddressHistoryConfig {
                kind: InputKind::LiveUrl,
                selected: 0,
                values: vec![],
            },
            AddressHistoryConfig {
                kind: InputKind::LiveUrl,
                selected: 1,
                values: vec!["x".into()],
            },
            AddressHistoryConfig {
                kind: InputKind::LiveUrl,
                selected: 0,
                values: vec!["x".into(), "x".into()],
            },
            AddressHistoryConfig {
                kind: InputKind::LiveUrl,
                selected: 0,
                values: vec!["x".repeat(8193)],
            },
            AddressHistoryConfig {
                kind: InputKind::LiveUrl,
                selected: 0,
                values: (0..31).map(|index| index.to_string()).collect(),
            },
        ] {
            assert!(AddressHistoryState::new(config).is_none());
        }
    }
}
