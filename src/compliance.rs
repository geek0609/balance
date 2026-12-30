//! What is owed to the government and when: GST, TDS, provident fund and
//! insurance, with the interest that late payment costs.
use crate::sharing::Cached as _;
use crate::{
    parse_date,
    payroll_returns::HeadUse,
    reports::Period,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    tds, Result, Store,
};
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::params;
use std::collections::BTreeMap;

struct Duty {
    due: NaiveDate,
    what: String,
    period: String,
    amount: Option<i64>,
    /// The day it was paid.
    paid: Option<NaiveDate>,
    interest: i64,
    state: &'static str,
}

/// A day of the month after the one given.
fn next_month(month: NaiveDate, day: u32) -> NaiveDate {
    (month + Months::new(1)).with_day(day).unwrap_or(month)
}

/// Tax deducted is paid by the 7th, that of March by 30 April.
pub(crate) fn tds_due(date: NaiveDate) -> NaiveDate {
    let first = date.with_day(1).unwrap_or(date);
    if first.month() == 3 {
        next_month(first, 30)
    } else {
        next_month(first, 7)
    }
}

/// One and a half percent for each calendar month touched, from the deduction to
/// the payment, once the payment is late.
pub(crate) fn tds_interest(tax: i64, deducted: NaiveDate, paid: NaiveDate) -> i64 {
    if paid <= tds_due(deducted) {
        return 0;
    }
    let count = |day: NaiveDate| i64::from(day.year()) * 12 + i64::from(day.month());
    let months = count(paid) - count(deducted) + 1;
    (tax * 15 * months + 500) / 1000
}

/// Eighteen percent a year on GST paid in cash after the due date.
fn gst_interest(cash: i64, due: NaiveDate, paid: NaiveDate) -> i64 {
    let days = (paid - due).num_days().max(0);
    (i128::from(cash) * 18 * i128::from(days) / 36_500) as i64
}

impl Store {
    /// Returns and tax of one registration, named when there are several.
    fn gst_duties(
        &self,
        company: i64,
        named: &str,
        start: NaiveDate,
        as_of: NaiveDate,
        duties: &mut Vec<Duty>,
    ) -> Result<()> {
        let profile = self.gst_profile(company)?;
        if profile.tax_id.trim().is_empty()
            || profile
                .registration_type
                .eq_ignore_ascii_case("composition")
        {
            return Ok(());
        }
        let filings = self.gst_filings(company)?;
        self.gather_supplies(company)?;
        let mut month = start;
        while month <= as_of {
            let last = month + Months::new(1) - Days::new(1);
            let mut label = month.format("%B %Y").to_string();
            if !named.is_empty() {
                label = format!("{label}, {named}");
            }
            {
                let whole = Period::new(&month.to_string(), &last.to_string())?;
                let filed = |kind: &str| {
                    filings
                        .iter()
                        .find(|f| f.kind == kind && f.from <= whole.from && f.to >= whole.to)
                        .map(|f| parse_date(&f.filed_on))
                        .transpose()
                };
                let (first, second) = (filed("gstr1")?, filed("gstr3b")?);
                duties.push(Duty {
                    due: next_month(month, 11),
                    what: "File GSTR-1".into(),
                    period: label.clone(),
                    amount: None,
                    paid: first,
                    interest: 0,
                    state: if first.is_some() { "Filed" } else { "" },
                });
                let due = next_month(month, 20);
                let paid = match self.gst_payment(company, &whole)? {
                    Some((voucher, _)) => {
                        let date: String = self.conn.read_row(
                            "SELECT date FROM vouchers WHERE id = ?1",
                            [voucher],
                            |r| r.get(0),
                        )?;
                        Some(parse_date(&date)?)
                    }
                    None => None,
                };
                let figures = self.gstr3b(company, &whole)?;
                let cash = figures.payment().cash.total() + figures.reverse.tax.total();
                // A bill entered or changed after the payment leaves more to pay.
                let went: i64 = match self.gst_payment(company, &whole)? {
                    Some((voucher, _)) => self.conn.read_row(
                        "SELECT COALESCE(-SUM(p.amount), 0) FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                         WHERE p.voucher_id = ?1 AND p.amount < 0
                         AND l.id IN (SELECT value FROM json_each(?2))",
                        params![voucher, serde_json::json!(self.ledgers_under(company, &["Bank Accounts", "Cash-in-Hand", "Bank OD A/c", "Bank OCC A/c"])?).to_string()],
                        |r| r.get(0),
                    )?,
                    None => cash,
                };
                if paid.is_some() && cash - went > 100 {
                    duties.push(Duty {
                        due,
                        what: "Correct GST in the next return or by DRC-03: the month changed after it was paid".into(),
                        period: label.clone(),
                        amount: Some(cash - went),
                        paid: None,
                        interest: gst_interest(cash - went, due, as_of),
                        state: "",
                    });
                }
                duties.push(Duty {
                    due,
                    what: "File GSTR-3B and pay GST".into(),
                    period: label.clone(),
                    amount: Some(cash),
                    interest: gst_interest(cash, due, paid.unwrap_or(as_of)),
                    paid: if cash == 0 { paid.or(second) } else { paid },
                    state: match (paid.is_some() || cash == 0, second.is_some()) {
                        (true, true) => "Filed",
                        (true, false) => "To file",
                        (false, true) => "Filed, payment not entered",
                        _ => "",
                    },
                });
            }
            month = month + Months::new(1);
        }
        Ok(())
    }

    /// Taxes and contributions worked out and not yet paid, with the day they are due.
    pub(crate) fn unpaid_duties(
        &self,
        company: i64,
        as_of: NaiveDate,
    ) -> Result<Vec<(NaiveDate, i64)>> {
        let year = self.financial_year(company, &as_of.to_string())?.from;
        let books = self.company_profile(company)?.books_start;
        let start = parse_date(&year)?.max(parse_date(&books)?);
        let mut duties = Vec::new();
        self.under_registration(crate::gst::MAIN, |store| {
            store.gst_duties(company, "", start, as_of, &mut duties)
        })?;
        for r in &self.gst_registrations(company)? {
            self.under_registration(r.id, |store| {
                store.gst_duties(company, &r.name, start, as_of, &mut duties)
            })?;
        }
        self.tds_duties(company, start, as_of, &mut duties)?;
        self.payroll_duties(company, start, as_of, &mut duties)?;
        Ok(duties
            .into_iter()
            .filter(|duty| duty.paid.is_none())
            .filter_map(|duty| {
                duty.amount
                    .filter(|amount| *amount > 0)
                    .map(|amount| (duty.due, amount))
            })
            .collect())
    }

    /// Duties of the months from a day on, as they stand on another day.
    pub fn due_dates_table(
        &self,
        company: i64,
        period: &Period,
        with_done: bool,
    ) -> Result<ReportTable> {
        let _steady = self.steady()?;
        let as_of = parse_date(&period.to)?;
        let start = parse_date(&period.from)?;
        let books = self.company_profile(company)?.books_start;
        let start = parse_date(&books).map_or(start, |books| start.max(books));
        let start = start.with_day(1).unwrap_or(start);
        // What falls due soon is worth knowing too.
        let horizon = as_of + Days::new(31);
        let mut duties = Vec::new();
        let others = self.gst_registrations(company)?;
        self.under_registration(crate::gst::MAIN, |store| {
            let own = if others.is_empty() { "" } else { "Main" };
            store.gst_duties(company, own, start, as_of, &mut duties)
        })?;
        for r in &others {
            self.under_registration(r.id, |store| {
                store.gst_duties(company, &r.name, start, as_of, &mut duties)
            })?;
        }
        self.tds_duties(company, start, as_of, &mut duties)?;
        self.payroll_duties(company, start, as_of, &mut duties)?;
        let mut table = ReportTable::new(
            "Due dates",
            &self.company_name(company)?,
            &format!("As of {as_of}, for periods from {start}"),
            &[
                ("Due", Column::Date),
                ("What", Column::Text),
                ("For", Column::Text),
                ("Amount", Column::Money),
                ("Status", Column::Text),
                ("Paid", Column::Date),
                ("Interest", Column::Money),
            ],
        );
        table.indian_digits = true;
        duties.sort_by(|a, b| (a.due, &a.what).cmp(&(b.due, &b.what)));
        let (mut open, mut interest) = (0_i128, 0_i128);
        for duty in duties {
            let settled = duty.paid.is_some() || duty.amount == Some(0);
            if duty.due > horizon || (settled && !with_done && duty.interest == 0) {
                continue;
            }
            let state = if !duty.state.is_empty() {
                duty.state
            } else {
                match duty.paid {
                    Some(paid) if paid > duty.due => "Paid late",
                    Some(_) => "Paid",
                    None if duty.amount == Some(0) => "Nothing to pay",
                    None if duty.amount.is_none() && duty.due < as_of => "Check that it is filed",
                    None if duty.due < as_of => "Overdue",
                    None => "Coming up",
                }
            };
            if duty.paid.is_none() {
                open += i128::from(duty.amount.unwrap_or(0));
            }
            interest += i128::from(duty.interest);
            table.push_styled(
                vec![
                    duty.due.to_string().into(),
                    duty.what.into(),
                    duty.period.into(),
                    duty.amount.into(),
                    state.into(),
                    duty.paid.map(|day| day.to_string()).into(),
                    (duty.interest != 0).then_some(duty.interest).into(),
                ],
                RowStyle::Normal,
                0,
                None,
            );
        }
        table.push_styled(
            vec![
                Cell::Empty,
                "Still to pay".into(),
                Cell::Empty,
                open.into(),
                Cell::Empty,
                Cell::Empty,
                interest.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(
            "Dates are for monthly GST filers and do not follow extensions or holidays. Record filed GST returns with gst filed; other returns are not tracked. Interest is 18% a year on GST paid in cash and 1.5% a month on TDS and TCS; late fees are left out.".into(),
        );
        Ok(table)
    }

    fn tds_duties(
        &self,
        company: i64,
        start: NaiveDate,
        as_of: NaiveDate,
        duties: &mut Vec<Duty>,
    ) -> Result<()> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT s.collected, e.date, e.tax, dv.date FROM tds_entries e
             JOIN tds_sections s ON s.id = e.section_id {} LEFT JOIN vouchers dv ON dv.id = d.voucher_id
             WHERE e.company_id = ?1 AND e.date BETWEEN ?2 AND ?3 AND e.tax > 0 AND {} ORDER BY e.date",
            tds::DEPOSIT,
            tds::LIVE
        ))?;
        let rows = statement
            .query_map(
                params![company, start.to_string(), as_of.to_string()],
                |r| {
                    Ok((
                        r.get::<_, bool>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut months: BTreeMap<(NaiveDate, bool, Option<NaiveDate>), (i64, i64)> =
            BTreeMap::new();
        let mut quarters: BTreeMap<(NaiveDate, bool), ()> = BTreeMap::new();
        for (collected, date, tax, paid) in rows {
            let date = parse_date(&date)?;
            let paid = paid.map(|day| parse_date(&day)).transpose()?;
            let first = date.with_day(1).unwrap_or(date);
            let sums = months.entry((first, collected, paid)).or_default();
            sums.0 += tax;
            sums.1 += tds_interest(tax, date, paid.unwrap_or(as_of));
            let quarter = first - Months::new((first.month() + 2) % 3);
            quarters.insert((quarter, collected), ());
        }
        for ((month, collected, paid), (tax, interest)) in months {
            duties.push(Duty {
                due: tds_due(month),
                what: format!("Pay {}", if collected { "TCS" } else { "TDS" }),
                period: month.format("%B %Y").to_string(),
                amount: Some(tax),
                paid,
                interest,
                state: "",
            });
        }
        for (quarter, collected) in quarters.into_keys() {
            duties.push(statement_duty(
                quarter,
                if collected {
                    "File the TCS statement, Form 143"
                } else {
                    "File the TDS statement, Form 140"
                },
            ));
        }
        Ok(())
    }

    /// Payroll dues are matched with whatever was paid out of their ledgers,
    /// oldest month first.
    fn payroll_duties(
        &self,
        company: i64,
        start: NaiveDate,
        as_of: NaiveDate,
        duties: &mut Vec<Duty>,
    ) -> Result<()> {
        let uses = self.head_uses(company)?;
        let heads = self.pay_heads(company)?;
        for (what, group) in [
            (
                "Pay provident fund and file the ECR",
                &[
                    HeadUse::ProvidentFund,
                    HeadUse::EmployerProvidentFund,
                    HeadUse::EmployerPension,
                ][..],
            ),
            (
                "Pay ESI",
                &[HeadUse::StateInsurance, HeadUse::EmployerStateInsurance],
            ),
            (
                "Pay professional tax (your state sets the day)",
                &[HeadUse::ProfessionalTax],
            ),
            ("Pay TDS on salaries", &[HeadUse::IncomeTax]),
        ] {
            let mut ledgers: Vec<i64> = heads
                .iter()
                .filter(|head| uses.get(&head.id).is_some_and(|used| group.contains(used)))
                .map(|head| {
                    head.details
                        .liability_ledger_id
                        .unwrap_or(head.details.ledger_id)
                })
                .collect();
            ledgers.sort_unstable();
            ledgers.dedup();
            let mut owed: BTreeMap<NaiveDate, i64> = BTreeMap::new();
            let mut payments: Vec<(NaiveDate, i64)> = Vec::new();
            for ledger in &ledgers {
                let mut statement = self.conn.prepare_cached(
                    "SELECT v.date, p.amount, a.period_end FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                     LEFT JOIN payroll_accruals a ON a.voucher_id = v.id
                     WHERE p.ledger_id = ?1 AND v.date <= ?2 ORDER BY v.date, v.id",
                )?;
                let mut rows = statement.query(params![ledger, as_of.to_string()])?;
                while let Some(r) = rows.next()? {
                    let amount: i64 = r.get(1)?;
                    let date = parse_date(&r.get::<_, String>(0)?)?;
                    if amount > 0 {
                        payments.push((date, amount));
                    } else {
                        let of = match r.get::<_, Option<String>>(2)? {
                            Some(end) => parse_date(&end)?,
                            None => date,
                        };
                        *owed.entry(of.with_day(1).unwrap_or(of)).or_default() -= amount;
                    }
                }
            }
            payments.sort_unstable();
            let mut payments = payments.into_iter();
            let mut left = 0;
            let mut last = None;
            for (month, amount) in &owed {
                let mut missing = *amount;
                while missing > 0 {
                    if left == 0 {
                        match payments.next() {
                            Some((date, paid)) => {
                                left = paid;
                                last = Some(date);
                            }
                            None => break,
                        }
                    }
                    let take = left.min(missing);
                    left -= take;
                    missing -= take;
                }
                if *month < start {
                    continue;
                }
                let tax = group == [HeadUse::IncomeTax];
                let due = if tax {
                    tds_due(*month)
                } else {
                    // The earliest day a state commonly asks for.
                    next_month(
                        *month,
                        if group == [HeadUse::ProfessionalTax] {
                            10
                        } else {
                            15
                        },
                    )
                };
                let paid = last.filter(|_| missing == 0);
                duties.push(Duty {
                    due,
                    what: what.into(),
                    period: month.format("%B %Y").to_string(),
                    amount: Some(if missing == 0 { *amount } else { missing }),
                    paid,
                    interest: if tax {
                        let deducted = *month + Months::new(1) - Days::new(1);
                        tds_interest(
                            if missing == 0 { *amount } else { missing },
                            deducted,
                            paid.unwrap_or(as_of),
                        )
                    } else {
                        0
                    },
                    state: if missing != 0 && missing != *amount {
                        "Partly paid"
                    } else {
                        ""
                    },
                });
            }
            if group == [HeadUse::IncomeTax] {
                let quarters: BTreeMap<NaiveDate, ()> = owed
                    .keys()
                    .filter(|month| **month >= start)
                    .map(|month| (*month - Months::new((month.month() + 2) % 3), ()))
                    .collect();
                for quarter in quarters.into_keys() {
                    duties.push(statement_duty(
                        quarter,
                        "File the salary TDS statement, Form 138",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Quarterly statements are due on the last day of the month after, that of
/// the last quarter on 31 May.
fn statement_duty(quarter: NaiveDate, what: &str) -> Duty {
    let after = quarter + Months::new(if quarter.month() == 1 { 5 } else { 4 });
    Duty {
        due: after - Days::new(1),
        what: what.into(),
        period: format!(
            "{} to {}",
            quarter.format("%B"),
            (quarter + Months::new(2)).format("%B %Y")
        ),
        amount: None,
        paid: None,
        interest: 0,
        state: "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_interest_follow_the_calendar() {
        let day = |text| parse_date(text).unwrap();
        assert_eq!(tds_due(day("2026-05-14")), day("2026-06-07"));
        assert_eq!(tds_due(day("2027-03-31")), day("2027-04-30"));
        // Paid a day late: two months of interest, for May and June.
        assert_eq!(
            tds_interest(100_000, day("2026-05-14"), day("2026-06-07")),
            0
        );
        assert_eq!(
            tds_interest(100_000, day("2026-05-14"), day("2026-06-08")),
            3_000
        );
        assert_eq!(
            gst_interest(3_650_000, day("2026-06-20"), day("2026-06-30")),
            18_000
        );
        assert_eq!(statement_duty(day("2026-04-01"), "").due, day("2026-07-31"));
        assert_eq!(statement_duty(day("2026-10-01"), "").due, day("2027-01-31"));
        assert_eq!(statement_duty(day("2027-01-01"), "").due, day("2027-05-31"));
    }
}
