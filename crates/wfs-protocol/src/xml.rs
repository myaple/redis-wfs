//! A minimal namespace-aware XML DOM for request parsing, plus escaping helpers for
//! the hand-written (fast) encoders.
//!
//! Requests are small, so a DOM keeps the FES/GML interpretation code simple. The
//! parser never resolves DTDs or external entities.

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

pub const NS_WFS: &str = "http://www.opengis.net/wfs";
pub const NS_WFS2: &str = "http://www.opengis.net/wfs/2.0";
pub const NS_OGC: &str = "http://www.opengis.net/ogc";
pub const NS_FES2: &str = "http://www.opengis.net/fes/2.0";
pub const NS_GML: &str = "http://www.opengis.net/gml";
pub const NS_GML32: &str = "http://www.opengis.net/gml/3.2";
pub const NS_OWS: &str = "http://www.opengis.net/ows";
pub const NS_OWS11: &str = "http://www.opengis.net/ows/1.1";
pub const NS_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
pub const NS_XLINK: &str = "http://www.w3.org/1999/xlink";

/// An element: namespace URI, local name, attributes and children.
#[derive(Debug, Clone, Default)]
pub struct Element {
    pub ns: Option<String>,
    pub name: String,
    /// `(namespace, local name, value)`.
    pub attrs: Vec<(Option<String>, String, String)>,
    pub children: Vec<Element>,
    /// Concatenated direct text content.
    pub text: String,
}

impl Element {
    /// Attribute by local name (any namespace).
    pub fn attr(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(_, n, _)| n == local)
            .map(|(_, _, v)| v.as_str())
    }

    /// Attribute by local name, case-insensitive.
    pub fn attr_ci(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(_, n, _)| n.eq_ignore_ascii_case(local))
            .map(|(_, _, v)| v.as_str())
    }

    /// First child with the given local name.
    pub fn child(&self, local: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == local)
    }

    pub fn children_named<'a>(&'a self, local: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == local)
    }

    /// Trimmed text of this element including all descendants.
    pub fn deep_text(&self) -> String {
        let mut s = self.text.clone();
        for c in &self.children {
            s.push_str(&c.deep_text());
        }
        s.trim().to_string()
    }

    pub fn trimmed_text(&self) -> &str {
        self.text.trim()
    }
}

/// Parse an XML document into its root element.
pub fn parse(input: &[u8]) -> Result<Element, String> {
    let mut reader = NsReader::from_reader(input);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    let mut buf = Vec::new();
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut depth_guard = 0usize;
    loop {
        let (ns, ev) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|e| format!("XML parse error: {e}"))?;
        let ns_str = match ns {
            ResolveResult::Bound(n) => Some(String::from_utf8_lossy(n.as_ref()).into_owned()),
            _ => None,
        };
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                depth_guard += 1;
                if depth_guard > 256 {
                    return Err("XML document nested too deeply".into());
                }
                let mut el = Element {
                    ns: ns_str,
                    name: String::from_utf8_lossy(e.local_name().as_ref()).into_owned(),
                    ..Default::default()
                };
                for a in e.attributes() {
                    let a = a.map_err(|e| format!("XML attribute error: {e}"))?;
                    let key = a.key;
                    if key.as_ref().starts_with(b"xmlns") {
                        continue;
                    }
                    let (ans, local) = reader.resolve_attribute(key);
                    let ans = match ans {
                        ResolveResult::Bound(n) => {
                            Some(String::from_utf8_lossy(n.as_ref()).into_owned())
                        }
                        _ => None,
                    };
                    let value = a
                        .unescape_value()
                        .map_err(|e| format!("XML attribute error: {e}"))?
                        .into_owned();
                    el.attrs.push((
                        ans,
                        String::from_utf8_lossy(local.as_ref()).into_owned(),
                        value,
                    ));
                }
                if matches!(ev, Event::Empty(_)) {
                    depth_guard -= 1;
                    match stack.last_mut() {
                        Some(p) => p.children.push(el),
                        None => root = Some(el),
                    }
                } else {
                    stack.push(el);
                }
            }
            Event::End(_) => {
                depth_guard = depth_guard.saturating_sub(1);
                let el = stack.pop().ok_or("unbalanced XML")?;
                match stack.last_mut() {
                    Some(p) => p.children.push(el),
                    None => root = Some(el),
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(
                        &t.xml_content()
                            .map_err(|e| format!("XML text error: {e}"))?,
                    );
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(&t.into_inner()));
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        top.text.push(c);
                    } else {
                        let name = r.decode().map_err(|e| format!("XML entity error: {e}"))?;
                        match quick_xml::escape::resolve_xml_entity(&name) {
                            Some(v) => top.text.push_str(v),
                            None => return Err(format!("unknown XML entity &{name};")),
                        }
                    }
                }
            }
            Event::DocType(_) => return Err("DOCTYPE declarations are not allowed".into()),
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !stack.is_empty() {
        return Err("unexpected end of XML document".into());
    }
    root.ok_or_else(|| "empty XML document".into())
}

/// Escape text content.
#[inline]
pub fn escape_into(out: &mut String, s: &str) {
    if !s
        .bytes()
        .any(|b| matches!(b, b'<' | b'>' | b'&' | b'"' | b'\'') || b < 0x20)
    {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {} // not representable in XML 1.0
            c => out.push(c),
        }
    }
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    escape_into(&mut o, s);
    o
}

/// Strip a namespace prefix from a QName.
pub fn local_part(qname: &str) -> &str {
    let q = qname.trim();
    match q.rsplit_once(':') {
        // `{uri}name` Clark notation or `prefix:name`
        Some((_, l)) if !q.starts_with('{') => l,
        _ => q.rsplit_once('}').map(|(_, l)| l).unwrap_or(q),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_with_namespaces() {
        let x = br#"<?xml version="1.0"?>
<wfs:GetFeature xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:fes="http://www.opengis.net/fes/2.0" service="WFS" version="2.0.0">
  <wfs:Query typeNames="ns:obs"><fes:Filter><fes:PropertyIsEqualTo><fes:ValueReference>a</fes:ValueReference><fes:Literal>x &amp; y &#65;<![CDATA[<z>]]></fes:Literal></fes:PropertyIsEqualTo></fes:Filter></wfs:Query>
</wfs:GetFeature>"#;
        let root = parse(x).unwrap();
        assert_eq!(root.name, "GetFeature");
        assert_eq!(root.ns.as_deref(), Some(NS_WFS2));
        assert_eq!(root.attr("version"), Some("2.0.0"));
        let lit = root
            .child("Query")
            .unwrap()
            .child("Filter")
            .unwrap()
            .child("PropertyIsEqualTo")
            .unwrap()
            .child("Literal")
            .unwrap();
        assert_eq!(lit.trimmed_text(), "x & y A<z>");
    }

    #[test]
    fn rejects_doctype_and_garbage() {
        assert!(parse(br#"<!DOCTYPE x [<!ENTITY a "b">]><x>&a;</x>"#).is_err());
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"").is_err());
    }

    #[test]
    fn escaping() {
        assert_eq!(escape("a<b&\"c'"), "a&lt;b&amp;&quot;c&apos;");
        assert_eq!(local_part("ns:obs"), "obs");
        assert_eq!(local_part("{http://x}obs"), "obs");
        assert_eq!(local_part("obs"), "obs");
    }
}
