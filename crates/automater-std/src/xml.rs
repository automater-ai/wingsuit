//! Linear-time streaming XML & Apple plist pull parser replacing `quick-xml`.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum XmlError {
    Syntax(String),
    UnexpectedEof,
    DepthExceeded,
    NodeLimitExceeded,
}

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(m) => write!(f, "XML syntax error: {m}"),
            Self::UnexpectedEof => write!(f, "unexpected EOF in XML"),
            Self::DepthExceeded => write!(f, "XML nesting depth exceeded"),
            Self::NodeLimitExceeded => write!(f, "XML node limit exceeded"),
        }
    }
}

impl std::error::Error for XmlError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event<'a> {
    Decl,
    Start {
        name: &'a str,
        attrs: Vec<(&'a str, String)>,
    },
    Empty {
        name: &'a str,
        attrs: Vec<(&'a str, String)>,
    },
    End {
        name: &'a str,
    },
    Text(String),
    CData(&'a str),
    Comment(&'a str),
    DocType(&'a str),
    Eof,
}

pub struct Reader<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
    max_depth: usize,
    open_tags: Vec<&'a str>,
}

impl<'a> Reader<'a> {
    pub fn from_str(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            max_depth: 128,
            open_tags: Vec::new(),
        }
    }

    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, XmlError> {
        let s = std::str::from_utf8(bytes)
            .map_err(|_| XmlError::Syntax("invalid UTF-8 in XML".into()))?;
        Ok(Self::from_str(s.strip_prefix('\u{FEFF}').unwrap_or(s)))
    }

    pub fn set_max_depth(&mut self, max_depth: usize) {
        self.max_depth = max_depth;
    }

    pub fn read_event(&mut self) -> Result<Event<'a>, XmlError> {
        if self.pos >= self.src.len() {
            return Ok(Event::Eof);
        }
        let rest = &self.src[self.pos..];
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Event::Text(unescape_xml(raw)?));
        }

        if rest.starts_with("<?") {
            let end = rest[2..]
                .find("?>")
                .ok_or(XmlError::UnexpectedEof)?;
            let inner = &rest[2..2 + end];
            self.pos += 2 + end + 2;
            let _ = inner;
            return Ok(Event::Decl);
        }

        if rest.starts_with("<!--") {
            let end = rest[4..]
                .find("-->")
                .ok_or(XmlError::UnexpectedEof)?;
            let body = &rest[4..4 + end];
            self.pos += 4 + end + 3;
            return Ok(Event::Comment(body));
        }

        if rest.starts_with("<![CDATA[") {
            let end = rest[9..]
                .find("]]>")
                .ok_or(XmlError::UnexpectedEof)?;
            let body = &rest[9..9 + end];
            self.pos += 9 + end + 3;
            return Ok(Event::CData(body));
        }

        if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
            let end = rest.find('>').ok_or(XmlError::UnexpectedEof)?;
            let body = &rest[9..end];
            self.pos += end + 1;
            return Ok(Event::DocType(body.trim()));
        }

        if rest.starts_with("</") {
            let end = rest[2..].find('>').ok_or(XmlError::UnexpectedEof)?;
            let name = rest[2..2 + end].trim();
            if name.is_empty() {
                return Err(XmlError::Syntax("empty closing tag".into()));
            }
            let expected = self
                .open_tags
                .pop()
                .ok_or_else(|| XmlError::Syntax(format!("unexpected closing tag </{name}>")))?;
            if expected != name {
                return Err(XmlError::Syntax(format!(
                    "mismatched closing tag </{name}> for <{expected}>"
                )));
            }
            self.pos += 2 + end + 1;
            self.depth = self.depth.saturating_sub(1);
            return Ok(Event::End { name });
        }

        // Start or Empty tag
        let tag_end = find_tag_close(rest)?;
        let raw_inner = &rest[1..tag_end];
        self.pos += tag_end + 1;
        let is_empty = raw_inner.ends_with('/');
        let inner = if is_empty {
            &raw_inner[..raw_inner.len() - 1]
        } else {
            raw_inner
        }
        .trim();

        let (name, attrs) = parse_tag_name_and_attrs(inner)?;
        if !is_empty {
            self.depth += 1;
            if self.depth > self.max_depth {
                return Err(XmlError::DepthExceeded);
            }
            self.open_tags.push(name);
            Ok(Event::Start { name, attrs })
        } else {
            Ok(Event::Empty { name, attrs })
        }
    }
}

fn find_tag_close(s: &str) -> Result<usize, XmlError> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Ok(i);
        } else if b == b'<' {
            return Err(XmlError::Syntax("unexpected '<' inside XML tag".into()));
        }
    }
    Err(XmlError::UnexpectedEof)
}

fn parse_tag_name_and_attrs(mut s: &str) -> Result<(&str, Vec<(&str, String)>), XmlError> {
    let name_end = s
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(s.len());
    let name = &s[..name_end];
    if name.is_empty() {
        return Err(XmlError::Syntax("missing XML tag name".into()));
    }
    s = s[name_end..].trim_start();
    let mut attrs = Vec::new();
    while !s.is_empty() {
        let eq = s
            .find('=')
            .ok_or_else(|| XmlError::Syntax("expected '=' in XML attribute".into()))?;
        let attr_name = s[..eq].trim();
        s = s[eq + 1..].trim_start();
        let quote = s
            .chars()
            .next()
            .filter(|&c| c == '"' || c == '\'')
            .ok_or_else(|| XmlError::Syntax("expected quoted XML attribute value".into()))?;
        s = &s[1..];
        let val_end = s
            .find(quote)
            .ok_or(XmlError::UnexpectedEof)?;
        let val = unescape_xml(&s[..val_end])?;
        attrs.push((attr_name, val));
        s = s[val_end + 1..].trim_start();
    }
    Ok((name, attrs))
}

pub fn unescape_xml(s: &str) -> Result<String, XmlError> {
    if !s.contains('&') {
        return Ok(s.to_string());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after
            .find(';')
            .ok_or_else(|| XmlError::Syntax("unterminated XML entity".into()))?;
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                let cp = u32::from_str_radix(&ent[2..], 16)
                    .map_err(|_| XmlError::Syntax("invalid hex character reference".into()))?;
                let ch = char::from_u32(cp)
                    .ok_or_else(|| XmlError::Syntax("invalid XML codepoint".into()))?;
                out.push(ch);
            }
            _ if ent.starts_with('#') => {
                let cp = ent[1..]
                    .parse::<u32>()
                    .map_err(|_| XmlError::Syntax("invalid decimal character reference".into()))?;
                let ch = char::from_u32(cp)
                    .ok_or_else(|| XmlError::Syntax("invalid XML codepoint".into()))?;
                out.push(ch);
            }
            _ => return Err(XmlError::Syntax(format!("unknown XML entity `&{ent};`"))),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlistValue {
    String(String),
    Integer(i64),
    Real(f64),
    Boolean(bool),
    Data(Vec<u8>),
    Date(String),
    Array(Vec<PlistValue>),
    Dict(BTreeMap<String, PlistValue>),
}

/// Parse an Apple XML `<plist>` document with bounded node count and depth.
pub fn parse_plist(bytes: &[u8], max_depth: usize, max_nodes: usize) -> Result<PlistValue, XmlError> {
    let mut r = Reader::from_bytes(bytes)?;
    r.set_max_depth(max_depth);
    let mut nodes = 0usize;

    // Advance until `<plist>`
    loop {
        match r.read_event()? {
            Event::Start { name: "plist", .. } => break,
            Event::Decl | Event::DocType(_) | Event::Comment(_) => {}
            Event::Text(t) if t.trim().is_empty() => {}
            Event::Eof => return Err(XmlError::Syntax("missing <plist> root".into())),
            _ => return Err(XmlError::Syntax("unexpected root element before <plist>".into())),
        }
    }

    let val = read_plist_node(&mut r, &mut nodes, max_nodes)?
        .ok_or_else(|| XmlError::Syntax("empty <plist> document".into()))?;

    // Expect `</plist>`
    loop {
        match r.read_event()? {
            Event::End { name: "plist" } => break,
            Event::Text(t) if t.trim().is_empty() => {}
            Event::Comment(_) => {}
            _ => return Err(XmlError::Syntax("expected </plist>".into())),
        }
    }
    Ok(val)
}

fn read_plist_node(
    r: &mut Reader<'_>,
    nodes: &mut usize,
    max_nodes: usize,
) -> Result<Option<PlistValue>, XmlError> {
    loop {
        match r.read_event()? {
            Event::Text(t) if t.trim().is_empty() => continue,
            Event::Comment(_) => continue,
            Event::Empty { name: "true", .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return Ok(Some(PlistValue::Boolean(true)));
            }
            Event::Empty { name: "false", .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return Ok(Some(PlistValue::Boolean(false)));
            }
            Event::Empty { name: "dict", .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return Ok(Some(PlistValue::Dict(BTreeMap::new())));
            }
            Event::Empty { name: "array", .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return Ok(Some(PlistValue::Array(Vec::new())));
            }
            Event::Empty { name: "string", .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return Ok(Some(PlistValue::String(String::new())));
            }
            Event::Start { name, .. } => {
                *nodes += 1;
                if *nodes > max_nodes {
                    return Err(XmlError::NodeLimitExceeded);
                }
                return match name {
                    "dict" => {
                        let mut map = BTreeMap::new();
                        loop {
                            match r.read_event()? {
                                Event::Text(t) if t.trim().is_empty() => continue,
                                Event::Comment(_) => continue,
                                Event::End { name: "dict" } => break,
                                Event::Start { name: "key", .. } => {
                                    let k = read_text_until_end(r, "key")?;
                                    let v = read_plist_node(r, nodes, max_nodes)?
                                        .ok_or_else(|| XmlError::Syntax("missing plist dict value".into()))?;
                                    map.insert(k, v);
                                }
                                _ => return Err(XmlError::Syntax("expected <key> or </dict>".into())),
                            }
                        }
                        Ok(Some(PlistValue::Dict(map)))
                    }
                    "array" => {
                        let mut arr = Vec::new();
                        loop {
                            let next = read_plist_or_end(r, "array", nodes, max_nodes)?;
                            match next {
                                Some(v) => arr.push(v),
                                None => break,
                            }
                        }
                        Ok(Some(PlistValue::Array(arr)))
                    }
                    "string" => Ok(Some(PlistValue::String(read_text_until_end(r, "string")?))),
                    "date" => Ok(Some(PlistValue::Date(read_text_until_end(r, "date")?))),
                    "integer" => {
                        let t = read_text_until_end(r, "integer")?;
                        let v = t.trim().parse::<i64>().map_err(|_| {
                            XmlError::Syntax("invalid plist integer".into())
                        })?;
                        Ok(Some(PlistValue::Integer(v)))
                    }
                    "real" => {
                        let t = read_text_until_end(r, "real")?;
                        let v = t.trim().parse::<f64>().map_err(|_| {
                            XmlError::Syntax("invalid plist real".into())
                        })?;
                        Ok(Some(PlistValue::Real(v)))
                    }
                    "data" => {
                        let t = read_text_until_end(r, "data")?;
                        let clean: String = t.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                        let decoded = crate::base64::decode_standard(&clean)
                            .map_err(|_| XmlError::Syntax("invalid base64 in plist <data>".into()))?;
                        Ok(Some(PlistValue::Data(decoded)))
                    }
                    other => Err(XmlError::Syntax(format!("unexpected plist tag <{other}>"))),
                };
            }
            Event::End { name } => {
                let _ = name;
                return Ok(None);
            }
            Event::Eof => return Err(XmlError::UnexpectedEof),
            _ => return Err(XmlError::Syntax("unexpected XML token in plist".into())),
        }
    }
}

fn read_plist_or_end(
    r: &mut Reader<'_>,
    end_tag: &str,
    nodes: &mut usize,
    max_nodes: usize,
) -> Result<Option<PlistValue>, XmlError> {
    let _ = end_tag;
    read_plist_node(r, nodes, max_nodes)
}

fn read_text_until_end(r: &mut Reader<'_>, tag: &str) -> Result<String, XmlError> {
    let mut out = String::new();
    loop {
        match r.read_event()? {
            Event::Text(t) => out.push_str(&t),
            Event::CData(c) => out.push_str(c),
            Event::End { name } if name == tag => return Ok(out),
            _ => return Err(XmlError::Syntax(format!("expected </{tag}>"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_apple_entitlements_plist() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>aps-environment</key>
  <string>production &amp; verified</string>
  <key>get-task-allow</key>
  <false/>
  <key>ports</key>
  <array><integer>443</integer></array>
</dict>
</plist>"#;
        let PlistValue::Dict(dict) = parse_plist(xml, 16, 4096).unwrap() else {
            panic!("expected dict");
        };
        assert_eq!(
            dict.get("aps-environment"),
            Some(&PlistValue::String("production & verified".into()))
        );
        assert_eq!(dict.get("get-task-allow"), Some(&PlistValue::Boolean(false)));
        assert_eq!(
            dict.get("ports"),
            Some(&PlistValue::Array(vec![PlistValue::Integer(443)]))
        );
    }

    #[test]
    fn plist_enforces_max_nodes_on_empty_string_and_rejects_mismatched_closing_tags() {
        let many_empty = b"<plist><array><string/><string/><string/></array></plist>";
        assert_eq!(
            parse_plist(many_empty, 16, 3),
            Err(XmlError::NodeLimitExceeded)
        );

        let mismatched = b"<plist><array><integer>1</integer></dict></array></plist>";
        assert!(matches!(parse_plist(mismatched, 16, 64), Err(XmlError::Syntax(_))));
    }

    #[test]
    fn plist_depth_and_node_limits_are_inclusive() {
        let xml = b"<plist><array><string>A &amp; B</string><true/></array></plist>";
        assert_eq!(
            parse_plist(xml, 3, 3).unwrap(),
            PlistValue::Array(vec![
                PlistValue::String("A & B".into()),
                PlistValue::Boolean(true),
            ])
        );
        assert_eq!(parse_plist(xml, 2, 3), Err(XmlError::DepthExceeded));
        assert_eq!(parse_plist(xml, 3, 2), Err(XmlError::NodeLimitExceeded));
    }

    #[test]
    fn entities_decode_once_and_cdata_stays_literal() {
        let mut reader = Reader::from_str(
            r#"<row id="&#49;">&amp;lt;&#x2603;<![CDATA[&amp;]]></row>"#,
        );
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Start { name: "row", attrs: vec![("id", "1".into())] }
        );
        assert_eq!(reader.read_event().unwrap(), Event::Text("&lt;☃".into()));
        assert_eq!(reader.read_event().unwrap(), Event::CData("&amp;"));
        assert_eq!(reader.read_event().unwrap(), Event::End { name: "row" });
        assert_eq!(reader.read_event().unwrap(), Event::Eof);
        assert!(matches!(unescape_xml("&custom;"), Err(XmlError::Syntax(_))));
    }
}
