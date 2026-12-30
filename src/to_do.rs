//! What is left to do in the books, with the command that does it.
use crate::sharing::Cached as _;
use crate::{
    held::Hold,
    parse_date,
    reports::Period,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Result, Store,
};
use chrono::Days;
use rusqlite::params;
use serde_json::{json, Map, Value};

/// One line of the list.
#[derive(Debug, Clone)]
pub struct ToDo {
    pub what: String,
    pub count: usize,
    pub amount: Option<i128>,
    pub command: String,
    /// Options for the command.
    pub values: Map<String, Value>,
}

#[derive(Default)]
struct List(Vec<ToDo>);

impl List {
    fn add(
        &mut self,
        what: String,
        count: usize,
        amount: Option<i128>,
        command: &str,
        with: &[(&str, &str)],
    ) {
        if count > 0 {
            let values = with
                .iter()
                .map(|(name, value)| ((*name).to_owned(), json!(value)))
                .collect();
            self.0.push(ToDo {
                what,
                count,
                amount,
                command: command.into(),
                values,
            });
        }
    }
}

fn some<'a>(count: usize, one: &'a str, more: &'a str) -> &'a str {
    if count == 1 {
        one
    } else {
        more
    }
}

impl Store {
    pub fn to_do_table(&self, company: i64, as_of: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "To do",
            &self.company_name(company)?,
            &format!("At {}", parse_date(as_of)?),
            &[
                ("What", Column::Text),
                ("Number", Column::Count),
                ("Amount", Column::Money),
                ("Command", Column::Text),
                ("With", Column::Text),
            ],
        );
        table.indian_digits = true;
        for entry in self.to_do(company, as_of)? {
            let with: Vec<String> = entry
                .values
                .iter()
                .map(|(name, value)| format!("{name}={}", value.as_str().unwrap_or_default()))
                .collect();
            table.push(vec![
                entry.what.into(),
                entry.count.into(),
                entry.amount.into(),
                entry.command.into(),
                with.join(", ").into(),
            ]);
        }
        if table.rows.is_empty() {
            table.notes.push("Nothing is left to do.".into());
        }
        Ok(table)
    }

    pub fn to_do(&self, company: i64, as_of: &str) -> Result<Vec<ToDo>> {
        let _steady = self.steady()?;
        let day = parse_date(as_of)?;
        let as_of = day.to_string();
        let year = Period::new(&self.financial_year(company, &as_of)?.from, &as_of)?;
        let mut list = List::default();

        let waiting = self.proposals(company, false)?.len();
        list.add(
            some(
                waiting,
                "Proposed change waits for approval",
                "Proposed changes wait for approval",
            )
            .into(),
            waiting,
            None,
            "proposal list",
            &[],
        );
        let held: Vec<_> = self
            .held_vouchers(company)?
            .into_iter()
            .filter(|held| held.open())
            .collect();
        let due = held
            .iter()
            .filter(|held| held.hold == Hold::PostDated && held.date <= as_of)
            .count();
        list.add(
            "Post-dated vouchers whose day has come".into(),
            due,
            None,
            "held post-due",
            &[],
        );
        let optional = held
            .iter()
            .filter(|held| held.hold == Hold::Optional)
            .count();
        list.add(
            "Optional vouchers without a decision".into(),
            optional,
            None,
            "held list",
            &[],
        );
        let journals = self
            .monthly_journals(company)?
            .iter()
            .filter(|journal| journal.next_date().is_some_and(|next| next <= day))
            .count();
        list.add(
            "Monthly journals due".into(),
            journals,
            None,
            "recurring post",
            &[],
        );

        let old = (day - Days::new(90)).to_string();
        for (bank, name) in self.money_ledgers(company)? {
            let lines = self.suggest_ledgers(company, bank, &as_of)?;
            let sure = lines.iter().filter(|line| line.sure).count();
            let total: i128 = lines.iter().map(|line| i128::from(line.amount)).sum();
            let known = if sure > 0 {
                format!(". The ledger is clear for {sure}")
            } else {
                String::new()
            };
            list.add(
                format!("{name}: statement lines without a voucher{known}"),
                lines.len(),
                Some(total),
                "bank suggest",
                &[("bank", name.as_str())],
            );
            // Without a single statement or clearing date nobody reconciles.
            let (uncleared, amount, used): (i64, i64, bool) = self.conn.read_row(
                "SELECT COUNT(*), COALESCE(SUM(p.amount), 0),
                    EXISTS(SELECT 1 FROM bank_statement_entries WHERE company_id = ?1 AND ledger_id = ?2)
                    OR EXISTS(SELECT 1 FROM bank_clearances c JOIN postings q ON q.id = c.posting_id WHERE q.ledger_id = ?2)
                 FROM postings p JOIN vouchers v ON v.id = p.voucher_id WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND v.date < ?3
                 AND NOT EXISTS(SELECT 1 FROM opening_balances o WHERE o.voucher_id = v.id)
                 AND NOT EXISTS(SELECT 1 FROM bank_clearances c WHERE c.posting_id = p.id)
                 AND NOT EXISTS(SELECT 1 FROM bank_matches m WHERE m.posting_id = p.id)
                 AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id OR r.reversal_voucher_id = v.id)",
                params![company, bank, old],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            if used {
                list.add(
                    format!("{name}: not cleared after 90 days"),
                    usize::try_from(uncleared).unwrap_or(0),
                    Some(amount.into()),
                    "bank reconcile",
                    &[("bank", name.as_str())],
                );
            }
        }

        let bills = self.open_bills(company, &as_of)?;
        for (sale, what) in [
            (true, "Overdue bills of customers"),
            (false, "Bills to suppliers past their due date"),
        ] {
            let late: Vec<i128> = bills
                .iter()
                .filter(|bill| !bill.on_account && (bill.amount > 0) == sale)
                .filter(|bill| {
                    bill.due_date
                        .as_ref()
                        .or(bill.date.as_ref())
                        .is_some_and(|due| *due < as_of)
                })
                .map(|bill| bill.amount.abs())
                .collect();
            list.add(
                what.into(),
                late.len(),
                Some(late.iter().sum()),
                "report ageing",
                &[("side", if sale { "receivable" } else { "payable" })],
            );
        }
        let loose: Vec<_> = bills
            .iter()
            .filter(|bill| bill.on_account)
            .filter(|bill| {
                bills.iter().any(|other| {
                    !other.on_account
                        && other.party_id == bill.party_id
                        && other.amount.signum() != bill.amount.signum()
                })
            })
            .collect();
        list.add(
            "Parties with money on account and open bills it could settle".into(),
            loose.len(),
            Some(loose.iter().map(|bill| bill.amount.abs()).sum()),
            "report outstanding",
            &[],
        );

        let soon = (day + Days::new(7)).to_string();
        // The same return for many months is one line.
        let mut duties: Vec<(String, String, String, usize, i128)> = Vec::new();
        for row in self.due_dates_table(company, &year, false)?.rows {
            let (Cell::Text(due), Cell::Text(what), Cell::Text(of)) =
                (&row.cells[0], &row.cells[1], &row.cells[2])
            else {
                continue;
            };
            if row.style == RowStyle::Total || *due > soon {
                continue;
            }
            let amount = match &row.cells[3] {
                Cell::Number(amount) => *amount,
                _ => 0,
            };
            if let Some(known) = duties.iter_mut().find(|known| known.0 == *what) {
                known.3 += 1;
                known.4 += amount;
            } else {
                duties.push((what.clone(), of.clone(), due.clone(), 1, amount));
            }
        }
        for (what, of, due, count, amount) in duties {
            let when = if due < as_of { "was due" } else { "is due" };
            let line = if count == 1 {
                format!("{what} for {of} {when} {due}")
            } else {
                format!("{what} for {count} periods. The first, {of}, {when} {due}")
            };
            list.add(
                line,
                count,
                (amount != 0).then_some(amount),
                "report due-dates",
                &[],
            );
        }
        let documents = self.gst_problems_table(company, &year)?.rows.len();
        list.add(
            "Documents to put right before a GST return".into(),
            documents,
            None,
            "gst check",
            &[("from", year.from.as_str()), ("to", year.to.as_str())],
        );
        let odd = self.exception_table(company, &year)?.rows.len();
        list.add(
            "Negative cash or stock, and gaps in numbers".into(),
            odd,
            None,
            "report exceptions",
            &[],
        );

        let suspense = self.ledgers_under(company, &["Suspense A/c"])?;
        for balance in self.balances_in_period(company, None, Some(&as_of))? {
            if balance.amount != 0 && suspense.contains(&balance.ledger.id) {
                list.add(
                    format!("{} is not cleared", balance.ledger.name),
                    1,
                    Some(balance.amount.into()),
                    "report ledger",
                    &[("ledger", balance.ledger.name.as_str())],
                );
            }
        }
        let low = self.low_stock(company, Some(&as_of))?.len();
        list.add(
            "Items to order again".into(),
            low,
            None,
            "report reorder",
            &[],
        );
        let month = (day + Days::new(30)).to_string();
        let expiring: i64 = self.conn.read_row(
            "SELECT COUNT(*) FROM (SELECT b.id FROM stock_batches b JOIN warehouse_stock_movements m ON m.batch_id = b.id
             WHERE b.company_id = ?1 AND b.expires_on <= ?2 AND m.date <= ?3 GROUP BY b.id HAVING SUM(m.quantity) > 0)",
            params![company, month, as_of],
            |r| r.get(0),
        )?;
        list.add(
            "Batches in stock that expire within 30 days".into(),
            usize::try_from(expiring).unwrap_or(0),
            None,
            "batch list",
            &[],
        );
        let orders: i64 = self.conn.read_row(
            "SELECT COUNT(DISTINCT o.id) FROM orders o JOIN order_line_availability l ON l.order_id = o.id
             WHERE o.company_id = ?1 AND o.closed_at IS NULL AND o.expected_on < ?2 AND l.quantity > l.fulfilled",
            params![company, as_of],
            |r| r.get(0),
        )?;
        list.add(
            "Orders past their expected date".into(),
            usize::try_from(orders).unwrap_or(0),
            None,
            "order pending",
            &[("through", as_of.as_str())],
        );
        Ok(list.0)
    }
}
