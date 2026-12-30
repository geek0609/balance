//! What a company adds to the documents it prints: a logo, a signature, terms
//! and a UPI code to pay by.
use crate::sharing::Cached as _;
use crate::{gst::qr_svg, tables::escape, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::fmt::Write;

pub(crate) const TABLES: &[&str] = &["print_setups"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS print_setups(
            company_id INTEGER PRIMARY KEY REFERENCES companies(id),
            logo TEXT NOT NULL,
            signature TEXT NOT NULL,
            terms TEXT NOT NULL,
            upi TEXT NOT NULL,
            copies INTEGER NOT NULL CHECK(copies BETWEEN 1 AND 3)
        );",
    )?;
    Ok(())
}

/// The bank account that invoices ask to be paid into.
pub(crate) fn migrate_bank(conn: &Connection) -> Result<()> {
    let there: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('print_setups') WHERE name = 'bank_id')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        conn.execute_batch("ALTER TABLE print_setups ADD COLUMN bank_id INTEGER;")?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintSetup {
    /// Pictures as data addresses, so that a printed page needs no other file.
    pub logo: String,
    pub signature: String,
    pub terms: String,
    pub upi: String,
    /// Copies of a sales invoice.
    pub copies: u32,
    /// Bank ledger to be paid into. The first one with an account number
    /// when it is not chosen.
    pub bank: Option<i64>,
}

impl Default for PrintSetup {
    fn default() -> Self {
        Self {
            logo: String::new(),
            signature: String::new(),
            terms: String::new(),
            upi: String::new(),
            copies: 1,
            bank: None,
        }
    }
}

const LARGEST: usize = 500 * 1024;

/// A PNG or JPEG file as an address that carries the picture itself.
pub fn picture(bytes: &[u8]) -> Result<String> {
    let kind = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpeg"
    } else {
        return Err(Error::Validation("Choose a PNG or JPEG picture".into()));
    };
    if bytes.len() > LARGEST {
        return Err(Error::Validation(
            "The picture is larger than 500 KB. Save a smaller one".into(),
        ));
    }
    Ok(format!("data:image/{kind};base64,{}", base64(bytes)))
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let group = part
            .iter()
            .fold(0_u32, |group, byte| group << 8 | u32::from(*byte))
            << (8 * (3 - part.len()));
        for index in 0..4 {
            text.push(if index <= part.len() {
                DIGITS[(group >> (18 - 6 * index) & 63) as usize].into()
            } else {
                '='
            });
        }
    }
    text
}

impl PrintSetup {
    pub(crate) fn logo_html(&self) -> String {
        if self.logo.is_empty() {
            String::new()
        } else {
            format!("<img src=\"{}\" alt=\"\" style=\"float:left;max-height:18mm;max-width:45mm;margin:0 10px 4px 0\">", self.logo)
        }
    }

    pub(crate) fn signature_html(&self) -> String {
        if self.signature.is_empty() {
            "<div class=\"sign\">Authorised signatory</div>".into()
        } else {
            format!("<div class=\"sign\" style=\"padding-top:4px\"><img src=\"{}\" alt=\"\" style=\"max-height:14mm;max-width:50mm\"><br>Authorised signatory</div>", self.signature)
        }
    }

    pub(crate) fn terms_html(&self) -> String {
        if self.terms.is_empty() {
            String::new()
        } else {
            format!(
                "<div class=\"block\"><span class=\"label\">Terms</span><br>{}</div>",
                escape(&self.terms).replace('\n', "<br>")
            )
        }
    }

    /// A code any UPI app can pay by, filled in with the amount and number.
    pub(crate) fn upi_html(&self, name: &str, amount: i64, number: &str) -> Result<String> {
        if self.upi.is_empty() || amount <= 0 {
            return Ok(String::new());
        }
        let address = format!(
            "upi://pay?pa={}&pn={}&am={}.{:02}&cu=INR&tn={}",
            encoded(&self.upi),
            encoded(name),
            amount / 100,
            amount % 100,
            encoded(number)
        );
        Ok(format!(
            "<div class=\"qr\" style=\"text-align:center;height:auto\">{}<span class=\"label\">Pay by UPI</span></div>",
            qr_svg(&address)?
        ))
    }
}

pub(crate) fn encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-._~@".contains(&byte) {
            out.push(byte.into());
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

/// The same sheet several times, each marked with who it is for.
pub(crate) fn copies(page: &str, count: u32) -> String {
    const MARKS: [&str; 3] = [
        "Original for recipient",
        "Duplicate for transporter",
        "Triplicate for supplier",
    ];
    let parts = page
        .split_once("<body>")
        .and_then(|(head, rest)| Some((head, rest.strip_suffix("</body></html>")?)));
    let (Some((head, body)), true) = (parts, count > 1) else {
        return page.to_owned();
    };
    let mut out = format!("{head}<body>");
    for (index, mark) in MARKS.iter().take(count as usize).enumerate() {
        // Without a transporter there are two copies, and the second stays.
        let mark = if count == 2 && index == 1 {
            "Duplicate for supplier"
        } else {
            mark
        };
        let rule = if index + 1 < count as usize {
            "break-after:page"
        } else {
            ""
        };
        let _ = write!(
            out,
            "<div style=\"{rule}\"><div class=\"label\" style=\"text-align:right\">{mark}</div>{body}</div>"
        );
    }
    out.push_str("</body></html>");
    out
}

/// Pages of the same style one after the other, each on a new sheet.
pub(crate) fn joined(pages: &[String], title: &str) -> Result<String> {
    let cannot = || Error::Validation("Cannot join the pages".into());
    // The first page brings the style, under a title for all of them.
    let first = pages.first().ok_or_else(cannot)?;
    let (head, _) = first.split_once("<body>").ok_or_else(cannot)?;
    let (before, rest) = head.split_once("<title>").ok_or_else(cannot)?;
    let (_, after) = rest.split_once("</title>").ok_or_else(cannot)?;
    let mut out = format!(
        "{before}<title>{}</title>{after}<body>",
        crate::tables::escape(title)
    );
    for (index, page) in pages.iter().enumerate() {
        let body = page
            .split_once("<body>")
            .and_then(|(_, rest)| rest.strip_suffix("</body></html>"))
            .ok_or_else(cannot)?;
        let rule = if index + 1 < pages.len() {
            "break-after:page"
        } else {
            ""
        };
        let _ = write!(out, "<div style=\"{rule}\">{body}</div>");
    }
    out.push_str("</body></html>");
    Ok(out)
}

impl Store {
    pub fn print_setup(&self, company: i64) -> Result<PrintSetup> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT logo, signature, terms, upi, copies, bank_id FROM print_setups WHERE company_id = ?1",
            )?
            .query_row([company], |r| {
                Ok(PrintSetup {
                    logo: r.get(0)?,
                    signature: r.get(1)?,
                    terms: r.get(2)?,
                    upi: r.get(3)?,
                    copies: r.get(4)?,
                    bank: r.get(5)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_print_setup(&mut self, company: i64, setup: &PrintSetup) -> Result<()> {
        let upi = setup.upi.trim();
        if !upi.is_empty() && (upi.split('@').count() != 2 || upi.contains(char::is_whitespace)) {
            return Err(Error::Validation(
                "A UPI address looks like name@bank".into(),
            ));
        }
        if !(1..=3).contains(&setup.copies) {
            return Err(Error::Validation("Print 1, 2 or 3 copies".into()));
        }
        if let Some(bank) = setup.bank {
            let ours: bool = self.conn.read_row(
                &format!(
                    "{} SELECT EXISTS(SELECT 1 FROM ledgers WHERE company_id = ?1 AND id = ?2
                       AND group_id IN (SELECT id FROM bank))",
                    crate::banking::BANKS
                ),
                [company, bank],
                |r| r.get(0),
            )?;
            if !ours {
                return Err(Error::Validation(
                    "Choose a ledger under Bank Accounts to be paid into".into(),
                ));
            }
        }
        self.conn.change(
            "INSERT INTO print_setups(company_id, logo, signature, terms, upi, copies, bank_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(company_id) DO UPDATE SET logo = excluded.logo, signature = excluded.signature,
                 terms = excluded.terms, upi = excluded.upi, copies = excluded.copies,
                 bank_id = excluded.bank_id",
            params![company, setup.logo, setup.signature, setup.terms.trim(), upi, setup.copies, setup.bank],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_embedded_and_copies_marked() {
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"M"), "TQ==");
        assert!(picture(b"GIF89a").is_err());
        let page = "<html><head></head><body><h1>Invoice</h1></body></html>";
        assert_eq!(copies(page, 1), page);
        let three = copies(page, 3);
        assert_eq!(three.matches("<h1>").count(), 3);
        assert!(three.contains("Triplicate for supplier"));
        assert_eq!(encoded("A & B"), "A%20%26%20B");
    }
}
