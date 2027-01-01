// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The message: a text and an HTML part (RFC 5322, RFC 2045 to 2047). Names and subjects come from people, so a control
//! character in any header value is refused, and whatever is not plain text is written as encoded words.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use lettre::Address;
use lettre::address::Envelope;
use uuid::Uuid;

use crate::server::Server;

/// One mail to one person.
#[derive(Clone)]
pub struct Mail {
    /// The recipient's address.
    pub to: String,
    /// The subject, one line.
    pub subject: String,
    /// The text part.
    pub text: String,
    /// The HTML part; every value put into it goes through [`escape_html`].
    pub html: String,
}

impl fmt::Debug for Mail {
    /// Neither the address nor the parts: a part can hold a sign-in link.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mail(<redacted>)")
    }
}

/// `text` as HTML text or a quoted attribute's value.
#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Which part of a mail cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unwritable {
    /// The sender's address or name.
    Sender,
    /// The recipient's address.
    Recipient,
    /// The subject or the parts.
    Message,
}

/// The longest line of a body written as it is (RFC 5322 allows 998 characters).
const LINE: usize = 900;

/// The bytes in one encoded word: with its frame and the longest header name before it, a line stays under the 76
/// characters of RFC 2047.
const WORD: usize = 39;

/// The envelope and the bytes of `mail` from `server`'s sender.
pub(crate) fn compose(server: &Server, mail: &Mail) -> Result<(Envelope, Vec<u8>), Unwritable> {
    let one_line = |text: &str| !text.chars().any(char::is_control);
    if !one_line(&server.from_name) || !one_line(&server.from_address) {
        return Err(Unwritable::Sender);
    }
    let from: Address = server
        .from_address
        .parse()
        .map_err(|_| Unwritable::Sender)?;
    if !one_line(&mail.to) {
        return Err(Unwritable::Recipient);
    }
    let to: Address = mail.to.parse().map_err(|_| Unwritable::Recipient)?;
    if !one_line(&mail.subject) {
        return Err(Unwritable::Message);
    }
    let date = jiff::fmt::rfc2822::to_string(&Timestamp::now().to_zoned(TimeZone::UTC))
        .map_err(|_| Unwritable::Message)?;
    let sender = if server.from_name.is_empty() {
        from.to_string()
    } else {
        format!("{}\r\n <{from}>", name(&server.from_name))
    };
    // Random, so no part can hold it.
    let boundary = Uuid::new_v4().simple();
    // `Auto-Submitted`: an answering machine does not answer it (RFC 3834).
    let message = format!(
        "From: {sender}\r\n\
         To: {to}\r\n\
         Subject: {subject}\r\n\
         Date: {date}\r\n\
         Message-ID: <{id}@{domain}>\r\n\
         Auto-Submitted: auto-generated\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\
         \r\n\
         --{boundary}\r\n{text}\r\n\
         --{boundary}\r\n{html}\r\n\
         --{boundary}--\r\n",
        subject = subject(&mail.subject),
        id = Uuid::new_v4(),
        domain = from.domain(),
        text = part("plain", &mail.text),
        html = part("html", &mail.html),
    );
    let envelope = Envelope::new(Some(from), vec![to]).map_err(|_| Unwritable::Recipient)?;
    Ok((envelope, message.into_bytes()))
}

/// A sender's name: letters, digits and spaces as they are, everything else encoded, so no quote, comma or angle
/// bracket of a name is read as part of an address.
fn name(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == ' ';
    if text.len() <= WORD && text.chars().all(plain) {
        text.to_owned()
    } else {
        encoded_words(text)
    }
}

/// A subject: a short one in printable ASCII as it is, unless it could be read as an encoded word.
fn subject(text: &str) -> String {
    let plain = |c: char| c.is_ascii_graphic() || c == ' ';
    if text.len() <= 60 && text.chars().all(plain) && !text.contains("=?") {
        text.to_owned()
    } else {
        encoded_words(text)
    }
}

/// `text` as encoded words (RFC 2047), one on a line; a character is never split over two.
fn encoded_words(text: &str) -> String {
    let mut words = vec![String::new()];
    for c in text.chars() {
        if words
            .last()
            .is_none_or(|word| word.len() + c.len_utf8() > WORD)
        {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut() {
            word.push(c);
        }
    }
    let words: Vec<String> = words
        .iter()
        .map(|word| format!("=?UTF-8?B?{}?=", STANDARD.encode(word)))
        .collect();
    words.join("\r\n ")
}

/// One part with its headers: ASCII text with lines of a permitted length as it is, anything else in base64.
fn part(kind: &str, body: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let plain = |c: char| c.is_ascii_graphic() || matches!(c, ' ' | '\t' | '\n');
    let (encoding, body) = if body.chars().all(plain) && body.lines().all(|line| line.len() <= LINE)
    {
        ("7bit", body.replace('\n', "\r\n"))
    } else {
        let mut lines = String::new();
        // 57 bytes are a line of 76 characters.
        for chunk in body.replace('\n', "\r\n").as_bytes().chunks(57) {
            lines.push_str(&STANDARD.encode(chunk));
            lines.push_str("\r\n");
        }
        ("base64", lines)
    };
    format!(
        "Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n{body}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Encryption;

    fn server(from_name: &str) -> Server {
        Server {
            host: "mail.example".to_owned(),
            port: 465,
            encryption: Encryption::Tls,
            login: None,
            from_address: "data@example.com".to_owned(),
            from_name: from_name.to_owned(),
        }
    }

    fn mail(to: &str, subject: &str) -> Mail {
        Mail {
            to: to.to_owned(),
            subject: subject.to_owned(),
            text: "Hello".to_owned(),
            html: "<p>Hello</p>".to_owned(),
        }
    }

    #[test]
    fn a_line_break_never_becomes_a_header() {
        let good = mail("ana@example.com", "Join");
        assert_eq!(
            compose(&server("A\r\nBcc: x@example.com"), &good).err(),
            Some(Unwritable::Sender)
        );
        assert_eq!(
            compose(
                &server(""),
                &mail("ana@example.com", "Join\nBcc: x@example.com")
            )
            .err(),
            Some(Unwritable::Message)
        );
        for to in [
            "ana",
            "ana@example.com\r\nBcc: x@example.com",
            "a@b.com, c@d.com",
        ] {
            assert_eq!(
                compose(&server(""), &mail(to, "Join")).err(),
                Some(Unwritable::Recipient),
                "{to:?}"
            );
        }
    }

    #[test]
    fn names_in_any_script_are_encoded_and_the_message_is_ascii() -> Result<(), String> {
        let from = server("\"Zoë\" <x@evil.example>, 東京");
        let mut mail = mail("ana@example.com", "Einladung für 東京");
        mail.text = "Grüße".to_owned();
        let (envelope, bytes) = compose(&from, &mail).map_err(|e| format!("{e:?}"))?;
        assert!(bytes.is_ascii());
        assert_eq!(envelope.to().len(), 1);
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("x@evil.example"), "{text}");
        assert!(text.contains("Auto-Submitted: auto-generated"));
        assert!(text.contains("@example.com>"));
        Ok(())
    }

    #[test]
    fn long_and_foreign_values_keep_every_character_in_short_lines() -> Result<(), String> {
        let title = "東京 é =?UTF-8?B?eA==?= ".repeat(12);
        let words = encoded_words(&title);
        let mut read = Vec::new();
        for line in words.split("\r\n ") {
            assert!(line.len() <= 64, "{line}");
            let word = line
                .strip_prefix("=?UTF-8?B?")
                .and_then(|rest| rest.strip_suffix("?="))
                .ok_or(line)?;
            let bytes = STANDARD.decode(word).map_err(|e| e.to_string())?;
            // Each word is whole characters.
            assert!(std::str::from_utf8(&bytes).is_ok());
            read.extend(bytes);
        }
        assert_eq!(String::from_utf8(read).map_err(|e| e.to_string())?, title);

        assert_eq!(subject("Join Acme, Inc. (data)"), "Join Acme, Inc. (data)");
        assert!(subject("=?UTF-8?B?eA==?=").starts_with("=?UTF-8?B?PT9"));
        assert_eq!(name("Acme Data"), "Acme Data");
        assert!(name("Acme, Inc.").starts_with("=?UTF-8?B?"));
        Ok(())
    }

    #[test]
    fn a_part_is_plain_or_base64_with_short_lines() -> Result<(), String> {
        assert_eq!(
            part("plain", "a\nb\r\nc"),
            "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\na\r\nb\r\nc"
        );
        for body in [
            "x".repeat(2000),
            "Grüße\nTokio".to_owned(),
            "a\rb\0".to_owned(),
        ] {
            let written = part("html", &body);
            let (head, lines) = written.split_once("\r\n\r\n").ok_or("no body")?;
            assert!(head.ends_with("Content-Transfer-Encoding: base64"));
            assert!(lines.lines().all(|line| line.len() <= 76));
            let bytes = STANDARD
                .decode(lines.replace("\r\n", ""))
                .map_err(|e| e.to_string())?;
            assert_eq!(
                String::from_utf8(bytes).map_err(|e| e.to_string())?,
                body.replace('\n', "\r\n")
            );
        }
        Ok(())
    }

    #[test]
    fn html_values_are_text() {
        assert_eq!(
            escape_html(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert!(!format!("{:?}", mail("ana@example.com", "Join")).contains("ana"));
    }
}
