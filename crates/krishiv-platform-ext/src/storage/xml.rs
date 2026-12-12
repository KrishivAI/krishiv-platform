// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The few XML reads the S3 backends need (ListObjectsV2, the STS `AssumeRole` answer, an `<Error>` body): the
//! text of named elements, with the five predefined entities and character references decoded. S3 and STS answer
//! with flat, known documents (no CDATA, no repeated element nested in itself), so no XML crate is needed.

/// The raw inner text of every `<tag>…</tag>` in `doc`, in order (an opening tag may carry attributes).
pub(crate) fn elements<'a>(doc: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = doc;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        // `<Key>` must not match `<KeyCount>`: the name ends at `>`, `/` or whitespace.
        let Some(next) = after.chars().next() else {
            break;
        };
        if next != '>' && next != '/' && !next.is_whitespace() {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            out.push("");
            rest = &after[gt + 1..];
            continue;
        }
        let body = &after[gt + 1..];
        let Some(end) = body.find(&close) else { break };
        out.push(&body[..end]);
        rest = &body[end + close.len()..];
    }
    out
}

/// `text` with `&`, `<`, `>` and `"` written as entities, for an element's content.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// The decoded text of the first `<tag>` in `doc`.
pub(crate) fn first(doc: &str, tag: &str) -> Option<String> {
    elements(doc, tag).first().and_then(|raw| text(raw))
}

/// `raw` with `&lt;`, `&gt;`, `&amp;`, `&quot;`, `&apos;`, `&#N;` and `&#xN;` decoded; `None` for a malformed
/// reference.
pub(crate) fn text(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after.find(';')?;
        let name = &after[..semi];
        let c = match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = name.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    name.strip_prefix('#')?.parse().ok()?
                };
                char::from_u32(code)?
            }
        };
        out.push(c);
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// `s` with `%XX` decoded and `+` read as a space (S3's `encoding-type=url`, as botocore decodes it); `None` when
/// an escape is malformed or the bytes are not UTF-8.
pub(crate) fn url_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::{elements, first, text, url_decode};

    #[test]
    fn elements_match_whole_names_only() {
        let doc = r#"<R xmlns="x"><KeyCount>2</KeyCount><Contents><Key>a</Key></Contents><Contents><Key>b&amp;c</Key></Contents><Empty/></R>"#;
        assert_eq!(elements(doc, "Contents").len(), 2);
        assert_eq!(elements(doc, "Key"), vec!["a", "b&amp;c"]);
        assert_eq!(first(doc, "KeyCount").as_deref(), Some("2"));
        assert_eq!(elements(doc, "Empty"), vec![""]);
        assert_eq!(first(doc, "R").map(|s| s.len() > 10), Some(true));
        assert_eq!(first(doc, "Missing"), None);
        assert!(elements("<Key>unclosed", "Key").is_empty());
        assert!(elements("<Key", "Key").is_empty());
    }

    #[test]
    fn text_decodes_entities_and_references() {
        assert_eq!(
            text("a&lt;b&gt;&amp;&quot;&apos;&#65;&#x42;").as_deref(),
            Some("a<b>&\"'AB")
        );
        assert_eq!(text("plain").as_deref(), Some("plain"));
        assert_eq!(text("&nope;"), None);
        assert_eq!(text("&amp"), None);
        assert_eq!(text("&#xZZ;"), None);
        assert_eq!(text("&#1114112;"), None);
    }

    #[test]
    fn url_decode_reads_plus_as_space() {
        assert_eq!(
            url_decode("a+b%2Bc%2F%E2%82%AC").as_deref(),
            Some("a b+c/€")
        );
        assert_eq!(url_decode("%2"), None);
        assert_eq!(url_decode("%ZZ"), None);
        assert_eq!(url_decode("%FF"), None);
    }
}
