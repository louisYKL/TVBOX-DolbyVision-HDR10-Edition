//! Form/controller components only; this does not launch Android or render GL.
use super::*;

fn open(kind: FormKind, active: usize) -> UiController {
    let mut ui = UiController::new();
    assert!(ui.open_form(FormConfig {
        kind,
        active,
        values: match kind {
            FormKind::Subscription => vec![
                "https://example.test/config.json".into(),
                "https://example.test/live.m3u".into()
            ],
            FormKind::WebDav => vec![
                "http://example.test:80/dav/".into(),
                "fixture-user".into(),
                " fixture-password ".into()
            ],
        },
    }));
    ui
}
fn form(ui: &UiController) -> &FormState {
    ui.current.form.as_ref().unwrap()
}

#[test]
fn form_remote_fields_remain_independent_and_enter_only_finishes_input() {
    let mut ui = open(FormKind::Subscription, 0);
    let generation = ui.generation();
    assert_eq!(
        ui.remote_input_kinds(),
        &[InputKind::Subscription, InputKind::LiveUrl]
    );
    assert!(!ui.editing());
    assert!(ui.fill_input(InputKind::LiveUrl, " live draft ".into()));
    assert!(ui.fill_input(InputKind::Subscription, " config draft ".into()));
    assert!(!ui.fill_input(InputKind::WebDavPassword, "wrong target".into()));
    assert_eq!(form(&ui).active, 0);
    assert_eq!(form(&ui).value(0), Some(" config draft "));
    assert_eq!(form(&ui).value(1), Some(" live draft "));
    assert_eq!(ui.generation(), generation);
    assert!(ui.edit_form_field(1));
    ui.type_text('x');
    assert!(ui.fill_input(InputKind::Subscription, "replacement draft".into()));
    assert_eq!(form(&ui).active, 1);
    assert!(ui.key(66).is_none());
    assert!(!ui.editing());
    assert!(ui.current.form.is_some());
    assert_eq!(ui.generation(), generation);
    assert!(ui.edit_form_field(0));
    assert!(ui.commit_text().is_none());
    assert!(ui.current.form.is_some());
    assert_eq!(form(&ui).value(0), Some("replacement draft"));
}

#[test]
fn explicit_subscription_confirm_submits_only_the_chosen_field() {
    for index in 0..2 {
        let mut ui = open(FormKind::Subscription, index);
        assert!(ui.fill_input(
            InputKind::Subscription,
            " https://example.test/new.json ".into()
        ));
        assert!(ui.fill_input(InputKind::LiveUrl, " https://example.test/new.m3u ".into()));
        let action = ui.confirm_form_field(index).unwrap();
        assert!(
            matches!(action, Action::Configure { ref subscription_url, ref live_url }
            if subscription_url.as_deref() == (index == 0).then_some("https://example.test/new.json")
            && live_url.as_deref() == (index == 1).then_some("https://example.test/new.m3u"))
        );
        assert!(ui.current.form.is_none());
        assert_eq!(ui.page(), &Page::Home);
    }
}

#[test]
fn empty_subscription_can_clear_but_empty_live_never_closes_or_submits() {
    let mut ui = open(FormKind::Subscription, 1);
    assert!(ui.fill_input(InputKind::LiveUrl, " \t ".into()));
    let generation = ui.generation();
    assert!(ui.confirm_form_field(1).is_none());
    assert!(ui.current.message.contains("直播源地址不能为空"));
    assert!(ui.current.form.is_some());
    assert_eq!(ui.generation(), generation);
    assert!(ui.fill_input(InputKind::Subscription, String::new()));
    assert!(matches!(ui.confirm_form_field(0), Some(Action::Configure {
        subscription_url: Some(ref value), live_url: None }) if value.is_empty()));
}

#[test]
fn back_hides_keyboard_before_canceling_the_form() {
    let mut ui = open(FormKind::WebDav, 2);
    assert!(ui.edit_form_field(2));
    ui.type_text('x');
    let generation = ui.generation();
    assert!(ui.back());
    assert!(!ui.editing());
    assert_eq!(ui.generation(), generation);
    assert_eq!(form(&ui).value(2), Some(" fixture-password x"));
    assert!(ui.back());
    assert!(ui.current.form.is_none());
    assert!(ui.remote_input_kinds().is_empty());
    assert!(ui.generation() > generation);
    assert!(!ui.fill_input(InputKind::WebDavPassword, "stale draft".into()));
}

#[test]
fn webdav_save_waits_for_its_ack_and_errors_preserve_all_drafts() {
    let mut ui = open(FormKind::WebDav, 2);
    assert!(ui.edit_form_field(2));
    assert!(
        matches!(ui.commit_form(), Some(Action::WebDavConfigure { ref base, ref username, ref password })
        if base == "http://example.test:80/dav/" && username == "fixture-user" && password == " fixture-password ")
    );
    assert!(ui.current.form.is_some());
    assert!(!ui.editing());
    let generation = ui.pending("正在保存…");
    assert!(ui.remote_input_kinds().is_empty());
    assert!(!ui.fill_input(InputKind::WebDavUser, "late draft".into()));
    assert!(!ui.edit_form_field(0));
    assert!(ui.commit_form().is_none());
    ui.type_text('x');
    ui.erase_text();
    ui.clear_text();
    assert_eq!(form(&ui).value(2), Some(" fixture-password "));
    assert_eq!(
        ui.scene().items.iter().filter(|item| item.enabled).count(),
        1
    );
    let scene = ui.scene();
    let disabled = scene
        .items
        .iter()
        .position(|card| card.style == CardStyle::FormField)
        .unwrap();
    let rect = UiLayout::new(1280, 720, &scene).rect(disabled).unwrap();
    let focus = ui.current.focus;
    assert!(ui
        .tap(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, 1280, 720)
        .is_none());
    assert_eq!(ui.current.focus, focus);
    assert!(ui.key(22).is_none());
    assert!(matches!(ui.key(23), Some(Action::Back)));
    assert!(!ui.webdav_saved(generation - 1));
    assert!(ui.error(generation, "地址无效，草稿已保留"));
    assert!(ui.current.form.is_some());
    assert_eq!(form(&ui).value(1), Some("fixture-user"));
    assert!(!ui.webdav_saved(generation)); // a generic notice/error is not a save ack
    assert!(ui.fill_input(InputKind::WebDavUser, "retry-user".into()));
    assert!(ui.commit_form().is_some());
    let retry = ui.pending("正在保存…");
    assert!(ui.webdav_saved(retry));
    assert!(ui.current.form.is_none());
    assert!(ui.current.message.contains("WebDAV 设置已保存"));
    assert!(!ui.webdav_saved(retry));
}

#[test]
fn form_results_and_save_ack_cannot_reopen_or_close_a_new_generation() {
    let mut ui = open(FormKind::WebDav, 0);
    let saving = ui.pending("正在保存…");
    assert!(ui.back());
    let generation = ui.generation();
    assert!(!ui.webdav_saved(saving));
    assert!(!ui.show_form(
        saving,
        FormConfig {
            kind: FormKind::WebDav,
            active: 0,
            values: vec!["example.test".into(), String::new(), String::new()]
        }
    ));
    assert_eq!(ui.generation(), generation);
    assert!(ui.current.form.is_none());
    let loading = ui.pending("正在读取…");
    assert!(ui.show_form(
        loading,
        FormConfig {
            kind: FormKind::Subscription,
            active: 1,
            values: vec![String::new(), "https://example.test/live".into()]
        }
    ));
    assert_eq!(form(&ui).active, 1);
    assert!(ui.generation() > loading);
    assert!(!ui.webdav_saved(ui.generation()));
}

#[test]
fn paged_keyboard_keeps_three_controls_fixed_and_every_focus_hittable() {
    for kind in [FormKind::Subscription, FormKind::WebDav] {
        let mut ui = open(kind, 0);
        assert!(ui.edit_form_field(0));
        let keys = ui
            .current
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| (item.card.style == CardStyle::KeyCap).then_some(index))
            .collect::<Vec<_>>();
        assert!(keys.len() > 63);
        for &absolute in &keys {
            ui.current.focus = absolute;
            let indices = ui.visible_indices();
            assert_eq!(
                &indices
                    .iter()
                    .copied()
                    .filter(|index| keys[..3].contains(index))
                    .collect::<Vec<_>>(),
                &keys[..3]
            );
            let scene = ui.scene();
            assert!(scene.validate());
            assert_eq!(indices[scene.focus_index], absolute);
            let key_cards = scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::KeyCap)
                .collect::<Vec<_>>();
            assert_eq!(key_cards[0].title, "输入完成");
            assert_eq!(key_cards[1].title, "删除");
            assert_eq!(key_cards[2].title, "清空");
            assert!(key_cards.len() <= 33);
            for (width, height) in [(400, 900), (1280, 720), (1920, 1080), (3840, 2160)] {
                let viewport = UiViewport::new(width, height);
                let layout = UiLayout::for_viewport(viewport, &scene);
                let rect = layout.rect(scene.focus_index).unwrap();
                assert_eq!(
                    ui.pointer_hit(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, viewport),
                    Some(absolute)
                );
            }
        }
        // Directional paging remains reachable beyond the first 30 characters.
        ui.current.focus = keys[32];
        ui.key(22);
        assert_eq!(ui.current.focus, keys[33]);
        ui.key(21);
        assert_eq!(ui.current.focus, keys[32]);
    }
}

#[test]
fn password_drafts_never_enter_scene_or_action_debug_and_bad_fills_are_atomic() {
    let mut ui = open(FormKind::WebDav, 2);
    let secret = "🎬".repeat(crate::management::REMOTE_INPUT_MAX_UNITS / 2);
    assert!(ui.fill_input(InputKind::WebDavPassword, secret.clone()));
    assert!(!ui.fill_input(InputKind::WebDavPassword, format!("{secret}x")));
    assert_eq!(form(&ui).value(2), Some(secret.as_str()));
    let scene = ui.scene();
    assert!(scene.validate());
    assert!(!format!("{scene:?}").contains("🎬"));
    assert!(!format!("{:?}", ui.commit_form().unwrap()).contains("🎬"));
    assert!(ui.fill_input(InputKind::WebDavPassword, String::new()));
    assert!(form(&ui).value(2).unwrap().is_empty());
}

#[test]
fn pointer_wheel_changes_keyboard_focus_without_editing_or_submitting() {
    let mut ui = open(FormKind::Subscription, 0);
    assert!(ui.edit_form_field(0));
    let generation = ui.generation();
    let before = form(&ui).value(0).unwrap().to_owned();
    let scene = ui.scene();
    let key = scene
        .items
        .iter()
        .position(|item| item.style == CardStyle::KeyCap && item.title == "a")
        .unwrap();
    let rect = UiLayout::new(1280, 720, &scene).rect(key).unwrap();
    let point = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    assert!(ui.scroll_pointer(point, 0, 8, UiViewport::new(1280, 720)));
    assert_eq!(form(&ui).value(0), Some(before.as_str()));
    assert_eq!(ui.generation(), generation);
    let scene = ui.scene();
    assert!(UiLayout::new(1280, 720, &scene)
        .rect(scene.focus_index)
        .is_some());
}
