//! Bounded Assrt subtitle search and download link parsing.
//!
//! The legacy player exposes Assrt search from its subtitle dialog.  Keeping
//! the HTML handling here gives the native player the same data contract while
//! leaving transport, cancellation, and UI ownership to the activity runtime.

use scraper::{Html, Selector};
use url::Url;

pub const MAX_HTML_BYTES: usize = 1 << 20;
pub const MAX_RESULTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleSearchItem {
    pub name: String,
    pub url: String,
    pub is_zip: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleSearchPage {
    pub items: Vec<SubtitleSearchItem>,
    pub page: u32,
    pub total_pages: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubtitleSearchError {
    EmptyQuery,
    InvalidPage,
    HtmlTooLarge,
    InvalidLink,
}

pub fn search_url(query: &str, page: u32) -> Result<String, SubtitleSearchError> {
    let query = query.trim();
    if query.is_empty() {
        return Err(SubtitleSearchError::EmptyQuery);
    }
    if !(1..=10_000).contains(&page) {
        return Err(SubtitleSearchError::InvalidPage);
    }
    let mut url = Url::parse("https://secure.assrt.net/sub/")
        .map_err(|_| SubtitleSearchError::InvalidLink)?;
    url.query_pairs_mut()
        .append_pair("searchword", query)
        .append_pair("sort", "rank")
        .append_pair("page", &page.to_string())
        .append_pair("no_redir", "1");
    Ok(url.into())
}

pub fn parse_search_html(html: &str, page: u32) -> Result<SubtitleSearchPage, SubtitleSearchError> {
    if html.len() > MAX_HTML_BYTES {
        return Err(SubtitleSearchError::HtmlTooLarge);
    }
    let document = Html::parse_document(html);
    let item_selector = Selector::parse(".resultcard .sublist_box_title a.introtitle")
        .map_err(|_| SubtitleSearchError::InvalidLink)?;
    let mut items = Vec::new();
    for element in document.select(&item_selector).take(MAX_RESULTS) {
        let Some(url) = assrt_link(element.value().attr("href")) else {
            continue;
        };
        let fallback = element.text().collect::<String>();
        let name: String = element
            .value()
            .attr("title")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback.trim())
            .chars()
            .take(512)
            .collect();
        if name.is_empty() {
            continue;
        }
        items.push(SubtitleSearchItem {
            name,
            url,
            is_zip: true,
        });
    }
    let pages_selector =
        Selector::parse(".pagelinkcard a").map_err(|_| SubtitleSearchError::InvalidLink)?;
    let total_pages = document
        .select(&pages_selector)
        .filter_map(|item| {
            item.text()
                .collect::<String>()
                .split_once('/')
                .map(|(_, total)| total.trim().to_owned())
        })
        .find_map(|total| {
            total
                .parse::<u32>()
                .ok()
                .filter(|value| (1..=10_000).contains(value))
        });
    Ok(SubtitleSearchPage {
        items,
        page,
        total_pages,
    })
}

pub fn parse_detail_html(html: &str) -> Result<Vec<SubtitleSearchItem>, SubtitleSearchError> {
    if html.len() > MAX_HTML_BYTES {
        return Err(SubtitleSearchError::HtmlTooLarge);
    }
    let document = Html::parse_document(html);
    let file_selector = Selector::parse("#detail-filelist .waves-effect")
        .map_err(|_| SubtitleSearchError::InvalidLink)?;
    let mut result = Vec::new();
    for item in document.select(&file_selector).take(MAX_RESULTS) {
        let Some(onclick) = item.value().attr("onclick") else {
            continue;
        };
        let Some((id, token, name)) = parse_onthefly(onclick) else {
            continue;
        };
        let label_selector =
            Selector::parse("#filelist-name").map_err(|_| SubtitleSearchError::InvalidLink)?;
        let label = item
            .select(&label_selector)
            .next()
            .map(|node| node.text().collect::<String>())
            .unwrap_or_else(|| name.clone());
        let label = label.trim().chars().take(512).collect::<String>();
        result.push(SubtitleSearchItem {
            name: label,
            url: format!("https://secure.assrt.net/download/{id}/-/{token}/{name}"),
            is_zip: false,
        });
    }
    if !result.is_empty() {
        return Ok(result);
    }
    let download_selector = Selector::parse(".download a#btn_download")
        .map_err(|_| SubtitleSearchError::InvalidLink)?;
    let Some(href) = document
        .select(&download_selector)
        .next()
        .and_then(|node| node.value().attr("href"))
    else {
        return Ok(result);
    };
    let Some(url) = assrt_link(Some(href)) else {
        return Err(SubtitleSearchError::InvalidLink);
    };
    let lower = url.to_ascii_lowercase();
    if ![".srt", ".ass", ".ssa", ".scc", ".ttml", ".vtt"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return Ok(result);
    }
    let name = url.rsplit('/').next().unwrap_or("subtitle");
    result.push(SubtitleSearchItem {
        name: name.to_owned(),
        url,
        is_zip: false,
    });
    Ok(result)
}

pub fn redirect_location(location: &str) -> Result<String, SubtitleSearchError> {
    let parsed = Url::parse(location).map_err(|_| SubtitleSearchError::InvalidLink)?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("secure.assrt.net") {
        return Err(SubtitleSearchError::InvalidLink);
    }
    Ok(parsed.into())
}

fn assrt_link(href: Option<&str>) -> Option<String> {
    let href = href?.trim();
    let url = if href.starts_with('/') {
        format!("https://assrt.net{href}")
    } else {
        href.to_owned()
    };
    let parsed = Url::parse(&url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("assrt.net") {
        return None;
    }
    Some(parsed.into())
}

fn parse_onthefly(value: &str) -> Option<(String, String, String)> {
    let start = value.find("onthefly(\"")? + "onthefly(\"".len();
    let rest = &value[start..];
    let mut parts = rest.splitn(3, "\",");
    let id = parts.next()?.to_owned();
    let token = parts.next()?.trim_matches('"').to_owned();
    let name = parts
        .next()?
        .trim_end_matches(')')
        .trim_matches('"')
        .to_owned();
    if id.is_empty()
        || token.is_empty()
        || name.is_empty()
        || id.len() > 32
        || token.len() > 128
        || name.len() > 512
    {
        return None;
    }
    Some((id, token, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_bounded_search_url() {
        assert_eq!(
            search_url("A B", 2).unwrap(),
            "https://secure.assrt.net/sub/?searchword=A+B&sort=rank&page=2&no_redir=1"
        );
        assert_eq!(search_url("", 1), Err(SubtitleSearchError::EmptyQuery));
    }

    #[test]
    fn parses_search_and_detail_results() {
        let search = r#"<div class='resultcard'><div class='sublist_box_title'><a class='introtitle' title='Movie' href='/sub/1'>Movie</a></div></div><div class='pagelinkcard'><a>1/3</a></div>"#;
        let page = parse_search_html(search, 1).unwrap();
        assert_eq!(page.items[0].url, "https://assrt.net/sub/1");
        assert_eq!(page.total_pages, Some(3));
        let detail = r#"<div id='detail-filelist'><a class='waves-effect' onclick='onthefly("1","abc","movie.srt")'><span id='filelist-name'>movie.srt</span></a></div>"#;
        let files = parse_detail_html(detail).unwrap();
        assert_eq!(
            files[0].url,
            "https://secure.assrt.net/download/1/-/abc/movie.srt"
        );
    }

    #[test]
    fn rejects_cross_origin_redirects() {
        assert_eq!(
            redirect_location("https://evil.example/x"),
            Err(SubtitleSearchError::InvalidLink)
        );
    }
}
