//! Text out of Office Open XML documents (.docx / .xlsx / .pptx) for `read_file`.
//!
//! These formats are zip archives of XML parts. Reading one is a pure read, so
//! `read_file` does it itself instead of sending the model to a shell converter
//! (`unzip`, `pandoc`) — which plan mode refuses and many machines do not have.
//!
//! Deliberately small: a zip reader that only needs the central directory and
//! stored/deflate entries (what Office writes), and an XML scanner that only
//! needs element names, a few attributes and character data. Every inflate is
//! bounded, so a crafted archive cannot expand without limit.

use std::io::Read;
use std::path::Path;

/// Most bytes one archive member may inflate to.
#[cfg(not(test))]
const MAX_PART_BYTES: u64 = 32 * 1024 * 1024;
/// Small under test, so the cap can be crossed without building 32 MiB.
#[cfg(test)]
const MAX_PART_BYTES: u64 = 256 * 1024;
/// Most bytes all members of one archive may inflate to together.
const MAX_TOTAL_BYTES: u64 = 96 * 1024 * 1024;
/// Most extracted text kept; the rest is cut with a marker.
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Columns past this are dropped from a spreadsheet row, so one stray cell at
/// `XFD1` cannot turn every row into sixteen thousand tabs.
const MAX_COLUMNS: usize = 512;

/// An Office Open XML document kind `read_file` can turn into text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfficeKind {
    Word,
    Excel,
    PowerPoint,
}

impl OfficeKind {
    /// The kind for `path`'s extension, if it is one of these formats.
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "docx" | "docm" => Some(Self::Word),
            "xlsx" | "xlsm" => Some(Self::Excel),
            "pptx" | "pptm" => Some(Self::PowerPoint),
            _ => None,
        }
    }

    /// The line put above the extracted text, so the model knows what it is
    /// looking at and what is missing.
    pub(crate) fn note(self) -> &'static str {
        match self {
            Self::Word => {
                "[Text extracted from a Word document: body text and tables only (cells \
                 tab-separated); formatting, images, comments, headers and footers are not \
                 included. Line numbers refer to this extracted text.]"
            }
            Self::Excel => {
                "[Text extracted from an Excel workbook: one `## Sheet:` section per sheet, \
                 one row per line, cells tab-separated; cell values as stored (dates are \
                 serial numbers, formulas show their last value). Line numbers refer to this \
                 extracted text.]"
            }
            Self::PowerPoint => {
                "[Text extracted from a PowerPoint deck: one `## Slide` section per slide in \
                 presentation order; images, layout and speaker notes are not included. Line \
                 numbers refer to this extracted text.]"
            }
        }
    }
}

/// The document's text, or why it could not be read.
pub(crate) fn extract_text(kind: OfficeKind, bytes: &[u8]) -> Result<String, String> {
    // Password-protected OOXML (and a legacy .doc/.xls/.ppt renamed) is an OLE
    // compound file, not a zip: say so instead of "not a zip".
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return Err(
            "the file is an OLE compound file, not a zip archive: it is either \
                    password-protected or a legacy binary Office file with a modern extension"
                .into(),
        );
    }
    let zip = Zip::open(bytes)?;
    let mut out = Text::default();
    match kind {
        OfficeKind::Word => word(&zip, &mut out)?,
        OfficeKind::Excel => excel(&zip, &mut out)?,
        OfficeKind::PowerPoint => powerpoint(&zip, &mut out)?,
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// Formats

fn word(zip: &Zip, out: &mut Text) -> Result<(), String> {
    let xml = zip.require("word/document.xml")?;
    // Inside a table cell a paragraph end is a space, a cell end a tab and a
    // row end a newline, so a table reads as rows.
    let mut cell_depth = 0usize;
    let mut in_text = false;
    // A text box is stored twice: DrawingML under `mc:Choice` and a VML copy
    // under `mc:Fallback`. Read only the first.
    let mut fallback = 0usize;
    scan(&xml, |ev| match ev {
        Ev::Open {
            name: "Fallback",
            empty: false,
            ..
        } => fallback += 1,
        Ev::Close { name: "Fallback" } => fallback = fallback.saturating_sub(1),
        _ if fallback > 0 => {}
        Ev::Open {
            name: "t",
            empty: false,
            ..
        } => in_text = true,
        Ev::Close { name: "t" } => in_text = false,
        Ev::Text(text) if in_text => out.push(&text),
        Ev::Open {
            name: "tab",
            empty: true,
            ..
        } => out.push("\t"),
        Ev::Open {
            name: "br" | "cr",
            empty: true,
            ..
        } => out.push("\n"),
        Ev::Open {
            name: "tc",
            empty: false,
            ..
        } => cell_depth += 1,
        Ev::Close { name: "tc" } => {
            cell_depth = cell_depth.saturating_sub(1);
            out.trim_end_spaces();
            out.push("\t");
        }
        Ev::Close { name: "tr" } => {
            out.trim_end_tabs();
            out.push("\n");
        }
        Ev::Close { name: "p" } => out.push(if cell_depth > 0 { " " } else { "\n" }),
        _ => {}
    })
}

fn excel(zip: &Zip, out: &mut Text) -> Result<(), String> {
    let shared = match zip.read("xl/sharedStrings.xml")? {
        Some(xml) => shared_strings(&xml)?,
        None => Vec::new(),
    };
    let workbook = zip.require("xl/workbook.xml")?;
    let rels = relationships(zip, "xl/_rels/workbook.xml.rels", "xl")?;
    let mut sheets = Vec::new();
    scan(&workbook, |ev| {
        if let Ev::Open {
            name: "sheet",
            attrs,
            ..
        } = ev
        {
            let name = attr(attrs, "name").unwrap_or_default();
            let target = prefixed_attr(attrs, "id").and_then(|id| rels.get(&id).cloned());
            sheets.push((name, target));
        }
    })?;
    for (n, (name, target)) in sheets.into_iter().enumerate() {
        if n > 0 {
            out.push("\n");
        }
        out.push(&format!("## Sheet: {name}\n"));
        let Some(xml) = target.map(|t| zip.read(&t)).transpose()?.flatten() else {
            // A chart sheet or a dangling relationship: nothing tabular to show.
            out.push("(no cell data)\n");
            continue;
        };
        sheet_rows(&xml, &shared, out)?;
    }
    Ok(())
}

fn shared_strings(xml: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    let mut current = String::new();
    // Phonetic guides (`rPh`) repeat a reading of the text; leave them out.
    let (mut in_text, mut phonetic) = (false, 0usize);
    scan(xml, |ev| match ev {
        Ev::Open {
            name: "si", empty, ..
        } => {
            current.clear();
            if empty {
                strings.push(String::new());
            }
        }
        Ev::Close { name: "si" } => strings.push(std::mem::take(&mut current)),
        Ev::Open {
            name: "rPh",
            empty: false,
            ..
        } => phonetic += 1,
        Ev::Close { name: "rPh" } => phonetic = phonetic.saturating_sub(1),
        Ev::Open {
            name: "t",
            empty: false,
            ..
        } => in_text = true,
        Ev::Close { name: "t" } => in_text = false,
        Ev::Text(text) if in_text && phonetic == 0 => current.push_str(&text),
        _ => {}
    })?;
    Ok(strings)
}

fn sheet_rows(xml: &str, shared: &[String], out: &mut Text) -> Result<(), String> {
    let mut row: Vec<String> = Vec::new();
    let mut cell: Option<(usize, String)> = None; // (column, type)
    let mut value = String::new();
    let mut in_value = false;
    let mut next_column = 0usize;
    let mut any = false;
    scan(xml, |ev| match ev {
        Ev::Open {
            name: "row", empty, ..
        } => {
            row.clear();
            next_column = 0;
            if empty {
                out.push("\n");
            }
        }
        Ev::Close { name: "row" } => {
            while row.last().is_some_and(String::is_empty) {
                row.pop();
            }
            out.push(&row.join("\t"));
            out.push("\n");
            any = true;
        }
        Ev::Open {
            name: "c",
            attrs,
            empty,
        } => {
            let column = attr(attrs, "r")
                .and_then(|r| column_index(&r))
                .unwrap_or(next_column);
            next_column = column + 1;
            let kind = attr(attrs, "t").unwrap_or_default();
            if empty {
                place(&mut row, column, String::new());
            } else {
                cell = Some((column, kind));
                value.clear();
            }
        }
        Ev::Close { name: "c" } => {
            if let Some((column, kind)) = cell.take() {
                let shown = match kind.as_str() {
                    "s" => value
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| shared.get(i).cloned())
                        .unwrap_or_default(),
                    "b" => match value.trim() {
                        "1" => "TRUE".into(),
                        "0" => "FALSE".into(),
                        other => other.into(),
                    },
                    _ => std::mem::take(&mut value),
                };
                // A cell's text may hold tabs or newlines; keep one cell on one line.
                place(&mut row, column, shown.replace(['\t', '\r', '\n'], " "));
            }
        }
        // `v` holds a stored value; `t` inside `is` an inline string. A formula
        // (`f`) is skipped: its last computed value is in `v`.
        Ev::Open {
            name: "v" | "t",
            empty: false,
            ..
        } if cell.is_some() => in_value = true,
        Ev::Close { name: "v" | "t" } => in_value = false,
        Ev::Text(text) if in_value => value.push_str(&text),
        _ => {}
    })?;
    if !any {
        out.push("(no cell data)\n");
    }
    Ok(())
}

fn place(row: &mut Vec<String>, column: usize, value: String) {
    if column >= MAX_COLUMNS {
        return;
    }
    if row.len() <= column {
        row.resize(column + 1, String::new());
    }
    row[column] = value;
}

/// Zero-based column of a cell reference such as `B7` or `AA12`.
fn column_index(reference: &str) -> Option<usize> {
    let letters: Vec<u8> = reference
        .bytes()
        .take_while(u8::is_ascii_alphabetic)
        .collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let mut n = 0usize;
    for b in letters {
        n = n * 26 + usize::from(b.to_ascii_uppercase() - b'A' + 1);
    }
    Some(n - 1)
}

fn powerpoint(zip: &Zip, out: &mut Text) -> Result<(), String> {
    let presentation = zip.require("ppt/presentation.xml")?;
    let rels = relationships(zip, "ppt/_rels/presentation.xml.rels", "ppt")?;
    let mut slides = Vec::new();
    scan(&presentation, |ev| {
        if let Ev::Open {
            name: "sldId",
            attrs,
            ..
        } = ev
        {
            if let Some(target) = prefixed_attr(attrs, "id").and_then(|id| rels.get(&id).cloned()) {
                slides.push(target);
            }
        }
    })?;
    for (n, target) in slides.iter().enumerate() {
        if n > 0 {
            out.push("\n");
        }
        out.push(&format!("## Slide {}\n", n + 1));
        let Some(xml) = zip.read(target)? else {
            continue;
        };
        let mut in_text = false;
        scan(&xml, |ev| match ev {
            Ev::Open {
                name: "t",
                empty: false,
                ..
            } => in_text = true,
            Ev::Close { name: "t" } => in_text = false,
            Ev::Text(text) if in_text => out.push(&text),
            Ev::Open { name: "br", .. } => out.push("\n"),
            Ev::Open {
                name: "tab",
                empty: true,
                ..
            } => out.push("\t"),
            Ev::Close { name: "p" } => out.push("\n"),
            _ => {}
        })?;
    }
    Ok(())
}

/// `Id → archive path` for the relationships part `rels`, resolving each
/// target against `base` (the folder of the part the relationships belong to).
fn relationships(
    zip: &Zip,
    rels: &str,
    base: &str,
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut map = std::collections::HashMap::new();
    let Some(xml) = zip.read(rels)? else {
        return Ok(map);
    };
    scan(&xml, |ev| {
        if let Ev::Open {
            name: "Relationship",
            attrs,
            ..
        } = ev
        {
            if attr(attrs, "TargetMode").as_deref() == Some("External") {
                return;
            }
            if let (Some(id), Some(target)) = (attr(attrs, "Id"), attr(attrs, "Target")) {
                map.insert(id, resolve_part(base, &target));
            }
        }
    })?;
    Ok(map)
}

fn resolve_part(base: &str, target: &str) -> String {
    let joined = match target.strip_prefix('/') {
        Some(absolute) => absolute.to_owned(),
        None => format!("{base}/{target}"),
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

// ---------------------------------------------------------------------------
// Output

#[derive(Default)]
struct Text {
    buf: String,
    truncated: bool,
}

impl Text {
    fn push(&mut self, s: &str) {
        if self.truncated {
            return;
        }
        if self.buf.len() + s.len() > MAX_TEXT_BYTES {
            let mut end = MAX_TEXT_BYTES.saturating_sub(self.buf.len()).min(s.len());
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            self.buf.push_str(&s[..end]);
            self.truncated = true;
            return;
        }
        self.buf.push_str(s);
    }

    fn trim_end_spaces(&mut self) {
        let len = self.buf.trim_end_matches(' ').len();
        self.buf.truncate(len);
    }

    fn trim_end_tabs(&mut self) {
        let len = self.buf.trim_end_matches('\t').len();
        self.buf.truncate(len);
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.buf.push_str(&format!(
                "\n[Extracted text cut at {} MiB.]\n",
                MAX_TEXT_BYTES / (1024 * 1024)
            ));
        }
        self.buf
    }
}

// ---------------------------------------------------------------------------
// Zip

struct Zip<'a> {
    bytes: &'a [u8],
    entries: Vec<Entry>,
    inflated: std::cell::Cell<u64>,
}

struct Entry {
    name: String,
    method: u16,
    encrypted: bool,
    compressed: u64,
    size: u64,
    local_header: u64,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

const NOT_ZIP: &str =
    "the file is not a valid zip archive (damaged, truncated, or not really this format)";

impl<'a> Zip<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, String> {
        // The end-of-central-directory record sits in the last 22 + 65535 bytes
        // (the comment may be up to 64 KiB); search backwards for its signature.
        let floor = bytes.len().saturating_sub(22 + 0xFFFF);
        let eocd = (floor..=bytes.len().saturating_sub(22))
            .rev()
            .find(|&i| u32_at(bytes, i) == Some(0x0605_4b50))
            .ok_or(NOT_ZIP)?;
        let count = u16_at(bytes, eocd + 10).ok_or(NOT_ZIP)?;
        let directory = u32_at(bytes, eocd + 16).ok_or(NOT_ZIP)?;
        if count == 0xFFFF || directory == 0xFFFF_FFFF {
            return Err("the archive uses ZIP64, which is not supported here".into());
        }
        let mut entries = Vec::with_capacity(usize::from(count));
        let mut at = directory as usize;
        for _ in 0..count {
            if u32_at(bytes, at) != Some(0x0201_4b50) {
                return Err(NOT_ZIP.into());
            }
            let field = |off| u32_at(bytes, at + off).ok_or(NOT_ZIP);
            let short = |off| u16_at(bytes, at + off).ok_or(NOT_ZIP);
            let flags = short(8)?;
            let method = short(10)?;
            let compressed = field(20)?;
            let size = field(24)?;
            let name_len = usize::from(short(28)?);
            let extra_len = usize::from(short(30)?);
            let comment_len = usize::from(short(32)?);
            let local_header = field(42)?;
            let name = bytes.get(at + 46..at + 46 + name_len).ok_or(NOT_ZIP)?;
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                method,
                encrypted: flags & 1 != 0,
                compressed: u64::from(compressed),
                size: u64::from(size),
                local_header: u64::from(local_header),
            });
            at += 46 + name_len + extra_len + comment_len;
        }
        Ok(Self {
            bytes,
            entries,
            inflated: std::cell::Cell::new(0),
        })
    }

    /// The part at `name`, or an error naming it if the document lacks it.
    fn require(&self, name: &str) -> Result<String, String> {
        self.read(name)?.ok_or_else(|| {
            format!("the archive has no `{name}` part, so it is not this kind of document")
        })
    }

    /// The part at `name` as text, or `None` if there is no such part. Part
    /// names are matched case-insensitively, as OPC requires.
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        let Some(entry) = self
            .entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
        else {
            return Ok(None);
        };
        if entry.encrypted {
            return Err(format!("`{name}` is encrypted"));
        }
        let at = entry.local_header as usize;
        if u32_at(self.bytes, at) != Some(0x0403_4b50) {
            return Err(NOT_ZIP.into());
        }
        let name_len = usize::from(u16_at(self.bytes, at + 26).ok_or(NOT_ZIP)?);
        let extra_len = usize::from(u16_at(self.bytes, at + 28).ok_or(NOT_ZIP)?);
        let start = at + 30 + name_len + extra_len;
        let data = start
            .checked_add(entry.compressed as usize)
            .and_then(|end| self.bytes.get(start..end))
            .ok_or(NOT_ZIP)?;
        let budget = MAX_PART_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(self.inflated.get()));
        let too_big = || {
            format!(
                "`{name}` inflates past the {} MiB this reader allows",
                budget / (1024 * 1024)
            )
        };
        let raw = match entry.method {
            0 => {
                if entry.size > budget || data.len() as u64 > budget {
                    return Err(too_big());
                }
                data.to_vec()
            }
            8 => {
                let mut raw = Vec::new();
                flate2::read::DeflateDecoder::new(data)
                    .take(budget + 1)
                    .read_to_end(&mut raw)
                    .map_err(|e| format!("`{name}` could not be decompressed: {e}"))?;
                if raw.len() as u64 > budget {
                    return Err(too_big());
                }
                raw
            }
            other => {
                return Err(format!(
                    "`{name}` uses zip compression method {other}, which is not supported here"
                ))
            }
        };
        self.inflated.set(self.inflated.get() + raw.len() as u64);
        let text = match String::from_utf8(raw) {
            Ok(text) => text,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        Ok(Some(text))
    }
}

// ---------------------------------------------------------------------------
// XML

/// One thing the scanner met. Element names are local (prefix stripped).
enum Ev<'x> {
    Open {
        name: &'x str,
        attrs: &'x str,
        empty: bool,
    },
    Close {
        name: &'x str,
    },
    Text(String),
}

fn local(qname: &str) -> &str {
    qname.rsplit_once(':').map_or(qname, |(_, l)| l)
}

/// Walk `xml`, handing each element boundary and each run of character data
/// (entities decoded) to `f`. Comments, processing instructions and DOCTYPE
/// are skipped; CDATA is text.
fn scan<'x>(xml: &'x str, mut f: impl FnMut(Ev<'x>)) -> Result<(), String> {
    let malformed = || "an XML part of the document is malformed".to_string();
    let mut rest = xml;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            f(Ev::Text(unescape(rest)));
            break;
        };
        if lt > 0 {
            f(Ev::Text(unescape(&rest[..lt])));
        }
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after
                .find("-->")
                .map(|e| &after[e + 3..])
                .ok_or_else(malformed)?;
        } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after.find("]]>").ok_or_else(malformed)?;
            f(Ev::Text(after[..end].to_owned()));
            rest = &after[end + 3..];
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = rest
                .find('>')
                .map(|e| &rest[e + 1..])
                .ok_or_else(malformed)?;
        } else {
            // Find the tag's end, stepping over quoted attribute values (which
            // may hold `>`).
            let bytes = rest.as_bytes();
            let mut quote = None;
            let mut end = None;
            for (i, &b) in bytes.iter().enumerate().skip(1) {
                match (quote, b) {
                    (Some(q), _) if b == q => quote = None,
                    (Some(_), _) => {}
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'>') => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end.ok_or_else(malformed)?;
            let inner = &rest[1..end];
            rest = &rest[end + 1..];
            if let Some(name) = inner.strip_prefix('/') {
                f(Ev::Close {
                    name: local(name.trim()),
                });
            } else {
                let (body, empty) = match inner.strip_suffix('/') {
                    Some(body) => (body, true),
                    None => (inner, false),
                };
                let split = body
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(body.len());
                f(Ev::Open {
                    name: local(&body[..split]),
                    attrs: &body[split..],
                    empty,
                });
            }
        }
    }
    Ok(())
}

/// Every `name="value"` pair in a tag's attribute text, value decoded.
fn attributes(raw: &str) -> impl Iterator<Item = (&str, String)> {
    let mut rest = raw;
    std::iter::from_fn(move || {
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let close = after[1..].find(quote)?;
        let value = unescape(&after[1..1 + close]);
        rest = &after[close + 2..];
        Some((name, value))
    })
}

/// The attribute named exactly `name`.
fn attr(raw: &str, name: &str) -> Option<String> {
    attributes(raw).find(|(n, _)| *n == name).map(|(_, v)| v)
}

/// The attribute `<any prefix>:local` — a relationship id is `r:id` by
/// convention, but the prefix is the author's choice.
fn prefixed_attr(raw: &str, local_name: &str) -> Option<String> {
    attributes(raw)
        .find(|(n, _)| n.rsplit_once(':').is_some_and(|(_, l)| l == local_name))
        .map(|(_, v)| v)
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';').filter(|&i| i <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A zip of `(name, content)` parts, deflated, as Office writes them.
    pub(crate) fn zip_of(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, content) in parts {
            let mut enc =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(content.as_bytes()).unwrap();
            let data = enc.finish().unwrap();
            let offset = out.len() as u32;
            let crc = crc32(content.as_bytes());
            let header = |sig: u32| {
                let mut h = sig.to_le_bytes().to_vec();
                h.extend(20u16.to_le_bytes()); // version
                h
            };
            let mut local = header(0x0403_4b50);
            local.extend(0u16.to_le_bytes()); // flags
            local.extend(8u16.to_le_bytes()); // deflate
            local.extend([0u8; 4]); // time, date
            local.extend(crc.to_le_bytes());
            local.extend((data.len() as u32).to_le_bytes());
            local.extend((content.len() as u32).to_le_bytes());
            local.extend((name.len() as u16).to_le_bytes());
            local.extend(0u16.to_le_bytes());
            local.extend(name.as_bytes());
            out.extend(local);
            out.extend(&data);
            let mut central = header(0x0201_4b50);
            central.extend(20u16.to_le_bytes()); // version needed
            central.extend(0u16.to_le_bytes());
            central.extend(8u16.to_le_bytes());
            central.extend([0u8; 4]);
            central.extend(crc.to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((content.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0u8; 12]); // extra, comment, disk, attrs
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
            directory.extend(central);
        }
        let directory_at = out.len() as u32;
        out.extend(&directory);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((parts.len() as u16).to_le_bytes());
        out.extend((parts.len() as u16).to_le_bytes());
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend(directory_at.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        !crc
    }

    pub(crate) fn docx(body: &str) -> Vec<u8> {
        zip_of(&[(
            "word/document.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
            ),
        )])
    }

    #[test]
    fn a_word_document_reads_as_paragraphs_and_table_rows() {
        let bytes = docx(concat!(
            r#"<w:p><w:r><w:t>反诈规则 2：</w:t></w:r><w:r><w:t xml:space="preserve"> 二次人脸</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>A &amp; B</w:t><w:tab/><w:t>&#x4E2D;</w:t><w:br/><w:t>next</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:delText>deleted</w:delText><w:instrText>PAGE</w:instrText><w:t/></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice><w:t>box</w:t></mc:Choice><mc:Fallback><w:t>box</w:t></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>k</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>v1</w:t></w:r></w:p><w:p><w:r><w:t>v2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        ));
        let text = extract_text(OfficeKind::Word, &bytes).unwrap();
        assert_eq!(
            text,
            "反诈规则 2： 二次人脸\nA & B\t中\nnext\n\nbox\nk\tv1 v2\n"
        );
    }

    #[test]
    fn a_workbook_reads_sheet_by_sheet_in_workbook_order() {
        let bytes = zip_of(&[
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="r"><sheets><sheet name="规则" sheetId="2" r:id="rId2"/><sheet name="Empty" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="/xl/worksheets/sheet2.xml"/></Relationships>"#,
            ),
            (
                "xl/sharedStrings.xml",
                r#"<sst><si><t>名称</t></si><si><r><t>阈</t></r><r><t>值</t></r><rPh><t>yu</t></rPh></si></sst>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet><sheetData/></worksheet>"#,
            ),
            (
                "xl/worksheets/sheet2.xml",
                concat!(
                    r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c></row>"#,
                    r#"<row r="2"><c r="A2" t="inlineStr"><is><t>a&lt;b</t></is></c><c r="B2"><f>1+1</f><v>2</v></c><c r="C2" t="b"><v>1</v></c></row></sheetData></worksheet>"#,
                ),
            ),
        ]);
        let text = extract_text(OfficeKind::Excel, &bytes).unwrap();
        assert_eq!(
            text,
            "## Sheet: 规则\n名称\t\t阈值\na<b\t2\tTRUE\n\n## Sheet: Empty\n(no cell data)\n"
        );
    }

    #[test]
    fn a_deck_reads_slide_by_slide_in_presentation_order() {
        let slide = |t: &str| {
            format!(
                r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>{t}</a:t></a:r></a:p><a:p><a:r><a:t>second</a:t></a:r></a:p></p:sld>"#
            )
        };
        let bytes = zip_of(&[
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="p" xmlns:rel="r"><p:sldIdLst><p:sldId id="256" rel:id="rId9"/><p:sldId id="257" rel:id="rId3"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="rId3" Target="slides/slide1.xml"/><Relationship Id="rId9" Target="slides/slide2.xml"/></Relationships>"#,
            ),
            ("ppt/slides/slide1.xml", &slide("one")),
            ("ppt/slides/slide2.xml", &slide("two")),
        ]);
        let text = extract_text(OfficeKind::PowerPoint, &bytes).unwrap();
        assert_eq!(text, "## Slide 1\ntwo\nsecond\n\n## Slide 2\none\nsecond\n");
    }

    #[test]
    fn what_is_not_a_document_is_refused_with_a_reason() {
        let ole = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0];
        assert!(extract_text(OfficeKind::Word, &ole)
            .unwrap_err()
            .contains("password-protected"));
        assert!(extract_text(OfficeKind::Word, b"PK\x03\x04 truncated")
            .unwrap_err()
            .contains("not a valid zip"));
        let wrong_kind = zip_of(&[("xl/workbook.xml", "<workbook/>")]);
        assert!(extract_text(OfficeKind::Word, &wrong_kind)
            .unwrap_err()
            .contains("word/document.xml"));
    }

    #[test]
    fn a_part_that_inflates_past_the_cap_is_refused() {
        let huge = "a".repeat(MAX_PART_BYTES as usize + 1);
        let bytes = zip_of(&[("word/document.xml", &huge)]);
        assert!(extract_text(OfficeKind::Word, &bytes)
            .unwrap_err()
            .contains("inflates past"));
    }

    #[test]
    fn column_references_map_to_indexes() {
        assert_eq!(column_index("A1"), Some(0));
        assert_eq!(column_index("Z9"), Some(25));
        assert_eq!(column_index("AA10"), Some(26));
        assert_eq!(column_index("12"), None);
    }
}
