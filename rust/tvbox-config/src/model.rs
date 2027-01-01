//! Lossless subscription model: stores the resolved JSON once, with compact
//! indices for usable sources. Invalid/duplicate entries are diagnosed without
//! discarding the remaining subscription or unknown crawler configuration.

use crate::{Invalid, Resolver, MAX_BASE, MAX_DOCUMENT};
use serde_json::{Map, Value};
use std::collections::HashSet;
use url::Url;

pub const MAX_SOURCES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteProblem {
    NotArray,
    NotObject,
    MissingKey,
    MissingApi,
    InvalidType,
    DuplicateKey,
    TooManySources,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SiteIssue {
    pub index: usize,
    pub problem: SiteProblem,
}

#[derive(Debug)]
pub struct Subscription {
    base: Url,
    document: Value,
    sources: Vec<usize>,
    issues: Vec<SiteIssue>,
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|value| value.is_finite())
                .map(|value| value as i64)
        })
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

#[derive(Clone, Copy, Debug)]
pub struct SourceRef<'a> {
    fields: &'a Map<String, Value>,
}
impl<'a> SourceRef<'a> {
    pub fn key(self) -> &'a str {
        // `Subscription::parse` only indexes validated source objects, but a
        // caller can still hold a `SourceRef` while inspecting a document
        // produced by an older migration. Returning an empty key keeps the
        // accessor total if that invariant is ever violated.
        self.fields.get("key").and_then(Value::as_str).unwrap_or("")
    }
    pub fn name(self) -> &'a str {
        self.fields
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_else(|| self.key())
    }
    pub fn api(self) -> &'a str {
        self.fields.get("api").and_then(Value::as_str).unwrap_or("")
    }
    pub fn kind(self) -> i32 {
        self.fields.get("type").and_then(integer).unwrap_or(0) as i32
    }
    pub fn jar(self) -> Option<&'a str> {
        self.fields.get("jar").and_then(Value::as_str)
    }
    pub fn ext(self) -> Option<&'a Value> {
        self.fields.get("ext")
    }
    pub fn fields(self) -> &'a Map<String, Value> {
        self.fields
    }
    pub fn searchable(self) -> bool {
        self.fields.get("searchable").and_then(integer).unwrap_or(1) != 0
    }
    /// Match the legacy source switch rule. Python sources are always
    /// selectable because their endpoint supplies its own category model.
    pub fn filterable(self) -> bool {
        self.key().starts_with("py_")
            || self.fields.get("filterable").and_then(integer).unwrap_or(1) == 1
    }
    pub fn selectable(self) -> bool {
        self.filterable()
            && !(self.kind() == 3
                && self
                    .api()
                    .trim()
                    .to_ascii_lowercase()
                    .contains("csp_allliveguard"))
    }
}

impl Subscription {
    pub fn parse(base: &str, input: &[u8]) -> Result<Self, Invalid> {
        if base.len() > MAX_BASE || input.len() > MAX_DOCUMENT {
            return Err(Invalid::Size);
        }
        let mut base = Url::parse(base).map_err(|_| Invalid::Address)?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(Invalid::Address);
        }
        base.set_query(None);
        base.set_fragment(None);
        let mut document: Value = serde_json::from_slice(input).map_err(|_| Invalid::Json)?;
        if !document.is_object() {
            return Err(Invalid::Json);
        }
        Resolver {
            base: base.clone(),
            remaining: MAX_DOCUMENT - input.len(),
        }
        .visit(&mut document, false)?;
        let mut sources = Vec::new();
        let mut issues = Vec::new();
        let mut keys = HashSet::new();
        if let Some(sites) = document.get("sites") {
            if let Some(sites) = sites.as_array() {
                if sites.len() > MAX_SOURCES {
                    return Err(Invalid::Size);
                }
                for (index, value) in sites.iter().enumerate() {
                    let Some(fields) = value.as_object() else {
                        issues.push(SiteIssue {
                            index,
                            problem: SiteProblem::NotObject,
                        });
                        continue;
                    };
                    let key = fields
                        .get("key")
                        .and_then(Value::as_str)
                        .filter(|key| !key.is_empty() && key.len() <= 1024);
                    let Some(key) = key else {
                        issues.push(SiteIssue {
                            index,
                            problem: SiteProblem::MissingKey,
                        });
                        continue;
                    };
                    if fields
                        .get("api")
                        .and_then(Value::as_str)
                        .filter(|api| !api.is_empty())
                        .is_none()
                    {
                        issues.push(SiteIssue {
                            index,
                            problem: SiteProblem::MissingApi,
                        });
                        continue;
                    }
                    if fields.get("type").is_some_and(|kind| {
                        integer(kind)
                            .filter(|value| (0..=i32::MAX as i64).contains(value))
                            .is_none()
                    }) {
                        issues.push(SiteIssue {
                            index,
                            problem: SiteProblem::InvalidType,
                        });
                        continue;
                    }
                    if !keys.insert(key) {
                        issues.push(SiteIssue {
                            index,
                            problem: SiteProblem::DuplicateKey,
                        });
                        continue;
                    }
                    sources.push(index);
                }
            } else {
                issues.push(SiteIssue {
                    index: 0,
                    problem: SiteProblem::NotArray,
                });
            }
        }
        drop(keys);
        Ok(Self {
            base,
            document,
            sources,
            issues,
        })
    }
    pub fn base(&self) -> &Url {
        &self.base
    }
    pub fn document(&self) -> &Value {
        &self.document
    }
    pub fn issues(&self) -> &[SiteIssue] {
        &self.issues
    }
    pub fn sources(&self) -> impl ExactSizeIterator<Item = SourceRef<'_>> {
        self.sources.iter().map(|&index| SourceRef {
            fields: self.document["sites"][index].as_object().unwrap(),
        })
    }
    pub fn source(&self, key: &str) -> Option<SourceRef<'_>> {
        self.sources().find(|source| source.key() == key)
    }
    pub fn live_config(&self) -> Option<&Value> {
        self.document.get("lives")
    }
    pub fn parser_config(&self) -> Option<&Value> {
        self.document.get("parses")
    }
    /// Optional subscription wallpaper URL. The resolver has already made
    /// relative wallpaper paths absolute, so callers can pass this directly
    /// to the bounded poster cache after applying their own image policy.
    pub fn wallpaper(&self) -> Option<&str> {
        self.document.get("wallpaper").and_then(Value::as_str)
    }
    pub fn encode(&self) -> Result<Vec<u8>, Invalid> {
        let bytes = serde_json::to_vec(&self.document).map_err(|_| Invalid::Json)?;
        if bytes.len() > MAX_DOCUMENT {
            return Err(Invalid::Size);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_structured_ext_and_invalid_entries_without_losing_good_sources() {
        let input = br#"{"spider":"./csp.jar;md5;x","sites":[{"key":"js","name":"JS","type":3,"api":"../crawler.js","ext":{"header":{"url":"./opaque"},"config":"./data.json","n":900719925474099312345}},42,{"key":"py","api":"../crawler.py","ext":["../a.py",{"script":"./unchanged"}]},{"key":"js","api":"csp_Other"}],"lives":[{"url":"./live.m3u"}],"custom":{"token_shape":"preserve"}}"#;
        let subscription =
            Subscription::parse("https://example.invalid/cfg/main.json", input).unwrap();
        assert_eq!(subscription.sources().len(), 2);
        assert_eq!(subscription.issues().len(), 2);
        let source = subscription.source("js").unwrap();
        assert_eq!(source.api(), "https://example.invalid/crawler.js");
        assert_eq!(source.ext().unwrap()["header"]["url"], "./opaque");
        assert_eq!(
            source.ext().unwrap()["config"],
            "https://example.invalid/cfg/data.json"
        );
        assert_eq!(
            source.ext().unwrap()["n"].to_string(),
            "900719925474099312345"
        );
        assert_eq!(subscription.document()["sites"][1], 42);
        assert_eq!(subscription.document()["custom"]["token_shape"], "preserve");
        let bytes = subscription.encode().unwrap();
        assert_eq!(
            Subscription::parse("https://example.invalid/cfg/main.json", &bytes)
                .unwrap()
                .encode()
                .unwrap(),
            bytes
        );
    }
    #[test]
    fn malformed_sources_do_not_hide_live_only_configuration() {
        let subscription = Subscription::parse(
            "https://example.invalid/a.json",
            br#"{"sites":false,"lives":[{"url":"./a.m3u"}]}"#,
        )
        .unwrap();
        assert_eq!(subscription.sources().len(), 0);
        assert_eq!(subscription.issues()[0].problem, SiteProblem::NotArray);
        assert!(subscription.live_config().is_some());
    }
    #[test]
    fn source_filterable_honors_legacy_flag_and_python_exception() {
        let subscription = Subscription::parse(
            "https://example.invalid/a.json",
            br#"{"sites":[
                {"key":"hidden","api":"https://example.invalid/a","filterable":0},
                {"key":"py_demo","api":"https://example.invalid/b","type":3,"filterable":0},
                {"key":"default","api":"https://example.invalid/c"}
            ]}"#,
        )
        .unwrap();
        assert!(!subscription.source("hidden").unwrap().filterable());
        assert!(subscription.source("py_demo").unwrap().filterable());
        assert!(subscription.source("default").unwrap().filterable());
    }
    #[test]
    fn known_crash_python_source_is_not_selectable() {
        let subscription = Subscription::parse(
            "https://example.invalid/a.json",
            br#"{"sites":[{"key":"bad","api":"csp_allliveguard","type":3}]}"#,
        )
        .unwrap();
        let source = subscription.source("bad").unwrap();
        assert!(source.filterable());
        assert!(!source.selectable());
    }
}
