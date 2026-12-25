//! Documents by email: a draft with the document attached, to look over and send.
use crate::{print_setup::base64, printing, Error, Result};
use serde_json::{json, Value};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub message: String,
    /// Pages by name, attached as PDF.
    pub pages: Vec<(String, String)>,
}

/// Header text, encoded when it is not plain.
fn header(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.is_ascii() && text.len() < 900 {
        return text;
    }
    let mut words = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        // An encoded word may be 75 characters long.
        if word.len() + c.len_utf8() > 42 {
            words.push(std::mem::take(&mut word));
        }
        word.push(c);
    }
    words.push(word);
    words
        .iter()
        .map(|word| format!("=?utf-8?B?{}?=", base64(word.as_bytes())))
        .collect::<Vec<_>>()
        .join("\r\n ")
}

fn wrapped(bytes: &[u8]) -> String {
    let text = base64(bytes);
    let mut out = String::with_capacity(text.len() + text.len() / 38);
    for line in text.as_bytes().chunks(76) {
        out.extend(line.iter().map(|&b| char::from(b)));
        out.push_str("\r\n");
    }
    out
}

fn file_name(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .-_()".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    plain.trim().to_owned()
}

/// Addresses with commas between them.
pub fn addresses(text: &str) -> Result<String> {
    let list: Vec<&str> = text
        .split([',', ';'])
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .collect();
    for one in &list {
        let good = one.split_once('@').is_some_and(|(name, host)| {
            !name.is_empty() && host.contains('.') && !host.contains('@')
        });
        if !good
            || !one.is_ascii()
            || one.contains(|c: char| c.is_whitespace() || "<>\"".contains(c))
        {
            return Err(Error::Validation(format!("{one} is not an email address")));
        }
    }
    Ok(list.join(", "))
}

impl Mail {
    /// A message file that mail programs open as a draft ready to send.
    pub fn to_eml(&self) -> Result<Vec<u8>> {
        let mut mark = [0_u8; 12];
        getrandom::fill(&mut mark)
            .map_err(|e| Error::Validation(format!("Cannot prepare the email: {e}")))?;
        let mark: String = mark.iter().map(|b| format!("{b:02x}")).collect();
        let mut out = format!("X-Unsent: 1\r\nTo: {}\r\n", header(&addresses(&self.to)?));
        if !self.cc.trim().is_empty() {
            out += &format!("Cc: {}\r\n", header(&addresses(&self.cc)?));
        }
        out += &format!(
            "Subject: {}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"{mark}\"\r\n\r\n\
             --{mark}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            header(&self.subject),
            wrapped(self.message.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes())
        );
        for (name, page) in &self.pages {
            let name = file_name(name);
            out += &format!(
                "--{mark}\r\nContent-Type: application/pdf; name=\"{name}.pdf\"\r\nContent-Disposition: attachment; filename=\"{name}.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                wrapped(&printing::pdf(page)?)
            );
        }
        out += &format!("--{mark}--\r\n");
        Ok(out.into_bytes())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "to": self.to,
            "cc": self.cc,
            "subject": self.subject,
            "message": self.message,
            "attachments": self.pages.iter().map(|(name, _)| format!("{}.pdf", file_name(name))).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_are_well_formed() {
        let mail = Mail {
            to: "a@example.com; b@example.com".into(),
            subject: "Invoice ₹1,000\r\nBcc: x@example.com".into(),
            message: "Dear Asha\nThanks".into(),
            ..Mail::default()
        };
        let text = String::from_utf8(mail.to_eml().unwrap()).unwrap();
        assert!(text.contains("To: a@example.com, b@example.com\r\n"));
        assert!(text.contains("Subject: =?utf-8?B?"));
        assert!(!text.contains("Bcc"));
        assert!(text.contains(&base64("Dear Asha\r\nThanks".as_bytes())));
        assert!(text.lines().all(|line| line.len() < 200));
        for wrong in [
            "asha",
            "a@b",
            "a b@example.com",
            "a@example.com\nBcc: c@example.com",
        ] {
            assert!(addresses(wrong).is_err(), "{wrong}");
        }
    }
}
