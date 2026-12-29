//! FastNav — compact element snapshots + batched, safety-gated action plans.
//!
//! Zero dependencies. Reads HTML text (local file or string), never drives a
//! browser, never touches the network. See ARCHITECTURE.md for the design and
//! README.md for usage.
//!
//! Core idea (Skyvern-style): instead of feeding an AI a screenshot or the
//! full DOM, feed it a tiny indexed list of actionable elements
//! (@e1, @e2, ...), then batch its chosen actions into one validated plan.
//!
//! This is a Rust rewrite of the original stdlib-only Python implementation,
//! with the same features, output formats, signatures and safety gate.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const INTERACTIVE_TAGS: [&str; 6] = ["a", "button", "input", "select", "textarea", "form"];
pub const HEADING_TAGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];
pub const KEPT_ATTRS: [&str; 6] = ["href", "type", "name", "placeholder", "aria-label", "id"];
const VOID_TAGS: [&str; 13] = [
    "input", "br", "img", "hr", "meta", "link", "area", "base", "col", "embed", "source", "track",
    "wbr",
];
const SKIP_CONTENT_TAGS: [&str; 5] = ["script", "style", "noscript", "svg", "template"];
pub const TEXT_LIMIT: usize = 80;
pub const HREF_LIMIT: usize = 120;

fn is_kept_tag(tag: &str) -> bool {
    INTERACTIVE_TAGS.contains(&tag) || HEADING_TAGS.contains(&tag)
}

pub fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(text: &str, limit: usize) -> String {
    let text = norm(text);
    if text.chars().count() <= limit {
        text
    } else {
        let cut: String = text.chars().take(limit.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn css_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Validation / usage error (Python ValueError).
    Value(String),
    /// Safety-gate refusal (Python SafetyError).
    Safety(String),
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Value(m) | Error::Safety(m) | Error::Io(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e.to_string())
    }
}
pub type Result<T> = std::result::Result<T, Error>;

fn value_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Value(msg.into()))
}

// ---------------------------------------------------------------------------
// Minimal JSON value (parser + serializer, Python json-compatible output)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Raw number token, preserved so 300 stays 300 and 300.0 stays 300.0.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn int(n: i64) -> Json {
        Json::Number(n.to_string())
    }
    pub fn float(x: f64) -> Json {
        Json::Number(fmt_float(x))
    }
    pub fn str(s: impl Into<String>) -> Json {
        Json::String(s.into())
    }
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(raw) => raw.parse().ok(),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Json::Object(_))
    }
    fn set(&mut self, key: &str, value: Json) {
        if let Json::Object(pairs) = self {
            if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value;
                return;
            }
            pairs.push((key.to_string(), value));
        }
    }
    pub fn to_string_pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0, true);
        out
    }
    pub fn to_string_compact(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0, false);
        out
    }
    fn write(&self, out: &mut String, indent: usize, pretty: bool) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(raw) => out.push_str(raw),
            Json::String(s) => out.push_str(&json_escape(s)),
            Json::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(indent + 1));
                    }
                    item.write(out, indent + 1, pretty);
                }
                if pretty {
                    out.push('\n');
                    out.push_str(&"  ".repeat(indent));
                }
                out.push(']');
            }
            Json::Object(pairs) => {
                if pairs.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(indent + 1));
                    }
                    out.push_str(&json_escape(k));
                    out.push_str(if pretty { ": " } else { ":" });
                    v.write(out, indent + 1, pretty);
                }
                if pretty {
                    out.push('\n');
                    out.push_str(&"  ".repeat(indent));
                }
                out.push('}');
            }
        }
    }
}

fn fmt_float(x: f64) -> String {
    if x == x.trunc() && x.is_finite() && x.abs() < 1e15 {
        format!("{x:.1}")
    } else {
        let s = format!("{x}");
        s
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn parse_json(text: &str) -> Result<Json> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = JsonParser { chars, pos: 0 };
    p.skip_ws();
    let v = p.value()?;
    p.skip_ws();
    if p.pos != p.chars.len() {
        return value_err("trailing characters after JSON value");
    }
    Ok(v)
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}
impl JsonParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }
    fn expect(&mut self, c: char) -> Result<()> {
        if self.peek() == Some(c) {
            self.pos += 1;
            Ok(())
        } else {
            value_err(format!("expected {c:?} in JSON"))
        }
    }
    fn value(&mut self) -> Result<Json> {
        match self.peek() {
            Some('{') => {
                self.pos += 1;
                let mut pairs = Vec::new();
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                loop {
                    self.skip_ws();
                    let key = match self.value()? {
                        Json::String(s) => s,
                        _ => return value_err("object key must be a string"),
                    };
                    self.skip_ws();
                    self.expect(':')?;
                    self.skip_ws();
                    let v = self.value()?;
                    pairs.push((key, v));
                    self.skip_ws();
                    match self.peek() {
                        Some(',') => self.pos += 1,
                        Some('}') => {
                            self.pos += 1;
                            return Ok(Json::Object(pairs));
                        }
                        _ => return value_err("expected ',' or '}' in JSON object"),
                    }
                }
            }
            Some('[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    self.skip_ws();
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek() {
                        Some(',') => self.pos += 1,
                        Some(']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return value_err("expected ',' or ']' in JSON array"),
                    }
                }
            }
            Some('"') => Ok(Json::String(self.string()?)),
            Some('t') => self.literal("true", Json::Bool(true)),
            Some('f') => self.literal("false", Json::Bool(false)),
            Some('n') => self.literal("null", Json::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            _ => value_err("unexpected character in JSON"),
        }
    }
    fn literal(&mut self, word: &str, v: Json) -> Result<Json> {
        for c in word.chars() {
            self.expect(c)?;
        }
        Ok(v)
    }
    fn number(&mut self) -> Result<Json> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        if raw.parse::<f64>().is_err() {
            return value_err(format!("invalid JSON number {raw:?}"));
        }
        Ok(Json::Number(raw))
    }
    fn hex4(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let c = self
                .peek()
                .ok_or_else(|| Error::Value("bad \\u escape".into()))?;
            let d = c
                .to_digit(16)
                .ok_or_else(|| Error::Value("bad \\u escape".into()))?;
            v = v * 16 + d;
            self.pos += 1;
        }
        Ok(v)
    }
    fn string(&mut self) -> Result<String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let c = self
                .peek()
                .ok_or_else(|| Error::Value("unterminated JSON string".into()))?;
            self.pos += 1;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let e = self
                        .peek()
                        .ok_or_else(|| Error::Value("bad JSON escape".into()))?;
                    self.pos += 1;
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{08}'),
                        'f' => out.push('\u{0c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hi = self.hex4()?;
                            if (0xD800..0xDC00).contains(&hi)
                                && self.peek() == Some('\\')
                                && self.chars.get(self.pos + 1) == Some(&'u')
                            {
                                self.pos += 2;
                                let lo = self.hex4()?;
                                let cp = 0x10000
                                    + ((hi - 0xD800) << 10)
                                    + (lo.wrapping_sub(0xDC00) & 0x3FF);
                                out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                            } else {
                                out.push(char::from_u32(hi).unwrap_or('\u{fffd}'));
                            }
                        }
                        _ => return value_err("bad JSON escape"),
                    }
                }
                c => out.push(c),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SHA-256 (signatures must match the Python version byte-for-byte)
// ---------------------------------------------------------------------------

const SHA_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

// ---------------------------------------------------------------------------
// Snapshot model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub ref_: String, // "@e7"
    pub tag: String,
    pub text: String,
    pub attrs: Vec<(String, String)>,
    pub selector: String,
    pub signature: String,
}

impl Element {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    /// Human/model-facing label: visible text, else placeholder/aria/name.
    pub fn label(&self) -> &str {
        if !self.text.is_empty() {
            &self.text
        } else if let Some(v) = self.attr("aria-label") {
            v
        } else if let Some(v) = self.attr("placeholder") {
            v
        } else if let Some(v) = self.attr("name") {
            v
        } else {
            ""
        }
    }
    pub fn render(&self) -> String {
        let mut parts = vec![self.ref_.clone(), format!("[{}]", self.tag)];
        let label = self.label().to_string();
        if !label.is_empty() {
            parts.push(json_escape(&truncate(&label, TEXT_LIMIT)));
        }
        for key in ["href", "type", "name", "placeholder", "aria-label"] {
            if let Some(val) = self.attr(key) {
                if (key == "placeholder" || key == "aria-label") && val == label {
                    continue;
                }
                let val = if key == "href" {
                    truncate(val, HREF_LIMIT)
                } else {
                    val.to_string()
                };
                parts.push(format!("{key}={}", json_escape(&val)));
            }
        }
        parts.join(" ")
    }
    pub fn to_json(&self) -> Json {
        Json::Object(vec![
            ("ref".into(), Json::str(self.ref_.clone())),
            ("tag".into(), Json::str(self.tag.clone())),
            ("text".into(), Json::str(self.text.clone())),
            (
                "attrs".into(),
                Json::Object(
                    self.attrs
                        .iter()
                        .map(|(k, v)| (k.clone(), Json::str(v.clone())))
                        .collect(),
                ),
            ),
            ("selector".into(), Json::str(self.selector.clone())),
            ("signature".into(), Json::str(self.signature.clone())),
        ])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub raw_bytes: usize,
    pub snapshot_bytes: usize,
    pub snapshot_chars: usize,
    pub compression_pct: f64,
    pub size_ratio: f64,
    pub est_tokens_raw: usize,
    pub est_tokens_snapshot: usize,
    pub elements: usize,
    pub duplicates_removed: usize,
    pub hidden_skipped: usize,
}

impl Stats {
    pub fn to_json(&self) -> Json {
        Json::Object(vec![
            ("raw_bytes".into(), Json::int(self.raw_bytes as i64)),
            (
                "snapshot_bytes".into(),
                Json::int(self.snapshot_bytes as i64),
            ),
            (
                "snapshot_chars".into(),
                Json::int(self.snapshot_chars as i64),
            ),
            ("compression_pct".into(), Json::float(self.compression_pct)),
            ("size_ratio".into(), Json::float(self.size_ratio)),
            (
                "est_tokens_raw".into(),
                Json::int(self.est_tokens_raw as i64),
            ),
            (
                "est_tokens_snapshot".into(),
                Json::int(self.est_tokens_snapshot as i64),
            ),
            ("elements".into(), Json::int(self.elements as i64)),
            (
                "duplicates_removed".into(),
                Json::int(self.duplicates_removed as i64),
            ),
            (
                "hidden_skipped".into(),
                Json::int(self.hidden_skipped as i64),
            ),
        ])
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub elements: Vec<Element>,
    pub title: String,
    pub raw_bytes: usize,
    pub duplicates_removed: usize,
    pub hidden_skipped: usize,
}

impl Snapshot {
    pub fn render(&self) -> String {
        let mut lines = Vec::new();
        if !self.title.is_empty() {
            lines.push(format!("# {}", truncate(&self.title, 120)));
        }
        lines.extend(self.elements.iter().map(|el| el.render()));
        lines.join("\n")
    }
    pub fn by_ref(&self, ref_: &str) -> Option<&Element> {
        self.elements.iter().find(|el| el.ref_ == ref_)
    }
    /// Exact label match first, then substring. Case-insensitive.
    pub fn find_by_text(&self, text: &str) -> Vec<&Element> {
        let needle = norm(text).to_lowercase();
        let exact: Vec<&Element> = self
            .elements
            .iter()
            .filter(|el| el.label().to_lowercase() == needle)
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        self.elements
            .iter()
            .filter(|el| el.label().to_lowercase().contains(&needle))
            .collect()
    }
    pub fn stats(&self) -> Stats {
        let rendered = self.render();
        let snap_bytes = rendered.len();
        let raw = self.raw_bytes;
        let saved = raw as f64 - snap_bytes as f64;
        Stats {
            raw_bytes: raw,
            snapshot_bytes: snap_bytes,
            snapshot_chars: rendered.chars().count(),
            compression_pct: if raw > 0 {
                round2(100.0 * saved / raw as f64)
            } else {
                0.0
            },
            size_ratio: if snap_bytes > 0 {
                round2(raw as f64 / snap_bytes as f64)
            } else {
                0.0
            },
            est_tokens_raw: raw.div_ceil(4),
            est_tokens_snapshot: rendered.chars().count().div_ceil(4),
            elements: self.elements.len(),
            duplicates_removed: self.duplicates_removed,
            hidden_skipped: self.hidden_skipped,
        }
    }
    pub fn to_json(&self) -> Json {
        Json::Object(vec![
            ("title".into(), Json::str(self.title.clone())),
            ("stats".into(), self.stats().to_json()),
            (
                "elements".into(),
                Json::Array(self.elements.iter().map(|el| el.to_json()).collect()),
            ),
        ])
    }
}

// ---------------------------------------------------------------------------
// HTML entity decoding (html.parser convert_charrefs equivalent, common set)
// ---------------------------------------------------------------------------

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        // entity is &...; within a short window
        let semi = tail[..tail.len().min(12)].find(';');
        let decoded = semi.and_then(|end| {
            let body = &tail[1..end];
            let ch = if let Some(num) = body.strip_prefix('#') {
                let cp = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    num.parse::<u32>().ok()
                }?;
                char::from_u32(cp)?
            } else {
                match body {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    "nbsp" => '\u{a0}',
                    "copy" => '©',
                    "reg" => '®',
                    "trade" => '™',
                    "hellip" => '…',
                    "mdash" => '—',
                    "ndash" => '–',
                    "lsquo" => '‘',
                    "rsquo" => '’',
                    "ldquo" => '“',
                    "rdquo" => '”',
                    "laquo" => '«',
                    "raquo" => '»',
                    "middot" => '·',
                    "bull" => '•',
                    "deg" => '°',
                    "plusmn" => '±',
                    "times" => '×',
                    "divide" => '÷',
                    "euro" => '€',
                    "pound" => '£',
                    "yen" => '¥',
                    "cent" => '¢',
                    "sect" => '§',
                    "para" => '¶',
                    _ => return None,
                }
            };
            Some((ch, end + 1))
        });
        match decoded {
            Some((ch, consumed)) => {
                out.push(ch);
                rest = &tail[consumed..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    text_parts: Vec<String>,
    nth_of_type: usize,
    order: usize,
}

struct Parser {
    title_parts: Vec<String>,
    in_title: bool,
    skip_depth: usize,
    stack: Vec<Node>,
    found: Vec<Node>,
    tag_counts: [usize; 12],
    hidden_skipped: usize,
}

impl Parser {
    fn new() -> Self {
        Parser {
            title_parts: Vec::new(),
            in_title: false,
            skip_depth: 0,
            stack: Vec::new(),
            found: Vec::new(),
            tag_counts: [0; 12],
            hidden_skipped: 0,
        }
    }
    fn is_hidden(tag: &str, attrs: &[(String, String)]) -> bool {
        let get = |k: &str| {
            attrs
                .iter()
                .rev()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.as_str())
        };
        if get("hidden").is_some() {
            return true;
        }
        if get("aria-hidden").map(|v| v.to_lowercase()).as_deref() == Some("true") {
            return true;
        }
        if tag == "input" && get("type").map(|v| v.to_lowercase()).as_deref() == Some("hidden") {
            return true;
        }
        let style: String = get("style")
            .map(|v| {
                v.to_lowercase()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect()
            })
            .unwrap_or_default();
        style.contains("display:none") || style.contains("visibility:hidden")
    }
    fn finish(&mut self, mut node: Node) {
        let text = truncate(&node.text_parts.join(" "), TEXT_LIMIT);
        node.text_parts = vec![text];
        self.found.push(node);
    }
    fn start_tag(
        &mut self,
        tag: &str,
        attrs_list: Vec<(String, Option<String>)>,
        self_closing: bool,
    ) {
        // last duplicate wins, like a dict; linear lookup beats a HashMap
        // for the handful of attributes a tag carries
        let attrs: Vec<(String, String)> = attrs_list
            .into_iter()
            .map(|(k, v)| (k.to_lowercase(), v.unwrap_or_default()))
            .collect();
        let get_attr = |k: &str| {
            attrs
                .iter()
                .rev()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.as_str())
        };
        if tag == "title" {
            self.in_title = true;
            if self_closing {
                self.in_title = false;
            }
            return;
        }
        if SKIP_CONTENT_TAGS.contains(&tag) {
            if !self_closing {
                self.skip_depth += 1;
            }
            return;
        }
        if self.skip_depth > 0 {
            return;
        }
        if !is_kept_tag(tag) {
            return;
        }
        if Self::is_hidden(tag, &attrs) {
            self.hidden_skipped += 1;
            return;
        }
        let tag_idx = INTERACTIVE_TAGS
            .iter()
            .chain(HEADING_TAGS.iter())
            .position(|t| *t == tag)
            .unwrap_or(0);
        self.tag_counts[tag_idx] += 1;
        let nth = self.tag_counts[tag_idx];
        let kept: Vec<(String, String)> = KEPT_ATTRS
            .iter()
            .filter_map(|k| match get_attr(k) {
                Some(v) if !v.is_empty() => Some((k.to_string(), norm(v))),
                _ => None,
            })
            .collect();
        let mut node = Node {
            tag: tag.to_string(),
            attrs: kept,
            text_parts: Vec::new(),
            nth_of_type: nth,
            order: self.found.len() + self.stack.len(),
        };
        if tag == "input" {
            if let Some(value) = get_attr("value") {
                let ty = get_attr("type")
                    .map(|v| v.to_lowercase())
                    .unwrap_or_default();
                if !value.is_empty() && ["submit", "button", "reset"].contains(&ty.as_str()) {
                    node.text_parts.push(value.to_string());
                }
            }
        }
        if VOID_TAGS.contains(&tag) || self_closing {
            self.finish(node);
        } else {
            self.stack.push(node);
        }
    }
    fn end_tag(&mut self, tag: &str) {
        if tag == "title" {
            self.in_title = false;
            return;
        }
        if SKIP_CONTENT_TAGS.contains(&tag) {
            self.skip_depth = self.skip_depth.saturating_sub(1);
            return;
        }
        if let Some(i) = self.stack.iter().rposition(|n| n.tag == tag) {
            while self.stack.len() > i {
                let node = self.stack.pop().unwrap();
                self.finish(node);
            }
        }
    }
    fn data(&mut self, data: &str) {
        if self.in_title {
            self.title_parts.push(data.to_string());
            return;
        }
        if self.skip_depth > 0 || data.trim().is_empty() {
            return;
        }
        for node in self.stack.iter_mut() {
            node.text_parts.push(data.to_string());
        }
    }
    fn close(&mut self) {
        while let Some(node) = self.stack.pop() {
            self.finish(node);
        }
    }
}

/// Parse attributes inside a tag body (after the tag name).
fn parse_attrs(body: &str) -> Vec<(String, Option<String>)> {
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == '/') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '=' && chars[i] != '/' {
            i += 1;
        }
        if start == i {
            i += 1;
            continue;
        }
        let name: String = chars[start..i].iter().collect();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut value = None;
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let quote = chars[i];
                i += 1;
                let vstart = i;
                while i < chars.len() && chars[i] != quote {
                    i += 1;
                }
                value = Some(decode_entities(
                    &chars[vstart..i].iter().collect::<String>(),
                ));
                if i < chars.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < chars.len() && !chars[i].is_whitespace() {
                    i += 1;
                }
                value = Some(decode_entities(
                    &chars[vstart..i].iter().collect::<String>(),
                ));
            }
        }
        out.push((name, value));
    }
    out
}

/// Byte offset of `</name` (case-insensitive) at or after `from`.
fn find_close_tag(bytes: &[u8], from: usize, name: &str) -> Option<usize> {
    let name = name.as_bytes();
    let mut i = from;
    while i + 2 + name.len() <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + name.len()].eq_ignore_ascii_case(name)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn feed(parser: &mut Parser, html: &str) {
    let bytes = html.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            // comment
            if html[pos..].starts_with("<!--") {
                match html[pos + 4..].find("-->") {
                    Some(end) => pos += 4 + end + 3,
                    None => break,
                }
                continue;
            }
            // doctype / processing instruction / declaration
            if html[pos..].starts_with("<!") || html[pos..].starts_with("<?") {
                match html[pos..].find('>') {
                    Some(end) => pos += end + 1,
                    None => break,
                }
                continue;
            }
            // find end of tag, respecting quoted attribute values
            let mut i = pos + 1;
            let mut quote: Option<u8> = None;
            while i < bytes.len() {
                match quote {
                    Some(q) => {
                        if bytes[i] == q {
                            quote = None;
                        }
                    }
                    None => match bytes[i] {
                        b'"' | b'\'' => quote = Some(bytes[i]),
                        b'>' => break,
                        _ => {}
                    },
                }
                i += 1;
            }
            if i >= bytes.len() {
                // unterminated tag: treat rest as data
                parser.data(&decode_entities(&html[pos..]));
                break;
            }
            let inner = &html[pos + 1..i];
            pos = i + 1;
            let inner_trim = inner.trim();
            if let Some(end_name) = inner_trim.strip_prefix('/') {
                let name: String = end_name
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect::<String>()
                    .to_lowercase();
                if !name.is_empty() {
                    parser.end_tag(&name);
                }
                continue;
            }
            let self_closing = inner_trim.ends_with('/');
            let name_end = inner_trim
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(inner_trim.len());
            let name = inner_trim[..name_end].to_lowercase();
            if name.is_empty()
                || !name
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_alphabetic())
                    .unwrap_or(false)
            {
                parser.data(&decode_entities(&format!("<{inner}>")));
                continue;
            }
            let attrs = parse_attrs(&inner_trim[name_end..]);
            let raw_text = (name == "script" || name == "style") && !self_closing;
            parser.start_tag(&name, attrs, self_closing);
            if raw_text {
                // script/style are CDATA in html.parser: skip to close tag
                match find_close_tag(bytes, pos, &name) {
                    Some(off) => pos = off,
                    None => pos = bytes.len(),
                }
            }
        } else {
            let next = html[pos..]
                .find('<')
                .map(|o| pos + o)
                .unwrap_or(bytes.len());
            parser.data(&decode_entities(&html[pos..next]));
            pos = next;
        }
    }
}

fn selector_for(node: &Node) -> String {
    let get = |k: &str| {
        node.attrs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.as_str())
    };
    if let Some(id) = get("id") {
        if !id.is_empty() {
            return format!("#{id}");
        }
    }
    if let Some(name) = get("name") {
        if !name.is_empty() {
            return format!("{}[name=\"{}\"]", node.tag, css_escape(name));
        }
    }
    if node.tag == "a" {
        if let Some(href) = get("href") {
            if !href.is_empty() && href.chars().count() <= 80 {
                return format!("a[href=\"{}\"]", css_escape(href));
            }
        }
    }
    format!("{}:nth-of-type({})", node.tag, node.nth_of_type)
}

fn signature_for(tag: &str, text: &str, attrs: &[(String, String)]) -> String {
    let sorted: BTreeMap<&str, &str> = attrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut parts = vec![tag.to_string(), text.to_lowercase()];
    for (k, v) in sorted {
        parts.push(format!("{k}={v}"));
    }
    sha256_hex(parts.join("|").as_bytes())[..16].to_string()
}

/// Parse HTML into a compact indexed Snapshot.
/// `max_elements` caps the snapshot (document order) for very dense pages;
/// stats still report the full raw size, so compression stays honest.
pub fn parse_html(html: &str, max_elements: Option<usize>) -> Snapshot {
    parse_html_bytes(html.as_bytes(), max_elements)
}

pub fn parse_html_bytes(html: &[u8], max_elements: Option<usize>) -> Snapshot {
    let raw_bytes = html.len();
    let text = String::from_utf8_lossy(html);
    let mut parser = Parser::new();
    feed(&mut parser, &text);
    parser.close();

    let mut nodes = parser.found;
    nodes.sort_by_key(|n| n.order);
    let mut snap = Snapshot {
        title: norm(&parser.title_parts.join(" ")),
        raw_bytes,
        hidden_skipped: parser.hidden_skipped,
        ..Default::default()
    };
    let mut seen: HashSet<String> = HashSet::new();
    for mut node in nodes {
        let text = if node.text_parts.is_empty() {
            String::new()
        } else {
            node.text_parts.remove(0)
        };
        let get = |k: &str| {
            node.attrs
                .iter()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let dedupe_key = format!(
            "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
            node.tag,
            text.to_lowercase(),
            get("href"),
            get("name"),
            get("type"),
            get("placeholder"),
            get("aria-label"),
            get("id")
        );
        if !seen.insert(dedupe_key) {
            snap.duplicates_removed += 1;
            continue;
        }
        let selector = selector_for(&node);
        let signature = signature_for(&node.tag, &text, &node.attrs);
        snap.elements.push(Element {
            ref_: format!("@e{}", snap.elements.len() + 1),
            tag: node.tag,
            text,
            attrs: node.attrs,
            selector,
            signature,
        });
        if let Some(max) = max_elements {
            if max > 0 && snap.elements.len() >= max {
                break;
            }
        }
    }
    snap
}

// ---------------------------------------------------------------------------
// Selector cache
// ---------------------------------------------------------------------------

/// JSON cache: signature -> {ref, selector, tag, text, seen}.
/// Refs (@e7) are per-snapshot and can renumber; signatures survive that.
pub struct SelectorCache {
    pub path: Option<PathBuf>,
    pub entries: Vec<(String, Json)>, // signature -> entry object
}

fn load_cache_entries(path: &Option<PathBuf>) -> Vec<(String, Json)> {
    let Some(path) = path else { return Vec::new() };
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match parse_json(&text) {
        Ok(Json::Object(pairs)) => match pairs.iter().find(|(k, _)| k == "entries") {
            Some((_, Json::Object(entries))) => entries.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(), // corrupt cache = empty cache
    }
}

fn save_cache(path: &Option<PathBuf>, version: i64, entries: &[(String, Json)]) {
    let Some(path) = path else { return };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let data = Json::Object(vec![
        ("version".into(), Json::int(version)),
        ("entries".into(), Json::Object(entries.to_vec())),
    ]);
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    if fs::write(&tmp, data.to_string_pretty()).is_ok() {
        let _ = fs::rename(&tmp, path); // atomic: no half-written cache
    }
}

impl SelectorCache {
    pub fn new(path: Option<PathBuf>) -> Self {
        let entries = load_cache_entries(&path);
        SelectorCache { path, entries }
    }
    pub fn save(&self) {
        save_cache(&self.path, 1, &self.entries);
    }
    fn entry_mut(&mut self, signature: &str) -> Option<&mut Json> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == signature)
            .map(|(_, v)| v)
    }
    pub fn remember(&mut self, snapshot: &Snapshot, save: bool) -> usize {
        for el in &snapshot.elements {
            let seen = self
                .lookup_signature(&el.signature)
                .and_then(|e| e.get("seen"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as i64
                + 1;
            let entry = Json::Object(vec![
                ("ref".into(), Json::str(el.ref_.clone())),
                ("selector".into(), Json::str(el.selector.clone())),
                ("tag".into(), Json::str(el.tag.clone())),
                ("text".into(), Json::str(el.label())),
                ("seen".into(), Json::int(seen)),
            ]);
            match self.entry_mut(&el.signature) {
                Some(slot) => *slot = entry,
                None => self.entries.push((el.signature.clone(), entry)),
            }
        }
        if save {
            self.save();
        }
        snapshot.elements.len()
    }
    pub fn lookup_signature(&self, signature: &str) -> Option<&Json> {
        self.entries
            .iter()
            .find(|(k, _)| k == signature)
            .map(|(_, v)| v)
    }
    pub fn lookup_ref(&self, ref_: &str) -> Option<Json> {
        for (sig, entry) in &self.entries {
            if entry.get("ref").and_then(|v| v.as_str()) == Some(ref_) {
                let mut pairs = vec![("signature".to_string(), Json::str(sig.clone()))];
                if let Json::Object(fields) = entry {
                    pairs.extend(fields.clone());
                }
                return Some(Json::Object(pairs));
            }
        }
        None
    }
    pub fn invalidate(&mut self, ref_: Option<&str>, signature: Option<&str>, save: bool) -> bool {
        let key = match signature {
            Some(s) => Some(s.to_string()),
            None => ref_.and_then(|r| self.lookup_ref(r)).and_then(|hit| {
                hit.get("signature")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        };
        if let Some(key) = key {
            if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
                self.entries.remove(pos);
                if save {
                    self.save();
                }
                return true;
            }
        }
        false
    }
    /// Which snapshot elements are already known (reuse) vs new/changed.
    pub fn resolve(&self, snapshot: &Snapshot) -> ResolveResult {
        let (mut hits, mut misses) = (Vec::new(), Vec::new());
        for el in &snapshot.elements {
            let hit = self
                .lookup_signature(&el.signature)
                .and_then(|e| e.get("selector"))
                .and_then(|v| v.as_str())
                == Some(el.selector.as_str());
            if hit {
                hits.push(el.ref_.clone());
            } else {
                misses.push(el.ref_.clone());
            }
        }
        let hit_rate_pct =
            round2(100.0 * hits.len() as f64 / snapshot.elements.len().max(1) as f64);
        ResolveResult {
            hits,
            misses,
            hit_rate_pct,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolveResult {
    pub hits: Vec<String>,
    pub misses: Vec<String>,
    pub hit_rate_pct: f64,
}
impl ResolveResult {
    pub fn to_json(&self) -> Json {
        Json::Object(vec![
            (
                "hits".into(),
                Json::Array(self.hits.iter().map(|h| Json::str(h.clone())).collect()),
            ),
            (
                "misses".into(),
                Json::Array(self.misses.iter().map(|m| Json::str(m.clone())).collect()),
            ),
            ("hit_rate_pct".into(), Json::float(self.hit_rate_pct)),
        ])
    }
}

// ---------------------------------------------------------------------------
// Safety gate + action-plan batching
// ---------------------------------------------------------------------------

pub const ALLOWED_ACTIONS: [&str; 4] = ["click", "fill", "wait", "extract"];

// (phrases, reason). Word-boundary aware; "sign in" navigation is NOT
// blocked, signing a transaction/message is.
const DANGER: &[(&[&str], &str)] = &[
    (
        &[
            "pay",
            "payment",
            "checkout",
            "purchase",
            "buy now",
            "place order",
            "transfer",
            "send money",
            "card number",
            "credit card",
            "debit card",
            "cvv",
            "cvc",
        ],
        "payment",
    ),
    (
        &[
            "sign transaction",
            "sign message",
            "signing",
            "signature",
            "approve transaction",
            "confirm transaction",
        ],
        "signing",
    ),
    (
        &[
            "password",
            "passcode",
            "credential",
            "seed phrase",
            "mnemonic",
            "private key",
            "secret key",
            "recovery phrase",
            "otp",
            "2fa",
            "verification code",
            "one-time code",
            "one time code",
        ],
        "credential/secret",
    ),
];

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Find `phrase` in `text` (case-insensitive) with word boundaries at both
/// ends, like the Python regex \b(phrase)\b.
fn find_phrase(text: &str, phrase: &str) -> Option<String> {
    let hay: Vec<char> = text.chars().collect();
    let needle: Vec<char> = phrase.chars().collect();
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    for start in 0..=(hay.len() - needle.len()) {
        let matched = needle
            .iter()
            .enumerate()
            .all(|(j, nc)| hay[start + j].to_lowercase().eq(nc.to_lowercase()));
        if !matched {
            continue;
        }
        let before_ok = start == 0 || !is_word_char(hay[start - 1]);
        let end = start + needle.len();
        let after_ok = end >= hay.len() || !is_word_char(hay[end]);
        if before_ok && after_ok {
            return Some(hay[start..end].iter().collect());
        }
    }
    None
}

/// Raise a safety error if any text (or a password field) is dangerous.
pub fn check_safety(texts: &[&str], field_type: &str) -> Result<()> {
    if field_type.to_lowercase() == "password" {
        return Err(Error::Safety(
            "blocked: password field — credentials are typed by the human, never by a plan".into(),
        ));
    }
    for text in texts {
        if text.is_empty() {
            continue;
        }
        for (phrases, why) in DANGER {
            for phrase in *phrases {
                if let Some(found) = find_phrase(text, phrase) {
                    return Err(Error::Safety(format!(
                        "blocked: {why} action ({found:?} in {text:?}) — \
                         payment/signing/credential steps are human-only"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn resolve_target<'a>(
    intent: &Json,
    snapshot: Option<&'a Snapshot>,
) -> Result<Option<&'a Element>> {
    if let Some(ref_) = intent.get("ref").and_then(|v| v.as_str()) {
        let el = snapshot.and_then(|s| s.by_ref(ref_));
        if snapshot.is_some() && el.is_none() {
            return value_err(format!("unknown ref {ref_:?} in snapshot"));
        }
        return Ok(el);
    }
    if let Some(text) = intent.get("text").and_then(|v| v.as_str()) {
        let Some(snapshot) = snapshot else {
            return value_err("text target needs a snapshot to resolve against");
        };
        let matches = snapshot.find_by_text(text);
        if matches.is_empty() {
            return value_err(format!("no element matches text {text:?}"));
        }
        if matches.len() > 1 {
            let refs: Vec<&str> = matches.iter().map(|m| m.ref_.as_str()).collect();
            return value_err(format!(
                "ambiguous text {text:?} matches {}; use a ref",
                refs.join(", ")
            ));
        }
        return Ok(Some(matches[0]));
    }
    value_err("intent needs a 'ref' or 'text' target")
}

/// Validate intents and batch them into one plan (JSON object).
/// Intents: {"action": "click"|"fill"|"wait"|"extract", "ref": "@e7"} or
/// {"action": ..., "text": "Search"}; fill needs "value"; wait needs "ms"
/// (or "stable_ms"). Consecutive extract/wait steps share a batch;
/// click/fill are barriers. Any invalid or dangerous step fails the whole
/// plan — nothing partial is emitted.
pub fn build_plan(intents: &Json, snapshot: Option<&Snapshot>) -> Result<Json> {
    let Some(intents) = intents.as_array() else {
        return value_err("intents must be a non-empty list");
    };
    if intents.is_empty() {
        return value_err("intents must be a non-empty list");
    }
    let mut steps: Vec<Json> = Vec::new();
    let mut batch: i64 = 0;
    let mut prev_mutating = true;
    for (i, intent) in intents.iter().enumerate() {
        if !intent.is_object() {
            return value_err(format!("intent {i} is not an object"));
        }
        let action = intent
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        if !ALLOWED_ACTIONS.contains(&action.as_str()) {
            return value_err(format!(
                "intent {i}: action {action:?} not allowed (allowed: ['click', 'extract', 'fill', 'wait'])"
            ));
        }
        let mut step = Json::Object(vec![
            ("step".into(), Json::int(i as i64 + 1)),
            ("action".into(), Json::str(action.clone())),
        ]);
        if action == "wait" {
            let ms = intent.get("ms").or_else(|| intent.get("stable_ms"));
            let Some(ms_val) = ms.and_then(|v| v.as_f64()) else {
                return value_err(format!("intent {i}: wait needs non-negative 'ms'"));
            };
            if ms_val < 0.0 {
                return value_err(format!("intent {i}: wait needs non-negative 'ms'"));
            }
            step.set("ms", ms.unwrap().clone());
            step.set(
                "mode",
                Json::str(
                    if intent.get("stable_ms").is_some() && intent.get("ms").is_none() {
                        "stable"
                    } else if intent.get("stable_ms").is_some() {
                        "stable"
                    } else {
                        "fixed"
                    },
                ),
            );
        } else {
            let el = resolve_target(intent, snapshot)?;
            if let Some(el) = el {
                step.set("ref", Json::str(el.ref_.clone()));
                step.set("tag", Json::str(el.tag.clone()));
                step.set("label", Json::str(el.label()));
                step.set("selector", Json::str(el.selector.clone()));
                step.set("signature", Json::str(el.signature.clone()));
                check_safety(
                    &[
                        el.label(),
                        el.attr("name").unwrap_or(""),
                        el.attr("placeholder").unwrap_or(""),
                        el.attr("aria-label").unwrap_or(""),
                    ],
                    el.attr("type").unwrap_or(""),
                )?;
            } else {
                // ref-only, no snapshot: still gate on the ref text given
                step.set("ref", intent.get("ref").cloned().unwrap_or(Json::Null));
            }
            check_safety(
                &[
                    intent.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                    intent.get("label").and_then(|v| v.as_str()).unwrap_or(""),
                ],
                "",
            )?;
            if action == "fill" {
                let Some(value) = intent.get("value") else {
                    return value_err(format!("intent {i}: fill needs a 'value'"));
                };
                step.set("value", value.clone());
            }
        }
        let mutating = action == "click" || action == "fill";
        if mutating || prev_mutating {
            batch += 1;
        }
        step.set("batch", Json::int(batch));
        prev_mutating = mutating;
        steps.push(step);
    }
    let n = steps.len() as i64;
    Ok(Json::Object(vec![
        ("version".into(), Json::int(1)),
        ("steps".into(), Json::Array(steps)),
        (
            "summary".into(),
            Json::Object(vec![
                ("actions".into(), Json::int(n)),
                ("batches".into(), Json::int(batch)),
                ("naive_round_trips".into(), Json::int(n)),
                ("batched_round_trips".into(), Json::int(1)),
                ("round_trips_saved".into(), Json::int(n - 1)),
            ]),
        ),
    ]))
}

// ---------------------------------------------------------------------------
// Wait-for-stable (pure, testable)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct WaitResult {
    pub stable: bool,
    pub wait_ms: f64,
    pub timed_out: bool,
}

/// Decide if a page has stopped mutating. Timestamps are milliseconds on the
/// same clock. Stable once the last mutation is at least quiet_ms in the past.
pub fn wait_for_stable(
    mutation_timestamps: &[f64],
    now: f64,
    quiet_ms: f64,
    timeout_ms: f64,
) -> Result<WaitResult> {
    if quiet_ms < 0.0 || timeout_ms < 0.0 {
        return value_err("quiet_ms/timeout_ms must be non-negative");
    }
    let mut stamps: Vec<f64> = mutation_timestamps.to_vec();
    stamps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if stamps.is_empty() {
        return Ok(WaitResult {
            stable: true,
            wait_ms: 0.0,
            timed_out: false,
        });
    }
    let since_last = now - stamps[stamps.len() - 1];
    if since_last >= quiet_ms {
        return Ok(WaitResult {
            stable: true,
            wait_ms: 0.0,
            timed_out: false,
        });
    }
    let waited = now - stamps[0];
    if waited >= timeout_ms {
        return Ok(WaitResult {
            stable: false,
            wait_ms: 0.0,
            timed_out: true,
        });
    }
    Ok(WaitResult {
        stable: false,
        wait_ms: (quiet_ms - since_last).min(timeout_ms - waited),
        timed_out: false,
    })
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BenchmarkResult {
    pub file: String,
    pub repeats: usize,
    pub parse_ms_median: f64,
    pub parse_ms_min: f64,
    pub parse_ms_mean: f64,
    pub stats: Stats,
}

impl BenchmarkResult {
    pub fn to_json(&self) -> Json {
        let mut pairs = vec![
            ("file".into(), Json::str(self.file.clone())),
            ("repeats".into(), Json::int(self.repeats as i64)),
            ("parse_ms_median".into(), Json::float(self.parse_ms_median)),
            ("parse_ms_min".into(), Json::float(self.parse_ms_min)),
            ("parse_ms_mean".into(), Json::float(self.parse_ms_mean)),
        ];
        if let Json::Object(stats) = self.stats.to_json() {
            pairs.extend(stats);
        }
        Json::Object(pairs)
    }
}

pub fn benchmark_file(path: &Path, repeats: usize) -> Result<BenchmarkResult> {
    let data = fs::read(path)?;
    let repeats = repeats.max(1);
    let mut times_ms = Vec::with_capacity(repeats);
    let mut snap = Snapshot::default();
    for _ in 0..repeats {
        let start = Instant::now();
        snap = parse_html_bytes(&data, None);
        times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let mut sorted = times_ms.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = if sorted.len() % 2 == 1 {
        sorted[sorted.len() / 2]
    } else {
        (sorted[sorted.len() / 2 - 1] + sorted[sorted.len() / 2]) / 2.0
    };
    Ok(BenchmarkResult {
        file: path.display().to_string(),
        repeats,
        parse_ms_median: round3(median),
        parse_ms_min: round3(sorted[0]),
        parse_ms_mean: round3(times_ms.iter().sum::<f64>() / times_ms.len() as f64),
        stats: snap.stats(),
    })
}

// ---------------------------------------------------------------------------
// v2: inspo from Skyvern / Stagehand / browser-use / Playwright MCP
// - Playwright MCP browser_find: return only matches, not whole snapshot
// - browser-use previous_cached_state + "*" new elements: snapshot diff
// - Stagehand observe(): scored candidates before acting, no execution
// - Skyvern code-caching + Stagehand ActCache: record plan, replay
//   deterministically (no model), self-heal = invalidate on signature drift
// - agent-browser interactive-only / compact render: fewer tokens per look
// ---------------------------------------------------------------------------

/// Shorter render: '@e1 a Home /' — drops brackets/quotes/attr names.
pub fn render_compact(snapshot: &Snapshot) -> String {
    let mut lines = Vec::new();
    for el in &snapshot.elements {
        let label = truncate(el.label(), 60);
        let extra = el
            .attr("href")
            .or_else(|| el.attr("name"))
            .or_else(|| el.attr("type"))
            .unwrap_or("");
        if !extra.is_empty() && extra != label {
            lines.push(
                format!("{} {} {} {}", el.ref_, el.tag, label, truncate(extra, 60))
                    .trim_end()
                    .to_string(),
            );
        } else {
            lines.push(
                format!("{} {} {}", el.ref_, el.tag, label)
                    .trim_end()
                    .to_string(),
            );
        }
    }
    lines.join("\n")
}

/// Playwright-MCP-style find: only matching elements (+refs).
pub fn find_elements<'a>(
    snapshot: &'a Snapshot,
    query: &str,
    regex: bool,
    limit: usize,
) -> Result<Vec<&'a Element>> {
    let hits: Vec<&Element> = if regex {
        let re = MiniRegex::new(query)?;
        snapshot
            .elements
            .iter()
            .filter(|el| re.is_match(el.label()) || re.is_match(el.attr("href").unwrap_or("")))
            .collect()
    } else {
        let q = norm(query).to_lowercase();
        snapshot
            .elements
            .iter()
            .filter(|el| {
                el.label().to_lowercase().contains(&q)
                    || el.attr("href").unwrap_or("").to_lowercase().contains(&q)
                    || el.attr("name").unwrap_or("").to_lowercase().contains(&q)
            })
            .collect()
    };
    Ok(hits.into_iter().take(limit).collect())
}

pub fn render_find(snapshot: &Snapshot, query: &str, regex: bool, limit: usize) -> Result<String> {
    let hits = find_elements(snapshot, query, regex, limit)?;
    if hits.is_empty() {
        Ok("(no matches)".to_string())
    } else {
        Ok(hits
            .iter()
            .map(|el| el.render())
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

#[derive(Debug, Clone)]
pub struct Diff<'a> {
    pub added: Vec<&'a Element>,
    pub removed: Vec<&'a Element>,
    pub unchanged: usize,
}

/// browser-use-style diff: only what changed since last look.
pub fn diff_snapshots<'a>(old: &'a Snapshot, new: &'a Snapshot) -> Diff<'a> {
    let old_sigs: HashMap<&str, &Element> = old
        .elements
        .iter()
        .map(|el| (el.signature.as_str(), el))
        .collect();
    let new_sigs: HashMap<&str, &Element> = new
        .elements
        .iter()
        .map(|el| (el.signature.as_str(), el))
        .collect();
    // document order (Python dict order), not hash order
    let added: Vec<&Element> = new
        .elements
        .iter()
        .filter(|el| !old_sigs.contains_key(el.signature.as_str()))
        .collect();
    let removed: Vec<&Element> = old
        .elements
        .iter()
        .filter(|el| !new_sigs.contains_key(el.signature.as_str()))
        .collect();
    let unchanged = old_sigs
        .keys()
        .filter(|s| new_sigs.contains_key(**s))
        .count();
    Diff {
        added,
        removed,
        unchanged,
    }
}

pub fn render_diff(old: &Snapshot, new: &Snapshot) -> String {
    let d = diff_snapshots(old, new);
    let mut lines = vec![format!(
        "# diff: +{} -{} ={} unchanged",
        d.added.len(),
        d.removed.len(),
        d.unchanged
    )];
    lines.extend(d.added.iter().map(|el| format!("* {}", el.render()))); // * = new
    lines.extend(
        d.removed
            .iter()
            .map(|el| format!("- {} [{}] {:?}", el.ref_, el.tag, truncate(el.label(), 60))),
    );
    lines.join("\n")
}

fn verb_tags(verb: &str) -> Option<&'static [&'static str]> {
    match verb {
        "click" => Some(&["button", "a", "input"]),
        "fill" => Some(&["input", "textarea", "select"]),
        "type" => Some(&["input", "textarea"]),
        "select" => Some(&["select"]),
        "open" => Some(&["a", "button"]),
        "search" => Some(&["input", "button", "a"]),
        _ => None,
    }
}
const STOP_WORDS: [&str; 15] = [
    "the", "a", "an", "to", "on", "in", "click", "fill", "type", "press", "open", "select",
    "button", "link", "field",
];
// note: Python also stops "please"; kept below via extra check
fn is_stop(w: &str) -> bool {
    STOP_WORDS.contains(&w) || w == "please"
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub score: f64,
    pub ref_: String,
    pub tag: String,
    pub label: String,
    pub selector: String,
    pub signature: String,
    pub confident: bool,
}

/// Stagehand observe(): ranked candidate actions, executes nothing.
/// Selector-first: a high-confidence hit can act with no model call.
pub fn observe(snapshot: &Snapshot, instruction: &str, limit: usize) -> Vec<Candidate> {
    let words: Vec<String> = instruction
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();
    let verb = words.iter().find(|w| verb_tags(w).is_some()).cloned();
    let terms: Vec<&str> = words
        .iter()
        .map(|w| w.as_str())
        .filter(|w| !is_stop(w))
        .collect();
    let mut scored: Vec<(f64, &Element)> = Vec::new();
    for el in &snapshot.elements {
        let label = el.label().to_lowercase();
        if label.is_empty() {
            continue;
        }
        let mut score = 0.0;
        if !terms.is_empty() && label.contains(&terms.join(" ")) {
            score += 5.0;
        }
        score += 2.0 * terms.iter().filter(|t| label.contains(**t)).count() as f64;
        if let Some(tags) = verb.as_deref().and_then(verb_tags) {
            if tags.contains(&el.tag.as_str()) {
                score += 1.0;
            }
        }
        if HEADING_TAGS.contains(&el.tag.as_str()) || el.tag == "form" {
            score -= 2.0;
        }
        if score > 0.0 {
            scored.push((score, el));
        }
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let second = scored.get(1).map(|(s, _)| *s);
    scored
        .iter()
        .take(limit)
        .map(|(score, el)| Candidate {
            score: *score,
            ref_: el.ref_.clone(),
            tag: el.tag.clone(),
            label: el.label().to_string(),
            selector: el.selector.clone(),
            signature: el.signature.clone(),
            confident: *score >= 5.0 && (second.is_none() || *score > second.unwrap()),
        })
        .collect()
}

/// Skyvern code-caching / Stagehand ActCache, local JSON.
/// Record a validated plan once; replay with zero model calls while every
/// step signature still exists on the page. Drift -> invalidate (self-heal).
pub struct ActionCache {
    pub path: Option<PathBuf>,
    pub entries: Vec<(String, Json)>,
}

impl ActionCache {
    pub fn new(path: Option<PathBuf>) -> Self {
        let entries = load_cache_entries(&path);
        ActionCache { path, entries }
    }
    fn key(url: &str, goal: &str) -> String {
        sha256_hex(format!("{url}\n{}", norm(goal).to_lowercase()).as_bytes())[..24].to_string()
    }
    pub fn save(&self) {
        save_cache(&self.path, 2, &self.entries);
    }
    pub fn record(&mut self, url: &str, goal: &str, plan: &Json, save: bool) -> Result<()> {
        // safety: never cache a plan the gate would refuse
        if let Some(steps) = plan.get("steps").and_then(|v| v.as_array()) {
            for step in steps {
                check_safety(
                    &[step.get("label").and_then(|v| v.as_str()).unwrap_or("")],
                    "",
                )?;
            }
        }
        let signatures: Vec<Json> = plan
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|steps| {
                steps
                    .iter()
                    .filter_map(|s| s.get("signature").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .map(|s| Json::str(s))
                    .collect()
            })
            .unwrap_or_default();
        let entry = Json::Object(vec![
            ("url".into(), Json::str(url)),
            ("goal".into(), Json::str(goal)),
            ("plan".into(), plan.clone()),
            ("signatures".into(), Json::Array(signatures)),
            ("hits".into(), Json::int(0)),
        ]);
        let key = Self::key(url, goal);
        match self.entries.iter_mut().find(|(k, _)| *k == key) {
            Some((_, slot)) => *slot = entry,
            None => self.entries.push((key, entry)),
        }
        if save {
            self.save();
        }
        Ok(())
    }
    /// Return (plan, "hit...") or (None, reason). Invalidates on drift.
    pub fn replay(&mut self, url: &str, goal: &str, snapshot: &Snapshot) -> (Option<Json>, String) {
        let key = Self::key(url, goal);
        let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) else {
            return (None, "miss: no cached plan".to_string());
        };
        let live: HashSet<&str> = snapshot
            .elements
            .iter()
            .map(|el| el.signature.as_str())
            .collect();
        let missing = self.entries[pos]
            .1
            .get("signatures")
            .and_then(|v| v.as_array())
            .map(|sigs| {
                sigs.iter()
                    .filter(|s| s.as_str().map(|sig| !live.contains(sig)).unwrap_or(false))
                    .count()
            })
            .unwrap_or(0);
        if missing > 0 {
            self.entries.remove(pos);
            self.save();
            return (
                None,
                format!("self-heal: {missing} step signature(s) drifted, cache invalidated"),
            );
        }
        let entry = &mut self.entries[pos].1;
        let hits = entry.get("hits").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64 + 1;
        entry.set("hits", Json::int(hits));
        let plan = entry.get("plan").cloned();
        self.save();
        (plan, "hit: replay, 0 model calls".to_string())
    }
}

// ---------------------------------------------------------------------------
// Mini regex engine for find_elements(regex=true)
// Supports: literals, ., ^, $, [class], [^class], \d \w \s \D \W \S,
// groups, alternation |, quantifiers * + ? {m} {m,} {m,n}. Case-insensitive.
// Thompson NFA simulation: linear time, no backtracking blowup.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Pred {
    Any,
    Char(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        digit: bool,
        word: bool,
        space: bool,
    },
}
impl Pred {
    fn matches(&self, c: char) -> bool {
        match self {
            Pred::Any => c != '\n',
            Pred::Char(want) => c.to_lowercase().eq(want.to_lowercase()),
            Pred::Class {
                negated,
                ranges,
                digit,
                word,
                space,
            } => {
                let lc = c.to_lowercase().next().unwrap_or(c);
                let mut hit = ranges.iter().any(|(lo, hi)| lc >= *lo && lc <= *hi)
                    || (*digit && c.is_ascii_digit())
                    || (*word && (c.is_alphanumeric() || c == '_'))
                    || (*space && c.is_whitespace());
                if *negated {
                    hit = !hit;
                }
                hit
            }
        }
    }
}

#[derive(Debug, Clone)]
enum State {
    Char(Pred, usize),
    Split(Vec<usize>),
    AnchorStart(usize),
    AnchorEnd(usize),
    Match,
}

pub struct MiniRegex {
    states: Vec<State>,
    start: usize,
}

struct ReParser {
    chars: Vec<char>,
    pos: usize,
    states: Vec<State>,
}

impl ReParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn add(&mut self, state: State) -> usize {
        self.states.push(state);
        self.states.len() - 1
    }
    fn patch(&mut self, outs: &[usize], target: usize) {
        for &o in outs {
            match &mut self.states[o] {
                State::Char(_, next) => *next = target,
                State::AnchorStart(next) | State::AnchorEnd(next) => *next = target,
                State::Split(list) => {
                    for slot in list.iter_mut() {
                        if *slot == usize::MAX {
                            *slot = target;
                        }
                    }
                }
                State::Match => {}
            }
        }
    }
    // fragment = (start_state, dangling out states to patch)
    fn parse_alt(&mut self) -> Result<(usize, Vec<usize>)> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            return Ok(branches.pop().unwrap());
        }
        let starts: Vec<usize> = branches.iter().map(|b| b.0).collect();
        let outs: Vec<usize> = branches.into_iter().flat_map(|b| b.1).collect();
        let split = self.add(State::Split(starts));
        Ok((split, outs))
    }
    fn parse_concat(&mut self) -> Result<(usize, Vec<usize>)> {
        let mut frag: Option<(usize, Vec<usize>)> = None;
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let atom = self.parse_quantifier(atom)?;
            frag = Some(match frag {
                None => atom,
                Some((start, outs)) => {
                    self.patch(&outs, atom.0);
                    (start, atom.1)
                }
            });
        }
        match frag {
            Some(f) => Ok(f),
            None => {
                // empty fragment: split with dangling out
                let s = self.add(State::Split(vec![usize::MAX]));
                Ok((s, vec![s]))
            }
        }
    }
    fn parse_quantifier(&mut self, atom: (usize, Vec<usize>)) -> Result<(usize, Vec<usize>)> {
        let (min, max): (usize, Option<usize>) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                // try {m}, {m,}, {m,n}; if malformed, treat as literal later
                let save = self.pos;
                self.pos += 1;
                let mut m = String::new();
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    m.push(self.chars[self.pos]);
                    self.pos += 1;
                }
                if m.is_empty() {
                    self.pos = save;
                    return Ok(atom);
                }
                let min: usize = m.parse().map_err(|_| Error::Value("bad repeat".into()))?;
                let max = if self.peek() == Some(',') {
                    self.pos += 1;
                    let mut n = String::new();
                    while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                        n.push(self.chars[self.pos]);
                        self.pos += 1;
                    }
                    if n.is_empty() {
                        None
                    } else {
                        Some(n.parse().map_err(|_| Error::Value("bad repeat".into()))?)
                    }
                } else {
                    Some(min)
                };
                if self.peek() != Some('}') {
                    self.pos = save;
                    return Ok(atom);
                }
                self.pos += 1;
                (min, max)
            }
            _ => return Ok(atom),
        };
        // lazy quantifier marker: accepted, same match existence
        if self.peek() == Some('?') {
            self.pos += 1;
        }
        if min == 1 && max == Some(1) {
            return Ok(atom);
        }
        // Expand by cloning is complex; instead wrap with split loops.
        // min==0,max=None (*): split -> atom or out; atom outs loop back.
        // min==1,max=None (+): atom outs -> split(atom again or out).
        // min==0,max=1 (?): split -> atom or out.
        // General {m,n} with m>1 or n>1: rejected unless simple (rare in find).
        match (min, max) {
            (0, None) => {
                let split = self.add(State::Split(vec![atom.0, usize::MAX]));
                self.patch(&atom.1, split);
                Ok((split, vec![split]))
            }
            (1, None) => {
                let split = self.add(State::Split(vec![atom.0, usize::MAX]));
                self.patch(&atom.1, split);
                Ok((atom.0, vec![split]))
            }
            (0, Some(1)) => {
                let split = self.add(State::Split(vec![atom.0, usize::MAX]));
                let mut outs = atom.1;
                outs.push(split);
                Ok((split, outs))
            }
            _ => value_err("regex repeat {m,n} with m>1 or n>1 not supported in mini engine"),
        }
    }
    fn parse_atom(&mut self) -> Result<(usize, Vec<usize>)> {
        let c = self
            .peek()
            .ok_or_else(|| Error::Value("unexpected end of regex".into()))?;
        self.pos += 1;
        match c {
            '(' => {
                // (?:...) non-capturing accepted
                if self.peek() == Some('?') && self.chars.get(self.pos + 1) == Some(&':') {
                    self.pos += 2;
                }
                let frag = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return value_err("unclosed group in regex");
                }
                self.pos += 1;
                Ok(frag)
            }
            '^' => {
                let s = self.add(State::AnchorStart(usize::MAX));
                Ok((s, vec![s]))
            }
            '$' => {
                let s = self.add(State::AnchorEnd(usize::MAX));
                Ok((s, vec![s]))
            }
            '.' => {
                let s = self.add(State::Char(Pred::Any, usize::MAX));
                Ok((s, vec![s]))
            }
            '[' => {
                let pred = self.parse_class()?;
                let s = self.add(State::Char(pred, usize::MAX));
                Ok((s, vec![s]))
            }
            '\\' => {
                let e = self
                    .peek()
                    .ok_or_else(|| Error::Value("trailing \\ in regex".into()))?;
                self.pos += 1;
                let pred = match e {
                    'd' | 'w' | 's' | 'D' | 'W' | 'S' => Pred::Class {
                        negated: e.is_uppercase(),
                        ranges: vec![],
                        digit: e.to_lowercase().next() == Some('d'),
                        word: e.to_lowercase().next() == Some('w'),
                        space: e.to_lowercase().next() == Some('s'),
                    },
                    'n' => Pred::Char('\n'),
                    't' => Pred::Char('\t'),
                    'r' => Pred::Char('\r'),
                    other => Pred::Char(other),
                };
                let s = self.add(State::Char(pred, usize::MAX));
                Ok((s, vec![s]))
            }
            other => {
                let s = self.add(State::Char(Pred::Char(other), usize::MAX));
                Ok((s, vec![s]))
            }
        }
    }
    fn parse_class(&mut self) -> Result<Pred> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let (mut ranges, mut digit, mut word, mut space) = (Vec::new(), false, false, false);
        let mut first = true;
        loop {
            let c = self
                .peek()
                .ok_or_else(|| Error::Value("unclosed character class".into()))?;
            if c == ']' && !first {
                self.pos += 1;
                break;
            }
            first = false;
            self.pos += 1;
            let lo = if c == '\\' {
                let e = self
                    .peek()
                    .ok_or_else(|| Error::Value("trailing \\ in class".into()))?;
                self.pos += 1;
                match e {
                    'd' => {
                        digit = true;
                        continue;
                    }
                    'w' => {
                        word = true;
                        continue;
                    }
                    's' => {
                        space = true;
                        continue;
                    }
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                }
            } else {
                c
            };
            if self.peek() == Some('-')
                && self
                    .chars
                    .get(self.pos + 1)
                    .map(|c| *c != ']')
                    .unwrap_or(false)
            {
                self.pos += 1; // '-'
                let hi_c = self.chars[self.pos];
                self.pos += 1;
                let hi = if hi_c == '\\' {
                    let e = self.peek().unwrap_or('\\');
                    self.pos += 1;
                    e
                } else {
                    hi_c
                };
                ranges.push((
                    lo.to_lowercase().next().unwrap_or(lo),
                    hi.to_lowercase().next().unwrap_or(hi),
                ));
            } else {
                let lc = lo.to_lowercase().next().unwrap_or(lo);
                ranges.push((lc, lc));
            }
        }
        Ok(Pred::Class {
            negated,
            ranges,
            digit,
            word,
            space,
        })
    }
}

impl MiniRegex {
    pub fn new(pattern: &str) -> Result<Self> {
        let mut p = ReParser {
            chars: pattern.chars().collect(),
            pos: 0,
            states: Vec::new(),
        };
        let (start, outs) = p.parse_alt()?;
        if p.pos != p.chars.len() {
            return value_err(format!("unexpected {:?} in regex", p.chars[p.pos]));
        }
        let m = p.add(State::Match);
        p.patch(&outs, m);
        Ok(MiniRegex {
            states: p.states,
            start,
        })
    }
    fn closure(
        &self,
        seeds: &[usize],
        pos: usize,
        len: usize,
        out: &mut Vec<usize>,
        seen: &mut HashSet<usize>,
    ) {
        let mut stack: Vec<usize> = seeds.to_vec();
        while let Some(s) = stack.pop() {
            if !seen.insert(s) {
                continue;
            }
            match &self.states[s] {
                State::Split(list) => stack.extend(list.iter().copied()),
                State::AnchorStart(next) => {
                    if pos == 0 {
                        stack.push(*next);
                    }
                }
                State::AnchorEnd(next) => {
                    if pos == len {
                        stack.push(*next);
                    }
                }
                _ => out.push(s),
            }
        }
    }
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        for start_pos in 0..=chars.len() {
            let (mut current, mut seen) = (Vec::new(), HashSet::new());
            self.closure(
                &[self.start],
                start_pos,
                chars.len(),
                &mut current,
                &mut seen,
            );
            let mut pos = start_pos;
            loop {
                if current
                    .iter()
                    .any(|s| matches!(self.states[*s], State::Match))
                {
                    return true;
                }
                if pos >= chars.len() {
                    break;
                }
                let c = chars[pos];
                let next_seeds: Vec<usize> = current
                    .iter()
                    .filter_map(|s| match &self.states[*s] {
                        State::Char(pred, next) if pred.matches(c) => Some(*next),
                        _ => None,
                    })
                    .collect();
                if next_seeds.is_empty() {
                    break;
                }
                pos += 1;
                let (mut next, mut seen) = (Vec::new(), HashSet::new());
                self.closure(&next_seeds, pos, chars.len(), &mut next, &mut seen);
                current = next;
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

const USAGE: &str = "usage: fastnav <snapshot|stats|plan|benchmark> ...\n\
  fastnav snapshot <html_file> [--json] [--cache <file>] [--limit N]\n\
  fastnav stats <html_file>\n\
  fastnav plan <html_file> <intents_json|->\n\
  fastnav benchmark <html_file>... [--repeat N]";

pub fn run_cli(args: &[String]) -> i32 {
    match cli_inner(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn cli_inner(args: &[String]) -> Result<()> {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        return value_err(USAGE);
    };
    let rest = &args[1..];
    match cmd {
        "snapshot" => {
            let file = rest.first().ok_or_else(|| Error::Value(USAGE.into()))?;
            let (mut json, mut cache_path, mut limit) = (false, None, None);
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => json = true,
                    "--cache" => {
                        i += 1;
                        cache_path = rest.get(i).map(PathBuf::from);
                    }
                    "--limit" => {
                        i += 1;
                        limit = rest.get(i).and_then(|v| v.parse::<usize>().ok());
                    }
                    other => return value_err(format!("unknown argument {other:?}\n{USAGE}")),
                }
                i += 1;
            }
            let snap = parse_html_bytes(&fs::read(file)?, limit);
            if let Some(path) = cache_path {
                let mut cache = SelectorCache::new(Some(path));
                // Python prints the resolve dict repr; JSON here, same data.
                eprintln!(
                    "# cache: {}",
                    cache.resolve(&snap).to_json().to_string_compact()
                );
                cache.remember(&snap, true);
            }
            if json {
                println!("{}", snap.to_json().to_string_pretty());
            } else {
                println!("{}", snap.render());
            }
            Ok(())
        }
        "stats" => {
            let file = rest.first().ok_or_else(|| Error::Value(USAGE.into()))?;
            let snap = parse_html_bytes(&fs::read(file)?, None);
            println!("{}", snap.stats().to_json().to_string_pretty());
            Ok(())
        }
        "plan" => {
            let file = rest.first().ok_or_else(|| Error::Value(USAGE.into()))?;
            let intents_arg = rest.get(1).ok_or_else(|| Error::Value(USAGE.into()))?;
            let snap = parse_html_bytes(&fs::read(file)?, None);
            let raw = if intents_arg == "-" {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                fs::read_to_string(intents_arg)?
            };
            let intents = parse_json(&raw)?;
            println!("{}", build_plan(&intents, Some(&snap))?.to_string_pretty());
            Ok(())
        }
        "benchmark" => {
            let mut files: Vec<&String> = Vec::new();
            let mut repeat = 20usize;
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--repeat" {
                    i += 1;
                    repeat = rest
                        .get(i)
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| Error::Value("--repeat needs a number".into()))?;
                } else {
                    files.push(&rest[i]);
                }
                i += 1;
            }
            if files.is_empty() {
                return value_err(USAGE);
            }
            for f in files {
                let r = benchmark_file(Path::new(f), repeat)?;
                let s = &r.stats;
                println!(
                    "{}: raw={}B snapshot={}B ({}% smaller, {}x) elements={} dupes_removed={} parse_median={}ms tokens~{}->{}",
                    r.file,
                    s.raw_bytes,
                    s.snapshot_bytes,
                    fmt_float(s.compression_pct),
                    fmt_float(s.size_ratio),
                    s.elements,
                    s.duplicates_removed,
                    fmt_float(r.parse_ms_median),
                    s.est_tokens_raw,
                    s.est_tokens_snapshot
                );
            }
            Ok(())
        }
        _ => value_err(USAGE),
    }
}
