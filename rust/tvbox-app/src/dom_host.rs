//! Bounded, Java-free HTML5/CSS implementation of the crawler DOM globals.
//!
//! Compose `DomHost::new(CryptoHost::new(network_host))` (or the reverse).
//! Hiker `&&` stages select the first match except the final array/list stage,
//! an explicit legacy index, an ID selector, or `body`. Legacy indexes operate
//! on the ordered, deduplicated selection; negative indexes count from its end.
//! In particular `:lt`/`:gt` are selection-relative, unlike Jsoup's sibling-index
//! evaluators. `:first`/`:last` are supported extensions to the Java implementation.
//!
//! CSS is parsed, not approximated. Unsupported Jsoup extensions (`:contains`,
//! regex attributes, etc.), unknown pseudos (including inside forgiving CSS
//! lists), and nonterminal legacy indexes within a compound produce errors.
//! Attribute `~=` is rejected because Jsoup means regex while CSS means words.
//! Comma groups with legacy indexes are rejected rather than guessed. Literal
//! Hiker delimiters in CSS identifiers must be escaped or quoted. HTML5 repair,
//! compact HTML serialization, attribute order, and whitespace in `pre`/`textarea`
//! need not be byte-identical to Jsoup's pretty printer. Malformed URL joins fail
//! explicitly instead of Java's fallback-to-parent behavior. No DOM is cached or
//! shared: exclusions mutate only the fresh, request-local document.
//!
//! Parsing is fed in UTF-8-safe 2 KiB work units, checking cancellation, allocated
//! nodes and depth between units. A unit can transiently exceed the accepted node
//! limit; its allocations are still bounded by the HTML input and unit size.
//! HTML5 token processing and one CSS match are not preemptible, so HTML, rule,
//! depth and total-work limits are enforced in addition to the host deadline.

use cssparser::{Parser, ParserInput, Token};
use html5ever::serialize::{serialize, SerializeOpts, TraversalScope};
use html5ever::tendril::TendrilSink;
use html5ever::tree_builder::TreeSink;
use scraper::{ElementRef, Html, HtmlTreeSink, Node, Selector};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, Write};
use tvbox_compat::quickjs::{
    QuickJsHost, QuickJsHostContext, QuickJsHostError, MAX_QUICKJS_JSON_BYTES,
};

type NodeId = <HtmlTreeSink as TreeSink>::Handle;
type Result<T> = std::result::Result<T, QuickJsHostError>;

pub const MAX_DOM_HTML_BYTES: usize = 512 * 1024;
pub const MAX_DOM_NODES: usize = 16 * 1024;
pub const MAX_DOM_DEPTH: usize = 128;
pub const MAX_DOM_RULE_BYTES: usize = 4096;
pub const MAX_DOM_RULE_DEPTH: usize = 8;
pub const MAX_DOM_STEPS: usize = 32;
pub const MAX_DOM_RESULTS: usize = 2048;
const MAX_WORK: usize = 2 * 1024 * 1024;
const MAX_INTERMEDIATE_BYTES: usize = 4 * 1024 * 1024;
const PARSE_UNIT: usize = 2048;

pub struct DomHost<H> {
    inner: H,
}
impl<H> DomHost<H> {
    pub fn new(inner: H) -> Self {
        Self { inner }
    }
}
impl<H: QuickJsHost> QuickJsHost for DomHost<H> {
    fn module_source(&self, context: &QuickJsHostContext, url: &str) -> Result<String> {
        self.inner.module_source(context, url)
    }
    fn req(&self, context: &QuickJsHostContext, url: &str, options: &Value) -> Result<Value> {
        self.inner.req(context, url, options)
    }
    fn crypto(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value> {
        self.inner.crypto(context, operation, args)
    }
    fn other(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value> {
        self.inner.other(context, operation, args)
    }
    fn log(&self, context: &QuickJsHostContext, level: &str, args: &[Value]) {
        self.inner.log(context, level, args);
    }
    fn parse(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value> {
        if !matches!(
            operation,
            "pd" | "pdfh" | "pdfa" | "pdfla" | "joinUrl" | "xpath" | "jsonpath"
        ) {
            return self.inner.parse(context, operation, args);
        }
        context.check()?;
        let _permit = tvbox_compat::resources::CpuGovernor::global()
            .acquire_checked(context.deadline, || context.check().is_err())
            .map_err(|error| match error {
                tvbox_compat::resources::AdmissionError::Cancelled => QuickJsHostError::Cancelled,
                _ => QuickJsHostError::Timeout,
            })?;
        let arity = match operation {
            "pd" => 3,
            "pdfla" => 5,
            "xpath" => 2,
            "jsonpath" => 4,
            _ => 2,
        };
        if args.len() != arity {
            return Err(failed("invalid DOM argument count"));
        }
        let string = |index: usize| {
            args[index]
                .as_str()
                .ok_or_else(|| failed("DOM arguments must be strings"))
        };
        let mut budget = Budget::new(context);
        let output = if operation == "joinUrl" {
            Value::String(join_url(string(0)?, string(1)?)?)
        } else if operation == "xpath" {
            let mut budget = Budget::new(context);
            Value::Array(xpath_scalars(string(0)?, string(1)?, &mut budget)?)
        } else if operation == "jsonpath" {
            let mut budget = Budget::new(context);
            let mode = string(2)?;
            let base_url = string(3)?;
            let value =
                serde_json::from_str(string(0)?).map_err(|_| failed("invalid JSON input"))?;
            let mut values = jsonpath_values(&value, string(1)?, &mut budget)?;
            if !base_url.is_empty() {
                for value in &mut values {
                    join_json_urls(value, base_url)?;
                }
            }
            if mode == "first" {
                values.into_iter().next().unwrap_or(Value::Null)
            } else if mode == "array" {
                Value::Array(values)
            } else {
                return Err(failed("invalid JSONPath output mode"));
            }
        } else {
            let html = string(0)?;
            match operation {
                "pd" | "pdfh" => {
                    let rule = ExtractRule::parse(string(1)?)?;
                    let base = if operation == "pd" { string(2)? } else { "" };
                    check_size(base.len(), MAX_DOM_RULE_BYTES, "base URL")?;
                    Value::String(extract(html, &rule, base, &mut budget)?)
                }
                "pdfa" => {
                    let rule = SelectionRule::parse(string(1)?, false)?;
                    let mut doc = parse_html(html, &mut budget)?;
                    let nodes = select(&mut doc, &rule, &mut budget)?;
                    check_size(nodes.len(), MAX_DOM_RESULTS, "DOM result count")?;
                    let mut rows = Vec::new();
                    for id in nodes {
                        budget.tick()?;
                        let row = serialize_node(&doc, id, false, &mut budget)?;
                        budget.output_string(&row)?;
                        rows.push(Value::String(row));
                    }
                    Value::Array(rows)
                }
                "pdfla" => {
                    // Validate every rule before selecting, even if no rows match.
                    let rule = SelectionRule::parse(string(1)?, false)?;
                    let text = ExtractRule::parse(string(2)?)?;
                    let link = ExtractRule::parse(string(3)?)?;
                    let base = string(4)?;
                    check_size(base.len(), MAX_DOM_RULE_BYTES, "base URL")?;
                    let mut doc = parse_html(html, &mut budget)?;
                    let nodes = select(&mut doc, &rule, &mut budget)?;
                    check_size(nodes.len(), MAX_DOM_RESULTS, "DOM result count")?;
                    let mut rows = Vec::new();
                    for id in nodes {
                        budget.tick()?;
                        // Only one row is serialized/reparsed at a time. A shared
                        // cumulative budget stops quadratic overlapping output.
                        let row = serialize_node(&doc, id, false, &mut budget)?;
                        check_size(row.len(), MAX_DOM_HTML_BYTES, "list row HTML")?;
                        let name = extract(&row, &text, "", &mut budget)?;
                        let url = extract(&row, &link, base, &mut budget)?;
                        let mut item = String::new();
                        append(&mut item, name.trim(), MAX_QUICKJS_JSON_BYTES)?;
                        append(&mut item, "$", MAX_QUICKJS_JSON_BYTES)?;
                        append(&mut item, &url, MAX_QUICKJS_JSON_BYTES)?;
                        budget.output_string(&item)?;
                        rows.push(Value::String(item));
                    }
                    Value::Array(rows)
                }
                _ => return Err(failed("unsupported DOM operation")),
            }
        };
        // Count JSON escaping too, without allocating another serialized copy.
        let mut counter = JsonCounter { bytes: 0, context };
        serde_json::to_writer(&mut counter, &output).map_err(|_| {
            context
                .check()
                .err()
                .unwrap_or_else(|| failed("DOM JSON output exceeds limit"))
        })?;
        context.check()?;
        Ok(output)
    }
}
fn failed(message: impl Into<String>) -> QuickJsHostError {
    QuickJsHostError::Failed(message.into())
}
fn unsupported(message: impl Into<String>) -> QuickJsHostError {
    QuickJsHostError::Unsupported(message.into())
}
fn check_size(size: usize, limit: usize, what: &str) -> Result<()> {
    if size > limit {
        Err(failed(format!("{what} exceeds {limit} limit")))
    } else {
        Ok(())
    }
}
fn append(out: &mut String, text: &str, limit: usize) -> Result<()> {
    check_size(out.len().saturating_add(text.len()), limit, "DOM string")?;
    out.push_str(text);
    Ok(())
}
struct Budget<'a> {
    context: &'a QuickJsHostContext,
    work: usize,
    intermediate: usize,
    output: usize,
}
impl<'a> Budget<'a> {
    fn new(context: &'a QuickJsHostContext) -> Self {
        Self {
            context,
            work: 0,
            intermediate: 0,
            output: 2,
        }
    }
    fn tick(&mut self) -> Result<()> {
        self.work += 1;
        check_size(self.work, MAX_WORK, "DOM work")?;
        if self.work % 128 == 0 {
            self.context.check()?;
        }
        Ok(())
    }
    fn output_string(&mut self, text: &str) -> Result<()> {
        self.output = self.output.saturating_add(text.len()).saturating_add(3);
        check_size(self.output, MAX_QUICKJS_JSON_BYTES, "DOM output")
    }
}
struct JsonCounter<'a> {
    bytes: usize,
    context: &'a QuickJsHostContext,
}
impl Write for JsonCounter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.context.check().map_err(io::Error::other)?;
        if bytes.len() > MAX_QUICKJS_JSON_BYTES.saturating_sub(self.bytes) {
            return Err(io::Error::other("DOM JSON limit"));
        }
        self.bytes += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse_html(html: &str, budget: &mut Budget<'_>) -> Result<Html> {
    check_size(html.len(), MAX_DOM_HTML_BYTES, "HTML input")?;
    budget.context.check()?;
    let mut parser =
        html5ever::parse_document(HtmlTreeSink::new(Html::new_document()), Default::default());
    let mut start = 0;
    let mut checked_nodes = 0;
    while start < html.len() {
        budget.context.check()?;
        let mut end = (start + PARSE_UNIT).min(html.len());
        while !html.is_char_boundary(end) {
            end -= 1;
        }
        parser.process(html[start..end].into());
        {
            let doc = parser.tokenizer.sink.sink.0.borrow();
            check_size(doc.tree.nodes().len(), MAX_DOM_NODES, "DOM node count")?;
            for node in doc.tree.nodes().skip(checked_nodes) {
                budget.tick()?;
                for (depth, _) in node.ancestors().enumerate() {
                    budget.tick()?;
                    check_size(depth + 1, MAX_DOM_DEPTH, "DOM depth")?;
                }
            }
            checked_nodes = doc.tree.nodes().len();
        }
        start = end;
    }
    budget.context.check()?;
    let doc = parser.finish();
    check_size(doc.tree.nodes().len(), MAX_DOM_NODES, "DOM node count")?;
    // Includes detached nodes generated by HTML5 repair. Ancestor walks are
    // bounded by depth and the shared work budget, never recursive Rust calls.
    for node in doc.tree.nodes() {
        budget.tick()?;
        let mut depth = 0;
        for _ in node.ancestors() {
            budget.tick()?;
            depth += 1;
            check_size(depth, MAX_DOM_DEPTH, "DOM depth")?;
        }
    }
    budget.context.check()?;
    Ok(doc)
}

/// Evaluate the scalar XPath subset used by Pyramid sources. Element handles
/// are deliberately not exposed across the Python IPC boundary. Supported
/// forms are `//tag`, `//tag/text()`, `//tag/@attribute`, `//*[@id='value']`
/// and `contains(@class, 'value')` predicates.
fn xpath_scalars(html: &str, expression: &str, budget: &mut Budget<'_>) -> Result<Vec<Value>> {
    let expression = expression.trim();
    check_size(expression.len(), MAX_DOM_RULE_BYTES, "XPath expression")?;
    if !expression.starts_with("//") {
        return Err(unsupported("XPath must use a descendant expression"));
    }
    let mut expression = &expression[2..];
    let terminal = if let Some(value) = expression.strip_suffix("/text()") {
        expression = value;
        "text"
    } else if let Some(value) = expression.rsplit_once("/@") {
        expression = value.0;
        check_size(value.1.len(), 128, "XPath attribute")?;
        value.1
    } else if expression == "text()" {
        expression = "*";
        "text"
    } else {
        "text"
    };
    let (selector, predicate) = if let Some((selector, predicate)) = expression.split_once('[') {
        let predicate = predicate
            .strip_suffix(']')
            .ok_or_else(|| failed("malformed XPath predicate"))?;
        (selector, Some(predicate.trim()))
    } else {
        (expression, None)
    };
    let selector = if selector.is_empty() { "*" } else { selector };
    let selector = if selector == "*" {
        None
    } else {
        Some(parse_css(selector)?)
    };
    let predicate = predicate.map(parse_xpath_predicate).transpose()?;
    let doc = parse_html(html, budget)?;
    let mut output = Vec::new();
    for node in doc.tree.root().descendants() {
        budget.tick()?;
        let Some(element) = ElementRef::wrap(node) else {
            continue;
        };
        if selector
            .as_ref()
            .is_some_and(|selector| !selector.matches(&element))
        {
            continue;
        }
        if predicate
            .as_ref()
            .is_some_and(|predicate| !predicate.matches(&element))
        {
            continue;
        }
        if terminal == "text" {
            output.push(Value::String(text_node(&doc, node.id(), budget)?));
        } else if let Some(value) = element.attr(terminal) {
            output.push(Value::String(value.to_string()));
        }
        check_size(output.len(), MAX_DOM_RESULTS, "XPath result count")?;
    }
    Ok(output)
}

#[derive(Clone)]
enum XPathPredicate {
    Attribute { name: String, value: String },
    Contains { name: String, value: String },
}
impl XPathPredicate {
    fn matches(&self, element: &ElementRef<'_>) -> bool {
        match self {
            Self::Attribute { name, value } => {
                element.attr(name).is_some_and(|actual| actual == value)
            }
            Self::Contains { name, value } => element
                .attr(name)
                .is_some_and(|actual| actual.contains(value)),
        }
    }
}
fn parse_xpath_predicate(predicate: &str) -> Result<XPathPredicate> {
    let predicate = predicate.trim();
    if let Some(inner) = predicate
        .strip_prefix("contains(")
        .and_then(|value| value.strip_suffix(')'))
    {
        let (attribute, value) = inner
            .split_once(',')
            .ok_or_else(|| failed("malformed XPath contains predicate"))?;
        let name = attribute
            .trim()
            .strip_prefix('@')
            .ok_or_else(|| failed("XPath contains predicate must target an attribute"))?;
        return Ok(XPathPredicate::Contains {
            name: name.to_string(),
            value: unquote_xpath(value.trim())?,
        });
    }
    let (attribute, value) = predicate
        .split_once('=')
        .ok_or_else(|| failed("malformed XPath attribute predicate"))?;
    let name = attribute
        .trim()
        .strip_prefix('@')
        .ok_or_else(|| failed("XPath predicate must target an attribute"))?;
    Ok(XPathPredicate::Attribute {
        name: name.to_string(),
        value: unquote_xpath(value.trim())?,
    })
}
fn unquote_xpath(value: &str) -> Result<String> {
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        Ok(value[1..value.len() - 1].to_string())
    } else {
        Err(failed("XPath predicate values must be quoted"))
    }
}

/// Evaluate a bounded JSONPath subset with object keys, array indexes,
/// wildcards and recursive `..key` lookup. Results remain JSON scalars or
/// objects and are capped by the same DOM result budget as XPath.
fn jsonpath_values(value: &Value, expression: &str, budget: &mut Budget<'_>) -> Result<Vec<Value>> {
    let expression = expression.trim();
    check_size(expression.len(), MAX_DOM_RULE_BYTES, "JSONPath expression")?;
    let expression = expression.strip_prefix('$').unwrap_or(expression);
    let mut current = vec![value.clone()];
    let mut rest = expression;
    while !rest.is_empty() {
        budget.context.check()?;
        if let Some(value) = rest.strip_prefix("..") {
            let end = value.find(['.', '[']).unwrap_or(value.len());
            let key = &value[..end];
            if key.is_empty() {
                return Err(failed("empty JSONPath recursive key"));
            }
            let mut next = Vec::new();
            for item in &current {
                collect_json_key(item, key, &mut next, budget)?;
            }
            current = next;
            rest = &value[end..];
        } else {
            rest = rest.strip_prefix('.').unwrap_or(rest);
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let key = &rest[..end];
            if !key.is_empty() {
                let mut next = Vec::new();
                for item in &current {
                    if key == "*" {
                        collect_json_children(item, &mut next, budget)?;
                    } else if let Some(value) = item.get(key) {
                        next.push(value.clone());
                    }
                }
                current = next;
                rest = &rest[end..];
            }
        }
        while let Some(value) = rest.strip_prefix('[') {
            let end = value
                .find(']')
                .ok_or_else(|| failed("unterminated JSONPath index"))?;
            let token = value[..end].trim();
            let mut next = Vec::new();
            for item in &current {
                if token == "*" {
                    collect_json_children(item, &mut next, budget)?;
                } else if let Ok(index) = token.parse::<usize>() {
                    if let Some(value) = item.as_array().and_then(|values| values.get(index)) {
                        next.push(value.clone());
                    }
                } else {
                    let key = unquote_xpath(token)?;
                    if let Some(value) = item.get(&key) {
                        next.push(value.clone());
                    }
                }
            }
            current = next;
            rest = &value[end + 1..];
        }
    }
    check_size(current.len(), MAX_DOM_RESULTS, "JSONPath result count")?;
    Ok(current)
}
fn collect_json_children(
    value: &Value,
    output: &mut Vec<Value>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    match value {
        Value::Array(values) => output.extend(values.iter().cloned()),
        Value::Object(values) => output.extend(values.values().cloned()),
        _ => {}
    }
    budget.tick()?;
    check_size(output.len(), MAX_DOM_RESULTS, "JSONPath result count")
}
fn collect_json_key(
    value: &Value,
    key: &str,
    output: &mut Vec<Value>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    match value {
        Value::Array(values) => {
            for value in values {
                collect_json_key(value, key, output, budget)?;
            }
        }
        Value::Object(values) => {
            if let Some(value) = values.get(key) {
                output.push(value.clone());
                check_size(output.len(), MAX_DOM_RESULTS, "JSONPath result count")?;
            }
            for value in values.values() {
                collect_json_key(value, key, output, budget)?;
            }
        }
        _ => {}
    }
    budget.tick()
}
fn join_json_urls(value: &mut Value, base: &str) -> Result<()> {
    match value {
        Value::String(text) if !text.is_empty() => {
            *text = join_url(base, text)?;
        }
        Value::Array(values) => {
            for value in values {
                join_json_urls(value, base)?;
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                join_json_urls(value, base)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Index {
    Eq(i32),
    Lt(i32),
    Gt(i32),
    First,
    Last,
}
struct Step {
    selector: Selector,
    indexes: Vec<Index>,
    // Leading sibling combinators must scan outside the selected subtree.
    siblings: bool,
    excludes: Vec<Selector>,
}
struct SelectionRule {
    steps: Vec<Step>,
}
struct ExtractRule {
    selection: SelectionRule,
    option: Option<String>,
    document: bool,
}
impl ExtractRule {
    fn parse(rule: &str) -> Result<Self> {
        validate_rule(rule)?;
        if matches!(rule, "Text" | "body&&Text" | "Html" | "body&&Html") {
            return Ok(Self {
                selection: SelectionRule { steps: Vec::new() },
                option: Some(
                    if rule.ends_with("Text") {
                        "Text"
                    } else {
                        "Html"
                    }
                    .into(),
                ),
                document: true,
            });
        }
        let parts = split_top(rule, "&&")?;
        let (selector, option) = if parts.len() > 1 {
            let Some(last_part) = parts.last() else {
                return Err(failed("missing DOM extraction option"));
            };
            let option = last_part.trim();
            if option.is_empty() || option.chars().any(char::is_control) {
                return Err(failed("empty or invalid DOM extraction option"));
            }
            let end = rule.len() - last_part.len() - 2;
            (&rule[..end], Some(option.to_string()))
        } else {
            (rule, None)
        };
        Ok(Self {
            selection: SelectionRule::parse(selector, true)?,
            option,
            document: false,
        })
    }
}
impl SelectionRule {
    fn parse(rule: &str, first: bool) -> Result<Self> {
        validate_rule(rule)?;
        let segments = split_top(rule, "&&")?;
        let mut steps = Vec::new();
        for (position, segment) in segments.iter().enumerate() {
            let pieces = split_top(segment, "--")?;
            let css = pieces[0].trim();
            if css.is_empty() {
                return Err(failed("empty DOM selector"));
            }
            let mut excludes = Vec::new();
            let mut trailing_indexes = Vec::new();
            for exclude in pieces.iter().skip(1) {
                let (exclude, index) = exclusion_index(exclude.trim())?;
                excludes.push(parse_css(exclude)?);
                trailing_indexes.extend(index);
                check_size(excludes.len(), MAX_DOM_STEPS, "DOM exclusions")?;
            }
            let mut parsed = legacy_steps(css)?;
            let last = parsed
                .last_mut()
                .ok_or_else(|| failed("empty DOM selector"))?;
            if (first || position + 1 < segments.len())
                && trailing_indexes.is_empty()
                && !no_default_index(css)?
            {
                last.indexes.push(Index::First);
            }
            last.indexes.extend(trailing_indexes);
            last.excludes = excludes;
            steps.extend(parsed);
            check_size(steps.len(), MAX_DOM_STEPS, "DOM rule steps")?;
        }
        Ok(Self { steps })
    }
}

// Small lexical pass only for Hiker delimiters and legacy pseudos. All actual
// CSS syntax and matching is delegated to the CSS parser/selector engine.
fn validate_rule(rule: &str) -> Result<()> {
    check_size(rule.len(), MAX_DOM_RULE_BYTES, "DOM rule")?;
    if rule.trim().is_empty() {
        return Err(failed("empty DOM rule"));
    }
    top_positions(rule)?;
    Ok(())
}
fn top_positions(input: &str) -> Result<Vec<usize>> {
    let bytes = input.as_bytes();
    let mut result = Vec::new();
    let mut stack = Vec::new();
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\\' {
            i += 1;
            if i == bytes.len() {
                return Err(failed("trailing CSS escape"));
            }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if byte == q {
                quote = None;
            }
        } else if bytes[i..].starts_with(b"/*") {
            let rest = &input[i + 2..];
            let end = rest
                .find("*/")
                .ok_or_else(|| failed("unterminated CSS comment"))?;
            i += end + 4;
            continue;
        } else {
            if stack.is_empty() {
                result.push(i);
            }
            match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'(' | b'[' => {
                    stack.push(byte);
                    check_size(stack.len(), MAX_DOM_RULE_DEPTH, "CSS/rule depth")?;
                }
                b')' | b']' => {
                    let open = if byte == b')' { b'(' } else { b'[' };
                    if stack.pop() != Some(open) {
                        return Err(failed("unbalanced CSS rule"));
                    }
                }
                _ => (),
            }
        }
        i += 1;
    }
    if quote.is_some() || !stack.is_empty() {
        return Err(failed("unbalanced CSS rule"));
    }
    Ok(result)
}
fn split_top<'a>(input: &'a str, delimiter: &str) -> Result<Vec<&'a str>> {
    let mut parts = Vec::new();
    let mut start = 0;
    for i in top_positions(input)? {
        if i >= start && input.as_bytes()[i..].starts_with(delimiter.as_bytes()) {
            parts.push(&input[start..i]);
            start = i + delimiter.len();
            check_size(parts.len(), MAX_DOM_STEPS, "DOM rule parts")?;
        }
    }
    parts.push(&input[start..]);
    Ok(parts)
}
fn no_default_index(css: &str) -> Result<bool> {
    let positions = top_positions(css)?;
    let start = positions
        .iter()
        .copied()
        .filter(|&i| css.as_bytes()[i].is_ascii_whitespace())
        .last()
        .map_or(0, |i| i + 1);
    let last = css[start..].trim();
    // Preserve Java's NOADD_INDEX prefix test, including :first-child/:last-child.
    Ok(last == "body"
        || last.starts_with('#')
        || [":eq", ":lt", ":gt", ":first", ":last"]
            .iter()
            .any(|s| last.contains(s)))
}
// Java binds a terminal :eq after an exclusion to the selected element:
// `div--span:eq(-1)` means `div:eq(-1)--span`, not an indexed exclusion.
fn exclusion_index(exclude: &str) -> Result<(&str, Option<Index>)> {
    for i in top_positions(exclude)? {
        if !exclude.as_bytes()[i..].starts_with(b":eq(") {
            continue;
        }
        let closing = exclude[i + 4..]
            .find(')')
            .ok_or_else(|| failed("unclosed exclusion index"))?
            + i
            + 4;
        if !exclude[closing + 1..].trim().is_empty() {
            return Err(unsupported("nonterminal legacy index in exclusion"));
        }
        let n = exclude[i + 4..closing]
            .trim()
            .parse::<i32>()
            .map_err(|_| failed("invalid exclusion index"))?;
        return Ok((exclude[..i].trim(), Some(Index::Eq(n))));
    }
    Ok((exclude, None))
}
fn legacy_steps(css: &str) -> Result<Vec<Step>> {
    let positions = top_positions(css)?;
    let mut pseudos = Vec::new();
    for &i in &positions {
        if css.as_bytes()[i] != b':' {
            continue;
        }
        let tail = &css[i + 1..];
        let length = tail
            .bytes()
            .take_while(|b| b.is_ascii_alphabetic() || *b == b'-')
            .count();
        let name = &tail[..length];
        if !matches!(name, "eq" | "lt" | "gt" | "first" | "last") {
            continue;
        }
        let mut end = i + 1 + length;
        let index = if matches!(name, "eq" | "lt" | "gt") {
            if css.as_bytes().get(end) != Some(&b'(') {
                return Err(failed("legacy index requires parentheses"));
            }
            let closing = css[end + 1..]
                .find(')')
                .ok_or_else(|| failed("unclosed legacy index"))?
                + end
                + 1;
            let n = css[end + 1..closing]
                .trim()
                .parse::<i32>()
                .map_err(|_| failed("invalid legacy index"))?;
            end = closing + 1;
            match name {
                "eq" => Index::Eq(n),
                "lt" => Index::Lt(n),
                _ => Index::Gt(n),
            }
        } else if name == "first" {
            Index::First
        } else {
            Index::Last
        };
        pseudos.push((i, end, index));
    }
    if !pseudos.is_empty() && positions.iter().any(|&i| css.as_bytes()[i] == b',') {
        return Err(unsupported("comma selector groups with legacy indexes"));
    }
    let mut steps: Vec<Step> = Vec::new();
    let mut start = 0;
    for (i, end, index) in pseudos {
        let prefix = &css[start..i];
        if !prefix.trim().is_empty() {
            if start > 0
                && !prefix.starts_with(char::is_whitespace)
                && !prefix.starts_with(['>', '+', '~'])
            {
                return Err(unsupported("legacy index must end its CSS compound"));
            }
            steps.push(make_step(prefix.trim())?);
        } else if steps.is_empty() {
            steps.push(make_step("*")?);
        }
        let Some(last) = steps.last_mut() else {
            return Err(failed("legacy index has no selector"));
        };
        last.indexes.push(index);
        start = end;
    }
    let tail = &css[start..];
    if !tail.trim().is_empty() {
        if start > 0 && !tail.starts_with(char::is_whitespace) && !tail.starts_with(['>', '+', '~'])
        {
            return Err(unsupported("legacy index must end its CSS compound"));
        }
        steps.push(make_step(tail.trim())?);
    }
    check_size(steps.len(), MAX_DOM_STEPS, "DOM rule steps")?;
    Ok(steps)
}
fn make_step(css: &str) -> Result<Step> {
    let relative = css.starts_with(['>', '+', '~']);
    let selector = if relative {
        parse_css(&format!(":scope {css}"))?
    } else {
        parse_css(css)?
    };
    Ok(Step {
        selector,
        indexes: Vec::new(),
        siblings: css.starts_with(['+', '~']),
        excludes: Vec::new(),
    })
}
fn parse_css(css: &str) -> Result<Selector> {
    if css.is_empty() {
        return Err(failed("empty CSS selector"));
    }
    // Bound descendant/combinator recursion too, not just parentheses. The
    // scanner ignores quoted values, escaped identifiers and nested functions.
    let mut compounds = 0;
    let mut boundary = true;
    for i in top_positions(css)? {
        let b = css.as_bytes()[i];
        if b == b',' {
            compounds = 0;
            boundary = true;
        } else if b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~') {
            boundary = true;
        } else if boundary {
            compounds += 1;
            check_size(compounds, MAX_DOM_STEPS, "CSS combinator depth")?;
            boundary = false;
        }
    }
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    validate_pseudos(&mut parser, 0)
        .map_err(|_| unsupported("unsupported or malformed CSS selector"))?;
    Selector::parse(css).map_err(|_| unsupported("unsupported or malformed CSS selector"))
}
// `:is` and `:where` use forgiving selector lists. Without this explicit pass,
// an unsupported Jsoup pseudo inside them could be silently dropped by CSS.
fn validate_pseudos<'i>(
    parser: &mut Parser<'i, '_>,
    depth: usize,
) -> std::result::Result<(), cssparser::ParseError<'i, ()>> {
    if depth > MAX_DOM_RULE_DEPTH {
        return Err(parser.new_custom_error(()));
    }
    let mut colon = false;
    while !parser.is_exhausted() {
        let token = parser.next()?.clone();
        match token {
            Token::Colon => {
                if colon {
                    return Err(parser.new_custom_error(()));
                }
                colon = true;
            }
            Token::Ident(ref name) | Token::Function(ref name) if colon => {
                if ![
                    "root",
                    "scope",
                    "empty",
                    "first-child",
                    "last-child",
                    "only-child",
                    "first-of-type",
                    "last-of-type",
                    "only-of-type",
                    "nth-child",
                    "nth-last-child",
                    "nth-of-type",
                    "nth-last-of-type",
                    "not",
                    "is",
                    "where",
                    "has",
                ]
                .iter()
                .any(|allowed| name.eq_ignore_ascii_case(allowed))
                {
                    return Err(parser.new_custom_error(()));
                }
                colon = false;
                if matches!(token, Token::Function(_)) {
                    let selector_list = ["not", "is", "where", "has"]
                        .iter()
                        .any(|s| name.eq_ignore_ascii_case(s));
                    let relative = name.eq_ignore_ascii_case("has");
                    parser.parse_nested_block(|p| {
                        let start = p.position();
                        validate_pseudos(p, depth + 1)?;
                        if selector_list {
                            // Parse each arm strictly: the selector engine's
                            // forgiving :is/:where parser otherwise drops bad
                            // syntax even when every pseudo name is supported.
                            for arm in split_top(p.slice_from(start), ",")
                                .map_err(|_| p.new_custom_error(()))?
                            {
                                let arm = arm.trim();
                                let normalized;
                                let css = if relative && arm.starts_with(['>', '+', '~']) {
                                    normalized = format!(":scope {arm}");
                                    normalized.as_str()
                                } else {
                                    arm
                                };
                                Selector::parse(css).map_err(|_| p.new_custom_error(()))?;
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock => {
                if colon {
                    return Err(parser.new_custom_error(()));
                }
                parser.parse_nested_block(|p| validate_pseudos(p, depth + 1))?;
            }
            Token::IncludeMatch
            | Token::BadString(_)
            | Token::BadUrl(_)
            | Token::CurlyBracketBlock => return Err(parser.new_custom_error(())),
            _ => {
                if colon {
                    return Err(parser.new_custom_error(()));
                }
            }
        }
    }
    if colon {
        Err(parser.new_custom_error(()))
    } else {
        Ok(())
    }
}

fn select(doc: &mut Html, rule: &SelectionRule, budget: &mut Budget<'_>) -> Result<Vec<NodeId>> {
    let mut roots = vec![doc.tree.root().id()];
    for step in &rule.steps {
        budget.context.check()?;
        let mut matched = Vec::new();
        let mut seen = HashSet::new();
        for &root in &roots {
            let root_node = doc
                .tree
                .get(root)
                .ok_or_else(|| failed("missing DOM node"))?;
            let scope = ElementRef::wrap(root_node);
            let scan_root = if step.siblings {
                doc.tree.root()
            } else {
                root_node
            };
            for node in scan_root.descendants() {
                budget.tick()?;
                if let Some(element) = ElementRef::wrap(node) {
                    budget.context.check()?;
                    let matches = step.selector.matches_with_scope(&element, scope);
                    budget.context.check()?;
                    if matches && seen.insert(node.id()) {
                        matched.push(node.id());
                        check_size(matched.len(), MAX_DOM_NODES, "DOM selection")?;
                    }
                }
            }
        }
        // Roots and descendant walks preserve document order for ordinary
        // selections, but overlapping scopes can otherwise reorder siblings.
        // Rank using the arena's preorder, not allocation order (HTML5 repair).
        if roots.len() > 1 {
            let wanted: HashSet<_> = matched.iter().copied().collect();
            let mut ordered = Vec::new();
            let mut seen = HashSet::new();
            for node in doc.tree.root().descendants() {
                budget.tick()?;
                if wanted.contains(&node.id()) && seen.insert(node.id()) {
                    ordered.push(node.id());
                }
            }
            // Exclusions may have detached a selected root. Preserve those
            // independent request-local subtrees after connected document nodes.
            for &root in &roots {
                let Some(root_node) = doc.tree.get(root) else {
                    return Err(failed("missing DOM node"));
                };
                for node in root_node.descendants() {
                    budget.tick()?;
                    if wanted.contains(&node.id()) && seen.insert(node.id()) {
                        ordered.push(node.id());
                    }
                }
            }
            matched = ordered;
        }
        for &index in &step.indexes {
            apply_index(&mut matched, index);
        }
        if matched.is_empty() {
            return Ok(matched);
        }
        for exclusion in &step.excludes {
            let mut removed = HashSet::new();
            for &root in &matched {
                let Some(node) = doc.tree.get(root) else {
                    return Err(failed("missing DOM node"));
                };
                let scope = ElementRef::wrap(node);
                for child in node.descendants() {
                    budget.tick()?;
                    budget.context.check()?;
                    let matches = ElementRef::wrap(child)
                        .is_some_and(|e| exclusion.matches_with_scope(&e, scope));
                    budget.context.check()?;
                    if matches {
                        removed.insert(child.id());
                    }
                }
            }
            for id in removed {
                budget.tick()?;
                let Some(mut node) = doc.tree.get_mut(id) else {
                    return Err(failed("missing DOM node"));
                };
                node.detach();
            }
        }
        roots = matched;
    }
    budget.context.check()?;
    Ok(roots)
}
fn apply_index(nodes: &mut Vec<NodeId>, index: Index) {
    let len = nodes.len() as i64;
    let position = |n: i32| {
        if n < 0 {
            len + i64::from(n)
        } else {
            i64::from(n)
        }
    };
    match index {
        Index::Eq(n) => {
            let n = position(n);
            let selected = if n >= 0 {
                nodes.get(n as usize).copied()
            } else {
                None
            };
            nodes.clear();
            nodes.extend(selected);
        }
        Index::First => nodes.truncate(1),
        Index::Last => {
            let last = nodes.last().copied();
            nodes.clear();
            nodes.extend(last);
        }
        Index::Lt(n) => {
            let n = position(n).clamp(0, len) as usize;
            nodes.truncate(n);
        }
        Index::Gt(n) => {
            let n = (position(n) + 1).clamp(0, len) as usize;
            nodes.drain(..n);
        }
    }
}

fn extract(html: &str, rule: &ExtractRule, base: &str, budget: &mut Budget<'_>) -> Result<String> {
    let mut doc = parse_html(html, budget)?;
    let nodes = if rule.document {
        vec![doc.tree.root().id()]
    } else {
        select(&mut doc, &rule.selection, budget)?
    };
    let mut result = String::new();
    match rule.option.as_deref() {
        Some("Text") => {
            for id in nodes {
                if !result.is_empty() {
                    append(&mut result, " ", MAX_QUICKJS_JSON_BYTES)?;
                }
                append(
                    &mut result,
                    &text_node(&doc, id, budget)?,
                    MAX_QUICKJS_JSON_BYTES,
                )?;
            }
        }
        Some("Html") | None => {
            let inner = rule.option.is_some();
            for id in nodes {
                if !result.is_empty() {
                    append(&mut result, "\n", MAX_QUICKJS_JSON_BYTES)?;
                }
                append(
                    &mut result,
                    &serialize_node(&doc, id, inner, budget)?,
                    MAX_QUICKJS_JSON_BYTES,
                )?;
            }
        }
        Some(attribute) => {
            let attribute = attribute.to_ascii_lowercase();
            // Elements.attr uses the first element which has the attribute.
            for id in nodes {
                budget.tick()?;
                let Some(node) = doc.tree.get(id) else {
                    return Err(failed("missing DOM node"));
                };
                if let Some(value) = ElementRef::wrap(node).and_then(|e| e.attr(&attribute)) {
                    append(&mut result, value, MAX_QUICKJS_JSON_BYTES)?;
                    break;
                }
            }
            if attribute.contains("style") {
                result = style_url(&result, budget)?;
            }
            if !result.is_empty()
                && !base.is_empty()
                && url_attribute(&attribute)
                && !special_url(&result)
            {
                if let Some(http) = result.find("http") {
                    result = result[http..].to_string();
                } else {
                    result = join_url(base, &result)?;
                }
            }
        }
    }
    budget.context.check()?;
    Ok(result)
}
struct HtmlWriter<'a, 'b> {
    bytes: Vec<u8>,
    budget: &'a mut Budget<'b>,
    error: Option<QuickJsHostError>,
}
impl Write for HtmlWriter<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = self.budget.tick().and_then(|()| {
            check_size(
                self.bytes.len().saturating_add(bytes.len()),
                MAX_QUICKJS_JSON_BYTES,
                "DOM HTML output",
            )?;
            check_size(
                self.budget.intermediate.saturating_add(bytes.len()),
                MAX_INTERMEDIATE_BYTES,
                "DOM intermediate bytes",
            )
        });
        if let Err(error) = result {
            self.error = Some(error);
            return Err(io::Error::other("bounded DOM serialization stopped"));
        }
        self.budget.intermediate += bytes.len();
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn serialize_node(doc: &Html, id: NodeId, inner: bool, budget: &mut Budget<'_>) -> Result<String> {
    budget.context.check()?;
    let mut writer = HtmlWriter {
        bytes: Vec::new(),
        budget,
        error: None,
    };
    let scope = if inner {
        TraversalScope::ChildrenOnly(None)
    } else {
        TraversalScope::IncludeNode
    };
    let options = SerializeOpts {
        scripting_enabled: false,
        traversal_scope: scope,
        create_missing_parent: false,
    };
    let serialized = if id == doc.tree.root().id() {
        serialize(&mut writer, doc, options)
    } else {
        let element = ElementRef::wrap(doc.tree.get(id).ok_or_else(|| failed("missing DOM node"))?)
            .ok_or_else(|| failed("not an HTML element"))?;
        serialize(&mut writer, &element, options)
    };
    if let Err(error) = serialized {
        return Err(writer.error.unwrap_or_else(|| failed(error.to_string())));
    }
    writer.budget.context.check()?;
    String::from_utf8(writer.bytes).map_err(|_| failed("invalid serialized UTF-8"))
}
fn block(name: &str) -> bool {
    matches!(
        name,
        "html"
            | "head"
            | "body"
            | "address"
            | "article"
            | "aside"
            | "blockquote"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}
fn text_node(doc: &Html, id: NodeId, budget: &mut Budget<'_>) -> Result<String> {
    let mut out = String::new();
    let mut pending_space = false;
    let mut preserved = 0;
    let mut stack = vec![(id, false)];
    while let Some((id, closing)) = stack.pop() {
        budget.tick()?;
        let Some(node) = doc.tree.get(id) else {
            return Err(failed("missing DOM node"));
        };
        match node.value() {
            Node::Element(element) => {
                let name = element.name();
                if matches!(name, "script" | "style") {
                    continue;
                }
                if block(name) || name == "br" {
                    pending_space = !out.is_empty();
                }
                if matches!(name, "pre" | "textarea") {
                    if closing {
                        preserved -= 1;
                    } else {
                        preserved += 1;
                    }
                }
            }
            Node::Text(text) if !closing => {
                for c in text.chars() {
                    budget.tick()?;
                    if preserved == 0
                        && (matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000c}' | '\u{00a0}'))
                    {
                        pending_space = !out.is_empty();
                        continue;
                    }
                    if pending_space {
                        append(&mut out, " ", MAX_QUICKJS_JSON_BYTES)?;
                        pending_space = false;
                    }
                    let mut encoded = [0; 4];
                    append(
                        &mut out,
                        c.encode_utf8(&mut encoded),
                        MAX_QUICKJS_JSON_BYTES,
                    )?;
                }
            }
            _ => (),
        }
        if !closing {
            stack.push((id, true));
            for child in node.children().rev() {
                stack.push((child.id(), false));
            }
            check_size(stack.len(), MAX_DOM_NODES * 2, "DOM traversal stack")?;
        }
    }
    Ok(out.trim_matches(|c: char| c <= '\u{0020}').to_string())
}
fn url_attribute(attribute: &str) -> bool {
    [
        "url",
        "src",
        "href",
        "-original",
        "-src",
        "-play",
        "-url",
        "style",
    ]
    .iter()
    .any(|suffix| attribute.ends_with(suffix))
}
fn special_url(value: &str) -> bool {
    value.split_once(':').is_some_and(|(scheme, _)| {
        ["ftp", "magnet", "thunder", "ws"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    })
}
fn join_url(parent: &str, child: &str) -> Result<String> {
    check_size(parent.len(), MAX_DOM_RULE_BYTES, "parent URL")?;
    check_size(child.len(), MAX_DOM_HTML_BYTES, "child URL")?;
    if parent.is_empty() || special_url(child) {
        return Ok(child.to_string());
    }
    // Absolute URLs, including opaque data/javascript/custom protocols, do not
    // need a usable base. `url` implements WHATWG resolution/UTF-8 encoding.
    if let Ok(absolute) = url::Url::parse(child) {
        return Ok(absolute.to_string());
    }
    let base = url::Url::parse(parent).map_err(|_| failed("invalid joinUrl parent"))?;
    base.join(child)
        .map(|url| url.to_string())
        .map_err(|_| failed("invalid joinUrl child or non-base parent"))
}
fn style_url(style: &str, budget: &mut Budget<'_>) -> Result<String> {
    // Bound lexical nesting before cssparser performs recursive block parsing.
    check_size(style.len(), MAX_DOM_HTML_BYTES, "style attribute")?;
    top_positions(style)?;
    let mut input = ParserInput::new(style);
    let mut parser = Parser::new(&mut input);
    find_style_url(&mut parser, 0, budget)
        .map_err(|_| {
            budget
                .context
                .check()
                .err()
                .unwrap_or_else(|| failed("malformed or excessive style url()"))
        })
        .map(|url| url.unwrap_or_else(|| style.to_string()))
}
fn find_style_url<'i>(
    parser: &mut Parser<'i, '_>,
    depth: usize,
    budget: &mut Budget<'_>,
) -> std::result::Result<Option<String>, cssparser::ParseError<'i, ()>> {
    if depth > MAX_DOM_RULE_DEPTH {
        return Err(parser.new_custom_error(()));
    }
    while !parser.is_exhausted() {
        budget.tick().map_err(|_| parser.new_custom_error(()))?;
        match parser.next()?.clone() {
            Token::UnquotedUrl(url) => return Ok(Some(url.to_string())),
            Token::Function(name) if name.eq_ignore_ascii_case("url") => {
                let url = parser.parse_nested_block(|p| {
                    let value = p.expect_string()?.to_string();
                    p.expect_exhausted()?;
                    Ok(value)
                })?;
                return Ok(Some(url));
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                if let Some(url) =
                    parser.parse_nested_block(|p| find_style_url(p, depth + 1, budget))?
                {
                    return Ok(Some(url));
                }
            }
            Token::BadUrl(_) | Token::BadString(_) => return Err(parser.new_custom_error(())),
            _ => (),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tvbox_compat::quickjs::{
        QuickJsError, QuickJsForeground, QuickJsMethod, QuickJsOutput, QuickJsSource,
        UnsupportedQuickJsHost,
    };
    use tvbox_compat::CancellationToken;

    // Fixtures go through the real QuickJS binding: context deadlines are not
    // fabricated, and the production positional argument/JSON shapes are tested.
    fn call(expression: &str) -> std::result::Result<Value, QuickJsError> {
        let host = Arc::new(DomHost::new(UnsupportedQuickJsHost));
        let mut engine = QuickJsForeground::new(host).unwrap();
        engine.load(
            "dom",
            QuickJsSource::es_module(
                "dom.js",
                format!("export default {{home(){{return {expression}}}}}"),
            ),
            CancellationToken::new(),
        )?;
        match engine.call(
            "dom",
            QuickJsMethod::Home { filter: false },
            CancellationToken::new(),
        )? {
            QuickJsOutput::Json(value) => Ok(value),
            _ => panic!("undefined DOM result"),
        }
    }
    fn js(value: &str) -> String {
        serde_json::to_string(value).unwrap()
    }
    const LIST: &str = "<div class='group'><a href='../一.mp4'> 一 <b>集</b></a><a href='two'>二</a></div><div class='group'><a href='three'>三</a></div>";

    #[test]
    fn utf8_entities_text_html_and_attributes_are_real() {
        assert_eq!(
            call("pdfh('<p>你好&nbsp;<b>&amp;世界</b><br>后</p><script>bad()</script>','p&&Text')")
                .unwrap(),
            Value::String("你好 &世界 后".into())
        );
        assert_eq!(
            call("pdfh('<p><b>中&amp;文</b></p>','p&&Html')").unwrap(),
            Value::String("<b>中&amp;文</b>".into())
        );
        assert_eq!(
            call("pdfh('<a title=\"中文 &amp; x\"></a>','a&&TITLE')").unwrap(),
            Value::String("中文 & x".into())
        );
        assert_eq!(
            call("pdfa('<P>A<P>B','p')").unwrap(),
            serde_json::json!(["<p>A</p>", "<p>B</p>"])
        );
        assert_eq!(
            call("pdfh('<title>题</title><p>文</p>','Text')").unwrap(),
            Value::String("题 文".into())
        );
        let html = call("pdfh('<p>x</p>','body&&Html')").unwrap();
        assert!(html
            .as_str()
            .unwrap()
            .contains("<html><head></head><body><p>x</p></body></html>"));
    }
    #[test]
    fn hiker_default_first_and_legacy_indexes() {
        assert_eq!(
            call(&format!("pdfh({},'.group&&a&&Text')", js(LIST))).unwrap(),
            serde_json::json!("一 集")
        );
        assert_eq!(
            call(&format!("pdfa({},'.group&&a')", js(LIST)))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            call(&format!("pdfa({},'.group a')", js(LIST)))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
        for (rule, expected) in [
            ("a:eq(-1)", "三"),
            ("a:eq(-2)", "二"),
            ("a:first", "一 集"),
            ("a:last", "三"),
            ("a:lt(2):last", "二"),
            ("a:gt(0):first", "二"),
            ("a:lt(-1):last", "二"),
            ("a:eq(-99)", ""),
        ] {
            assert_eq!(
                call(&format!(
                    "pdfh({},{})",
                    js(LIST),
                    js(&format!("{rule}&&Text"))
                ))
                .unwrap(),
                serde_json::json!(expected),
                "{rule}"
            );
        }
        assert_eq!(
            call(&format!("pdfh({},'.group:eq(1) > a&&Text')", js(LIST))).unwrap(),
            serde_json::json!("三")
        );
        assert_eq!(
            call("pdfh('<i>A</i><i>B</i><i>C</i>','i:eq(0) + i&&Text')").unwrap(),
            serde_json::json!("B")
        );
        assert_eq!(
            call("pdfh('<a id=x>A</a><a id=x>B</a>','#x&&Text')").unwrap(),
            serde_json::json!("A B")
        );
    }
    #[test]
    fn exclusions_do_not_mutate_a_shared_document() {
        assert_eq!(call("(()=>{const h='<div>A<span>X</span><b>B</b></div>';return [pdfh(h,'div--span&&Text'),pdfh(h,'div&&Text'),pdfh(h,'div--span--b&&Html'),pdfa(h,'div--span')];})()").unwrap(), serde_json::json!(["AB", "AXB", "A", ["<div>A<b>B</b></div>"]]));
        assert_eq!(
            call("pdfh('<div>A<span>X</span></div><div>B<span>Y</span></div>','div--span:eq(-1)&&Text')").unwrap(),
            serde_json::json!("B")
        );
        assert_eq!(
            call("pdfh('<div>A<span>X</span></div><div>B<span>Y</span></div>','div:eq(-1)--span&&Text')").unwrap(),
            serde_json::json!("B")
        );
        assert_eq!(
            call("pdfa('<div><span>x</span></div>','div--span&&span')").unwrap(),
            serde_json::json!([])
        );
        assert_eq!(
            call("pdfh('<a data-x=\"a && b--c\">ok</a>','a[data-x=\"a && b--c\"]&&Text')").unwrap(),
            serde_json::json!("ok")
        );
    }
    #[test]
    fn style_url_relative_resolution_and_special_protocols() {
        assert_eq!(call("pd('<i style=\"background: URL( &quot;../中.png&quot; )\"></i>','i&&style','https://site.test/dir/page')").unwrap(), serde_json::json!("https://site.test/%E4%B8%AD.png"));
        assert_eq!(
            call("pd('<a href=\"//cdn.test/x\"></a>','a&&href','https://site.test/path')").unwrap(),
            serde_json::json!("https://cdn.test/x")
        );
        for value in [
            "magnet:?xt=urn:x",
            "THUNDER://abc",
            "ftp://x/a",
            "ws://x/a",
            "data:text/plain,hi",
            "javascript:play(1)",
        ] {
            assert_eq!(
                call(&format!(
                    "pd({},'a&&href','https://site.test/p')",
                    js(&format!("<a href='{value}'></a>"))
                ))
                .unwrap(),
                serde_json::json!(value)
            );
        }
        assert_eq!(
            call("joinUrl('https://a.test/dir/p?q=old#x','?q=new')").unwrap(),
            serde_json::json!("https://a.test/dir/p?q=new")
        );
        assert_eq!(
            call("joinUrl('','../x')").unwrap(),
            serde_json::json!("../x")
        );
        assert!(call("joinUrl('not a URL','../x')").is_err());
    }
    #[test]
    fn pdfla_returns_trimmed_text_dollar_url_rows() {
        assert_eq!(
            call(&format!(
                "pdfla({},'.group&&a','a&&Text','a&&href','https://s.test/dir/page')",
                js(LIST)
            ))
            .unwrap(),
            serde_json::json!([
                "一 集$https://s.test/%E4%B8%80.mp4",
                "二$https://s.test/dir/two"
            ])
        );
    }
    #[test]
    fn real_css_and_explicit_unsupported_selectors() {
        assert_eq!(call("pdfh('<ul><li>A</li><li class=x>B</li></ul>','ul > li:nth-child(2):not(.no)&&Text')").unwrap(), serde_json::json!("B"));
        for rule in [
            "p:contains(x)&&Text",
            "p:matches(x)&&Text",
            "p:is(.ok,:contains(x))&&Text",
            "p:is(p,???)&&Text",
            "p:where(p,)&&Text",
            "p[x~=regex]&&Text",
            "p:eq(no)&&Text",
            "p:eq(0).x&&Text",
            "p:eq(0),a&&Text",
            "p[&&Text",
            "p:foo&&Text",
        ] {
            assert!(
                call(&format!("pdfh('<p>x</p>',{})", js(rule))).is_err(),
                "{rule}"
            );
        }
        assert!(call("pdfla('','no-match','p:foo&&Text','a&&href','')").is_err());
        assert!(call("pdfh(123,'p&&Text')").is_err());
        assert!(call("pd('<p>x</p>','p&&Text')").is_err());
    }
    #[test]
    fn bounded_inputs_depth_nodes_and_overlapping_output() {
        let large = "x".repeat(MAX_DOM_HTML_BYTES + 1);
        assert!(call(&format!("pdfh({},'Text')", js(&large))).is_err());
        let deep = format!(
            "{}x{}",
            "<div>".repeat(MAX_DOM_DEPTH + 1),
            "</div>".repeat(MAX_DOM_DEPTH + 1)
        );
        assert!(call(&format!("pdfh({},'Text')", js(&deep))).is_err());
        let many = "<i></i>".repeat(MAX_DOM_NODES + 1);
        assert!(call(&format!("pdfa({},'i')", js(&many))).is_err());
        let overlap = format!(
            "{}{}{}",
            "<div>".repeat(100),
            "x".repeat(20_000),
            "</div>".repeat(100)
        );
        assert!(call(&format!("pdfa({},'div')", js(&overlap))).is_err());
        let rule = format!(
            "{}p{}&&Text",
            ":not(".repeat(MAX_DOM_RULE_DEPTH + 1),
            ")".repeat(MAX_DOM_RULE_DEPTH + 1)
        );
        assert!(call(&format!("pdfh('<p>x</p>',{})", js(&rule))).is_err());
    }
    struct CapturingHost(std::sync::Mutex<Option<QuickJsHostContext>>);
    impl QuickJsHost for CapturingHost {
        fn req(&self, context: &QuickJsHostContext, _: &str, _: &Value) -> Result<Value> {
            *self.0.lock().unwrap() = Some(context.clone());
            Ok(Value::Null)
        }
    }
    #[test]
    fn cancellation_and_deadlines_stop_native_dom_work() {
        let capture = Arc::new(CapturingHost(std::sync::Mutex::new(None)));
        let mut engine = QuickJsForeground::new(capture.clone()).unwrap();
        engine
            .load(
                "budget",
                QuickJsSource::es_module("b.js", "export default {home(){return req('capture')}}"),
                CancellationToken::new(),
            )
            .unwrap();
        engine
            .call(
                "budget",
                QuickJsMethod::Home { filter: false },
                CancellationToken::new(),
            )
            .unwrap();
        let mut context = capture.0.lock().unwrap().clone().unwrap();
        context.deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        context.cancellation = CancellationToken::new();
        let host = DomHost::new(UnsupportedQuickJsHost);
        let args = [serde_json::json!("<p>x</p>"), serde_json::json!("p&&Text")];
        let mut expired = context.clone();
        expired.deadline = std::time::Instant::now();
        assert_eq!(
            host.parse(&expired, "pdfh", &args),
            Err(QuickJsHostError::Timeout)
        );
        let mut cancelled = context.clone();
        cancelled.cancellation = CancellationToken::new();
        cancelled.cancellation.cancel();
        assert_eq!(
            host.parse(&cancelled, "pdfh", &args),
            Err(QuickJsHostError::Cancelled)
        );

        let html = format!(
            "{}{}{}",
            "<div>".repeat(100),
            "<i>x</i>".repeat(8000),
            "</div>".repeat(100)
        );
        let args = [serde_json::json!(html), serde_json::json!("i")];
        let cancellation = context.cancellation.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1));
            cancellation.cancel();
        });
        let start = std::time::Instant::now();
        assert_eq!(
            host.parse(&context, "pdfa", &args),
            Err(QuickJsHostError::Cancelled)
        );
        thread.join().unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        context.cancellation = CancellationToken::new();
        context.deadline = std::time::Instant::now() + std::time::Duration::from_millis(1);
        assert_eq!(
            host.parse(&context, "pdfa", &args),
            Err(QuickJsHostError::Timeout)
        );
    }

    struct DelegatingHost;
    impl QuickJsHost for DelegatingHost {
        fn req(&self, _: &QuickJsHostContext, _: &str, _: &Value) -> Result<Value> {
            Ok(serde_json::json!("req"))
        }
        fn crypto(&self, _: &QuickJsHostContext, _: &str, _: &[Value]) -> Result<Value> {
            Ok(serde_json::json!("crypto"))
        }
        fn other(&self, _: &QuickJsHostContext, _: &str, _: &[Value]) -> Result<Value> {
            Ok(serde_json::json!("other"))
        }
        fn parse(&self, _: &QuickJsHostContext, _: &str, _: &[Value]) -> Result<Value> {
            Ok(serde_json::json!("parse"))
        }
    }
    #[test]
    fn decorator_delegates_other_capabilities() {
        let mut engine = QuickJsForeground::new(Arc::new(DomHost::new(DelegatingHost))).unwrap();
        engine.load("delegate", QuickJsSource::es_module("d.js", "export default {home(){return [req('x'),aesX(),local.get(),pdfh('<p>x</p>','p&&Text')]}}"), CancellationToken::new()).unwrap();
        assert_eq!(
            engine
                .call(
                    "delegate",
                    QuickJsMethod::Home { filter: false },
                    CancellationToken::new()
                )
                .unwrap(),
            QuickJsOutput::Json(serde_json::json!(["req", "crypto", "other", "x"]))
        );
    }
}
