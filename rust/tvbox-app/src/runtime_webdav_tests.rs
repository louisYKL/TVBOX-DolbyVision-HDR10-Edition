//! Local synthetic WebDAV service fixtures. No Android/device playback is run.
use super::*;
use crate::runtime::tests::TestDirectory;
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use tvbox_network::{LocalRequest, LocalResponse, LocalServer};

fn configure(backend: &Backend, base: &str) {
    backend
        .save_webdav(
            base.into(),
            "fixture-user".into(),
            " fixture password ".into(),
            &CancellationToken::new(),
        )
        .unwrap();
}
fn listing(backend: &mut Backend, mode: DavMode) -> Arc<DavListing> {
    let event = backend
        .run(
            41,
            Command::WebDav {
                directory: String::new(),
                mode,
            },
            &CancellationToken::new(),
        )
        .unwrap();
    let Event::WebDav {
        generation: 41,
        listing,
    } = event
    else {
        panic!("directory result missing");
    };
    listing
}
fn xml() -> Vec<u8> {
    br#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">
<d:response><d:href>/dav/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/dav/folder/</d:href><d:displayname>folder</d:displayname><d:resourcetype><d:collection/></d:resourcetype></d:response>
<d:response><d:href>/dav/movie.mkv</d:href><d:displayname>movie.mkv</d:displayname><d:getcontentlength>1500</d:getcontentlength></d:response>
<d:response><d:href>/dav/movie.ass</d:href><d:displayname>movie.ass</d:displayname></d:response>
<d:response><d:href>/dav/movie.srt?token=fixture-private</d:href><d:displayname>movie.srt</d:displayname></d:response>
<d:response><d:href>/dav/readme.txt</d:href><d:displayname>readme.txt</d:displayname></d:response>
</d:multistatus>"#.to_vec()
}
fn server(fail_subtitle: bool, calls: Arc<AtomicUsize>) -> LocalServer {
    LocalServer::bind("127.0.0.1:0", 2, 8, move |request: &LocalRequest| {
        assert!(request
            .header("Authorization")
            .is_some_and(|auth| auth.starts_with("Basic ")));
        if request.method == "PROPFIND" {
            assert_eq!(request.header("Depth"), Some("1"));
            LocalResponse {
                status: 207,
                reason: "Multi-Status",
                headers: vec![("Content-Type".into(), "application/xml".into())],
                body: xml(),
            }
        } else {
            calls.fetch_add(1, Ordering::Relaxed);
            assert!(request.path.starts_with("/dav/movie.srt"));
            if fail_subtitle {
                LocalResponse {
                    status: 503,
                    reason: "Unavailable",
                    headers: Vec::new(),
                    body: Vec::new(),
                }
            } else {
                LocalResponse::ok_text(
                    b"1\n00:00:00,000 --> 00:00:02,000\nfixture subtitle\n".to_vec(),
                )
            }
        }
    })
    .unwrap()
}
#[test]
fn unconfigured_and_empty_directory_are_real_browser_states() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    let data = listing(&mut backend, DavMode::Browser);
    assert!(data.validate() && !data.configured() && data.entries.is_empty());
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, |_: &LocalRequest| {
        LocalResponse::ok_text(br#"<d:multistatus xmlns:d="DAV:"/>"#.to_vec())
    })
    .unwrap();
    configure(&backend, &format!("http://{}", server.local_addr()));
    let data = listing(&mut backend, DavMode::Browser);
    assert!(data.configured() && data.entries.is_empty() && data.directory.ends_with("/dav/"));
}
#[test]
fn browser_listing_picker_filter_and_sidecar_playback_use_exact_owned_entries() {
    let calls = Arc::new(AtomicUsize::new(0));
    let server = server(false, Arc::clone(&calls));
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    configure(&backend, &format!("http://{}", server.local_addr()));
    let data = listing(&mut backend, DavMode::Browser);
    assert_eq!(data.entries.len(), 5);
    assert!(data.entries[0].directory);
    assert!(!format!("{data:?}").contains("fixture-private"));
    let movie = data
        .entries
        .iter()
        .position(|entry| entry.name == "movie.mkv")
        .unwrap();
    let event = backend
        .run(
            42,
            Command::DavSelect {
                listing: Arc::clone(&data),
                index: movie,
            },
            &CancellationToken::new(),
        )
        .unwrap();
    let Event::DavPlayback {
        generation: 42,
        result,
        subtitle: Some(track),
        message,
    } = event
    else {
        panic!("sidecar playback missing");
    };
    assert!(message.is_empty());
    assert!(result["url"].as_str().unwrap().ends_with("/dav/movie.mkv"));
    assert!(result["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .starts_with("Basic "));
    let mut selected = Vec::new();
    track
        .try_lock()
        .unwrap()
        .select_into(1000, 0, &mut selected)
        .unwrap();
    assert_eq!(selected, vec![0]);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let readme = data
        .entries
        .iter()
        .position(|entry| entry.name == "readme.txt")
        .unwrap();
    assert!(backend
        .run(
            43,
            Command::DavSelect {
                listing: data,
                index: readme
            },
            &CancellationToken::new()
        )
        .unwrap_err()
        .contains("不是可播放"));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let data = listing(&mut backend, DavMode::SubtitlePicker);
    assert_eq!(data.entries.len(), 2);
    assert!(data
        .entries
        .iter()
        .all(|entry| !entry.directory && crate::ui_webdav::is_subtitle(&entry.name)));
    let index = data
        .entries
        .iter()
        .position(|entry| entry.name == "movie.srt")
        .unwrap();
    assert!(matches!(
        backend
            .run(
                44,
                Command::DavSelect {
                    listing: data,
                    index
                },
                &CancellationToken::new()
            )
            .unwrap(),
        Event::DavSubtitle { generation: 44, .. }
    ));
}
#[test]
fn sidecar_failure_keeps_video_available_and_picker_failure_keeps_original_track() {
    let server = server(true, Arc::new(AtomicUsize::new(0)));
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    configure(&backend, &format!("http://{}", server.local_addr()));
    let data = listing(&mut backend, DavMode::Browser);
    let index = data
        .entries
        .iter()
        .position(|entry| entry.name == "movie.mkv")
        .unwrap();
    let event = backend
        .run(
            45,
            Command::DavSelect {
                listing: data,
                index,
            },
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(
        matches!(event, Event::DavPlayback { subtitle: None, ref message, .. } if message.contains("继续播放"))
    );
    let data = listing(&mut backend, DavMode::SubtitlePicker);
    let index = data
        .entries
        .iter()
        .position(|entry| entry.name == "movie.srt")
        .unwrap();
    let error = backend
        .run(
            46,
            Command::DavSelect {
                listing: data,
                index,
            },
            &CancellationToken::new(),
        )
        .unwrap_err();
    assert!(error.contains("503") && !error.contains("fixture-private"));
}
#[test]
fn cancellation_changed_mount_and_escape_do_not_fetch_or_play() {
    let calls = Arc::new(AtomicUsize::new(0));
    let server = server(false, Arc::clone(&calls));
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    configure(&backend, &format!("http://{}", server.local_addr()));
    let data = listing(&mut backend, DavMode::Browser);
    let index = data
        .entries
        .iter()
        .position(|entry| entry.name == "movie.mkv")
        .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    assert!(backend
        .run(
            50,
            Command::DavSelect {
                listing: Arc::clone(&data),
                index
            },
            &token
        )
        .is_err());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(backend
        .run(
            50,
            Command::WebDav {
                directory: "https://other.example.test/dav/".into(),
                mode: DavMode::Browser
            },
            &CancellationToken::new()
        )
        .is_err());
    configure(&backend, &format!("http://{}/changed", server.local_addr()));
    assert!(backend
        .run(
            51,
            Command::DavSelect {
                listing: data,
                index
            },
            &CancellationToken::new()
        )
        .unwrap_err()
        .contains("配置已变化"));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}
#[test]
fn authenticated_dav_requests_never_follow_redirects_outside_the_mount() {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = LocalServer::bind("127.0.0.1:0", 1, 4, move |request: &LocalRequest| {
        seen.fetch_add(1, Ordering::Relaxed);
        assert!(request.path.starts_with("/dav/"));
        LocalResponse {
            status: 302,
            reason: "Found",
            headers: vec![("Location".into(), "/outside/fixture-secret".into())],
            body: Vec::new(),
        }
    })
    .unwrap();
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    configure(&backend, &format!("http://{}", server.local_addr()));
    let error = backend
        .run(
            80,
            Command::WebDav {
                directory: String::new(),
                mode: DavMode::Browser,
            },
            &CancellationToken::new(),
        )
        .unwrap_err();
    assert!(!error.contains("fixture-secret"));
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    let (client, _) = backend.dav(&CancellationToken::new()).unwrap();
    let entry = crate::webdav::DavEntry {
        name: "movie.srt".into(),
        url: client.resolve("movie.srt").unwrap(),
        directory: false,
        size: None,
        content_type: None,
    };
    assert!(client
        .subtitle_bytes(&entry, tvbox_network::CancellationToken::new())
        .is_err());
    assert_eq!(requests.load(Ordering::Relaxed), 2);
}

#[test]
fn service_errors_do_not_echo_url_tokens_or_credentials() {
    let directory = TestDirectory::new();
    let mut backend = directory.backend();
    backend.user.set_setting("webdav", json!({"base":"https://user:fixture-private@example.test/dav/", "password":"fixture-secret"})).unwrap();
    let error = backend
        .run(
            1,
            Command::WebDav {
                directory: String::new(),
                mode: DavMode::Browser,
            },
            &CancellationToken::new(),
        )
        .unwrap_err();
    assert!(
        !error.contains("fixture-private")
            && !error.contains("fixture-secret")
            && !error.contains("example.test")
    );
}
