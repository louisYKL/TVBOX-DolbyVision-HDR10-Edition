//! Address-history UI components, not Android/GL execution.
use super::*;

fn history(kind: InputKind, count: usize, selected: usize) -> AddressHistoryConfig {
    AddressHistoryConfig {
        kind,
        selected,
        values: (0..count)
            .map(|index| format!("https://example.test/{index}.json"))
            .collect(),
    }
}
fn open(kind: InputKind, count: usize, selected: usize) -> UiController {
    let mut ui = UiController::new();
    let generation = ui.pending("正在读取…");
    assert!(ui.show_address_history(generation, history(kind, count, selected)));
    ui
}
#[test]
fn selected_history_is_marked_protected_and_closes_without_mutation() {
    let mut ui = open(InputKind::Subscription, 30, 23);
    let scene = ui.scene();
    assert!(scene.validate());
    assert!(scene.items[scene.focus_index].title.starts_with("√ "));
    assert!(ui.delete_address_history(23).is_none());
    assert!(
        matches!(ui.delete_address_history(22), Some(Action::RemoveAddressHistory {
        kind:InputKind::Subscription, ref value, ref protected })
        if value == "https://example.test/22.json" && protected == "https://example.test/23.json")
    );
    assert!(ui.select_address_history(23).is_none());
    assert!(ui.current.address_history.is_none());
    assert_eq!(ui.page(), &Page::Home);
}
#[test]
fn explicit_config_history_select_applies_subscription_only() {
    let mut ui = open(InputKind::Subscription, 3, 0);
    assert!(
        matches!(ui.select_address_history(2), Some(Action::Configure {
        subscription_url:Some(ref url), live_url:None }) if url == "https://example.test/2.json")
    );
    assert!(ui.current.address_history.is_none());
}
#[test]
fn explicit_live_history_select_waits_for_save_ack_and_preserves_config_draft() {
    let mut ui = UiController::new();
    assert!(ui.open_form(FormConfig {
        kind: FormKind::Subscription,
        active: 0,
        values: vec![
            "unsaved config draft".into(),
            "https://example.test/0.json".into()
        ]
    }));
    let generation = ui.pending("正在读取历史…");
    assert!(ui.show_address_history(generation, history(InputKind::LiveUrl, 3, 0)));
    assert!(ui.remote_input_kinds().is_empty());
    assert!(
        matches!(ui.select_address_history(2), Some(Action::ApplyLiveHistory(ref value))
        if value == "https://example.test/2.json")
    );
    assert!(ui.current.address_history.is_some());
    let saving = ui.pending("正在选择…");
    assert!(!ui.live_history_applied(saving - 1, "wrong".into()));
    assert!(ui.live_history_applied(saving, "https://example.test/2.json".into()));
    let form = ui.current.form.as_ref().unwrap();
    assert_eq!(form.value(0), Some("unsaved config draft"));
    assert_eq!(form.value(1), Some("https://example.test/2.json"));
    assert_eq!(ui.remote_input_kinds().len(), 2);
    assert!(ui.scene().items.iter().all(|card| card.enabled));
    assert!(ui.confirm_form_field(0).is_some());
}
#[test]
fn delete_results_refresh_rows_without_closing_and_errors_keep_the_history() {
    let mut ui = open(InputKind::LiveUrl, 4, 2);
    ui.current.focus = 1;
    assert!(ui.delete_address_history(0).is_some());
    let deleting = ui.pending("正在删除…");
    assert!(ui.delete_address_history(0).is_none());
    assert!(ui.select_address_history(0).is_none());
    assert_eq!(
        ui.scene().items.iter().filter(|card| card.enabled).count(),
        1
    );
    assert!(!ui.show_address_history(deleting - 1, history(InputKind::LiveUrl, 3, 1)));
    let mut updated = history(InputKind::LiveUrl, 4, 2);
    updated.values.remove(0);
    updated.selected = 1;
    assert!(ui.show_address_history(deleting, updated));
    assert!(ui.current.address_history.is_some());
    assert_eq!(
        ui.current
            .address_history
            .as_ref()
            .unwrap()
            .config
            .values
            .len(),
        3
    );
    assert!(ui.current.message.contains("已删除"));
    let next = ui.pending("正在删除…");
    assert!(ui.error(next, "保存失败"));
    assert!(ui.current.address_history.is_some());
    assert!(ui.delete_address_history(0).is_some());
    assert!(ui.back());
    assert!(!ui.live_history_applied(next, "stale".into()));
}
#[test]
fn paired_rows_page_together_and_every_enabled_control_is_hittable() {
    let mut ui = open(InputKind::Subscription, 30, 17);
    for absolute in 0..ui.current.items.len() {
        if !ui.current.items[absolute].card.enabled {
            continue;
        }
        ui.current.focus = absolute;
        let scene = ui.scene();
        assert!(scene.validate());
        assert_eq!(ui.visible_indices()[scene.focus_index], absolute);
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::AddressHistoryValue)
                .count(),
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::AddressHistoryDelete)
                .count()
        );
        for (width, height) in [(400, 900), (1280, 720), (1920, 1080), (3840, 2160)] {
            let viewport =
                UiViewport::new(width, height).with_content(Some(crate::ui_layout::UiRect {
                    x: width as f32 * 0.04,
                    y: height as f32 * 0.06,
                    w: width as f32 * 0.90,
                    h: height as f32 * 0.86,
                }));
            let layout = UiLayout::for_viewport(viewport, &scene);
            let rect = layout.rect(scene.focus_index).unwrap();
            assert_eq!(
                ui.pointer_hit(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, viewport),
                Some(absolute)
            );
            for left in 0..scene.items.len() {
                let a = layout.rect(left).unwrap();
                for right in left + 1..scene.items.len() {
                    let b = layout.rect(right).unwrap();
                    assert!(
                        a.x + a.w <= b.x
                            || b.x + b.w <= a.x
                            || a.y + a.h <= b.y
                            || b.y + b.h <= a.y
                    );
                }
            }
        }
    }
    ui.current.focus = 10; // last value in the first six-row page
    ui.key(20);
    assert_eq!(ui.current.focus, 12);
    ui.key(19);
    assert_eq!(ui.current.focus, 10);
    ui.key(22);
    assert_eq!(ui.current.focus, 11);
    ui.key(21);
    assert_eq!(ui.current.focus, 10);
}
#[test]
fn closing_empty_or_stale_history_never_opens_a_broken_modal() {
    let mut ui = UiController::new();
    let generation = ui.generation();
    assert!(!ui.show_address_history(generation - 1, history(InputKind::LiveUrl, 2, 0)));
    assert!(ui.show_address_history(generation, history(InputKind::LiveUrl, 0, 0)));
    assert!(ui.current.address_history.is_none());
    assert!(ui.current.message.contains("地址历史无效"));
}
