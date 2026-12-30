//! Obtain parser results entirely through Rust HTTP/JSON. This supports explicit
//! JSON parse endpoints; WebView sniffer and arbitrary Java parser plug-ins are
//! separate compatibility inputs, never approximated by guessing media URLs.

use serde_json::Value;
use std::collections::HashSet;
use tvbox_network::{CancellationToken, NetworkClient, RedirectPolicy, Request, ReqwestTransport};

pub fn resolve(
    mut result: Value,
    parsers: Option<&Value>,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<Value, String> {
    let url = result
        .get("url")
        .and_then(Value::as_str)
        .ok_or("播放结果缺少 URL")?
        .to_string();
    let parse = result
        .get("parse")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0);
    if parse == 0 {
        return Ok(result);
    }
    let flag = result.get("flag").and_then(Value::as_str).unwrap_or("");
    let mut endpoints = Vec::new();
    if let Some(endpoint) = result
        .get("playUrl")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        endpoints.push((endpoint.to_string(), Value::Null));
    }
    if let Some(parsers) = parsers.and_then(Value::as_array) {
        for parser in parsers.iter().take(128) {
            let kind = parser.get("type").and_then(Value::as_i64).unwrap_or(0);
            if kind != 1 {
                continue;
            }
            if let Some(flags) = parser
                .get("ext")
                .and_then(|ext| ext.get("flag"))
                .and_then(Value::as_array)
            {
                if !flags.iter().any(|value| value.as_str() == Some(flag)) {
                    continue;
                }
            }
            if let Some(endpoint) = parser.get("url").and_then(Value::as_str) {
                endpoints.push((
                    endpoint.to_string(),
                    parser
                        .get("ext")
                        .and_then(|ext| ext.get("header"))
                        .cloned()
                        .unwrap_or(Value::Null),
                ));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    for (endpoint, headers) in endpoints {
        if !seen.insert(endpoint.clone()) {
            continue;
        }
        token.check().map_err(|error| error.to_string())?;
        let encoded = url::form_urlencoded::byte_serialize(url.as_bytes()).collect::<String>();
        let target = if endpoint.contains("{url}") {
            endpoint.replace("{url}", &encoded)
        } else {
            format!("{endpoint}{encoded}")
        };
        if target.len() > tvbox_network::MAX_URL_LENGTH {
            errors.push("解析 URL 超出长度上限".to_string());
            continue;
        }
        let operation = (|| -> Result<Value, String> {
            let mut request = Request::builder(&target)
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(1024 * 1024)
                .redirect_policy(RedirectPolicy {
                    max_redirects: 8,
                    allow_cross_origin: true,
                    preserve_method: false,
                })
                .cancellation_token(token.clone());
            if let Some(headers) = headers.as_object() {
                for (key, value) in headers {
                    if let Some(value) = value.as_str() {
                        request = request
                            .header(key, value)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
            let response = NetworkClient::new(http.clone())
                .execute(request.build().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("解析返回 HTTP {}", response.status()));
            }
            let decoded: Value = serde_json::from_slice(response.body())
                .map_err(|_| "解析返回非 JSON；HTML 嗅探器尚未接入")?;
            let decoded = decoded
                .get("data")
                .filter(|value| value.is_object())
                .unwrap_or(&decoded);
            let parsed = decoded
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or("解析 JSON 缺少 URL")?;
            tvbox_network::ValidatedUrl::new(parsed).map_err(|error| error.to_string())?;
            let mut output = result.as_object().cloned().ok_or("播放信息无效")?;
            for (key, value) in decoded.as_object().ok_or("解析结果无效")? {
                output.insert(key.clone(), value.clone());
            }
            output.insert("parse".into(), Value::from(0));
            output.insert("url".into(), Value::String(parsed.into()));
            Ok(Value::Object(output))
        })();
        match operation {
            Ok(output) => {
                result = output;
                return Ok(result);
            }
            Err(error) => errors.push(error),
        }
    }
    Err(if errors.is_empty() {
        "该播放结果需要尚未配置的 Rust JSON 解析器".into()
    } else {
        format!(
            "所有解析器失败: {}",
            errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
        )
    })
}
