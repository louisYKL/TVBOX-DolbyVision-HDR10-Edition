//! Native local management endpoints and bounded UI inbox. HTTP workers enqueue
//! data-only actions; Android objects are never used outside the UI owner.
//! Mutations require a per-process random access code and reject foreign origins.

use crate::ui::{MediaAction, Page};
use serde_json::Value;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tvbox_network::{LocalHandler, LocalRequest, LocalResponse, LocalServer};

const INBOX_CAPACITY: usize = 16;
#[derive(Clone, Debug)]
pub enum RemoteAction {
    Subscription(String),
    LiveUrl(String),
    Search(String),
    Push { url: String, headers: Value },
    Key(i32),
    Media(MediaAction),
    Open(Page),
}
impl RemoteAction {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subscription(url) | Self::LiveUrl(url) | Self::Search(url) => url.capacity(),
            Self::Push { url, headers } => url
                .capacity()
                .saturating_add(crate::footprint::json(headers)),
            _ => 0,
        })
    }
}
#[derive(Default)]
struct State {
    inbox: VecDeque<RemoteAction>,
    page: String,
    status: String,
    address: Option<SocketAddr>,
}
struct Shared {
    state: Mutex<State>,
    code: String,
    proxy: Mutex<Option<crate::proxy::ProxyBridge>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
#[derive(Clone)]
pub struct ManagementBridge(Arc<Shared>);
impl ManagementBridge {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let mut random = [0u8; 8];
        getrandom::getrandom(&mut random).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::Other, "management entropy unavailable")
        })?;
        let code = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self(Arc::new(Shared {
            state: Mutex::new(State::default()),
            code,
            proxy: Mutex::new(None),
            wake,
        })))
    }
    pub fn set_proxy(&self, proxy: crate::proxy::ProxyBridge) {
        *self.0.proxy.lock().unwrap_or_else(|p| p.into_inner()) = Some(proxy);
    }
    pub fn start(&self) -> std::io::Result<LocalServer> {
        let server = LocalServer::bind("0.0.0.0:9978", 2, 16, self.clone())?;
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .address = Some(server.local_addr());
        Ok(server)
    }
    pub fn credentials(&self) -> (Option<SocketAddr>, String) {
        (
            self.0
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .address,
            self.0.code.clone(),
        )
    }
    pub fn update_status(&self, page: String, status: String) {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        state.page = page.chars().take(128).collect();
        state.status = status.chars().take(512).collect();
    }
    pub fn try_action(&self) -> Option<RemoteAction> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .inbox
            .pop_front()
    }
    fn enqueue(&self, action: RemoteAction) -> LocalResponse {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let amount = action.retained_bytes();
        if state.inbox.len() == INBOX_CAPACITY
            || state
                .inbox
                .iter()
                .map(RemoteAction::retained_bytes)
                .fold(0usize, usize::saturating_add)
                .saturating_add(amount)
                > 512 * 1024
        {
            return response(503, "Service Unavailable", "management inbox is full");
        }
        state.inbox.push_back(action);
        drop(state);
        (self.0.wake)();
        LocalResponse::ok_json(br#"{"accepted":true}"#.to_vec())
    }
    fn allowed(&self, request: &LocalRequest) -> bool {
        let Some(code) = request.header("x-tvbox-code") else {
            return false;
        };
        if code.len() != self.0.code.len() {
            return false;
        }
        let mut mismatch = 0u8;
        for (a, b) in code.bytes().zip(self.0.code.bytes()) {
            mismatch |= a ^ b;
        }
        if mismatch != 0 {
            return false;
        }
        if let Some(origin) = request.header("origin") {
            let Ok(origin) = url::Url::parse(origin) else {
                return false;
            };
            let Some(host) = request.header("host") else {
                return false;
            };
            let Ok(expected) = url::Url::parse(&format!("http://{host}")) else {
                return false;
            };
            if !matches!(origin.scheme(), "http" | "https")
                || origin.host_str() != expected.host_str()
                || origin.port_or_known_default() != expected.port_or_known_default()
                || origin.port_or_known_default() != Some(9978)
            {
                return false;
            }
        }
        true
    }
}
fn response(status: u16, reason: &'static str, message: &str) -> LocalResponse {
    LocalResponse {
        status,
        reason,
        headers: vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-store".into()),
        ],
        body: serde_json::json!({"error":message})
            .to_string()
            .into_bytes(),
    }
}
impl LocalHandler for ManagementBridge {
    fn handle(&self, request: &LocalRequest) -> LocalResponse {
        let path = request.path.split('?').next().unwrap_or(&request.path);
        if request.method == "GET"
            && matches!(path, "/" | "/index.html" | "/api" | "/api/" | "/push.html")
        {
            return LocalResponse {status:200,reason:"OK",headers:vec![("Content-Type".into(),"text/html; charset=utf-8".into()),("Cache-Control".into(),"no-store".into()),("Content-Security-Policy".into(),"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'".into())],body:PAGE.as_bytes().to_vec()};
        }
        if path == "/proxy" && matches!(request.method.as_str(), "GET" | "HEAD") {
            let Some((_, query)) = request.path.split_once('?') else {
                return response(400, "Bad Request", "proxy params missing");
            };
            let mut fields = serde_json::Map::new();
            for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                fields.insert(key.into_owned(), Value::String(value.into_owned()));
            }
            let proxy = self
                .0
                .proxy
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let Some(proxy) = proxy else {
                return response(503, "Service Unavailable", "proxy runtime unavailable");
            };
            let Some(code) = fields.get("access").and_then(Value::as_str) else {
                return response(403, "Forbidden", "proxy capability missing");
            };
            if !proxy.authorize(code) {
                return response(403, "Forbidden", "proxy capability rejected");
            };
            let source = fields
                .get("siteKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            fields.remove("access");
            return match proxy.execute(&source, Value::Object(fields)) {
                Ok(response) => response,
                Err(error) => response(502, "Bad Gateway", &error),
            };
        }
        if !self.allowed(request) {
            return response(403, "Forbidden", "access code or origin rejected");
        }
        if request.method == "GET" && path == "/status" {
            let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
            return LocalResponse::ok_json(serde_json::json!({"page":state.page,"status":state.status,"pending":state.inbox.len()}).to_string().into_bytes());
        }
        if request.method != "POST" {
            return response(405, "Method Not Allowed", "POST is required");
        }
        if request.body.len() > 64 * 1024 {
            return response(413, "Content Too Large", "request body too large");
        }
        let params = if request
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/json"))
        {
            match serde_json::from_slice::<Value>(&request.body) {
                Ok(Value::Object(fields)) => Value::Object(fields),
                _ => return response(400, "Bad Request", "invalid JSON object"),
            }
        } else {
            let mut fields = serde_json::Map::new();
            for (name, value) in url::form_urlencoded::parse(&request.body) {
                fields.insert(name.into_owned(), Value::String(value.into_owned()));
            }
            Value::Object(fields)
        };
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let uri =
            |value: &str| value.len() <= 8192 && tvbox_network::ValidatedUrl::new(value).is_ok();
        match path {
            "/api" | "/config" => {
                let url = if !text("subscription_url").is_empty() {
                    text("subscription_url")
                } else {
                    text("url")
                };
                if !url.is_empty() {
                    if !uri(url) {
                        return response(400, "Bad Request", "invalid subscription URL");
                    }
                    return self.enqueue(RemoteAction::Subscription(url.into()));
                }
                let live = text("live_url");
                if !uri(live) {
                    return response(400, "Bad Request", "invalid live URL");
                }
                self.enqueue(RemoteAction::LiveUrl(live.into()))
            }
            "/search" => {
                let keyword = if !text("keyword").is_empty() {
                    text("keyword")
                } else {
                    text("wd")
                };
                if keyword.is_empty() || keyword.len() > 512 {
                    return response(400, "Bad Request", "invalid search keyword");
                }
                self.enqueue(RemoteAction::Search(keyword.into()))
            }
            "/push" | "/play" => {
                let url = text("url");
                if !uri(url) {
                    return response(400, "Bad Request", "invalid media URL");
                }
                let headers = params
                    .get("headers")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                if !headers.is_object() {
                    return response(400, "Bad Request", "headers must be an object");
                }
                self.enqueue(RemoteAction::Push {
                    url: url.into(),
                    headers,
                })
            }
            "/control" => {
                if let Some(code) = params.get("key").and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                }) {
                    if !matches!(code, 4 | 19..=23 | 66 | 67) {
                        return response(400, "Bad Request", "invalid remote key");
                    }
                    return self.enqueue(RemoteAction::Key(code as i32));
                }
                let action = match text("action") {
                    "pause" => RemoteAction::Media(MediaAction::Pause),
                    "resume" => RemoteAction::Media(MediaAction::Resume),
                    "stop" => RemoteAction::Media(MediaAction::Stop),
                    "home" => RemoteAction::Open(Page::Home),
                    "settings" => RemoteAction::Open(Page::Settings),
                    _ => return response(400, "Bad Request", "invalid control action"),
                };
                self.enqueue(action)
            }
            _ => LocalResponse::not_found(),
        }
    }
}
const PAGE: &str = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>TVBox 本地管理</title><style>body{font:16px system-ui;max-width:680px;margin:2rem auto;padding:1rem;background:#101622;color:#e6efff}input,button{font:inherit;padding:.7rem;margin:.3rem;border:1px solid #6380a0;border-radius:.4rem}input{width:90%}button{background:#2864ad;color:white}pre{white-space:pre-wrap}</style><h1>TVBox 本地管理</h1><p>仅本地连接。访问码显示在电视端设置页面，不会保存在浏览器中。</p><input id="code" type="password" placeholder="电视端访问码"><input id="url" placeholder="订阅 URL 或视频 URL"><button onclick="send('/config',{url:v('url')})">设置订阅</button><button onclick="send('/push',{url:v('url')})">播放视频</button><input id="keyword" placeholder="搜索关键词"><button onclick="send('/search',{keyword:v('keyword')})">搜索</button><p><button onclick="send('/control',{action:'pause'})">暂停</button><button onclick="send('/control',{action:'resume'})">继续</button><button onclick="send('/control',{key:4})">返回</button><button onclick="send('/control',{action:'settings'})">设置</button></p><pre id="result" role="status"></pre><script>function v(id){return document.getElementById(id).value}async function send(path,data){try{let r=await fetch(path,{method:'POST',headers:{'Content-Type':'application/json','X-TVBox-Code':v('code')},body:JSON.stringify(data)});document.getElementById('result').textContent=await r.text()}catch(e){document.getElementById('result').textContent=String(e)}}</script></html>"#;
