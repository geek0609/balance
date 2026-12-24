//! Letters to parties: payment reminders and confirmations of balance.
use crate::{
    gst::{long_date, STYLE},
    parse_date,
    print_setup::PrintSetup,
    reports::OpenBill,
    tables::{escape, grouped, rupees_in_words},
    Error, Result, Store,
};
use std::{collections::BTreeMap, fmt::Write};

const LETTER: &str = ".letter{max-width:180mm;margin:0 auto;font-size:12px;line-height:1.5;break-after:page}\
.letter:last-child{break-after:auto}.letter p{margin:10px 0}.head{border-bottom:1px solid #333;padding-bottom:8px;margin-bottom:12px}\
.cut{border-top:1px dashed #555;margin-top:28px;padding-top:12px}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Letter {
    /// Asks for bills past their due date by more than this many days.
    Reminder { overdue: i64 },
    /// Asks the party to agree the balance.
    Confirmation,
}

impl Store {
    /// One letter on a page of its own for each party it applies to, and how
    /// many there are.
    pub fn letters_html(
        &self,
        company: i64,
        letter: Letter,
        as_of: &str,
        party: Option<i64>,
    ) -> Result<(String, usize)> {
        let day = parse_date(as_of)?;
        let mut bills: BTreeMap<(String, i64), Vec<OpenBill>> = BTreeMap::new();
        for bill in self.open_bills(company, as_of)? {
            if party.is_none_or(|id| id == bill.party_id) && bill.amount != 0 {
                bills
                    .entry((bill.party.clone(), bill.party_id))
                    .or_default()
                    .push(bill);
            }
        }
        let name = self.company_name(company)?;
        let setup = self.print_setup(company)?;
        let business = self.company_profile(company)?;
        let mut head = format!(
            "<div class=\"head\">{}<span class=\"big\">{}</span><br>{}",
            setup.logo_html(),
            escape(&name),
            escape(business.address.trim()).replace('\n', "<br>")
        );
        for (label, value) in [
            ("GSTIN", &business.tax_id),
            ("Phone", &business.phone),
            ("Email", &business.email),
        ] {
            if !value.trim().is_empty() {
                let _ = write!(head, "<br>{label} {}", escape(value.trim()));
            }
        }
        head.push_str("</div>");
        let mut h = format!("<!doctype html><html><head><meta charset=\"utf-8\"><title>Letters</title><style>{STYLE}{LETTER}</style></head><body>");
        let mut count = 0;
        for ((party, id), mut open) in bills {
            let days = |bill: &OpenBill| -> Result<i64> {
                let due = bill.due_date.as_ref().or(bill.date.as_ref());
                Ok(match due {
                    Some(due) => (day - parse_date(due)?).num_days(),
                    None => 0,
                })
            };
            let balance: i128 = open.iter().map(|bill| bill.amount).sum();
            if let Letter::Reminder { overdue } = letter {
                // Someone whose advances cover the bills owes nothing.
                if balance <= 0 {
                    continue;
                }
                let mut late = Vec::new();
                for bill in open {
                    if bill.amount < 0 || days(&bill)? > overdue {
                        late.push(bill);
                    }
                }
                if !late.iter().any(|bill| bill.amount > 0)
                    || late.iter().map(|bill| bill.amount).sum::<i128>() <= 0
                {
                    continue;
                }
                open = late;
            } else if balance == 0 {
                continue;
            }
            count += 1;
            let profile = self.ledger_profile(company, id)?;
            let mailing = if profile.mailing_name.trim().is_empty() {
                &party
            } else {
                &profile.mailing_name
            };
            let _ = write!(
                h,
                "<div class=\"letter\">{head}<p>{}</p><p><b>{}</b><br>{} {}</p>",
                long_date(&day.to_string()),
                escape(mailing.trim()),
                escape(profile.address.trim()).replace('\n', "<br>"),
                escape(profile.postal_code.trim())
            );
            let total: i128 = open.iter().map(|bill| bill.amount).sum();
            match letter {
                Letter::Reminder { .. } => {
                    let _ = write!(
                        h,
                        "<p><b>Payment reminder</b></p><p>Our books show {} overdue from you as on {}. The bills are listed below.</p>",
                        money(total),
                        long_date(&day.to_string())
                    );
                    table(&mut h, &open, |bill| days(bill).map(|d| d.max(0)))?;
                    let _ = write!(
                        h,
                        "<p>Amount due: <b>{}</b> ({})</p><p>Please pay it at the earliest. If you have paid already, send us the details so that we can update your account.</p>{}",
                        money(total),
                        rupees_in_words(total),
                        setup.upi_html(&name, i64::try_from(total).unwrap_or(0), "Overdue bills")?
                    );
                    sign(&mut h, &setup, &name);
                }
                Letter::Confirmation => {
                    let side = |to_us: bool| {
                        if to_us {
                            "receivable from you"
                        } else {
                            "payable to you"
                        }
                    };
                    let _ = write!(
                        h,
                        "<p><b>Confirmation of balance</b></p><p>Our books show {} {} as on {}, made up of the bills below. Please compare it with your books, sign the slip and return it to us. Write to us about any difference.</p>",
                        money(total.abs()),
                        side(total > 0),
                        long_date(&day.to_string())
                    );
                    table(&mut h, &open, |bill| days(bill).map(|d| d.max(0)))?;
                    sign(&mut h, &setup, &name);
                    let _ = write!(
                        h,
                        "<div class=\"cut\"><p>To {}</p><p>We confirm that the balance of {} as on {} agrees with our books. &nbsp; Yes &#9744; &nbsp; No &#9744;</p><p>If not, the balance in our books is ____________________</p><div class=\"sign\">For {}<br><br>Signature, seal and date</div></div>",
                        escape(&name),
                        money(total.abs()),
                        long_date(&day.to_string()),
                        escape(mailing.trim())
                    );
                }
            }
            h.push_str("</div>");
        }
        if count == 0 {
            return Err(Error::Validation(match letter {
                Letter::Reminder { .. } => "Nobody has overdue bills".into(),
                Letter::Confirmation => "There is no balance to confirm".into(),
            }));
        }
        h.push_str("</body></html>");
        Ok((h, count))
    }
}

fn money(value: i128) -> String {
    format!("₹{}", grouped(value, 2, true))
}

fn sign(h: &mut String, setup: &PrintSetup, name: &str) {
    let _ = write!(
        h,
        "<div class=\"sign\" style=\"padding-top:8px\">For {}</div>{}",
        escape(name),
        setup.signature_html()
    );
}

fn table(
    h: &mut String,
    bills: &[OpenBill],
    days: impl Fn(&OpenBill) -> Result<i64>,
) -> Result<()> {
    h.push_str("<table class=\"lines\"><thead><tr><th>Bill</th><th>Date</th><th>Due</th><th class=\"n\">Days overdue</th><th class=\"n\">Amount</th></tr></thead><tbody>");
    let date = |text: &Option<String>| text.as_deref().map(long_date).unwrap_or_default();
    for bill in bills {
        let late = if bill.on_account {
            String::new()
        } else {
            days(bill)?.to_string()
        };
        let _ = write!(
            h,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"n\">{late}</td><td class=\"n\">{}</td></tr>",
            escape(&bill.reference),
            date(&bill.date),
            date(&bill.due_date),
            grouped(bill.amount, 2, true)
        );
    }
    let _ = write!(
        h,
        "<tr class=\"total\"><td colspan=\"4\">Total</td><td class=\"n\">{}</td></tr></tbody></table>",
        grouped(bills.iter().map(|bill| bill.amount).sum(), 2, true)
    );
    Ok(())
}
