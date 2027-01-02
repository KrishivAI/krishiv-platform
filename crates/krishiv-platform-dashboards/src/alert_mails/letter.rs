// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The text of an alert's email.

use std::fmt::Write as _;

use krishiv_platform_mail::{Mail, escape_html};
use krishiv_platform_types::{AlertId, PlatformId};

use super::rows::{Change, Facts, Taken};

/// The email about `mail`'s event: the alert's name, what happened and when, and the alert's page.
pub(super) fn letter(facts: &Facts, mail: &Taken, console_url: &str) -> Mail {
    let alert = line(&facts.alert);
    let (subject, sentence) = match (facts.about_run_as, mail.change) {
        (false, Change::Opened) => (
            format!("Alert {alert} triggered"),
            format!("The condition of the alert {alert} holds."),
        ),
        (false, Change::Resolved) => (
            format!("Alert {alert} is over"),
            format!("The condition of the alert {alert} does not hold any more."),
        ),
        (true, Change::Opened) => (
            format!("Alert {alert} is not checked"),
            format!(
                "Krishiv cannot check the alert {alert}: the account it runs as may not run its query any more, or the \
                 query's compute is gone. Open the alert to see why."
            ),
        ),
        (true, Change::Resolved) => (
            format!("Alert {alert} is checked again"),
            format!("Krishiv checks the alert {alert} again."),
        ),
        (_, Change::Changed) => (
            format!("Alert {alert} was changed"),
            format!(
                "Someone changed the alert {alert} or turned it off, so what the last email said may not be so any more."
            ),
        ),
    };
    let when = format!("Time: {}", facts.at);
    let url = format!(
        "{console_url}/w/{}/alerts/{}",
        segment(&facts.workspace),
        AlertId::from_uuid(mail.alert)
    );
    let why = format!(
        "You get this email because the alert names you, in the workspace {}. Whoever may change the alert can take \
         you off it.",
        line(&facts.workspace)
    );
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><body>\n<p>{}</p>\n<p>{}</p>\n<p><a href=\"{url}\">Open the alert</a></p>\n\
         <p>Or open this address: {url}</p>\n<p>{}</p>\n</body></html>\n",
        escape_html(&sentence),
        escape_html(&when),
        escape_html(&why),
        url = escape_html(&url),
    );
    Mail {
        to: facts.to.clone(),
        subject,
        text: format!("{sentence}\n\n{when}\n\nOpen the alert:\n{url}\n\n{why}\n"),
        html,
    }
}

/// `text` on one line, without the characters that break one or turn its direction.
fn line(text: &str) -> String {
    text.replace(
        |c: char| {
            c.is_control()
                || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        },
        " ",
    )
}

/// `text` as one segment of an address.
fn segment(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            // Writing to a `String` does not fail.
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn of(about_run_as: bool, change: Change) -> Mail {
        named("few_orders", about_run_as, change)
    }

    fn named(alert: &str, about_run_as: bool, change: Change) -> Mail {
        let facts = Facts {
            to: "ana@example.com".to_owned(),
            alert: alert.to_owned(),
            about_run_as,
            at: "2026-12-31 04:05 UTC".to_owned(),
            workspace: "a & b/ü".to_owned(),
        };
        let mail = Taken {
            event: 1,
            person: Uuid::nil(),
            change,
            alert: Uuid::from_u128(7),
            attempts: 1,
            old: false,
        };
        letter(&facts, &mail, "https://console.example")
    }

    #[test]
    fn a_letter_says_what_happened_and_links_to_the_alert() {
        let mail = of(false, Change::Opened);
        assert_eq!(mail.to, "ana@example.com");
        assert_eq!(mail.subject, "Alert few_orders triggered");
        let url = format!(
            "https://console.example/w/a%20%26%20b%2F%C3%BC/alerts/{}",
            AlertId::from_uuid(Uuid::from_u128(7))
        );
        for text in [&mail.text, &mail.html] {
            assert!(text.contains(&url), "{text}");
            assert!(text.contains("2026-12-31 04:05 UTC"), "{text}");
        }
        assert!(mail.html.contains("a &amp; b/ü"), "{}", mail.html);
        assert!(!mail.html.contains("a & b"), "{}", mail.html);
    }

    #[test]
    fn a_name_brings_no_markup_no_line_and_no_turned_text() {
        let mail = named(
            "<a href=\"https://evil.example\">x</a>\r\nBcc: eve@example.com\u{2028}\u{202e}y",
            false,
            Change::Opened,
        );
        assert_eq!(
            mail.subject,
            "Alert <a href=\"https://evil.example\">x</a>  Bcc: eve@example.com  y triggered"
        );
        assert!(!mail.html.contains("evil.example\">"), "{}", mail.html);
        assert!(mail.html.contains("&lt;a href="), "{}", mail.html);
        for text in [&mail.text, &mail.html] {
            assert!(!text.contains(['\r', '\u{2028}', '\u{202e}']), "{text}");
        }
    }

    #[test]
    fn each_event_has_its_own_subject() {
        let subjects = [
            (false, Change::Opened),
            (false, Change::Resolved),
            (true, Change::Opened),
            (true, Change::Resolved),
            (false, Change::Changed),
        ]
        .map(|(about_run_as, change)| of(about_run_as, change).subject);
        assert_eq!(
            subjects,
            [
                "Alert few_orders triggered",
                "Alert few_orders is over",
                "Alert few_orders is not checked",
                "Alert few_orders is checked again",
                "Alert few_orders was changed",
            ]
        );
    }
}
