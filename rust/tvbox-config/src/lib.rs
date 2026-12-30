//! Subscription paths, lossless configuration models and atomic Rust persistence.
pub mod model;
pub mod store;
pub mod user_state;

use serde_json::Value;
use url::Url;

pub const MAX_DOCUMENT: usize = 4 * 1024 * 1024;
pub const MAX_BASE: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    Size,
    Address,
    Json,
}

struct Resolver {
    base: Url,
    remaining: usize,
}
impl Resolver {
    fn resolve(&mut self, text: &mut String) -> Result<(), Invalid> {
        let (prefix, path) = match text.strip_prefix("img+") {
            Some(path) => ("img+", path),
            None => ("", text.as_str()),
        };
        if !path.starts_with("./") && !path.starts_with("../") {
            return Ok(());
        }
        // Keep checksum annotations, headers and channel labels byte-for-byte.
        let end = [";md5;", "|", "$"]
            .iter()
            .filter_map(|s| path.find(s))
            .min()
            .unwrap_or(path.len());
        let (path, suffix) = path.split_at(end);
        let absolute = self.base.join(path).map_err(|_| Invalid::Address)?;
        let size = prefix.len() + absolute.as_str().len() + suffix.len();
        self.remaining = self
            .remaining
            .checked_sub(size.saturating_sub(text.len()))
            .ok_or(Invalid::Size)?;
        *text = format!("{prefix}{absolute}{suffix}");
        Ok(())
    }
    fn visit(&mut self, value: &mut Value, is_path: bool) -> Result<(), Invalid> {
        match value {
            Value::String(text) if is_path => self.resolve(text)?,
            Value::Array(items) => {
                for item in items {
                    self.visit(item, is_path)?;
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    match key.as_str() {
                        "header" | "headers" | "rules" | "ads" | "script" | "regex" | "filter" => {
                            continue
                        }
                        "api" | "jar" | "spider" | "ext" | "url" | "urls" | "playUrl"
                        | "wallpaper" | "epg" | "logo" | "icon" | "js" | "config" => {
                            self.visit(item, true)?
                        }
                        _ => self.visit(item, false)?,
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn resolve(base: &str, document: &[u8]) -> Result<Vec<u8>, Invalid> {
    if base.len() > MAX_BASE || document.len() > MAX_DOCUMENT {
        return Err(Invalid::Size);
    }
    let mut base = Url::parse(base).map_err(|_| Invalid::Address)?;
    if !matches!(base.scheme(), "http" | "https") {
        return Err(Invalid::Address);
    }
    base.set_fragment(None);
    base.set_query(None);
    let mut root: Value = serde_json::from_slice(document).map_err(|_| Invalid::Json)?;
    if !root.is_object() {
        return Err(Invalid::Json);
    }
    let mut resolver = Resolver {
        base,
        remaining: MAX_DOCUMENT - document.len(),
    };
    resolver.visit(&mut root, false)?;
    let result = serde_json::to_vec(&root).map_err(|_| Invalid::Json)?;
    if result.len() > MAX_DOCUMENT {
        return Err(Invalid::Size);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "https://example.invalid/list/v2/main.json?redir=/other/";
    #[test]
    fn mixed_sites_keep_script_options_order_and_url_suffixes() {
        let raw = r#"{"spider":"img+../csp.jpg;md5;0123","sites":[
            {"key":"java","api":"csp_X","jar":"./module.jar;md5;def","ext":{"header":{"url":"./opaque"},"api":"./list","regex":"a./b"}},
            {"key":"js","api":"./main.js?rev=2","ext":["../js/a.js",{"url":"./rules.json"}]},
            {"key":"py","api":"../a.py","ext":"{\"script\":\"./literal\"}"},
            {"type":1,"api":"https://other.invalid/signed/./path?sig=a./b","name":"./title"}],
            "parses":[{"url":"./parse?url=","ext":{"flag":["a","b"]}}],
            "lives":[{"channels":[{"urls":["./a.m3u8$HD","proxy://do=js"]}]}],
            "rules":[{"url":"./pattern"}],"custom":900719925474099312345}"#;
        let out = resolve(BASE, raw.as_bytes()).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            v["spider"],
            "img+https://example.invalid/list/csp.jpg;md5;0123"
        );
        let sites = &v["sites"];
        assert_eq!(sites[0]["api"], "csp_X");
        assert_eq!(
            sites[0]["jar"],
            "https://example.invalid/list/v2/module.jar;md5;def"
        );
        assert_eq!(sites[0]["ext"]["header"]["url"], "./opaque");
        assert_eq!(
            sites[0]["ext"]["api"],
            "https://example.invalid/list/v2/list"
        );
        assert_eq!(sites[0]["ext"]["regex"], "a./b");
        assert_eq!(
            sites[1]["api"],
            "https://example.invalid/list/v2/main.js?rev=2"
        );
        assert_eq!(sites[1]["ext"][0], "https://example.invalid/list/js/a.js");
        assert_eq!(sites[2]["api"], "https://example.invalid/list/a.py");
        assert_eq!(sites[2]["ext"], r#"{"script":"./literal"}"#);
        assert_eq!(sites[3]["name"], "./title");
        assert_eq!(
            sites[3]["api"],
            "https://other.invalid/signed/./path?sig=a./b"
        );
        assert_eq!(
            v["parses"][0]["url"],
            "https://example.invalid/list/v2/parse?url="
        );
        assert_eq!(
            v["lives"][0]["channels"][0]["urls"][0],
            "https://example.invalid/list/v2/a.m3u8$HD"
        );
        assert_eq!(v["rules"][0]["url"], "./pattern");
        assert_eq!(v["custom"].to_string(), "900719925474099312345");
        assert_eq!(resolve(BASE, &out).unwrap(), out);
    }
    #[test]
    fn rejects_invalid_or_expanding_documents() {
        assert_eq!(resolve(BASE, b"{bad"), Err(Invalid::Json));
        assert_eq!(
            resolve(BASE, &vec![0; MAX_DOCUMENT + 1]),
            Err(Invalid::Size)
        );
        let huge = format!("https://example.invalid/{}/x", "a".repeat(12000));
        let raw = serde_json::json!({"urls":vec!["./x";500]}).to_string();
        assert_eq!(resolve(&huge, raw.as_bytes()), Err(Invalid::Size));
    }
}
