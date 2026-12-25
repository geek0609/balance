//! The annual return (GSTR-9), and what composition dealers pay and file (CMP-08, GSTR-4).
use super::{supplies::Supply, Figures, GstLine, GstPayment, Paid, TaxTotals};
use crate::sharing::Cached as _;
use crate::{
    insert_voucher_draft, parse_date,
    reports::Period,
    required,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use chrono::{Days, Months};
use rusqlite::params;
use std::collections::BTreeMap;

fn sum(all: impl IntoIterator<Item = Figures>) -> Figures {
    all.into_iter().fold(Figures::default(), plus)
}

fn plus(a: Figures, b: Figures) -> Figures {
    super::filing::minus(a, super::filing::minus(Figures::default(), b))
}

fn tax(of: TaxTotals) -> Figures {
    Figures {
        taxable: 0,
        tax: of,
    }
}

fn figure_table(title: &str, company: &str, period: &str) -> ReportTable {
    let mut table = ReportTable::new(
        title,
        company,
        period,
        &[
            ("Particulars", Column::Text),
            ("Taxable value", Column::Money),
            ("IGST", Column::Money),
            ("CGST", Column::Money),
            ("SGST", Column::Money),
            ("Cess", Column::Money),
        ],
    );
    table.indian_digits = true;
    table
}

fn cells(text: &str, f: Figures, with_value: bool) -> Vec<Cell> {
    vec![
        text.into(),
        if with_value {
            f.taxable.into()
        } else {
            Cell::Empty
        },
        f.tax.igst.into(),
        f.tax.cgst.into(),
        f.tax.sgst.into(),
        f.tax.cess.into(),
    ]
}

impl Store {
    /// Tables 4 to 9 of the annual return, worked out from today's books.
    pub fn gstr9_table(&self, company: i64, year: &Period) -> Result<ReportTable> {
        let supplies = self.gst_supplies(company, &year.from, &year.to)?;
        let whole = self.month_figures(company, year)?;
        let advances = self.advance_tax(company, year)?;
        let of = |pick: &dyn Fn(&Supply, &GstLine) -> bool| {
            sum(supplies.iter().filter(|s| s.outward).flat_map(|s| {
                s.lines.iter().filter(|line| pick(s, line)).map(|line| {
                    let mut f = Figures::default();
                    f.add(line, s.sign);
                    f
                })
            }))
        };
        let taxed = |l: &GstLine| l.taxability == "Taxable" && l.rate != 0;
        let charged = |s: &Supply| s.tax().total() != 0;
        let plain = |s: &Supply| !s.abroad && !s.sez() && !s.reverse_charge;
        let zero = |s: &Supply| s.abroad || s.sez();
        let consumer = of(&|s, l| taxed(l) && plain(s) && s.gstin.is_empty());
        let business = of(&|s, l| taxed(l) && plain(s) && !s.gstin.is_empty() && !s.note);
        let export_paid =
            of(&|s, l| l.taxability == "Taxable" && s.abroad && charged(s) && !s.note);
        let sez_paid = of(&|s, l| l.taxability == "Taxable" && s.sez() && charged(s) && !s.note);
        let received = super::AdvanceTax::sum(&advances.received);
        let used = super::AdvanceTax::sum(&advances.adjusted);
        let on_account = super::filing::minus(received, used);
        let notes = |sign: i64| {
            of(&|s, l| {
                l.taxability == "Taxable"
                    && s.note
                    && s.sign == sign
                    && ((taxed(l) && plain(s) && !s.gstin.is_empty()) || (zero(s) && charged(s)))
            })
        };
        let (credit_notes, debit_notes) = (notes(-1), notes(1));
        let mut table = figure_table("GSTR-9", &self.gst_name(company)?, &year.label());
        let heading = |table: &mut ReportTable, text: &str| {
            let mut row = vec![text.into()];
            row.extend((0..5).map(|_| Cell::Empty));
            table.push_styled(row, RowStyle::Group, 0, None);
        };
        let put = |table: &mut ReportTable, text: &str, f: Figures, with_value: bool| {
            table.push_styled(cells(text, f, with_value), RowStyle::Normal, 1, None);
        };
        let total = |table: &mut ReportTable, text: &str, f: Figures, with_value: bool| {
            table.push_styled(cells(text, f, with_value), RowStyle::Total, 1, None);
        };
        heading(&mut table, "4  Supplies on which tax is payable");
        let first = [
            ("4A  To unregistered customers", consumer),
            ("4B  To registered customers", business),
            ("4C  Exports with payment of tax", export_paid),
            ("4D  To SEZ with payment of tax", sez_paid),
            ("4F  Advances taxed and not yet billed", on_account),
            ("4G  Inward, liable to reverse charge", whole.reverse),
        ];
        for (text, f) in first {
            put(&mut table, text, f, true);
        }
        let above = sum(first.map(|(_, f)| f));
        total(&mut table, "4H  Total of the above", above, true);
        put(&mut table, "4I  Credit notes", credit_notes, true);
        put(&mut table, "4J  Debit notes", debit_notes, true);
        let payable = sum([above, credit_notes, debit_notes]);
        total(
            &mut table,
            "4N  Supplies on which tax is payable",
            payable,
            true,
        );
        heading(&mut table, "5  Supplies on which no tax is payable");
        let second = [
            (
                "5A  Exports without payment of tax",
                of(&|s, l| l.taxability == "Taxable" && s.abroad && !charged(s)),
            ),
            (
                "5B  To SEZ without payment of tax",
                of(&|s, l| l.taxability == "Taxable" && s.sez() && !charged(s)),
            ),
            (
                "5C  Customer pays the tax under reverse charge",
                of(&|s, l| taxed(l) && !zero(s) && s.reverse_charge),
            ),
            ("5D  Exempt", of(&|_, l| l.taxability == "Exempt")),
            (
                "5E  Nil rated",
                of(&|s, l| {
                    l.taxability == "Nil Rated"
                        || (l.taxability == "Taxable" && l.rate == 0 && !zero(s))
                }),
            ),
            ("5F  Non-GST", of(&|_, l| l.taxability == "Non-GST")),
        ];
        for (text, f) in second {
            put(&mut table, text, f, true);
        }
        let free = sum(second.map(|(_, f)| f));
        total(&mut table, "5M  Turnover without tax", free, true);
        let turnover = super::filing::minus(plus(payable, free), whole.reverse);
        total(
            &mut table,
            "5N  Total turnover, without reverse charge",
            turnover,
            true,
        );
        heading(&mut table, "6  Input tax credit taken");
        let credit = [
            ("6B  Purchases, other than those below", whole.credit),
            ("6C, 6D  Reverse charge", whole.reverse_credit),
            ("6E  Import of goods", whole.import_goods),
            ("6F  Import of services", whole.import_services),
            ("6H  Reclaimed", whole.changes.reclaimed),
        ];
        for (text, t) in credit {
            put(&mut table, text, tax(t), false);
        }
        let taken = sum(credit.map(|(_, t)| tax(t)));
        total(&mut table, "6O  Total credit taken", taken, false);
        heading(&mut table, "7  Credit reversed and blocked");
        let back = [
            (
                "7A  Reversed, such as for payment after 180 days",
                whole.changes.other,
            ),
            ("7C, 7D  Under rules 42 and 43", whole.changes.rules),
            ("7E  Blocked under section 17(5)", whole.blocked),
        ];
        for (text, t) in back {
            put(&mut table, text, tax(t), false);
        }
        let given = sum(back.map(|(_, t)| tax(t)));
        total(&mut table, "7I  Total credit reversed", given, false);
        total(
            &mut table,
            "7J  Net credit",
            super::filing::minus(taken, given),
            false,
        );
        heading(&mut table, "9  Tax paid, by the monthly returns");
        let (mut cash, mut from_credit, mut reverse) = (
            tax(TaxTotals::default()),
            tax(TaxTotals::default()),
            tax(TaxTotals::default()),
        );
        let mut month = parse_date(&year.from)?;
        let end = parse_date(&year.to)?.min(parse_date(&crate::cli::today())?);
        while month <= end {
            let last = month + Months::new(1) - Days::new(1);
            let r = self.gstr3b(
                company,
                &Period::new(&month.to_string(), &last.to_string())?,
            )?;
            let payment = r.payment();
            cash = plus(cash, tax(payment.cash));
            from_credit = plus(from_credit, tax(payment.from_credit));
            reverse = plus(reverse, tax(r.reverse.tax));
            month = month + Months::new(1);
        }
        put(&mut table, "9  Paid from credit", from_credit, false);
        put(&mut table, "9  Paid in cash", cash, false);
        put(
            &mut table,
            "9  Reverse charge, paid in cash",
            reverse,
            false,
        );
        table.notes.push("Table 8 comes from the portal's GSTR-2B. Tables 10 to 14 are for changes made in the next year's returns, and table 15 and 16 for refunds and demands. They are left to you.".into());
        Ok(table)
    }

    /// Supplies of a year by HSN code: table 17 outward, table 18 inward.
    pub fn yearly_hsn_table(
        &self,
        company: i64,
        year: &Period,
        outward: bool,
    ) -> Result<ReportTable> {
        let mut rows = BTreeMap::<(String, String, i64), (i64, Figures)>::new();
        for s in self.gst_supplies(company, &year.from, &year.to)? {
            if s.outward != outward {
                continue;
            }
            for line in &s.lines {
                let unit = if line.services {
                    "NA"
                } else {
                    super::unit_code(&line.unit)
                };
                let row = rows
                    .entry((line.hsn.clone(), unit.to_owned(), line.rate))
                    .or_default();
                if !line.services {
                    row.0 += line.quantity * s.sign;
                }
                row.1.add(line, s.sign);
            }
        }
        let mut table = ReportTable::new(
            if outward {
                "GSTR-9 table 17: sales by HSN"
            } else {
                "GSTR-9 table 18: purchases by HSN"
            },
            &self.gst_name(company)?,
            &year.label(),
            &[
                ("HSN", Column::Text),
                ("Unit", Column::Text),
                ("Quantity", Column::Quantity),
                ("Rate", Column::Percent),
                ("Taxable value", Column::Money),
                ("IGST", Column::Money),
                ("CGST", Column::Money),
                ("SGST", Column::Money),
                ("Cess", Column::Money),
            ],
        );
        table.indian_digits = true;
        for ((hsn, unit, rate), (quantity, f)) in rows {
            let mut row = vec![hsn.into(), unit.into(), quantity.into(), rate.into()];
            row.extend(cells("", f, true).into_iter().skip(1));
            table.push(row);
        }
        Ok(table)
    }

    /// Turnover, the tax on it at one rate, and reverse-charge tax.
    fn composition_figures(
        &self,
        company: i64,
        period: &Period,
        rate: i64,
        taxable_only: bool,
    ) -> Result<(Figures, Figures)> {
        if !self
            .gst_profile(company)?
            .registration_type
            .eq_ignore_ascii_case("composition")
        {
            return Err(Error::Validation(
                "This is for companies registered under the composition scheme".into(),
            ));
        }
        if !(1..=100_000).contains(&rate) {
            return Err(Error::Validation(
                "Give the composition rate, such as 1 for traders, 5 for restaurants or 6 for services".into(),
            ));
        }
        let turnover: i64 = self
            .gst_supplies(company, &period.from, &period.to)?
            .iter()
            .filter(|s| s.outward)
            .flat_map(|s| s.lines.iter().map(|line| (line, s.sign)))
            .filter(|(line, _)| match line.taxability.as_str() {
                "Taxable" => true,
                "Non-GST" => false,
                _ => !taxable_only,
            })
            .map(|(line, sign)| line.taxable * sign)
            .sum();
        let half = ((i128::from(turnover.max(0)) * i128::from(rate) + 100_000) / 200_000) as i64;
        let own = Figures {
            taxable: turnover,
            tax: TaxTotals {
                cgst: half,
                sgst: half,
                ..Default::default()
            },
        };
        Ok((own, self.month_figures(company, period)?.reverse))
    }

    /// CMP-08 for a quarter, or table 6 of GSTR-4 for a year.
    pub fn composition_table(
        &self,
        company: i64,
        period: &Period,
        rate: i64,
        taxable_only: bool,
    ) -> Result<ReportTable> {
        let (own, reverse) = self.composition_figures(company, period, rate, taxable_only)?;
        let mut table = figure_table(
            "Composition statement (CMP-08)",
            &self.gst_name(company)?,
            &period.label(),
        );
        table.push(cells("Outward supplies, exempt ones included", own, true));
        table.push(cells("Inward, liable to reverse charge", reverse, true));
        table.push_styled(
            cells("Tax to pay", sum([own, reverse]), false),
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push("CMP-08 is due by the 18th after the quarter and the yearly GSTR-4 by 30 June. For GSTR-4, run this for the whole year.".into());
        Ok(table)
    }

    /// The yearly return of a composition dealer: purchases by rate, what the
    /// quarterly statements come to, and sales.
    pub fn gstr4_table(
        &self,
        company: i64,
        year: &Period,
        rate: i64,
        taxable_only: bool,
    ) -> Result<ReportTable> {
        let (own, reverse) = self.composition_figures(company, year, rate, taxable_only)?;
        let mut table = figure_table(
            "Annual return of a composition dealer (GSTR-4)",
            &self.gst_name(company)?,
            &year.label(),
        );
        const KINDS: [&str; 4] = [
            "4A  From registered suppliers",
            "4B  From registered suppliers, reverse charge",
            "4C  From unregistered suppliers, reverse charge",
            "4D  Import of services",
        ];
        let mut inward: [BTreeMap<i64, Figures>; 4] = Default::default();
        for s in self.gst_supplies(company, &year.from, &year.to)? {
            if s.outward {
                continue;
            }
            for line in &s.lines {
                let at = match (s.abroad, s.gstin.is_empty(), s.reverse_charge) {
                    (true, ..) if line.services => 3,
                    // Goods from abroad are taxed at customs.
                    (true, ..) => continue,
                    (_, false, false) => 0,
                    (_, false, true) => 1,
                    (_, true, true) => 2,
                    (_, true, false) => continue,
                };
                inward[at].entry(line.rate).or_default().add(line, s.sign);
            }
        }
        for (name, rates) in KINDS.iter().zip(inward) {
            table.push_styled(
                cells(name, sum(rates.values().copied()), true),
                RowStyle::Group,
                0,
                None,
            );
            for (rate, figures) in rates {
                let label = format!("At {}%", super::format_percent(rate));
                table.push_styled(cells(&label, figures, true), RowStyle::Normal, 1, None);
            }
        }
        table.push_styled(
            [
                vec!["5  Quarterly statements (CMP-08)".into()],
                vec![Cell::Empty; 5],
            ]
            .concat(),
            RowStyle::Group,
            0,
            None,
        );
        for quarter in year.split(3, 4)? {
            let (own, reverse) = self.composition_figures(company, &quarter, rate, taxable_only)?;
            table.push_styled(
                cells(&quarter.label(), sum([own, reverse]), true),
                RowStyle::Normal,
                1,
                None,
            );
        }
        table.push_styled(
            cells("6  Sales in the year, at the composition rate", own, true),
            RowStyle::Group,
            0,
            None,
        );
        table.push(cells("6  Inward, liable to reverse charge", reverse, true));
        table.push_styled(
            cells("Tax for the year", sum([own, reverse]), false),
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push("Due by 30 June after the year. Type the figures into the portal or its offline tool; compare them with the CMP-08 statements that were filed.".into());
        Ok(table)
    }

    /// Pay a composition dealer's tax for a period. All of it is a cost, as no credit is allowed.
    pub fn pay_composition(
        &mut self,
        company: i64,
        p: &GstPayment<'_>,
        rate: i64,
        taxable_only: bool,
        expense: i64,
    ) -> Result<Paid> {
        let date = parse_date(p.date)?.to_string();
        if date < p.period.to {
            return Err(Error::Validation(
                "The tax is paid after the period has ended".into(),
            ));
        }
        if let Some((_, number)) = self.gst_payment(company, p.period)? {
            return Err(Error::Validation(format!(
                "Voucher {number} already pays this period. Delete it to pay again"
            )));
        }
        let challan = required(p.challan, "Challan number")?;
        let (own, reverse) = self.composition_figures(company, p.period, rate, taxable_only)?;
        let due = own.tax.total() + reverse.tax.total();
        if due <= 0 {
            return Err(Error::Validation(
                "There is no tax to pay for this period".into(),
            ));
        }
        let mut sums = BTreeMap::<i64, i64>::new();
        *sums.entry(expense).or_default() += due;
        if p.extra != 0 {
            *sums.entry(p.extra_ledger.unwrap_or(expense)).or_default() += p.extra;
        }
        *sums.entry(p.bank).or_default() -= due + p.extra;
        let postings: Vec<Posting> = sums
            .into_iter()
            .map(|(ledger_id, amount)| Posting { ledger_id, amount })
            .collect();
        let tx = self.conn.transaction()?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Payment,
                reference: p.number,
                date: &date,
                narration: &format!("GST under composition for {} {challan}", p.period.label()),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        tx.change(
            "INSERT INTO gst_payments(company_id, voucher_id, from_date, to_date, challan) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![company, voucher, p.period.from, p.period.to, challan],
        )?;
        tx.commit()?;
        Ok(Paid {
            voucher,
            from_credit: 0,
            cash: due + p.extra,
        })
    }
}
