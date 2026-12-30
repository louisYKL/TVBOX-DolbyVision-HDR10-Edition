//! Concrete Rust host bridge for isolated Python/Pyramid. Only implemented
//! capabilities are advertised; the subprocess never calls a Java HTTP/DOM API.

use serde_json::{Map, Value};
use std::sync::Arc;
use tvbox_compat::python_uds::{
    PythonCapability, PythonHost, PythonHostContext, PythonHostRequest, PythonUdsError,
};
use tvbox_compat::quickjs::{QuickJsHost, QuickJsHostContext, QuickJsHostError};

pub struct NativePythonHost {
    host: Arc<dyn QuickJsHost>,
}
impl NativePythonHost {
    pub fn new(host: Arc<dyn QuickJsHost>) -> Self {
        Self { host }
    }
}
fn invalid() -> PythonUdsError {
    PythonUdsError::Protocol("invalid host request arguments".into())
}
fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str, PythonUdsError> {
    value.get(key).and_then(Value::as_str).ok_or_else(invalid)
}
fn host_error(error: QuickJsHostError) -> PythonUdsError {
    match error {
        QuickJsHostError::Cancelled => PythonUdsError::Cancelled,
        QuickJsHostError::Timeout => PythonUdsError::Timeout,
        QuickJsHostError::Unsupported(message) => PythonUdsError::Unsupported(message),
        QuickJsHostError::Failed(message) => PythonUdsError::Crawler(message),
    }
}
impl PythonHost for NativePythonHost {
    fn capabilities(&self) -> Vec<PythonCapability> {
        vec![
            PythonCapability::Http,
            PythonCapability::DomXpath,
            PythonCapability::DomPdfh,
            PythonCapability::DomPdfa,
            PythonCapability::DomJsonpath,
            PythonCapability::Crypto,
            PythonCapability::ProxyUrl,
            PythonCapability::Cache,
            PythonCapability::Log,
        ]
    }
    fn request(
        &self,
        request: &PythonHostRequest,
        context: &PythonHostContext,
    ) -> Result<Value, PythonUdsError> {
        context.check()?;
        let observed = context.clone();
        let cancellation =
            tvbox_compat::CancellationToken::with_observer(move || observed.check().is_err());
        let control = QuickJsHostContext::scoped(
            Arc::from(request.source_id.as_str()),
            context.deadline,
            cancellation,
        );
        let value = &request.payload;
        let output = match request.capability {
            PythonCapability::Http => {
                if value.get("verify") == Some(&Value::Bool(false)) {
                    return Err(PythonUdsError::Unsupported(
                        "TLS verification cannot be disabled".into(),
                    ));
                }
                let mut url = url::Url::parse(string(value, "url")?).map_err(|_| invalid())?;
                if let Some(parameters) = value.get("params").filter(|value| !value.is_null()) {
                    let parameters = parameters.as_object().ok_or_else(invalid)?;
                    for (key, value) in parameters {
                        let value = value
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| value.to_string());
                        url.query_pairs_mut().append_pair(key, &value);
                    }
                }
                let headers = value
                    .get("headers")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let mut headers = headers.as_object().cloned().ok_or_else(invalid)?;
                if let Some(cookies) = value.get("cookies").filter(|value| !value.is_null()) {
                    let cookies = cookies.as_object().ok_or_else(invalid)?;
                    let mut cookie = String::new();
                    for (key, value) in cookies {
                        let value = value
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| value.to_string());
                        if key.contains([';', '=', '\r', '\n']) || value.contains([';', '\r', '\n'])
                        {
                            return Err(invalid());
                        }
                        if !cookie.is_empty() {
                            cookie.push_str("; ");
                        }
                        cookie.push_str(key);
                        cookie.push('=');
                        cookie.push_str(&value);
                    }
                    if !cookie.is_empty() {
                        headers.insert("Cookie".into(), Value::String(cookie));
                    }
                }
                let mut options = serde_json::json!({"method":string(value,"method")?,"headers":headers,"buffer":2,
                    "redirect":if value.get("allow_redirects").and_then(Value::as_bool).unwrap_or(true){1}else{0}});
                if let Some(seconds) = value.get("timeout").and_then(Value::as_f64) {
                    if !seconds.is_finite() || seconds <= 0.0 || seconds > 60.0 {
                        return Err(invalid());
                    }
                    options["timeout"] = Value::from((seconds * 1000.0).ceil() as u64);
                }
                if let Some(json) = value.get("json").filter(|value| !value.is_null()) {
                    options["postType"] = Value::String("json".into());
                    options["data"] = json.clone();
                } else if let Some(data) = value.get("data").filter(|value| !value.is_null()) {
                    if let Some(body) = data.get("body_base64").and_then(Value::as_str) {
                        options["body_base64"] = Value::String(body.into());
                    } else if data.is_object() {
                        options["postType"] = Value::String("form".into());
                        options["data"] = data.clone();
                    } else if let Some(text) = data.as_str() {
                        options["body"] = Value::String(text.into());
                    } else {
                        return Err(invalid());
                    }
                }
                let response = self
                    .host
                    .req(&control, url.as_str(), &options)
                    .map_err(host_error)?;
                let status = response
                    .get("code")
                    .or_else(|| response.get("status"))
                    .and_then(Value::as_u64)
                    .ok_or_else(invalid)?;
                let body = response
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                let mut headers = Map::new();
                if let Some(values) = response.get("headers").and_then(Value::as_object) {
                    for (key, value) in values {
                        let value = if let Some(values) = value.as_array() {
                            values
                                .iter()
                                .map(|value| value.as_str().unwrap_or(""))
                                .collect::<Vec<_>>()
                                .join(", ")
                        } else {
                            value.as_str().map(str::to_string).ok_or_else(invalid)?
                        };
                        headers.insert(key.clone(), Value::String(value));
                    }
                }
                serde_json::json!({"status":status,"headers":headers,"body_base64":body,"url":url.as_str(),"encoding":"utf-8","cookies":{}})
            }
            PythonCapability::DomPdfh => {
                let args = [
                    Value::String(string(value, "html")?.into()),
                    Value::String(string(value, "parse")?.into()),
                    Value::String(
                        value
                            .get("base_url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                    ),
                ];
                self.host.parse(&control, "pd", &args).map_err(host_error)?
            }
            PythonCapability::DomPdfa => {
                let args = [
                    Value::String(string(value, "html")?.into()),
                    Value::String(string(value, "parse")?.into()),
                ];
                self.host
                    .parse(&control, "pdfa", &args)
                    .map_err(host_error)?
            }
            PythonCapability::DomXpath => {
                let args = [
                    Value::String(string(value, "html")?.into()),
                    Value::String(string(value, "expression")?.into()),
                ];
                self.host
                    .parse(&control, "xpath", &args)
                    .map_err(host_error)?
            }
            PythonCapability::DomJsonpath => {
                let args = [
                    Value::String(string(value, "json")?.into()),
                    Value::String(string(value, "parse")?.into()),
                    Value::String(string(value, "mode")?.into()),
                    Value::String(
                        value
                            .get("base_url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                    ),
                ];
                self.host
                    .parse(&control, "jsonpath", &args)
                    .map_err(host_error)?
            }
            PythonCapability::Crypto => {
                let operation = string(value, "operation")?;
                let arguments = value
                    .get("payload")
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?;
                self.host
                    .crypto(&control, operation, arguments)
                    .map_err(host_error)?
            }
            PythonCapability::ProxyUrl => self
                .host
                .other(
                    &control,
                    "getProxy",
                    &[value.get("local").cloned().unwrap_or(Value::Bool(true))],
                )
                .map_err(host_error)?,
            PythonCapability::Cache => {
                let operation = string(value, "operation")?;
                let key = string(value, "key")?;
                let mut arguments = vec![
                    Value::String(format!("python:{}", request.source_id)),
                    Value::String(key.into()),
                ];
                let operation = match operation {
                    "get" => "local.get",
                    "delete" => "local.delete",
                    "set" => {
                        let value = value.get("value").ok_or_else(invalid)?;
                        arguments.push(Value::String(
                            value
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| value.to_string()),
                        ));
                        "local.set"
                    }
                    _ => return Err(invalid()),
                };
                self.host
                    .other(&control, operation, &arguments)
                    .map_err(host_error)?
            }
            PythonCapability::Log => {
                self.host.log(
                    &control,
                    "info",
                    &[value.get("message").cloned().unwrap_or(Value::Null)],
                );
                Value::Null
            }
        };
        context.check()?;
        Ok(output)
    }
}
