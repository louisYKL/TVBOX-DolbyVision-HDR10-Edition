//! Controller/layout only; these tests are not Android/GL acceptance.
use super::*;
use url::Url;

fn listing(path: &str, mode: DavMode, count: usize) -> Arc<DavListing> {
    Arc::new(DavListing {
        root: "https://example.test/dav/".into(),
        directory: format!("https://example.test/dav/{path}"),
        mode,
        entries: (0..count)
            .map(|index| crate::webdav::DavEntry {
                name: format!(
                    "file-{index}.{}",
                    if mode == DavMode::SubtitlePicker {
                        "srt"
                    } else {
                        "mkv"
                    }
                ),
                url: Url::parse(&format!(
                    "https://example.test/dav/{path}file-{index}.{}",
                    if mode == DavMode::SubtitlePicker {
                        "srt"
                    } else {
                        "mkv"
                    }
                ))
                .unwrap(),
                directory: false,
                size: Some(1500),
                content_type: None,
            })
            .collect::<Vec<_>>()
            .into(),
    })
}
fn open(count: usize) -> UiController {
    let mut ui = UiController::new();
    assert!(ui.open_webdav(DavMode::Browser, String::new()));
    let generation = ui.pending("正在加载…");
    assert!(ui.show_webdav(generation, listing("", DavMode::Browser, count)));
    ui
}
#[test]
fn browser_header_empty_and_unconfigured_states_are_operable_without_fake_entries() {
    let mut ui = open(0);
    let scene = ui.scene();
    assert!(scene.validate());
    assert!(scene.message.contains("此目录为空"));
    assert_eq!(scene.items.len(), 3);
    assert_eq!(scene.items[0].style, CardStyle::DavBack);
    assert_eq!(scene.items[1].style, CardStyle::DavSettings);
    assert_eq!(scene.items[2].style, CardStyle::DavRefresh);
    assert!(ui.refresh_webdav().is_some());
    let generation = ui.pending("正在加载…");
    assert!(ui.show_webdav(generation, listing("", DavMode::Browser, 0)));
    assert!(ui.back());
    assert_eq!(ui.page(), &Page::Home);
    assert!(ui.open_webdav(DavMode::Browser, String::new()));
    let generation = ui.pending("配置…");
    assert!(ui.show_webdav(
        generation,
        Arc::new(DavListing::unconfigured(DavMode::Browser))
    ));
    assert!(ui.scene().message.contains("请先在设置"));
    assert!(ui.refresh_webdav().is_none());
    assert!(ui.scene().items[1].enabled && !ui.scene().items[2].enabled);
}
#[test]
fn directory_navigation_only_commits_parent_stack_after_success_and_restores_focus() {
    let mut ui = open(4);
    let mut root = (*listing("", DavMode::Browser, 4)).clone();
    Arc::make_mut(&mut root.entries)[2].directory = true;
    Arc::make_mut(&mut root.entries)[2].name = "folder".into();
    Arc::make_mut(&mut root.entries)[2].url =
        Url::parse("https://example.test/dav/folder/").unwrap();
    ui.refresh_webdav().unwrap();
    let generation = ui.pending("加载…");
    assert!(ui.show_webdav(generation, Arc::new(root.clone())));
    assert!(
        matches!(ui.select_webdav_entry(2), Some(Action::BrowseDav(ref target)) if target.ends_with("folder/"))
    );
    assert!(ui
        .browse_webdav("https://example.test/dav/folder/".into())
        .is_some());
    let generation = ui.pending("读取…");
    assert!(ui.webdav_blocks_back());
    assert!(ui.webdav_parent().is_none());
    assert!(ui.error(generation, "网络失败"));
    assert!(!ui.current.webdav.as_ref().unwrap().has_parent());
    assert!(ui
        .browse_webdav("https://example.test/dav/folder/".into())
        .is_some());
    let generation = ui.pending("读取…");
    assert!(ui.show_webdav(generation, listing("folder/", DavMode::Browser, 1)));
    assert_eq!(ui.back.len(), 1); // directory levels do not clone a View
    let (parent, mode) = ui.webdav_parent().unwrap();
    assert_eq!(parent, "https://example.test/dav/");
    assert_eq!(mode, DavMode::Browser);
    let generation = ui.pending("返回…");
    assert!(ui.error(generation, "返回读取失败"));
    assert!(ui.current.webdav.as_ref().unwrap().has_parent());
    ui.webdav_parent().unwrap();
    let generation = ui.pending("返回…");
    assert!(ui.show_webdav(generation, Arc::new(root)));
    assert_eq!(ui.current.focus, 3 + 2);
    assert!(!ui.current.webdav.as_ref().unwrap().has_parent());
}
#[test]
fn entry_activation_is_explicit_and_bound_to_the_full_displayed_listing() {
    let mut ui = open(2);
    let mut data = (*listing("", DavMode::Browser, 2)).clone();
    Arc::make_mut(&mut data.entries)[0].name = "readme.txt".into();
    ui.refresh_webdav().unwrap();
    let generation = ui.pending("读取…");
    assert!(ui.show_webdav(generation, Arc::new(data)));
    assert!(ui.select_webdav_entry(0).is_none());
    assert!(ui.scene().message.contains("不是可播放"));
    let action = ui.select_webdav_entry(1).unwrap();
    assert!(
        matches!(action, Action::DavSelect { ref listing, index: 1 } if listing.entries[1].name == "file-1.mkv")
    );
    assert!(!format!("{action:?}").contains("example.test"));
    let generation = ui.pending("查找字幕…");
    assert!(ui.select_webdav_entry(1).is_none());
    assert_eq!(
        ui.scene().items.iter().filter(|item| item.enabled).count(),
        1
    );
    assert!(ui.webdav_playback_ready(generation, String::new()));
    assert_eq!(ui.current.focus, 4);
    ui.open(Page::Player, "", Vec::new());
    assert!(ui.back());
    assert_eq!(ui.page(), &Page::WebDav);
    assert!(ui.scene().items.iter().all(|item| item.enabled));
}
#[test]
fn every_paged_entry_and_header_is_hittable_on_wide_tall_and_4k_content_bounds() {
    let mut ui = open(17);
    for absolute in 0..ui.current.items.len() {
        ui.current.focus = absolute;
        let scene = ui.scene();
        assert!(scene.validate());
        assert!(scene.items.len() <= 9);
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
    ui.current.focus = 3 + 12;
    ui.key(19);
    assert_eq!(ui.current.focus, 3 + 11);
    ui.current.focus = 3 + 12;
    let scene = ui.scene();
    let settings = UiLayout::new(1280, 720, &scene).rect(1).unwrap();
    assert!(ui.hover(
        settings.x + settings.w * 0.5,
        settings.y + settings.h * 0.5,
        UiViewport::new(1280, 720)
    ));
    assert_eq!(ui.current.focus, 1);
    assert!(matches!(&ui.scene().kind, SceneKind::WebDav(browser) if browser.first_visible == 12));
    ui.current.focus = 3 + 5;
    assert!(ui.key(20).is_none());
    assert_eq!(ui.current.focus, 3 + 6);
    assert_eq!(ui.scene().items[ui.scene().focus_index].title, "file-6.mkv");
    let viewport = UiViewport::new(1280, 720);
    let scene = ui.scene();
    let rect = UiLayout::for_viewport(viewport, &scene)
        .rect(scene.focus_index)
        .unwrap();
    assert!(ui.scroll_pointer((rect.x + 10.0, rect.y + 10.0), 0, 1, viewport));
    assert_eq!(ui.current.focus, 3 + 7);
}
#[test]
fn settings_returns_to_browser_and_requests_root_reload_only_once() {
    let mut ui = open(1);
    let generation = ui.pending("读取设置…");
    assert!(ui.show_form(
        generation,
        FormConfig {
            kind: FormKind::WebDav,
            active: 0,
            values: vec!["example.test".into(), String::new(), String::new()]
        }
    ));
    assert!(ui.current.form.is_some());
    assert!(ui.back());
    assert!(ui.scene().items.iter().all(|item| item.enabled));
    assert!(
        matches!(ui.reload_webdav_after_settings(), Some((ref target, DavMode::Browser)) if target.is_empty())
    );
    assert!(ui.reload_webdav_after_settings().is_none());
    let generation = ui.pending("刷新配置…");
    assert!(ui.show_webdav(generation, listing("", DavMode::Browser, 1)));
    let generation = ui.pending("读取设置…");
    assert!(ui.show_form(
        generation,
        FormConfig {
            kind: FormKind::WebDav,
            active: 0,
            values: vec!["example.test".into(), String::new(), String::new()]
        }
    ));
    assert!(ui.commit_form().is_some());
    let generation = ui.pending("保存…");
    assert!(ui.webdav_saved(generation));
    assert!(ui.reload_webdav_after_settings().is_some());
}
#[test]
fn subtitle_picker_success_returns_to_player_but_failures_and_stale_results_do_not() {
    let mut ui = UiController::new();
    ui.open(Page::Player, "", Vec::new());
    ui.player_hud(PlayerHud::default());
    assert!(ui.open_webdav(DavMode::SubtitlePicker, "https://example.test/dav/".into()));
    let generation = ui.pending("读取…");
    assert!(ui.show_webdav(generation, listing("", DavMode::SubtitlePicker, 2)));
    assert_eq!(ui.scene().items.len(), 4);
    assert!(!ui
        .scene()
        .items
        .iter()
        .any(|item| item.style == CardStyle::DavSettings));
    assert!(ui.remote_input_kinds().is_empty());
    assert!(matches!(
        ui.select_webdav_entry(0),
        Some(Action::DavSelect { index: 0, .. })
    ));
    let generation = ui.pending("读取字幕…");
    assert!(!ui.complete_webdav_subtitle(generation - 1));
    assert!(ui.error(generation, "字幕解析失败"));
    assert_eq!(ui.page(), &Page::WebDav);
    assert!(ui.select_webdav_entry(0).is_some());
    let generation = ui.pending("读取字幕…");
    assert!(ui.complete_webdav_subtitle(generation));
    assert_eq!(ui.page(), &Page::Player);
    ui.subtitle_label("fixture.srt");
    assert!(
        matches!(&ui.scene().kind, SceneKind::Player(hud) if hud.subtitle_label == "fixture.srt")
    );
    assert!(!ui.show_webdav(generation, listing("", DavMode::SubtitlePicker, 2)));
}
#[test]
fn picker_refresh_after_initial_failure_retries_the_requested_directory_not_mount_root() {
    let mut ui = UiController::new();
    let start = "https://example.test/dav/films/";
    assert!(ui.open_webdav(DavMode::SubtitlePicker, start.into()));
    let generation = ui.pending("读取目录…");
    assert!(ui.error(generation, "网络连接失败"));
    assert!(matches!(&ui.scene().kind, SceneKind::WebDav(browser) if browser.path == start));
    assert_eq!(
        ui.refresh_webdav(),
        Some((start.into(), DavMode::SubtitlePicker))
    );
    let generation = ui.pending("重试…");
    assert!(ui.show_webdav(generation, listing("films/", DavMode::SubtitlePicker, 1)));
}

#[test]
fn stale_wrong_target_and_oversized_results_preserve_browser_and_recover_controls() {
    let mut ui = open(1);
    ui.refresh_webdav().unwrap();
    let generation = ui.pending("刷新…");
    assert!(!ui.show_webdav(generation - 1, listing("", DavMode::Browser, 0)));
    assert!(ui.show_webdav(generation, listing("other/", DavMode::Browser, 0)));
    assert!(ui.scene().message.contains("已变化"));
    assert_eq!(
        ui.current
            .webdav
            .as_ref()
            .unwrap()
            .listing
            .as_ref()
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(ui.refresh_webdav().is_some());
    let generation = ui.pending("刷新…");
    let mut invalid = (*listing("", DavMode::Browser, 1)).clone();
    Arc::make_mut(&mut invalid.entries)[0].name = "x".repeat(8193);
    assert!(ui.show_webdav(generation, Arc::new(invalid)));
    assert!(ui.scene().items.iter().all(|item| item.enabled));
}
