//! Reads companies, masters, vouchers and closing balances from a running
//! TallyPrime or Tally.ERP 9 through its local HTTP gateway. Nothing in Tally
//! is changed unless books are sent to it with `send`.
use crate::{
    migration::source::{date, decode_text},
    tables::escape,
    Error, Result, TallyData,
};
use chrono::{Datelike, Days, Months, NaiveDate};
use std::{
    collections::HashSet,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};

/// More than any month of vouchers should need, and a guard against a
/// runaway response.
const MAX_RESPONSE: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TallyLink {
    pub host: String,
    pub port: u16,
}

impl Default for TallyLink {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: 9000,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TallyCompany {
    pub name: String,
    pub books_from: Option<String>,
    pub last_voucher: Option<String>,
}

fn offline(link: &TallyLink, error: &dyn std::fmt::Display) -> Error {
    Error::Validation(format!(
        "Tally is not answering on {}:{} ({error}). Open the company in Tally, then under F1 Help > Settings > Connectivity let Tally act as a server on this port.",
        link.host, link.port
    ))
}

/// Split an HTTP response into its body, undoing chunked transfer coding.
fn body(response: &[u8]) -> Result<Vec<u8>> {
    let bad = || Error::Validation("Tally sent an incomplete answer. Try again.".into());
    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(bad)?;
    let head = String::from_utf8_lossy(&response[..split]).to_lowercase();
    let mut rest = &response[split + 4..];
    if !head
        .lines()
        .next()
        .is_some_and(|line| line.contains(" 200"))
    {
        return Err(Error::Validation(format!(
            "Tally refused the request: {}",
            head.lines().next().unwrap_or_default()
        )));
    }
    let header = |name: &str| {
        head.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':').map(str::trim))
            .map(str::to_owned)
    };
    if header("transfer-encoding").is_some_and(|value| value.contains("chunked")) {
        let mut out = Vec::new();
        loop {
            let end = rest.windows(2).position(|w| w == b"\r\n").ok_or_else(bad)?;
            let size = std::str::from_utf8(&rest[..end])
                .ok()
                .and_then(|text| usize::from_str_radix(text.split(';').next()?.trim(), 16).ok())
                .ok_or_else(bad)?;
            if size == 0 {
                return Ok(out);
            }
            let start = end + 2;
            let part = start
                .checked_add(size)
                .and_then(|stop| rest.get(start..stop))
                .ok_or_else(bad)?;
            out.extend_from_slice(part);
            rest = rest.get(start + size + 2..).ok_or_else(bad)?;
        }
    }
    if let Some(length) = header("content-length").and_then(|n| n.parse::<usize>().ok()) {
        if rest.len() < length {
            return Err(bad());
        }
        rest = &rest[..length];
    }
    Ok(rest.to_vec())
}

fn envelope(kind: &str, id: &str, variables: &str, extra: &str) -> String {
    format!(
        "<ENVELOPE><HEADER><VERSION>1</VERSION><TALLYREQUEST>Export</TALLYREQUEST><TYPE>{kind}</TYPE><ID>{id}</ID></HEADER>\
         <BODY><DESC><STATICVARIABLES><SVEXPORTFORMAT>XML (Data Interchange)</SVEXPORTFORMAT>{variables}</STATICVARIABLES>{extra}</DESC></BODY></ENVELOPE>"
    )
}

fn collection(name: &str, object: &str, fetch: &str) -> String {
    format!(
        "<TDL><TDLMESSAGE><COLLECTION NAME=\"{name}\" ISMODIFY=\"No\"><TYPE>{object}</TYPE><NATIVEMETHOD>{}</NATIVEMETHOD></COLLECTION></TDLMESSAGE></TDL>",
        fetch.replace(',', "</NATIVEMETHOD><NATIVEMETHOD>")
    )
}

fn company_variable(company: &str) -> String {
    format!("<SVCURRENTCOMPANY>{}</SVCURRENTCOMPANY>", escape(company))
}

fn period(from: NaiveDate, to: NaiveDate) -> String {
    format!(
        "<SVFROMDATE TYPE=\"Date\">{}</SVFROMDATE><SVTODATE TYPE=\"Date\">{}</SVTODATE>",
        from.format("%Y%m%d"),
        to.format("%Y%m%d")
    )
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// What every element with a name holds.
fn values(text: &str, tag: &str) -> Vec<String> {
    text.split(&format!("<{tag}>"))
        .skip(1)
        .filter_map(|part| part.split_once("</"))
        .map(|(value, _)| unescape(value.trim()))
        .collect()
}

impl TallyLink {
    pub fn request(&self, xml: &str) -> Result<Vec<u8>> {
        let mut addresses: Vec<_> = (self.host.trim(), self.port)
            .to_socket_addrs()
            .map_err(|e| offline(self, &e))?
            .collect();
        // Tally listens on IPv4, and Windows takes two seconds to give up on the other.
        addresses.sort_by_key(std::net::SocketAddr::is_ipv6);
        let mut last = None;
        let mut stream = None;
        for address in addresses {
            match TcpStream::connect_timeout(&address, Duration::from_secs(3)) {
                Ok(open) => {
                    stream = Some(open);
                    break;
                }
                Err(error) => last = Some(error),
            }
        }
        let Some(mut stream) = stream else {
            return Err(match last {
                Some(error) => offline(self, &error),
                None => offline(self, &"no address"),
            });
        };
        // A large month can take Tally minutes to prepare.
        let limits = stream
            .set_read_timeout(Some(Duration::from_secs(600)))
            .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(30))));
        // UTF-16 keeps the rupee sign and Indian language names intact.
        let mut content = vec![0xff, 0xfe];
        content.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        let head = format!(
            "POST / HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: text/xml; charset=utf-16\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.host.trim(),
            self.port,
            content.len()
        );
        let mut response = Vec::new();
        limits
            .and_then(|()| stream.write_all(head.as_bytes()))
            .and_then(|()| stream.write_all(&content))
            .and_then(|()| {
                let mut chunk = [0_u8; 65536];
                let mut wanted = None;
                loop {
                    if wanted.is_some_and(|wanted| response.len() >= wanted) {
                        return Ok(());
                    }
                    let read = stream.read(&mut chunk)?;
                    if read == 0 {
                        return Ok(());
                    }
                    response.extend_from_slice(&chunk[..read]);
                    if response.len() as u64 > MAX_RESPONSE {
                        return Err(std::io::Error::other("the answer is too large"));
                    }
                    if wanted.is_none() {
                        // Older releases keep the connection open.
                        wanted =
                            response
                                .windows(4)
                                .position(|w| w == b"\r\n\r\n")
                                .and_then(|at| {
                                    String::from_utf8_lossy(&response[..at])
                                        .to_lowercase()
                                        .lines()
                                        .find_map(|line| {
                                            line.strip_prefix("content-length:")?
                                                .trim()
                                                .parse::<usize>()
                                                .ok()
                                        })
                                        .map(|length| at + 4 + length)
                                });
                    }
                }
            })
            .map_err(|e| offline(self, &e))?;
        body(&response)
    }

    /// Companies open in Tally.
    pub fn companies(&self) -> Result<Vec<TallyCompany>> {
        let xml = envelope(
            "Collection",
            "BalanceCompanies",
            "",
            &collection(
                "BalanceCompanies",
                "Company",
                "Name,BooksFrom,StartingFrom,LastVoucherDate",
            ),
        );
        let text = decode_text(&self.request(&xml)?)?;
        let mut rows = Vec::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("<COMPANY NAME=\"") {
            rest = &rest[at + 15..];
            let (Some(quote), Some(end)) = (rest.find('"'), rest.find("</COMPANY>")) else {
                break;
            };
            let block = &rest[..end];
            let value = |tag: &str| {
                let start = block.find(&format!("<{tag}"))?;
                let block = &block[start..];
                let open = block.find('>')? + 1;
                let close = block.find("</")?;
                date(block.get(open..close)?)
            };
            let name = unescape(&rest[..quote]);
            rows.push(TallyCompany {
                name,
                books_from: value("BOOKSFROM").or_else(|| value("STARTINGFROM")),
                last_voucher: value("LASTVOUCHERDATE"),
            });
            rest = &rest[end..];
        }
        Ok(rows)
    }

    /// Names of the masters a company in Tally has, by kind and in small letters.
    pub fn master_names(&self, company: &str) -> Result<HashSet<(String, String)>> {
        let mut found = HashSet::new();
        for kind in [
            "Group",
            "Ledger",
            "CostCategory",
            "CostCentre",
            "Godown",
            "StockGroup",
            "Unit",
            "StockItem",
            "VoucherType",
        ] {
            let name = format!("Balance{kind}Names");
            let xml = envelope(
                "Collection",
                &name,
                &company_variable(company),
                &collection(&name, kind, "Name"),
            );
            let text = decode_text(&self.request(&xml)?)?;
            let open = format!("<{} NAME=\"", kind.to_uppercase());
            for part in text.split(&open).skip(1) {
                if let Some((name, _)) = part.split_once('"') {
                    found.insert((kind.to_owned(), unescape(name).trim().to_lowercase()));
                }
            }
        }
        Ok(found)
    }

    /// Create or replace records in Tally. The reason comes back when Tally
    /// does not take them.
    pub fn send(
        &self,
        company: &str,
        report: &str,
        records: &[&crate::tally_export::Record],
    ) -> Result<std::result::Result<u64, String>> {
        let xml = crate::tally_export::import_envelope(report, company, records.iter().copied());
        let text = decode_text(&self.request(&xml)?)?;
        let count = |tag: &str| {
            values(&text, tag)
                .first()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let mut problems = values(&text, "LINEERROR");
        problems.dedup();
        let taken = count("CREATED") + count("ALTERED") + count("COMBINED") + count("IGNORED");
        Ok(
            if !problems.is_empty() || count("ERRORS") + count("EXCEPTIONS") > 0 || taken == 0 {
                Err(if problems.is_empty() {
                    "Tally did not say why it refused this. Its Exceptions report may show it"
                        .into()
                } else {
                    problems.join(". ")
                })
            } else {
                Ok(taken)
            },
        )
    }

    /// Read a whole company, one month of vouchers at a time. The callback
    /// receives a description and the fraction done, and returns false to stop.
    pub fn read_company(
        &self,
        company: &str,
        from: &str,
        to: &str,
        progress: &mut dyn FnMut(&str, f32) -> bool,
    ) -> Result<TallyData> {
        let from = crate::parse_date(from)?;
        let to = crate::parse_date(to)?;
        if to < from {
            return Err(Error::Validation(
                "The last date is before the first date".into(),
            ));
        }
        let mut step = |text: &str, done: f32| {
            if progress(text, done) {
                Ok(())
            } else {
                Err(Error::Validation("Reading from Tally was stopped".into()))
            }
        };
        let current = company_variable(company);
        let mut data = TallyData::default();
        step("Reading masters", 0.0)?;
        let info = collection(
            "BalanceCompany",
            "Company",
            "Name,GUID,BooksFrom,StartingFrom,StateName,CountryName,Pincode,Address,Email,PhoneNumber,GSTRegistrationNumber",
        );
        let mut found = TallyData::default();
        found.read(&self.request(&envelope("Collection", "BalanceCompany", &current, &info))?)?;
        data.company = found.company;
        data.company.name = company.to_owned();
        data.read(&self.request(&envelope(
            "Data",
            "List of Accounts",
            &format!(
                "{current}{}<ACCOUNTTYPE>All Masters</ACCOUNTTYPE>",
                period(from, to)
            ),
            "",
        ))?)?;
        if data.ledgers.is_empty() {
            return Err(Error::Validation(format!(
                "Tally returned no ledgers for {company}. Open that company in Tally and try again."
            )));
        }
        let days = (to - from).num_days().max(1) as f32;
        let mut start = from;
        while start <= to {
            let month = start.with_day(1).unwrap_or(start) + Months::new(1);
            let end = (month - Days::new(1)).min(to);
            step(
                &format!("Reading vouchers for {}", start.format("%B %Y")),
                0.1 + 0.8 * (start - from).num_days() as f32 / days,
            )?;
            data.read(&self.request(&envelope(
                "Data",
                "Voucher Register",
                &format!("{current}{}", period(start, end)),
                "",
            ))?)?;
            start = month;
        }
        step("Reading closing balances", 0.95)?;
        for (name, object, fetch) in [
            ("BalanceLedgers", "Ledger", "Name,ClosingBalance"),
            (
                "BalanceStock",
                "StockItem",
                "Name,ClosingBalance,ClosingValue",
            ),
        ] {
            data.read(&self.request(&envelope(
                "Collection",
                name,
                &format!("{current}{}", period(from, to)),
                &collection(name, object, fetch),
            ))?)?;
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoes_chunked_and_plain_answers() {
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(body(chunked).unwrap(), b"Wikipedia");
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcd";
        assert_eq!(body(plain).unwrap(), b"abc");
        assert!(body(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc").is_err());
        assert!(body(b"HTTP/1.1 500 No\r\n\r\n").is_err());
    }

    /// cargo test --lib live_tally -- --ignored, with Tally open.
    #[test]
    #[ignore = "needs a running Tally with a company open"]
    fn live_tally() {
        let link = TallyLink::default();
        let company = link.companies().unwrap().remove(0);
        println!("{company:?}");
        let from = company.books_from.clone().unwrap();
        let data = link
            .read_company(&company.name, &from, "2027-03-31", &mut |text, done| {
                println!("{text} {done:.2}");
                true
            })
            .unwrap();
        println!("{:?}", data.company);
        let mut store = crate::Store::memory().unwrap();
        let options = crate::migration::MigrationOptions {
            target: crate::migration::Target::New(company.name.clone()),
            books_from: None,
            source: "Live".into(),
        };
        let run = store
            .migrate_from_tally(&data, &options, &mut |_| true)
            .unwrap();
        for count in store.migration_counts(run).unwrap() {
            println!("{count:?}");
        }
        let checks = store.migration_checks(run).unwrap();
        assert!(!checks.is_empty());
        assert!(checks.iter().all(|c| c.tally == c.books), "{checks:?}");
    }
}
