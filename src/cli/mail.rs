//! Emails with a document attached, as drafts for the sender's mail program.
use super::{
    arg,
    documents::{order_page, quotation_page},
    Arg, Command, Context,
    Kind::*,
    Output, FROM, TO,
};
use crate::{
    gst::long_date,
    letters::Letter,
    mail::{addresses, Mail},
    tables::grouped,
    Error, Result,
};

const EMAIL: Arg = arg(
    "email",
    Text,
    "Address. Defaults to the one kept for the party",
);
const CC: Arg = arg("cc", Text, "Addresses to copy");
const SUBJECT: Arg = arg("subject", Text, "Subject. A usual one is written");
const MESSAGE: Arg = arg("message", Text, "Message. A usual one is written");

const PHONE: Arg = arg(
    "phone",
    Text,
    "Number. Defaults to the mobile or phone number kept for the party",
);

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "email invoice",
        about: "Draft an email with an invoice or note as PDF. Add --output FILE.eml and open it to send",
        writes: false,
        args: &[
            arg("invoice", Name, "Invoice or note number, #id of the invoice, or voucher 12 for a voucher id").must().bare(),
            EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = super::gst::document(c, company, c.text("invoice"))?;
            let supply = c.store.gst_supply(company, voucher)?;
            let what = match (supply.note, supply.sign) {
                (false, _) => "Invoice",
                (true, -1) => "Credit note",
                _ => "Debit note",
            };
            let party = c.store.party_of_voucher(voucher)?;
            let page = c.store.tax_document_html(company, voucher)?;
            draft(
                c,
                company,
                party,
                &format!("{what} {}", supply.number),
                &format!(
                    "Please find attached our {} {} dated {} for ₹{}.",
                    what.to_lowercase(),
                    supply.number,
                    long_date(&supply.date),
                    grouped(i128::from(supply.total).abs(), 2, true)
                ),
                page,
            )
        },
    },
    Command {
        name: "email statement",
        about: "Draft an email with a party's statement of account as PDF",
        writes: false,
        args: &[
            arg("party", Name, "Customer or supplier").must().bare(),
            FROM, TO, EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let party = c.ledger(company, "party")?;
            let period = c.period(company)?;
            let page = c.store.ledger_table(company, party, &period)?.to_html();
            let dates = format!("{} to {}", long_date(&period.from), long_date(&period.to));
            draft(
                c,
                company,
                Some(party),
                &format!("Statement of account, {dates}"),
                &format!("Please find attached your account with us from {dates}. Tell us if anything differs from your books."),
                page,
            )
        },
    },
    Command {
        name: "email reminder",
        about: "Draft an email with a payment reminder as PDF",
        writes: false,
        args: &[
            arg("party", Name, "Customer").must().bare(),
            arg("overdue", Number, "Only bills late by more than this many days. Defaults to 0"),
            super::AS_OF, EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let overdue = c.number("overdue")?.unwrap_or(0);
            letter(
                c,
                Letter::Reminder { overdue },
                "Payment reminder",
                "Some of our bills to you are past their due date. They are listed in the attached letter. Please pay them at the earliest, or tell us if you have paid already.",
            )
        },
    },
    Command {
        name: "email confirmation",
        about: "Draft an email asking a party to confirm its balance, with the letter as PDF",
        writes: false,
        args: &[
            arg("party", Name, "Customer or supplier").must().bare(),
            super::AS_OF, EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            letter(
                c,
                Letter::Confirmation,
                "Confirmation of balance",
                "Please compare the balance in the attached letter with your books and return the signed slip to us.",
            )
        },
    },
    Command {
        name: "email advice",
        about: "Draft an email telling a supplier which bills a payment is for, with the advice as PDF",
        writes: false,
        args: &[
            arg("voucher", Number, "Id of the payment voucher").must().bare(),
            EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let advice = c.store.payment_advice(company, voucher)?;
            draft(
                c,
                company,
                Some(advice.party_id),
                &format!("Payment advice {}", advice.number),
                &format!(
                    "We have paid you ₹{} on {}. The attached advice lists the bills it is for.",
                    grouped(advice.amount.into(), 2, true),
                    long_date(&advice.date)
                ),
                advice.html,
            )
        },
    },
    Command {
        name: "email order",
        about: "Draft an email with an order as PDF",
        writes: false,
        args: &[
            arg("order", Name, "Order number").must().bare(),
            EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let (party, number, page) = order_page(c, company)?;
            draft(
                c,
                company,
                Some(party),
                &format!("Order {number}"),
                &format!("Please find attached order {number}."),
                page,
            )
        },
    },
    Command {
        name: "email quotation",
        about: "Draft an email with a quotation as PDF",
        writes: false,
        args: &[
            arg("quotation", Name, "Quotation number").must().bare(),
            EMAIL, CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let (party, number, page) = quotation_page(c, company)?;
            draft(
                c,
                company,
                Some(party),
                &format!("Quotation {number}"),
                &format!("Please find attached quotation {number}. We look forward to your order."),
                page,
            )
        },
    },
    Command {
        name: "email payslip",
        about: "Draft an email with a payslip as PDF",
        writes: false,
        args: &[
            arg("salary", Number, "Id from payroll list").must().bare(),
            arg("email", Text, "Address of the employee").must(),
            CC, SUBJECT, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let page = c.store.payslip_html(company, c.number("salary")?.unwrap_or(0))?;
            draft(c, company, None, "Payslip", "Please find attached your payslip.", page)
        },
    },
    Command {
        name: "message reminder",
        about: "A WhatsApp message to a customer about unpaid bills, with a link that opens it ready to send. Nothing is sent by itself",
        writes: false,
        args: &[
            arg("party", Name, "Customer").must().bare(),
            arg("overdue", Number, "Only bills late by more than this many days. Defaults to all open bills"),
            super::AS_OF, PHONE, MESSAGE,
        ],
        run: |c| {
            let company = c.company()?;
            let party = c.ledger(company, "party")?;
            let as_of = c.date_or_today("as-of")?;
            let late = c.number("overdue")?;
            let last = match late {
                Some(days) => Some(crate::parse_date(&as_of)? - chrono::Duration::days(days)),
                None => None,
            };
            let last = last.map(|day| day.to_string());
            let bills: Vec<_> = c
                .store
                .open_bills(company, &as_of)?
                .into_iter()
                .filter(|bill| bill.party_id == party)
                .filter(|bill| bill.on_account || last.as_ref().is_none_or(|last| bill.due_date.as_ref().is_some_and(|due| due < last)))
                .collect();
            let total: i128 = bills.iter().map(|bill| bill.amount).sum();
            if total <= 0 {
                return Err(Error::Validation("The customer has nothing to pay for this choice".into()));
            }
            let mut text = format!("This is a reminder of ₹{} open with us:", grouped(total, 2, true));
            for bill in bills.iter().take(10) {
                let due = match &bill.due_date {
                    Some(due) if !bill.on_account => format!(", due {}", long_date(due)),
                    _ => String::new(),
                };
                let name = if bill.on_account { "Paid on account" } else { bill.reference.as_str() };
                text += &format!("\n{name}: ₹{}{due}", grouped(bill.amount, 2, true));
            }
            if bills.len() > 10 {
                text += &format!("\nand {} more", bills.len() - 10);
            }
            text += &pay_by(c, company)?;
            whatsapp(c, company, party, &text)
        },
    },
    Command {
        name: "message invoice",
        about: "A WhatsApp message about an invoice, with a link that opens it ready to send. Nothing is sent by itself",
        writes: false,
        args: &[arg("invoice", Name, "Invoice number, #id of the invoice, or voucher 12 for a voucher id").must().bare(), PHONE, MESSAGE],
        run: |c| {
            let company = c.company()?;
            let voucher = super::gst::document(c, company, c.text("invoice"))?;
            let id: Option<i64> = c
                .store
                .conn
                .prepare_cached("SELECT id FROM invoices WHERE voucher_id = ?1")?
                .query_map([voucher], |r| r.get(0))?
                .next()
                .transpose()?;
            let invoice = match id {
                Some(id) => c.store.invoice(company, id)?,
                None => None,
            };
            let invoice = invoice.ok_or_else(|| Error::Validation("This is not an invoice".into()))?;
            let mut text = format!(
                "Your invoice {} of {} comes to ₹{}.",
                invoice.reference,
                long_date(&invoice.date),
                grouped(invoice.total.into(), 2, true)
            );
            if invoice.outstanding > 0 {
                if invoice.outstanding != invoice.total {
                    text += &format!(" ₹{} is open.", grouped(invoice.outstanding.into(), 2, true));
                }
                text += &pay_by(c, company)?;
            }
            whatsapp(c, company, invoice.party_ledger_id, &text)
        },
    },
];

fn pay_by(c: &Context<'_>, company: i64) -> Result<String> {
    let upi = c.store.print_setup(company)?.upi;
    Ok(if upi.is_empty() {
        String::new()
    } else {
        format!("\nPay by UPI to {upi}")
    })
}

fn whatsapp(c: &Context<'_>, company: i64, party: i64, text: &str) -> Result<Output> {
    let profile = c.store.ledger_profile(company, party)?;
    let name = c
        .store
        .ledgers(company)?
        .into_iter()
        .find(|ledger| ledger.id == party)
        .map(|ledger| ledger.name)
        .unwrap_or_default();
    let name = match profile.mailing_name.trim() {
        "" => name,
        mailing => mailing.to_owned(),
    };
    let kept = if profile.mobile.trim().is_empty() {
        profile.phone
    } else {
        profile.mobile
    };
    let phone = c.optional("phone").unwrap_or(&kept);
    let number = full_number(phone).ok_or_else(|| {
        Error::Validation(if phone.trim().is_empty() {
            "There is no phone number for this party. Give --phone, or keep one with ledger update --phone".into()
        } else {
            format!("{phone} is not a mobile number. Give it with --phone, with the country code outside India")
        })
    })?;
    let business = c.store.company_name(company)?;
    let message = c.optional("message").map_or_else(
        || format!("Dear {name},\n{text}\n{business}"),
        str::to_owned,
    );
    Ok(Output::Value(serde_json::json!({
        "to": format!("+{number}"),
        "text": message,
        "link": format!("https://wa.me/{number}?text={}", crate::print_setup::encoded(&message)),
    })))
}

/// A mobile number with its country code, which is India's when left out.
fn full_number(text: &str) -> Option<String> {
    let abroad = text.trim().starts_with('+') || text.trim().starts_with("00");
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_start_matches('0');
    let mobile = |number: &str| number.len() == 10 && number.starts_with(['6', '7', '8', '9']);
    if mobile(digits) && !abroad {
        Some(format!("91{digits}"))
    } else if digits.strip_prefix("91").is_some_and(mobile)
        || abroad && (8..=15).contains(&digits.len())
    {
        Some(digits.to_owned())
    } else {
        None
    }
}

fn letter(c: &mut Context<'_>, letter: Letter, subject: &str, message: &str) -> Result<Output> {
    let company = c.company()?;
    let party = c.ledger(company, "party")?;
    let as_of = c.date_or_today("as-of")?;
    let page = c
        .store
        .letters_html(company, letter, &as_of, Some(party))?
        .0;
    draft(c, company, Some(party), subject, message, page)
}

fn draft(
    c: &Context<'_>,
    company: i64,
    party: Option<i64>,
    subject: &str,
    message: &str,
    page: String,
) -> Result<Output> {
    let business = c.store.company_name(company)?;
    let mut greeting = "Hello".to_owned();
    let (mut to, mut cc) = (String::new(), String::new());
    if let Some(party) = party {
        let profile = c.store.ledger_profile(company, party)?;
        let name = if profile.mailing_name.trim().is_empty() {
            c.store
                .ledgers(company)?
                .into_iter()
                .find(|l| l.id == party)
                .map(|l| l.name)
                .unwrap_or_default()
        } else {
            profile.mailing_name.trim().to_owned()
        };
        greeting = format!("Dear {name}");
        to = profile.email;
        cc = profile.email_cc;
    }
    let to = addresses(c.optional("email").unwrap_or(&to))?;
    if to.is_empty() {
        return Err(Error::Validation(
            "There is no email address for this party. Give --email, or keep one with ledger update --email".into(),
        ));
    }
    Ok(Output::Mail(Mail {
        to,
        cc: addresses(c.given("cc").unwrap_or(&cc))?,
        subject: c
            .optional("subject")
            .map_or_else(|| format!("{subject} from {business}"), str::to_owned),
        message: c.optional("message").map_or_else(
            || format!("{greeting},\n\n{message}\n\nRegards,\n{business}\n"),
            str::to_owned,
        ),
        pages: vec![(subject.to_owned(), page)],
    }))
}
