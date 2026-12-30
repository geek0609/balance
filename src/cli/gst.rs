//! GST rates, returns, e-invoices and e-way bills.
use super::{arg, done, lookup::pick, Arg, Command, Context, Kind::*, Output, FROM, TO};
use crate::{
    gst::{
        action_name, parse_percent, GstPayment, ImsAnswer, Rate, RateOwner, Registration, Return,
        Section, TaxTotals, Transport,
    },
    reports::Period,
    tables::{Cell, RowStyle},
    Error, Result, VoucherKind,
};
use serde_json::json;

const MONTH: Arg = arg(
    "month",
    Text,
    "Return month such as 2026-04. Defaults to last month. --from and --to give another period",
);
const COMPOSITION_RATE: Arg = arg(
    "rate",
    Text,
    "Total rate in percent: 1 for traders and makers, 5 for restaurants, 6 for services",
)
.must();
const TAXABLE_ONLY: Arg = arg(
    "taxable-only",
    Flag,
    "Leave exempt sales out of the turnover, as traders may",
);
pub(super) const HSN: Arg = arg("hsn", Text, "HSN or SAC code");
pub(super) const GST_RATE: Arg = arg("gst-rate", Text, "GST rate such as 18");
pub(super) const CESS_RATE: Arg = arg("cess-rate", Text, "Cess rate by value");
pub(super) const TAXABILITY: Arg = arg(
    "taxability",
    Choice(&["Taxable", "Exempt", "Nil Rated", "Non-GST"]),
    "Defaults to Taxable",
);
const DOCUMENTS: Arg = arg(
    "invoice",
    Name,
    "Invoice or note number, #id of the invoice, or voucher 12 for a voucher id",
)
.must()
.bare()
.many();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "gst rates",
        about: "List the HSN codes and rates in the books",
        writes: false,
        args: &[],
        run: |c| Ok(Output::Table(c.store.gst_rates_table(c.company()?)?)),
    },
    Command {
        name: "gst set-rate",
        about: "Set the HSN and rate of an item, group, ledger or the whole company from a date",
        writes: true,
        args: &[
            arg("item", Name, "Stock item"),
            arg(
                "stock-group",
                Name,
                "Stock group, for items without their own rate",
            ),
            arg("ledger", Name, "Service, income or expense ledger"),
            arg("group", Name, "Account group"),
            HSN,
            GST_RATE,
            CESS_RATE,
            TAXABILITY,
            arg("reverse-charge", Flag, "The buyer pays the tax"),
            arg("above-price", Amount, "Goods priced above this each have the rate of --above-rate, such as clothes above 2500"),
            arg("above-rate", Text, "GST rate above that price"),
            arg(
                "from",
                Date,
                "First day of the rate. Defaults to the start of the financial year",
            ),
        ],
        run: set_rate,
    },
    Command {
        name: "gst registrations",
        about: "GSTINs of the company. Choose one for any command with --gst-registration",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.gst_registrations_table(company)?))
        },
    },
    Command {
        name: "gst profit-loss",
        about: "Profit and loss with a column for each GSTIN of the company",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("detail", Choice(&["groups", "tree", "ledgers"]), "How much to show. Defaults to ledgers"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let detail = match c.text("detail") {
                "groups" => crate::reports::Detail::Groups,
                "tree" => crate::reports::Detail::Tree,
                _ => crate::reports::Detail::Ledgers,
            };
            Ok(Output::Table(c.store.profit_by_registration_table(company, &period, detail)?))
        },
    },
    Command {
        name: "gst set-registration",
        about: "Add another GSTIN of the company, or change it. Each has its own invoices, returns and payments",
        writes: true,
        args: &[
            arg("name", Name, "Name such as Karnataka").must().bare(),
            arg("gstin", Text, "GSTIN. Needed for a new one"),
            arg("address", Text, "Address its invoices show. Defaults to the company's"),
            arg("pincode", Text, "Postal code"),
            arg("type", Choice(&["Regular", "Composition"]), "Defaults to Regular"),
            arg("invoice-prefix", Text, "Number its sales invoices apart, with this in front, such as MH/{fy}/"),
            arg("credit-note-prefix", Text, "The same for its credit notes, such as MHC/{fy}/"),
            arg("debit-note-prefix", Text, "The same for its debit notes"),
            arg("opening-igst", Amount, "IGST credit when the books were opened, out of the ledger's balance"),
            arg("opening-cgst", Amount, "The same for CGST"),
            arg("opening-sgst", Amount, "The same for SGST"),
            arg("opening-cess", Amount, "The same for cess"),
        ],
        run: set_registration,
    },
    Command {
        name: "gst remove-registration",
        about: "Remove a GSTIN no voucher uses",
        writes: true,
        args: &[arg("name", Name, "Registration").must().bare()],
        run: |c| {
            let company = c.company()?;
            let id = c.store.find_gst_registration(company, c.text("name"))?;
            if id == crate::gst::MAIN {
                return Err(Error::Validation(
                    "This is the company's own registration".into(),
                ));
            }
            c.store.remove_gst_registration(company, id)?;
            done(id, "Registration removed")
        },
    },
    Command {
        name: "gst gstr1",
        about: "Outward supplies for GSTR-1",
        writes: false,
        args: &[
            MONTH,
            FROM,
            TO,
            arg(
                "show",
                Choice(&[
                    "summary",
                    "documents",
                    "hsn",
                    "series",
                    "b2b",
                    "b2cl",
                    "exports",
                    "b2cs",
                    "cdnr",
                    "cdnur",
                    "amendments",
                ]),
                "Defaults to the totals of the sections that have entries",
            ),
            arg("lines", Flag, "Every document line, like --show documents"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let r = c.store.gstr1(company, &period)?;
            if c.flag("lines") && c.optional("show").is_some() {
                return Err(Error::Validation("Use either --lines or --show".into()));
            }
            Ok(Output::Table(match c.text("show") {
                "" if c.flag("lines") => r.documents_table(None),
                "" => {
                    let mut table = r.summary_table();
                    let all = table.rows.len();
                    table.rows.retain(|row| {
                        row.style == RowStyle::Total
                            || row.cells[1..]
                                .iter()
                                .any(|cell| !matches!(cell, Cell::Empty | Cell::Number(0)))
                    });
                    if table.rows.len() < all {
                        table.notes.push(
                            "Sections with nothing in them are left out. --show summary lists them all, --lines every document".into(),
                        );
                    }
                    table
                }
                "summary" => r.summary_table(),
                "documents" => r.documents_table(None),
                "hsn" => r.hsn_table(),
                "amendments" => r.amendments_table(),
                "series" => r.series_table(),
                "b2b" => r.documents_table(Some(Section::Registered)),
                "b2cl" => r.documents_table(Some(Section::LargeConsumer)),
                "exports" => r.documents_table(Some(Section::Export)),
                "b2cs" => r.documents_table(Some(Section::Consumer)),
                "cdnr" => r.documents_table(Some(Section::RegisteredNote)),
                _ => r.documents_table(Some(Section::ConsumerNote)),
            }))
        },
    },
    Command {
        name: "gst gstr1-file",
        about: "GSTR-1 as the JSON file the portal takes",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Value(
                c.store.gstr1(company, &period)?.portal_json()?,
            ))
        },
    },
    Command {
        name: "gst filed",
        about: "Record that a return was filed. Bills changed or added afterwards go into the next return as amendments",
        writes: true,
        args: &[
            arg("return", Choice(&["gstr1", "gstr3b"]), "Which return").must(),
            MONTH,
            arg("arn", Text, "Acknowledgement number"),
            arg("date", Date, "Day it was filed. Defaults to today"),
            arg("undo", Flag, "Take back the last record of this return instead"),
        ],
        run: |c| {
            let company = c.company()?;
            let kind = if c.text("return") == "gstr1" {
                Return::Gstr1
            } else {
                Return::Gstr3b
            };
            if c.flag("undo") {
                let month = c.store.undo_filing(company, kind)?;
                return Ok(Output::Value(json!({
                    "message": format!("{} of {month} is no longer recorded as filed", kind.label()),
                })));
            }
            let period = return_period(c)?;
            let (date, arn) = (c.date_or_today("date")?, c.text("arn").to_owned());
            let id = c.store.record_filing(company, kind, &period, &date, &arn)?;
            done(id, format!("{} recorded as filed", kind.label()))
        },
    },
    Command {
        name: "gst filings",
        about: "Returns recorded as filed",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.gst_filings_table(company)?))
        },
    },
    Command {
        name: "gst gstr3b",
        about: "GSTR-3B with the tax to pay after credit",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Table(c.store.gstr3b(company, &period)?.table()))
        },
    },
    Command {
        name: "gst gstr3b-file",
        about: "GSTR-3B as the JSON file the portal takes",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Value(
                c.store.gstr3b(company, &period)?.portal_json()?,
            ))
        },
    },
    Command {
        name: "gst reverse-charge",
        about: "Purchases whose reverse-charge tax is not in the ledgers yet",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Table(
                c.store.reverse_charge_table(company, &period)?,
            ))
        },
    },
    Command {
        name: "gst post-reverse-charge",
        about: "Post a month's reverse-charge tax as input credit and tax to pay",
        writes: true,
        args: &[
            MONTH,
            FROM,
            TO,
            arg(
                "date",
                Date,
                "Date of the journal. Defaults to the last day of the period",
            ),
            arg("number", Text, "Journal number. Defaults to the next one"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let date = c.date("date")?.unwrap_or_else(|| period.to.clone());
            let number = match c.optional("number") {
                Some(number) => number.to_owned(),
                None => c
                    .store
                    .next_voucher_number(company, VoucherKind::Journal, &date)?,
            };
            let (id, tax) = c
                .store
                .post_reverse_charge(company, &period, &date, &number)?;
            done(
                id,
                format!(
                    "Journal {number} posted for {} of reverse-charge tax",
                    crate::format_amount(tax)
                ),
            )
        },
    },
    Command {
        name: "gst advances",
        about: "GST on money received before a service is billed, tables 11A and 11B",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Table(c.store.advance_tax_table(company, &period)?))
        },
    },
    Command {
        name: "gst post-advances",
        about: "Post a month's tax on advances, and take back what invoices have used up",
        writes: true,
        args: &[
            MONTH,
            FROM,
            TO,
            arg("ledger", Name, "Asset ledger that holds it until the bill, such as GST on advances").must(),
            arg("number", Text, "Journal number. Defaults to the next one"),
        ],
        run: |c| {
            let company = c.company()?;
            let date = return_period(c)?.to;
            let ledger = c.ledger(company, "ledger")?;
            let number = match c.optional("number") {
                Some(number) => number.to_owned(),
                None => c
                    .store
                    .next_voucher_number(company, VoucherKind::Journal, &date)?,
            };
            let (id, tax) = c.store.post_advance_tax(company, ledger, &date, &number)?;
            done(
                id,
                format!("Journal {number} posted for {}", crate::format_amount(tax)),
            )
        },
    },
    Command {
        name: "gst pay",
        about: "Set the month's credit off against its tax and pay the rest from the bank, as GSTR-3B works it out",
        writes: true,
        args: &[
            MONTH,
            FROM,
            TO,
            arg("bank", Name, "Bank ledger").must(),
            arg("challan", Text, "Challan number (CPIN). Needed when money is paid"),
            arg("date", Date, "Defaults to today"),
            arg("round-off", Name, "Pay whole rupees and keep the difference in this ledger"),
            arg("interest", Amount, "Interest and late fee paid with it"),
            arg("interest-ledger", Name, "Expense ledger for them"),
            arg("number", Text, "Voucher number. Defaults to the next one"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let date = c.date_or_today("date")?;
            let named = |c: &Context<'_>, name: &str| {
                c.optional(name)
                    .map(|text| c.ledger_named(company, text))
                    .transpose()
            };
            let number = match c.optional("number") {
                Some(number) => number.to_owned(),
                None => c
                    .store
                    .next_voucher_number(company, VoucherKind::Payment, &date)?,
            };
            let challan = c.text("challan").to_owned();
            let payment = GstPayment {
                period: &period,
                bank: c.ledger(company, "bank")?,
                date: &date,
                number: &number,
                challan: &challan,
                extra: c.amount("interest")?.unwrap_or(0),
                extra_ledger: named(c, "interest-ledger")?,
                round_off: named(c, "round-off")?,
            };
            let paid = c.store.pay_gst(company, &payment)?;
            Ok(Output::Value(json!({
                "voucher": paid.voucher,
                "number": number,
                "from_credit": crate::format_amount(paid.from_credit),
                "paid": crate::format_amount(paid.cash),
                "message": format!("GST for {} settled", period.label()),
            })))
        },
    },
    Command {
        name: "gst cmp08",
        about: "What a composition dealer pays on turnover, for CMP-08 by quarter",
        writes: false,
        args: &[FROM, TO, COMPOSITION_RATE, TAXABLE_ONLY],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let rate = parse_percent(c.text("rate"))?;
            Ok(Output::Table(c.store.composition_table(
                company,
                &period,
                rate,
                c.flag("taxable-only"),
            )?))
        },
    },
    Command {
        name: "gst gstr4",
        about: "Yearly return of a composition dealer: purchases by rate, the quarters and sales",
        writes: false,
        args: &[FROM, TO, COMPOSITION_RATE, TAXABLE_ONLY],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let rate = parse_percent(c.text("rate"))?;
            Ok(Output::Table(c.store.gstr4_table(
                company,
                &period,
                rate,
                c.flag("taxable-only"),
            )?))
        },
    },
    Command {
        name: "gst pay-composition",
        about: "Pay a composition dealer's tax for a quarter from the bank",
        writes: true,
        args: &[
            FROM,
            TO,
            COMPOSITION_RATE,
            TAXABLE_ONLY,
            arg("expense", Name, "Expense ledger for the tax").must(),
            arg("bank", Name, "Bank ledger").must(),
            arg("challan", Text, "Challan number (CPIN)").must(),
            arg("date", Date, "Defaults to today"),
            arg("interest", Amount, "Interest and late fee paid with it"),
            arg("number", Text, "Voucher number. Defaults to the next one"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let date = c.date_or_today("date")?;
            let number = match c.optional("number") {
                Some(number) => number.to_owned(),
                None => c
                    .store
                    .next_voucher_number(company, VoucherKind::Payment, &date)?,
            };
            let challan = c.text("challan").to_owned();
            let payment = GstPayment {
                period: &period,
                bank: c.ledger(company, "bank")?,
                date: &date,
                number: &number,
                challan: &challan,
                extra: c.amount("interest")?.unwrap_or(0),
                extra_ledger: None,
                round_off: None,
            };
            let rate = parse_percent(c.text("rate"))?;
            let expense = c.ledger(company, "expense")?;
            let only = c.flag("taxable-only");
            let paid = c.store.pay_composition(company, &payment, rate, only, expense)?;
            Ok(Output::Value(json!({
                "voucher": paid.voucher,
                "number": number,
                "paid": crate::format_amount(paid.cash),
                "message": format!("GST for {} paid", period.label()),
            })))
        },
    },
    Command {
        name: "gst gstr9",
        about: "Figures of the annual return, tables 4 to 9, 17 and 18",
        writes: false,
        args: &[
            arg("year", Number, "Year it starts in, such as 2026 for 2026-27").must(),
            arg("show", Choice(&["summary", "hsn-out", "hsn-in"]), "Defaults to summary"),
        ],
        run: |c| {
            let company = c.company()?;
            let year = c.number("year")?.unwrap_or(0);
            let period = Period::new(&format!("{year}-04-01"), &format!("{}-03-31", year + 1))?;
            Ok(Output::Table(match c.text("show") {
                "hsn-out" => c.store.yearly_hsn_table(company, &period, true)?,
                "hsn-in" => c.store.yearly_hsn_table(company, &period, false)?,
                _ => c.store.gstr9_table(company, &period)?,
            }))
        },
    },
    Command {
        name: "gst reverse-credit",
        about: "Give input credit back, or take it again, with a journal against an expense",
        writes: true,
        args: &[
            arg("why", Choice(&["rules", "other", "reclaimed"]), "rules: for good, under rules 42 and 43. other: for now, such as a supplier unpaid for 180 days. reclaimed: taken again").must(),
            arg("ledger", Name, "Expense ledger that bears it").must(),
            arg("igst", Amount, "IGST"),
            arg("cgst", Amount, "CGST"),
            arg("sgst", Amount, "SGST"),
            arg("cess", Amount, "Cess"),
            arg("date", Date, "Defaults to today"),
            arg("number", Text, "Journal number. Defaults to the next one"),
            arg("narration", Text, "Narration"),
        ],
        run: |c| {
            let company = c.company()?;
            let date = c.date_or_today("date")?;
            let ledger = c.ledger(company, "ledger")?;
            let of = |name: &str| c.amount(name).map(Option::unwrap_or_default);
            let tax = TaxTotals {
                igst: of("igst")?,
                cgst: of("cgst")?,
                sgst: of("sgst")?,
                cess: of("cess")?,
            };
            let number = match c.optional("number") {
                Some(number) => number.to_owned(),
                None => c
                    .store
                    .next_voucher_number(company, VoucherKind::Journal, &date)?,
            };
            let why = c.text("why").to_owned();
            let narration = match (c.text("narration"), why.as_str()) {
                ("", "reclaimed") => "GST credit reclaimed".to_owned(),
                ("", _) => "GST credit reversed".to_owned(),
                (own, _) => own.to_owned(),
            };
            let id = c
                .store
                .change_credit(company, &why, tax, ledger, &date, &number, &narration)?;
            done(id, format!("Journal {number} posted"))
        },
    },
    Command {
        name: "gst check",
        about: "Find documents that would be refused or misreported in a return",
        writes: false,
        args: &[MONTH, FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            Ok(Output::Table(c.store.gst_problems_table(company, &period)?))
        },
    },
    Command {
        name: "gst match",
        about: "Compare purchases with a GSTR-2B JSON file downloaded from the portal",
        writes: false,
        args: &[
            arg("file", File, "GSTR-2B JSON file").must().bare(),
            MONTH,
            FROM,
            TO,
        ],
        run: |c| {
            let company = c.company()?;
            let period = return_period(c)?;
            let file = c.file("file")?;
            Ok(Output::Table(
                c.store.match_gstr2b(company, &file, &period)?,
            ))
        },
    },
    Command {
        name: "gst ims-load",
        about: "Take in the JSON file downloaded from the portal's Invoice Management System",
        writes: true,
        args: &[
            arg("file", File, "JSON file from the IMS dashboard").must().bare(),
            arg("add", Flag, "Add to what is loaded, for a list that came in several files"),
        ],
        run: |c| {
            let company = c.company()?;
            let file = c.file("file")?;
            let (count, dropped) = c.store.load_ims(company, &file, c.flag("add"))?;
            Ok(Output::Value(json!({
                "documents": count,
                "answers_dropped": dropped,
                "message": if dropped == 0 {
                    format!("{count} documents loaded")
                } else {
                    format!("{count} documents loaded. {dropped} were changed by the supplier and need a new answer")
                },
            })))
        },
    },
    Command {
        name: "gst ims",
        about: "Suppliers' documents from the portal against the books, with the answer to each",
        writes: false,
        args: &[
            arg(
                "show",
                Choice(&["matched", "different", "not-in-books", "open"]),
                "Only these. open has no answer yet",
            ),
            arg("missing", Flag, "Purchases in the books that are not on the portal"),
            MONTH,
            FROM,
            TO,
        ],
        run: |c| {
            let company = c.company()?;
            if c.flag("missing") {
                let period = return_period(c)?;
                return Ok(Output::Table(c.store.ims_missing_table(company, &period)?));
            }
            let only = c.optional("show").map(|only| match only {
                "matched" => "Matched",
                "different" => "Different",
                "not-in-books" => "Not in the books",
                _ => "Open",
            });
            Ok(Output::Table(c.store.ims_table(company, only)?))
        },
    },
    Command {
        name: "gst ims-answer",
        about: "Accept, reject or keep pending documents by their id in gst ims",
        writes: true,
        args: &[
            arg("document", Number, "Id in gst ims").bare().many(),
            arg("matched", Flag, "All documents that match the books and have no answer"),
            arg("action", Choice(&["accept", "reject", "pending", "none"]), "What to answer").must(),
            arg("remark", Text, "Why. Needed to reject or keep pending"),
            arg("give-back", Choice(&["yes", "no"]), "Whether an accepted credit note or lower amount gives credit back. Defaults to yes for credit notes"),
            arg("igst", Amount, "IGST to give back, when not all of it"),
            arg("cgst", Amount, "CGST to give back"),
            arg("sgst", Amount, "SGST to give back"),
            arg("cess", Amount, "Cess to give back"),
        ],
        run: |c| {
            let company = c.company()?;
            let ids: Vec<i64> = c.list("document").iter().filter_map(whole).collect();
            if ids.is_empty() != c.flag("matched") {
                return Err(Error::Validation(
                    "Give either the ids of the documents or --matched".into(),
                ));
            }
            let mut amounts = [0; 4];
            let mut some = false;
            for (at, name) in ["igst", "cgst", "sgst", "cess"].iter().enumerate() {
                if let Some(amount) = c.amount(name)? {
                    amounts[at] = amount;
                    some = true;
                }
            }
            let reduce = c.optional("give-back").map(|text| text == "yes");
            if some && reduce == Some(false) {
                return Err(Error::Validation(
                    "Amounts to give back do not go with --give-back no".into(),
                ));
            }
            let answer = ImsAnswer {
                action: match c.text("action") {
                    "accept" => "A",
                    "reject" => "R",
                    "pending" => "P",
                    _ => "N",
                }
                .into(),
                remark: c.text("remark").to_owned(),
                reduce,
                amounts: some.then_some(amounts),
            };
            let ids = (!ids.is_empty()).then_some(ids);
            let count = c.store.answer_ims(company, ids.as_deref(), &answer)?;
            Ok(Output::Value(json!({
                "answered": count,
                "message": format!("{count} documents: {}", action_name(&answer.action)),
            })))
        },
    },
    Command {
        name: "gst ims-file",
        about: "JSON file with the new answers, to upload to the IMS dashboard",
        writes: false,
        args: &[arg("part", Number, "Which file, when there are over 10000 answers")],
        run: |c| {
            let company = c.company()?;
            let part = usize::try_from(c.number("part")?.unwrap_or(1)).unwrap_or(0);
            Ok(Output::Value(c.store.ims_file(company, part)?))
        },
    },
    Command {
        name: "gst einvoice",
        about: "E-invoice JSON for one or more invoices or notes",
        writes: false,
        args: &[DOCUMENTS],
        run: |c| {
            let company = c.company()?;
            let vouchers = documents(c, company)?;
            Ok(Output::Value(c.store.einvoice_json(company, &vouchers)?))
        },
    },
    Command {
        name: "gst eway",
        about: "E-way bill JSON for one or more invoices",
        writes: false,
        args: &[
            DOCUMENTS,
            arg(
                "distance",
                Number,
                "Distance in km. 0 lets the portal work it out",
            ),
            arg(
                "mode",
                Choice(&["Road", "Rail", "Air", "Ship"]),
                "Defaults to Road",
            ),
            arg("vehicle", Text, "Vehicle number"),
            arg("transporter", Text, "Transporter's name"),
            arg("transporter-id", Text, "Transporter's GSTIN or TRANSIN"),
            arg("document", Text, "Transport document number"),
            arg("document-date", Date, "Transport document date"),
        ],
        run: |c| {
            let company = c.company()?;
            let vouchers = documents(c, company)?;
            let by = Transport {
                distance: c
                    .number("distance")?
                    .unwrap_or(0)
                    .try_into()
                    .map_err(|_| Error::Validation("The distance is out of range".into()))?,
                mode: c.text("mode").into(),
                vehicle: c.text("vehicle").into(),
                transporter: c.text("transporter").into(),
                transporter_id: c.text("transporter-id").into(),
                document: c.text("document").into(),
                document_date: c.date("document-date")?.unwrap_or_default(),
            };
            Ok(Output::Value(c.store.eway_json(company, &vouchers, &by)?))
        },
    },
    Command {
        name: "gst record",
        about: "Save the IRN or e-way bill number the portal gave to an invoice",
        writes: true,
        args: &[
            arg("invoice", Name, "Invoice or note number, #id of the invoice, or voucher 12 for a voucher id")
                .must()
                .bare(),
            arg("irn", Text, "Invoice reference number"),
            arg("ack-number", Text, "Acknowledgement number"),
            arg("ack-date", Text, "Acknowledgement date and time"),
            arg("qr", Text, "Signed QR code text"),
            arg("eway-bill", Text, "E-way bill number"),
            arg("eway-date", Text, "E-way bill date and time"),
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = document(c, company, c.text("invoice"))?;
            let given = |name: &str| c.given(name).map(str::to_owned);
            let (irn, ack, on, qr) = (
                given("irn"),
                given("ack-number"),
                given("ack-date"),
                given("qr"),
            );
            let (bill, bill_on) = (given("eway-bill"), given("eway-date"));
            c.store.record_portal_numbers(company, voucher, |d| {
                for (slot, value) in [
                    (&mut d.irn, irn),
                    (&mut d.irn_ack_number, ack),
                    (&mut d.irn_ack_date, on),
                    (&mut d.irn_qr, qr),
                    (&mut d.eway_bill_number, bill),
                    (&mut d.eway_bill_date, bill_on),
                ] {
                    if let Some(value) = value {
                        *slot = value;
                    }
                }
            })?;
            done(voucher, "Portal numbers saved")
        },
    },
];

/// The period asked for, or the month before this one.
fn return_period(c: &Context<'_>) -> Result<Period> {
    use chrono::{Datelike, Days, Months, NaiveDate};
    if c.optional("month").is_none() && (c.optional("from").is_some() || c.optional("to").is_some())
    {
        return c.period(c.company()?);
    }
    let bad = || Error::Validation("Give the month as YYYY-MM, such as 2026-04".into());
    let first = match c.optional("month") {
        Some(text) => {
            NaiveDate::parse_from_str(&format!("{text}-01"), "%Y-%m-%d").map_err(|_| bad())?
        }
        None => crate::parse_date(&super::today())?
            .with_day(1)
            .and_then(|day| day.checked_sub_months(Months::new(1)))
            .ok_or_else(bad)?,
    };
    let last = first
        .checked_add_months(Months::new(1))
        .and_then(|day| day.checked_sub_days(Days::new(1)))
        .ok_or_else(bad)?;
    Period::new(&first.to_string(), &last.to_string())
}

fn whole(value: &serde_json::Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

/// A sale, purchase or note by voucher number, or by id written as #12.
/// The voucher of an invoice or note: its number, "#5" for the invoice with that
/// id as everywhere else, "sale 5" and "purchase 5" when both have the number,
/// or "voucher 12".
pub(super) fn document(c: &Context<'_>, company: i64, text: &str) -> Result<i64> {
    let text = text.trim();
    let by_voucher = text
        .to_lowercase()
        .strip_prefix("voucher")
        .and_then(|id| id.trim().trim_start_matches('#').parse::<i64>().ok());
    let vouchers = c.store.trade_vouchers(company)?;
    let known = |id: i64| vouchers.iter().any(|(voucher, _)| *voucher == id);
    if let Some(id) = by_voucher.filter(|id| known(*id)) {
        return Ok(id);
    }
    if text.starts_with('#') || super::trade::of_kind(text).0.is_some() {
        return Ok(super::trade::invoice_named(c, company, text)?.voucher_id);
    }
    let found: Vec<i64> = vouchers
        .iter()
        .filter(|(_, number)| number.eq_ignore_ascii_case(text))
        .map(|(id, _)| *id)
        .collect();
    match found.as_slice() {
        [one] => Ok(*one),
        [] => {
            if let Some(id) = text.parse().ok().filter(|id| known(*id)) {
                return Ok(id);
            }
            if let [one] = c.store.invoices_by_supplier_number(company, text)?[..] {
                if let Some(invoice) = c.store.invoice(company, one)? {
                    return Ok(invoice.voucher_id);
                }
            }
            pick("invoice or note", text, &vouchers)
        }
        several => {
            let mut names = Vec::new();
            for id in several {
                let voucher = c.store.voucher(company, *id)?;
                names.push(voucher.map_or_else(String::new, |v| {
                    format!(
                        "\"voucher {id}\" ({}, {})",
                        crate::voucher_types::base_name(v.kind),
                        v.date
                    )
                }));
            }
            Err(Error::Validation(format!(
                "{text} is the number of {}. Name one of them",
                names.join(" and ")
            )))
        }
    }
}

fn documents(c: &Context<'_>, company: i64) -> Result<Vec<i64>> {
    c.list("invoice")
        .iter()
        .map(|value| {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            document(c, company, &text)
        })
        .collect()
}

/// The tax options given with an item or ledger. Anything left out keeps the
/// value it has now, when there is an owner already.
pub(super) fn read_rate(
    c: &Context<'_>,
    company: i64,
    owner: Option<RateOwner>,
) -> Result<Option<Rate>> {
    let options = ["hsn", "gst-rate", "cess-rate", "taxability"];
    if options.iter().all(|name| c.optional(name).is_none()) {
        return Ok(None);
    }
    let from = match c.date("from")? {
        Some(date) => date,
        None => {
            let books = c.store.company_profile(company)?.books_start;
            if books.is_empty() {
                c.store.financial_year(company, &super::today())?.from
            } else {
                books
            }
        }
    };
    let today = super::today();
    let day = if today > from { &today } else { &from };
    let before = match owner {
        Some(RateOwner::StockItem(id)) => c.store.gst_rate(company, Some(id), None, day)?,
        Some(RateOwner::Ledger(id)) => c.store.gst_rate(company, None, Some(id), day)?,
        _ => None,
    }
    .unwrap_or_default();
    let taxability = match c.optional("taxability") {
        Some(text) => text.to_owned(),
        None if before.taxability.is_empty() || c.optional("gst-rate").is_some() => {
            "Taxable".into()
        }
        None => before.taxability.clone(),
    };
    let taxed = taxability == "Taxable";
    let rate = |name: &str, old: i64| -> Result<i64> {
        match c.optional(name) {
            Some(text) => parse_percent(text),
            None if taxed => Ok(old),
            None => Ok(0),
        }
    };
    let above = match (c.amount("above-price")?, c.optional("above-rate")) {
        (Some(price), Some(rate)) => Some((price, parse_percent(rate)?)),
        (None, None) => None,
        _ => {
            return Err(Error::Validation(
                "Give --above-price and --above-rate together".into(),
            ))
        }
    };
    let rate = Rate {
        above,
        hsn: c.given("hsn").unwrap_or(&before.hsn).to_owned(),
        rate: rate("gst-rate", before.rate)?,
        cess: rate("cess-rate", before.cess)?,
        reverse_charge: c.flag("reverse-charge"),
        taxability,
        from,
    };
    rate.check()?;
    Ok(Some(rate))
}

fn set_registration(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let name = c.text("name").trim().to_owned();
    let mut r = c
        .store
        .gst_registrations(company)?
        .into_iter()
        .find(|r| r.name.eq_ignore_ascii_case(&name))
        .unwrap_or_else(|| Registration {
            name,
            kind: "Regular".into(),
            ..Registration::default()
        });
    if let Some(gstin) = c.given("gstin") {
        gstin.clone_into(&mut r.gstin);
        r.state.clear();
    }
    for (name, value) in [
        ("address", &mut r.address),
        ("pincode", &mut r.postal_code),
        ("type", &mut r.kind),
        ("invoice-prefix", &mut r.invoice_prefix),
        ("credit-note-prefix", &mut r.credit_note_prefix),
        ("debit-note-prefix", &mut r.debit_note_prefix),
    ] {
        if let Some(text) = c.given(name) {
            text.clone_into(value);
        }
    }
    for (name, value) in [
        ("opening-igst", &mut r.opening.igst),
        ("opening-cgst", &mut r.opening.cgst),
        ("opening-sgst", &mut r.opening.sgst),
        ("opening-cess", &mut r.opening.cess),
    ] {
        if let Some(amount) = c.amount(name)? {
            *value = amount;
        }
    }
    let id = c.store.set_gst_registration(company, &r)?;
    done(id, format!("Registration {} saved", r.name))
}

fn set_rate(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut owners = Vec::new();
    if let Some(name) = c.optional("item") {
        owners.push(RateOwner::StockItem(c.item_named(company, name)?));
    }
    if let Some(name) = c.optional("stock-group") {
        let list: Vec<_> = c
            .store
            .stock_groups(company)?
            .into_iter()
            .map(|g| (g.id, g.name))
            .collect();
        owners.push(RateOwner::StockGroup(pick("stock group", name, &list)?));
    }
    if c.optional("ledger").is_some() {
        owners.push(RateOwner::Ledger(c.ledger(company, "ledger")?));
    }
    if c.optional("group").is_some() {
        owners.push(RateOwner::AccountGroup(c.group(company, "group")?));
    }
    let owner = match owners.as_slice() {
        [] => RateOwner::Company,
        [one] => *one,
        _ => {
            return Err(Error::Validation(
                "Set the rate of one thing at a time".into(),
            ))
        }
    };
    let rate = read_rate(c, company, Some(owner))?.ok_or_else(|| {
        Error::Validation("Give --hsn, --gst-rate, --cess-rate or --taxability".into())
    })?;
    c.store.set_gst_rate(company, owner, &rate)?;
    Ok(Output::Value(json!({ "message": "Rate saved" })))
}
