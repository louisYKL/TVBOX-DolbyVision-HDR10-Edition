//! Offline component regressions. These do not run the Android application.
use super::*;
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use tvbox_config::user_state::LibraryRecord;
use tvbox_network::{LocalRequest, LocalResponse, LocalServer};

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) struct TestDirectory(PathBuf);
impl TestDirectory {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "tvbox-runtime-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }
    pub(super) fn backend(&self) -> Backend {
        Backend::new(
            &self.0,
            None,
            crate::proxy::ProxyBridge::new().unwrap(),
            None,
            None,
        )
        .unwrap()
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn record(id: &str) -> LibraryRecord {
    LibraryRecord {
        source: "fixture-source".into(),
        id: id.into(),
        title: "fixture title".into(),
        poster: String::new(),
        position_ms: 100,
        play_index: 0,
        duration_ms: 90_000,
        updated_at_ms: 123,
        play_flag: String::new(),
        play_note: String::new(),
        player_cfg: String::new(),
        reverse_sort: false,
    }
}

fn cache_subscription(backend: &mut Backend) {
    let url = "https://example.test/config.json";
    let document = json!({"sites":[{"key":"fixture-source","name":"fixture","type":1,"api":"https://example.test/api"}]});
    backend
        .configuration
        .write(&json!({"url":url,"subscription":document}))
        .unwrap();
    backend.subscription = Some(Arc::new(
        Subscription::parse(url, &serde_json::to_vec(&document).unwrap()).unwrap(),
    ));
}

#[test]
fn address_histories_preserve_existing_order_while_search_remains_recent() {
    let directory = TestDirectory::new();
    {
        let backend = directory.backend();
        for key in ["api_history", "live_api_history"] {
            for value in ["https://example.test/one", "https://example.test/two"] {
                backend.remember_history(key, value, 30).unwrap();
            }
            backend
                .remember_history(key, "https://example.test/one", 30)
                .unwrap();
            assert_eq!(
                backend.user.setting(key).unwrap(),
                Some(json!([
                    "https://example.test/two",
                    "https://example.test/one"
                ]))
            );
            backend.remember_history(key, "", 30).unwrap();
        }
        backend
            .remember_history("search_history", "one", 15)
            .unwrap();
        backend
            .remember_history("search_history", "two", 15)
            .unwrap();
        backend
            .remember_history("search_history", "one", 15)
            .unwrap();
        assert_eq!(
            backend.user.setting("search_history").unwrap(),
            Some(json!(["one", "two"]))
        );
    }
    let backend = directory.backend();
    for key in ["api_history", "live_api_history"] {
        assert_eq!(
            backend.user.setting(key).unwrap(),
            Some(json!([
                "https://example.test/two",
                "https://example.test/one"
            ]))
        );
        for index in 0..40 {
            backend
                .remember_history(key, &format!("https://example.test/{index}"), 30)
                .unwrap();
        }
        let before = backend.user.setting(key).unwrap().unwrap();
        assert_eq!(before.as_array().unwrap().len(), 30);
        backend
            .remember_history(key, "https://example.test/20", 30)
            .unwrap();
        assert_eq!(backend.user.setting(key).unwrap(), Some(before));
    }
}

#[test]
fn live_alias_fallback_distinguishes_missing_from_explicit_clear() {
    let directory = TestDirectory::new();
    let backend = directory.backend();
    backend
        .user
        .set_setting("live_api_url", json!("  https://example.test/legacy.m3u  "))
        .unwrap();
    assert_eq!(
        backend.configured_live_url().unwrap().as_deref(),
        Some("https://example.test/legacy.m3u")
    );
    backend.user.set_setting("live_url", json!("")).unwrap();
    assert!(backend.configured_live_url().unwrap().is_none());
    backend
        .user
        .set_setting("live_url", json!("https://example.test/current.m3u"))
        .unwrap();
    assert_eq!(
        backend.configured_live_url().unwrap().as_deref(),
        Some("https://example.test/current.m3u")
    );
}

#[test]
fn legacy_room_source_rows_rehydrate_missing_runtime_urls() {
    let directory = TestDirectory::new();
    {
        let backend = directory.backend();
        backend
            .user
            .set_setting(
                "legacy_local_live",
                json!([{"name":"旧直播","url":"https://example.test/live.m3u"}]),
            )
            .unwrap();
        backend
            .user
            .set_setting(
                "legacy_local_source",
                json!([{"name":"旧源","api":"https://example.test/api"}]),
            )
            .unwrap();
    }
    let backend = directory.backend();
    assert_eq!(
        backend.user.setting("live_url").unwrap(),
        Some(json!("https://example.test/live.m3u"))
    );
    assert_eq!(
        backend.user.setting("live_api_url").unwrap(),
        Some(json!("https://example.test/live.m3u"))
    );
    assert_eq!(
        backend.user.setting("api_url").unwrap(),
        Some(json!("https://example.test/api"))
    );
}

#[test]
fn fresh_backend_uses_builtin_live_source_until_user_clears_it() {
    let directory = TestDirectory::new();
    let backend = directory.backend();
    assert!(backend.live_url_is_unconfigured().unwrap());
    assert!(backend.configured_live_url().unwrap().is_none());
    drop(backend);
    let backend = directory.backend();
    backend.save_live_url("").unwrap();
    assert!(!backend.live_url_is_unconfigured().unwrap());
    assert!(backend.configured_live_url().unwrap().is_none());
}

#[test]
fn legacy_config_envelopes_are_unwrapped_before_subscription_parse() {
    let token = CancellationToken::new();
    let context = tvbox_compat::crypto::CryptoContext::new(&token);
    let key = legacy_right_pad("fixture").unwrap();
    let plain = br#"{"sites":[]}"#;
    let encrypted =
        tvbox_compat::crypto::aes_bytes("AES/ECB/PKCS7", true, plain, &key, None, &context)
            .unwrap();
    let encoded = hex_encode(&encrypted);
    assert_eq!(
        legacy_config_content(encoded.as_bytes(), Some("fixture"), &token).unwrap(),
        plain
    );
    let b64 = tvbox_compat::crypto::encode_base64(plain, &context).unwrap();
    let wrapped = format!("ABCDEFG0**{b64}");
    assert_eq!(
        legacy_config_content(wrapped.as_bytes(), None, &token).unwrap(),
        plain
    );
    let (request, key) = legacy_config_url("http://example.test/tv;pk;fixture").unwrap();
    assert_eq!(request, "http://example.test/tv");
    assert_eq!(key.as_deref(), Some("fixture"));
}

#[test]
fn navigation_subscription_page_follows_clipboard_config_url() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |request: &LocalRequest| {
        if request.path == "/nav" {
            LocalResponse::ok_text(br#"<div data-clipboard-text="/config.json"></div>"#.to_vec())
        } else {
            LocalResponse::ok_json(
                br#"{"sites":[{"key":"fixture-source","name":"fixture","type":1,"api":"https://example.test/api"}]}"#
                    .to_vec(),
            )
        }
    })
    .unwrap();
    let port = server.local_addr().port();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let url = format!("http://127.0.0.1:{port}/nav");
    let candidate = format!("http://127.0.0.1:{port}/config.json");
    let html = format!(r#"<div data-clipboard-text="{candidate}"></div>"#);
    // Keep the fixture's URL dynamic while exercising the same attribute used
    // by the public navigation page.
    assert_eq!(
        navigation_candidates(html.as_bytes(), &url),
        vec![candidate.clone()]
    );
    let event = backend
        .run(
            102,
            Command::Subscription { url: url.clone() },
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(matches!(
        event,
        Event::Items {
            generation: 102,
            ..
        }
    ));
    assert_eq!(backend.configuration.read().unwrap().unwrap()["url"], url);
}

#[test]
fn navigation_subscription_page_follows_inline_config_url_literals() {
    let url = "https://example.test/navigation";
    let html = br#"<script>const sources=['https://cdn.example.test/aiwex.json','https://static.example.test/app.js'];</script>"#;
    assert_eq!(
        navigation_candidates(html, url),
        vec!["https://cdn.example.test/aiwex.json"]
    );
}

#[test]
fn accepted_subscription_loads_the_selected_home_before_returning() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |request: &LocalRequest| {
        if request.path == "/config.json" {
            LocalResponse::ok_json(
                r#"{"sites":[{"key":"fixture-source","name":"饭太硬","type":1,"api":"./api"}]}"#
                    .as_bytes()
                    .to_vec(),
            )
        } else {
            LocalResponse::ok_json(
                r#"{"class":[{"type_id":"1","type_name":"电影"}],"list":[{"vod_id":"v1","vod_name":"推荐影片"}]}"#
                    .as_bytes()
                    .to_vec(),
            )
        }
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    backend.user.set_setting("home_rec", json!(1)).unwrap();
    let url = format!("http://{}/config.json", server.local_addr());
    let event = backend
        .run(
            103,
            Command::Subscription { url },
            &CancellationToken::new(),
        )
        .unwrap();
    let (generation, data, message) = match event {
        Event::Home {
            generation,
            data,
            message,
        } => (generation, data, message),
        Event::Items { message, .. } => panic!("home fallback: {message}"),
        _ => panic!("accepted subscription should return the loaded home"),
    };
    assert_eq!(generation, 103);
    assert_eq!(data.name, "饭太硬");
    assert_eq!(data.categories.len(), 1);
    assert_eq!(data.recommendations.len(), 1);
    assert!(message.contains("订阅已更新"));
}

#[test]
fn subscription_skips_a_failed_first_source_and_loads_the_next_home() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |request: &LocalRequest| {
        if request.path == "/config.json" {
            return LocalResponse::ok_json(
                r#"{"sites":[
                    {"key":"offline-source","name":"失效源","type":1,"api":"./offline"},
                    {"key":"working-source","name":"可用源","type":1,"api":"./working"}
                ]}"#
                    .as_bytes()
                    .to_vec(),
            );
        }
        if request.path.starts_with("/offline") {
            return LocalResponse {
                status: 503,
                reason: "Service Unavailable",
                headers: Vec::new(),
                body: b"offline".to_vec(),
            };
        }
        LocalResponse::ok_json(
            r#"{"class":[{"type_id":"1","type_name":"电影"}],"list":[{"vod_id":"v1","vod_name":"可用推荐"}]}"#
                .as_bytes()
                .to_vec(),
        )
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    backend.user.set_setting("home_rec", json!(1)).unwrap();
    let url = format!("http://{}/config.json", server.local_addr());
    let event = backend
        .run(
            104,
            Command::Subscription { url },
            &CancellationToken::new(),
        )
        .unwrap();
    let Event::Home {
        generation, data, ..
    } = event
    else {
        panic!("a later usable source should open the home page");
    };
    assert_eq!(generation, 104);
    assert_eq!(data.source, "working-source");
    assert_eq!(data.name, "可用源");
    assert_eq!(data.recommendations.len(), 1);
}

#[test]
fn persisted_douban_home_cache_is_reused_before_network() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    backend
        .user
        .set_settings(vec![
            ("home_hot_day".into(), json!(day)),
            (
                "home_hot".into(),
                json!({
                    "data": [{"title": "缓存热播", "rate": "9.1", "cover": "https://img.test/cache.jpg"}]
                }),
            ),
        ])
        .unwrap();
    let items = backend
        .remote_home_recommendations(&CancellationToken::new())
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].card.title, "缓存热播");
}

#[test]
fn first_search_source_toggle_normalizes_legacy_empty_array_setting() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |request: &LocalRequest| {
        if request.path == "/config.json" {
            LocalResponse::ok_json(
                r#"{"sites":[{"key":"fixture-source","name":"饭太硬","type":1,"api":"./api"}]}"#
                    .as_bytes()
                    .to_vec(),
            )
        } else {
            LocalResponse::ok_json(
                r#"{"class":[{"type_id":"1","type_name":"电影"}],"list":[]}"#
                    .as_bytes()
                    .to_vec(),
            )
        }
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let url = format!("http://{}/config.json", server.local_addr());
    backend
        .run(
            104,
            Command::Subscription { url },
            &CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(
        backend.user.setting("search_sources").unwrap(),
        Some(json!([]))
    );
    let event = backend
        .run(
            105,
            Command::ToggleSearchSource("fixture-source".into()),
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(matches!(
        event,
        Event::Items {
            page: Page::SearchSources,
            ..
        }
    ));
    assert_eq!(
        backend.user.setting("search_sources").unwrap(),
        Some(json!({"fixture-source": false}))
    );
}

#[test]
fn startup_fetches_builtin_subscription_when_runtime_state_is_empty() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |_request: &LocalRequest| {
        LocalResponse::ok_json(
            br#"{"sites":[{"key":"fixture-source","name":"fixture","type":1,"api":"https://example.test/api"}]}"#
                .to_vec(),
        )
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    backend
        .user
        .set_setting(
            "api_url",
            json!(format!("http://{}/config.json", server.local_addr())),
        )
        .unwrap();
    let event = backend
        .run(101, Command::Startup, &CancellationToken::new())
        .unwrap();
    assert!(matches!(
        event,
        Event::Items {
            generation: 101,
            page: Page::Sources,
            ..
        }
    ));
    assert_eq!(
        backend.configuration.read().unwrap().unwrap()["url"],
        format!("http://{}/config.json", server.local_addr())
    );
}

#[test]
fn malformed_cached_subscription_does_not_block_backend_startup() {
    let directory = TestDirectory::new();
    {
        let backend = directory.backend();
        backend
            .configuration
            .write(&json!({"url":"https://example.test/config.json"}))
            .unwrap();
    }
    let reopened = directory.backend();
    assert!(reopened.subscription.is_none());
}

#[test]
fn live_aliases_and_history_survive_reopen_without_empty_history_entries() {
    let directory = TestDirectory::new();
    {
        let backend = directory.backend();
        backend
            .save_live_url("https://example.test/live.m3u")
            .unwrap();
        backend.save_live_url("").unwrap();
    }
    let reopened = directory.backend();
    assert_eq!(reopened.user.setting("live_url").unwrap(), Some(json!("")));
    assert_eq!(
        reopened.user.setting("live_api_url").unwrap(),
        Some(json!(""))
    );
    assert!(reopened.configured_live_url().unwrap().is_none());
    assert_eq!(
        reopened.user.setting("live_api_history").unwrap(),
        Some(json!(["https://example.test/live.m3u"]))
    );
}

#[test]
fn subscription_clear_survives_reopen_and_preserves_library_and_histories() {
    let directory = TestDirectory::new();
    {
        let mut backend = directory.backend();
        cache_subscription(&mut backend);
        backend.user.record_history(record("history")).unwrap();
        backend.user.add_favorite(record("favorite")).unwrap();
        backend
            .remember_history("api_history", "https://example.test/config.json", 30)
            .unwrap();
        let event = backend
            .run(
                71,
                Command::Subscription { url: "  ".into() },
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(
            matches!(event, Event::Items { generation:71, page:Page::Sources, ref message, .. } if message.contains("已清除"))
        );
        assert!(backend.subscription.is_none());
        assert_eq!(
            backend.configuration.read().unwrap(),
            Some(json!({"url":""}))
        );
    }
    let reopened = directory.backend();
    assert!(reopened.subscription.is_none());
    assert!(reopened
        .user
        .history("fixture-source", "history")
        .unwrap()
        .is_some());
    assert!(reopened
        .user
        .favorite("fixture-source", "favorite")
        .unwrap()
        .is_some());
    assert_eq!(
        reopened.user.setting("api_history").unwrap(),
        Some(json!(["https://example.test/config.json"]))
    );
}

#[test]
fn configuration_pair_applies_both_fields_in_one_generation() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |_request: &LocalRequest| {
        LocalResponse::ok_json(
            br#"{"sites":[{"key":"fixture-source","name":"fixture","type":1,"api":"./api"}]}"#
                .to_vec(),
        )
    })
    .unwrap();
    let url = format!("http://{}/config.json", server.local_addr());
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let event = backend
        .run(
            72,
            Command::Configure {
                subscription_url: Some(format!("  {url}  ")),
                live_url: Some("  https://example.test/live.m3u  ".into()),
            },
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(match event {
        Event::Home {
            generation: 72,
            ref message,
            ..
        }
        | Event::Items {
            generation: 72,
            ref message,
            ..
        } => message.contains("直播地址已保存") || message.contains("订阅已更新"),
        _ => false,
    });
    assert!(backend
        .subscription
        .as_ref()
        .unwrap()
        .source("fixture-source")
        .is_some());
    assert_eq!(backend.configuration.read().unwrap().unwrap()["url"], url);
    assert_eq!(
        backend.configured_live_url().unwrap().as_deref(),
        Some("https://example.test/live.m3u")
    );
    assert_eq!(
        backend.user.setting("live_api_url").unwrap(),
        Some(json!("https://example.test/live.m3u"))
    );
    let reopened = directory.backend();
    assert!(reopened
        .subscription
        .as_ref()
        .unwrap()
        .source("fixture-source")
        .is_some());
}

#[test]
fn invalid_configuration_pair_never_mutates_either_setting() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    cache_subscription(&mut backend);
    backend
        .save_live_url("https://example.test/old.m3u")
        .unwrap();
    let before_config = backend.configuration.read().unwrap();
    let before_live = backend.user.setting("live_url").unwrap();
    let before_history = backend.user.setting("live_api_history").unwrap();
    for command in [
        Command::Configure {
            subscription_url: Some("invalid".into()),
            live_url: Some("https://example.test/new.m3u".into()),
        },
        Command::Configure {
            subscription_url: Some(String::new()),
            live_url: Some("invalid".into()),
        },
        Command::Configure {
            subscription_url: None,
            live_url: None,
        },
    ] {
        assert!(backend.run(73, command, &CancellationToken::new()).is_err());
        assert_eq!(backend.configuration.read().unwrap(), before_config);
        assert_eq!(backend.user.setting("live_url").unwrap(), before_live);
        assert_eq!(
            backend.user.setting("live_api_history").unwrap(),
            before_history
        );
    }
}

#[test]
fn explicit_configuration_clears_only_the_requested_fields() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    cache_subscription(&mut backend);
    backend
        .save_live_url("https://example.test/old.m3u")
        .unwrap();
    let config = backend.configuration.read().unwrap();
    let token = CancellationToken::new();
    let event = backend
        .run(
            74,
            Command::Configure {
                subscription_url: None,
                live_url: Some(String::new()),
            },
            &token,
        )
        .unwrap();
    assert!(matches!(
        event,
        Event::Items {
            generation: 74,
            page: Page::Settings,
            ..
        }
    ));
    assert_eq!(backend.configuration.read().unwrap(), config);
    assert!(backend.subscription.is_some());
    assert!(backend.configured_live_url().unwrap().is_none());
    backend
        .save_live_url("https://example.test/keep.m3u")
        .unwrap();
    backend
        .run(
            75,
            Command::Configure {
                subscription_url: Some(String::new()),
                live_url: None,
            },
            &token,
        )
        .unwrap();
    assert!(backend.subscription.is_none());
    assert_eq!(
        backend.configured_live_url().unwrap().as_deref(),
        Some("https://example.test/keep.m3u")
    );
}

#[test]
fn subscription_fetch_failure_keeps_live_change_and_reports_partial_result() {
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |_request: &LocalRequest| {
        LocalResponse {
            status: 503,
            reason: "Service Unavailable",
            headers: vec![],
            body: vec![],
        }
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    cache_subscription(&mut backend);
    let before = backend.configuration.read().unwrap();
    let error = backend
        .run(
            76,
            Command::Configure {
                subscription_url: Some(format!("http://{}/unavailable.json", server.local_addr())),
                live_url: Some("https://example.test/new.m3u".into()),
            },
            &CancellationToken::new(),
        )
        .unwrap_err();
    assert!(error.contains("直播地址已保存；订阅未应用"));
    assert!(error.contains("503"));
    assert_eq!(backend.configuration.read().unwrap(), before);
    assert!(backend.subscription.is_some());
    assert_eq!(
        backend.configured_live_url().unwrap().as_deref(),
        Some("https://example.test/new.m3u")
    );
}

#[test]
fn cancelled_configuration_does_not_mutate_storage() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let token = CancellationToken::new();
    token.cancel();
    assert!(backend
        .run(
            77,
            Command::Configure {
                subscription_url: Some(String::new()),
                live_url: Some(String::new())
            },
            &token
        )
        .is_err());
    assert!(backend.configuration.read().unwrap().is_none());
    assert!(backend.user.setting("live_url").unwrap().is_none());
}

#[test]
fn history_commands_apply_the_selected_retention_and_leave_favorites_alone() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let token = CancellationToken::new();
    backend.user.add_favorite(record("favorite")).unwrap();
    backend
        .run(
            78,
            Command::Setting {
                key: "history_num".into(),
                value: json!(1),
            },
            &token,
        )
        .unwrap();
    for index in 0..60 {
        backend
            .run(78, Command::History(record(&index.to_string())), &token)
            .unwrap();
    }
    assert_eq!(backend.user.history_page(0, 100).unwrap().len(), 50);
    let event = backend
        .run(
            79,
            Command::Setting {
                key: "history_num".into(),
                value: json!(0),
            },
            &token,
        )
        .unwrap();
    let Event::Items {
        generation: 79,
        items,
        ..
    } = event
    else {
        panic!("settings result missing")
    };
    let retention = items
        .iter()
        .find(|item| item.card.title == "历史保留")
        .unwrap();
    assert_eq!(retention.card.subtitle, "30 条");
    assert!(
        matches!(retention.action, ui::Action::Setting { ref key, ref value } if key == "history_num" && value == &json!(1))
    );
    let history = backend.user.history_page(0, 100).unwrap();
    assert_eq!(history.len(), 30);
    assert_eq!(history[0].id, "59");
    assert!(backend
        .user
        .favorite("fixture-source", "favorite")
        .unwrap()
        .is_some());
    assert!(backend
        .run(
            80,
            Command::Setting {
                key: "history_num".into(),
                value: json!(3)
            },
            &token
        )
        .is_err());
    assert_eq!(backend.user.history_page(0, 100).unwrap().len(), 30);
    assert_eq!(backend.user.setting("history_num").unwrap(), Some(json!(0)));
}

#[test]
fn unified_webdav_save_is_atomic_normalized_and_confirmed_after_reopen() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    backend.user.set_setting("webdav", json!({"base":"http://old.example.test:80/dav/",
        "username":"old-user", "password":"old-password", "authorization":"Bearer fixture-old", "extra":true})).unwrap();
    let token = CancellationToken::new();
    let event = backend
        .run(
            84,
            Command::WebDavConfigure {
                base: " http://media.example.test:80 ".into(),
                username: "  new-user  ".into(),
                password: " fixture password ".into(),
            },
            &token,
        )
        .unwrap();
    assert!(matches!(event, Event::WebDavSaved { generation: 84 }));
    assert_eq!(event.generation(), 84);
    let expected = json!({"base":"http://media.example.test:80/dav/", "username":"new-user",
        "password":" fixture password ", "extra":true});
    assert_eq!(
        backend.user.setting("webdav").unwrap(),
        Some(expected.clone())
    );
    drop(backend);
    let reopened = directory.backend();
    assert_eq!(reopened.user.setting("webdav").unwrap(), Some(expected));
    let auth = reopened.dav(&token).unwrap().1.unwrap();
    let bytes = tvbox_compat::crypto::decode_base64(
        auth.strip_prefix("Basic ").unwrap(),
        &tvbox_compat::crypto::CryptoContext::new(&token),
    )
    .unwrap();
    assert_eq!(bytes, b"new-user: fixture password ");
}

#[test]
fn invalid_unified_webdav_fields_leave_every_saved_value_unchanged() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let before = json!({"base":"https://old.example.test/dav/", "username":"old-user", "password":"old-password"});
    backend.user.set_setting("webdav", before.clone()).unwrap();
    for (base, username, password) in [
        (String::new(), "new-user".into(), "fixture-private".into()),
        (
            "https://new.example.test".into(),
            "invalid:user".into(),
            "fixture-private".into(),
        ),
        (
            "https://new.example.test".into(),
            "new-user".into(),
            "x".repeat(8193),
        ),
        (
            "x".repeat(8193),
            "new-user".into(),
            "fixture-private".into(),
        ),
        (
            "https://new.example.test".into(),
            "x".repeat(8193),
            "fixture-private".into(),
        ),
        (
            "file:///fixture".into(),
            "new-user".into(),
            "fixture-private".into(),
        ),
        (
            "https://fixture-user:fixture-private@new.example.test".into(),
            "new-user".into(),
            "fixture-private".into(),
        ),
    ] {
        let error = backend
            .run(
                85,
                Command::WebDavConfigure {
                    base,
                    username,
                    password,
                },
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert!(!error.contains("fixture-private"));
        assert!(!error.contains("new-user"));
        assert_eq!(
            backend.user.setting("webdav").unwrap(),
            Some(before.clone())
        );
    }
}

#[test]
fn cancelled_webdav_save_never_writes_and_empty_credentials_are_explicitly_cleared() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let before = json!({"base":"http://old.example.test:80/dav/", "username":"old-user", "password":"old-password"});
    backend.user.set_setting("webdav", before.clone()).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let command = || Command::WebDavConfigure {
        base: "new.example.test".into(),
        username: String::new(),
        password: String::new(),
    };
    assert!(backend.run(86, command(), &token).is_err());
    assert_eq!(backend.user.setting("webdav").unwrap(), Some(before));
    assert!(matches!(
        backend
            .run(87, command(), &CancellationToken::new())
            .unwrap(),
        Event::WebDavSaved { generation: 87 }
    ));
    assert_eq!(
        backend.user.setting("webdav").unwrap(),
        Some(json!({"base":"http://new.example.test:5244/dav/", "username":"", "password":""}))
    );
}

#[test]
fn form_loads_prefill_complete_saved_values_without_persisting_a_selected_history_draft() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    cache_subscription(&mut backend);
    backend
        .save_live_url("https://example.test/current.m3u")
        .unwrap();
    backend.user.set_setting("webdav", json!({"base":"https://example.test/dav/", "username":" user ", "password":" fixture-private "})).unwrap();
    let before_config = backend.configuration.read().unwrap();
    let before_live = backend.user.setting("live_url").unwrap();
    let token = CancellationToken::new();
    for (kind, active, value, expected) in [
        (
            crate::ui_form::FormKind::Subscription,
            0,
            None,
            vec![
                "https://example.test/config.json",
                "https://example.test/current.m3u",
            ],
        ),
        (
            crate::ui_form::FormKind::Subscription,
            1,
            Some("https://example.test/history.m3u".into()),
            vec![
                "https://example.test/config.json",
                "https://example.test/history.m3u",
            ],
        ),
        (
            crate::ui_form::FormKind::WebDav,
            2,
            None,
            vec!["https://example.test/dav/", " user ", " fixture-private "],
        ),
    ] {
        let event = backend
            .run(
                88,
                Command::Form {
                    kind,
                    active,
                    value,
                },
                &token,
            )
            .unwrap();
        assert_eq!(event.generation(), 88);
        assert!(!format!("{event:?}").contains("fixture-private"));
        let Event::Form { config, .. } = event else {
            panic!("form missing");
        };
        assert_eq!(config.kind, kind);
        assert_eq!(config.active, active);
        assert_eq!(config.values, expected);
    }
    assert_eq!(backend.configuration.read().unwrap(), before_config);
    assert_eq!(backend.user.setting("live_url").unwrap(), before_live);
    assert!(backend
        .run(
            89,
            Command::Form {
                kind: crate::ui_form::FormKind::WebDav,
                active: 3,
                value: None
            },
            &token
        )
        .is_err());
    assert!(backend
        .run(
            89,
            Command::Form {
                kind: crate::ui_form::FormKind::WebDav,
                active: 2,
                value: Some("x".repeat(65_537))
            },
            &token
        )
        .is_err());
}

#[test]
fn settings_and_sources_open_joint_forms_instead_of_partial_credential_editors() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    cache_subscription(&mut backend);
    let event = backend
        .run(90, Command::Settings, &CancellationToken::new())
        .unwrap();
    let Event::Items { items, .. } = event else {
        panic!("settings missing");
    };
    for (title, kind, active) in [
        ("订阅 URL", crate::ui_form::FormKind::Subscription, 0),
        ("直播 URL", crate::ui_form::FormKind::Subscription, 1),
        ("WebDAV 设置", crate::ui_form::FormKind::WebDav, 0),
    ] {
        let entry = items.iter().find(|item| item.card.title == title).unwrap();
        assert!(
            matches!(entry.action, ui::Action::LoadForm { kind:k, active:a, value:None } if k == kind && a == active)
        );
    }
    assert!(!items.iter().any(|item| matches!(
        item.action,
        ui::Action::EditText { .. } | ui::Action::WebDavSetting { .. }
    )));
    assert!(matches!(
        backend.sources().unwrap()[0].action,
        ui::Action::LoadForm {
            kind: crate::ui_form::FormKind::Subscription,
            active: 0,
            value: None
        }
    ));
}

#[test]
fn command_debug_never_prints_form_credentials_or_url_tokens() {
    for command in [
        Command::WebDavConfigure {
            base: "https://example.test/?fixture-private".into(),
            username: "fixture-private".into(),
            password: "fixture-private".into(),
        },
        Command::WebDavSetting {
            field: "password".into(),
            value: "fixture-private".into(),
        },
        Command::Form {
            kind: crate::ui_form::FormKind::WebDav,
            active: 2,
            value: Some("fixture-private".into()),
        },
    ] {
        assert!(!format!("{command:?}").contains("fixture-private"));
    }
}

#[test]
fn address_history_order_selection_and_empty_behavior_follow_the_original_dialog() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    assert!(backend
        .address_history(ui::InputKind::Subscription)
        .unwrap_err()
        .contains("历史配置为空"));
    assert!(backend
        .address_history(ui::InputKind::LiveUrl)
        .unwrap_err()
        .contains("直播历史为空"));
    assert!(backend.address_history(ui::InputKind::WebDavBase).is_err());
    let values = (0..30)
        .map(|index| format!("https://example.test/{index}.json"))
        .collect::<Vec<_>>();
    backend
        .user
        .set_setting("api_history", json!(values))
        .unwrap();
    backend
        .configuration
        .write(&json!({"url":values[23]}))
        .unwrap();
    let event = backend
        .run(
            91,
            Command::AddressHistory {
                kind: ui::InputKind::Subscription,
            },
            &CancellationToken::new(),
        )
        .unwrap();
    let Event::AddressHistory {
        generation: 91,
        config,
    } = event
    else {
        panic!("history missing");
    };
    assert_eq!(config.values, values);
    assert_eq!(config.selected, 23);
    backend
        .configuration
        .write(&json!({"url":"https://example.test/not-in-history"}))
        .unwrap();
    assert_eq!(
        backend
            .address_history(ui::InputKind::Subscription)
            .unwrap()
            .selected,
        0
    );
    assert_eq!(
        backend.user.setting("api_history").unwrap(),
        Some(json!(values))
    );
}

#[test]
fn address_history_delete_is_persistent_and_never_removes_selected_or_changed_current() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let values = vec![
        "https://example.test/a.json",
        "https://example.test/b.json",
        "https://example.test/c.json",
    ];
    backend
        .user
        .set_setting("api_history", json!(values))
        .unwrap();
    cache_subscription(&mut backend);
    let mut stored = backend.configuration.read().unwrap().unwrap();
    stored["url"] = json!(values[1]);
    backend.configuration.write(&stored).unwrap();
    let token = CancellationToken::new();
    let command = |value: &str, protected: &str| Command::RemoveAddressHistory {
        kind: ui::InputKind::Subscription,
        value: value.into(),
        protected: protected.into(),
    };
    for bad in [
        command(values[1], values[1]),
        command(values[2], values[2]),
        command("not present", values[1]),
    ] {
        assert!(backend.run(92, bad, &token).is_err());
        assert_eq!(
            backend.user.setting("api_history").unwrap(),
            Some(json!(values))
        );
    }
    let event = backend
        .run(93, command(values[0], values[1]), &token)
        .unwrap();
    let Event::AddressHistory {
        generation: 93,
        config,
    } = event
    else {
        panic!("history missing");
    };
    assert_eq!(config.values, &values[1..]);
    assert_eq!(config.selected, 0);
    drop(backend);
    let mut reopened = directory.backend();
    assert_eq!(
        reopened.user.setting("api_history").unwrap(),
        Some(json!(&values[1..]))
    );
    stored["url"] = json!(values[2]);
    reopened.configuration.write(&stored).unwrap();
    assert!(reopened
        .run(94, command(values[2], values[1]), &token)
        .is_err());
}

#[test]
fn live_history_select_updates_aliases_without_playback_or_reordering_history() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let values = vec!["https://example.test/a.m3u", "https://example.test/b.m3u"];
    backend
        .user
        .set_setting("live_api_history", json!(values))
        .unwrap();
    backend
        .user
        .set_setting("live_url", json!(values[0]))
        .unwrap();
    let event = backend
        .run(
            95,
            Command::ApplyLiveHistory(values[1].into()),
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(
        matches!(event,Event::LiveHistoryApplied { generation:95, ref value } if value == values[1])
    );
    assert_eq!(
        backend.user.setting("live_url").unwrap(),
        Some(json!(values[1]))
    );
    assert_eq!(
        backend.user.setting("live_api_url").unwrap(),
        Some(json!(values[1]))
    );
    assert_eq!(
        backend.user.setting("live_api_history").unwrap(),
        Some(json!(values))
    );
    assert!(backend
        .run(
            95,
            Command::ApplyLiveHistory("https://example.test/not-present".into()),
            &CancellationToken::new()
        )
        .is_err());
    drop(backend);
    let reopened = directory.backend();
    assert_eq!(
        reopened.configured_live_url().unwrap().as_deref(),
        Some(values[1])
    );
}

#[test]
fn canceled_history_mutations_and_invalid_types_leave_both_history_lists_unchanged() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let values = json!(["https://example.test/a", "https://example.test/b"]);
    backend
        .user
        .set_settings(vec![
            ("api_history".into(), values.clone()),
            ("live_api_history".into(), values.clone()),
        ])
        .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    for command in [
        Command::ApplyLiveHistory("https://example.test/b".into()),
        Command::RemoveAddressHistory {
            kind: ui::InputKind::LiveUrl,
            value: "https://example.test/b".into(),
            protected: "https://example.test/a".into(),
        },
    ] {
        assert!(backend.run(96, command, &token).is_err());
    }
    assert!(backend
        .run(
            96,
            Command::RemoveAddressHistory {
                kind: ui::InputKind::WebDavPassword,
                value: "https://example.test/b".into(),
                protected: "https://example.test/a".into()
            },
            &CancellationToken::new()
        )
        .is_err());
    assert_eq!(
        backend.user.setting("api_history").unwrap(),
        Some(values.clone())
    );
    assert_eq!(
        backend.user.setting("live_api_history").unwrap(),
        Some(values)
    );
    assert!(backend.configured_live_url().unwrap().is_none());
}

fn decoded_basic(settings: Value) -> Vec<u8> {
    let token = CancellationToken::new();
    let auth = dav_authorization(&settings, &token).unwrap().unwrap();
    tvbox_compat::crypto::decode_base64(
        auth.strip_prefix("Basic ").unwrap(),
        &tvbox_compat::crypto::CryptoContext::new(&token),
    )
    .unwrap()
}

#[test]
fn webdav_basic_auth_supports_password_only_and_preserves_password_whitespace() {
    assert_eq!(
        decoded_basic(json!({"username":"  tv-user  ","password":"  pass word  "})),
        b"tv-user:  pass word  "
    );
    assert_eq!(
        decoded_basic(json!({"username":"", "password":"  password  "})),
        b":  password  "
    );
    assert!(dav_authorization(
        &json!({"username":"  ", "password":""}),
        &CancellationToken::new()
    )
    .unwrap()
    .is_none());
}

#[test]
fn webdav_auth_validates_headers_username_and_cancellation_without_echoing_secrets() {
    let token = CancellationToken::new();
    let error = dav_authorization(
        &json!({"username":"fixture:user", "password":"fixture-private-value"}),
        &token,
    )
    .unwrap_err();
    assert!(!error.contains("fixture"));
    assert!(dav_authorization(
        &json!({"authorization":"Basic fixture\r\nX-Test: invalid"}),
        &token
    )
    .is_err());
    assert_eq!(
        dav_authorization(&json!({"authorization":"Bearer fixture-token"}), &token)
            .unwrap()
            .as_deref(),
        Some("Bearer fixture-token")
    );
    token.cancel();
    assert!(dav_authorization(
        &json!({"username":"fixture", "password":"fixture-private-value"}),
        &token
    )
    .is_err());
}

#[test]
fn saved_webdav_standard_port_remains_standard_when_opening_media() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let token = CancellationToken::new();
    backend
        .run(
            81,
            Command::WebDavSetting {
                field: "base".into(),
                value: "http://media.example.test:80".into(),
            },
            &token,
        )
        .unwrap();
    backend
        .run(
            81,
            Command::WebDavSetting {
                field: "password".into(),
                value: " fixture password ".into(),
            },
            &token,
        )
        .unwrap();
    let saved = backend.user.setting("webdav").unwrap().unwrap();
    assert_eq!(saved["base"], "http://media.example.test:80/dav/");
    assert_eq!(saved["password"], " fixture password ");
    let event = backend
        .run(
            82,
            Command::DavMedia {
                url: "movie.mkv".into(),
                title: "fixture movie".into(),
            },
            &token,
        )
        .unwrap();
    let Event::Player {
        generation: 82,
        result,
        ..
    } = event
    else {
        panic!("media result missing")
    };
    let url = url::Url::parse(result["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.port_or_known_default(), Some(80));
    assert_eq!(url.path(), "/dav/movie.mkv");
    assert!(result["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .starts_with("Basic "));
    assert!(backend
        .run(
            83,
            Command::DavMedia {
                url: "../outside.mkv".into(),
                title: "fixture".into()
            },
            &token
        )
        .is_err());
}
