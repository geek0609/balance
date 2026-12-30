//! Answers an accountant looks up while working: what an item sold for last,
//! how much cash is coming, which cheques are left and whether the books hold.
use crate::sharing::Cached as _;
use crate::{
    parse_date,
    reports::Period,
    required,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherKind,
};
use chrono::{Days, Months, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension, Params, Row};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &["interest_charges", "cheque_books", "spoilt_cheques"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS interest_charges(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            party_id INTEGER NOT NULL REFERENCES ledgers(id),
            reference TEXT NOT NULL,
            until TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS interest_charges_bill ON interest_charges(company_id, party_id, reference);
        CREATE INDEX IF NOT EXISTS interest_charges_voucher ON interest_charges(voucher_id);
        CREATE TABLE IF NOT EXISTS cheque_books(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            first INTEGER NOT NULL CHECK(first >= 0),
            last INTEGER NOT NULL CHECK(last >= first),
            width INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS spoilt_cheques(
            company_id INTEGER NOT NULL REFERENCES companies(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            number INTEGER NOT NULL,
            reason TEXT NOT NULL,
            PRIMARY KEY(ledger_id, number)
        );",
    )?;
    Ok(())
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(params, read)?
        .collect::<rusqlite::Result<_>>()?)
}

/// Interest on one open bill.
#[derive(Debug, Clone)]
pub struct BillInterest {
    pub party_id: i64,
    pub party: String,
    pub reference: String,
    /// The day interest runs from: when the bill fell due, or the last time
    /// interest was charged on it.
    pub since: String,
    pub days: i64,
    pub open: i128,
    pub rate: i64,
    /// Receivable is positive, payable is negative.
    pub interest: i128,
}

/// Where the ledgers that hold money are.
pub(crate) const MONEY_GROUPS: &[&str] = &[
    "Bank Accounts",
    "Cash-in-Hand",
    "Bank OD A/c",
    "Bank OCC A/c",
];

impl Store {
    /// Vouchers that only carry the opening balances.
    pub(crate) fn all_openings(&self, company: i64) -> Result<std::collections::HashSet<i64>> {
        Ok(rows(
            &self.conn,
            "SELECT voucher_id FROM opening_balances WHERE company_id = ?1
             UNION SELECT original_voucher_id FROM opening_balance_clears WHERE company_id = ?1
             UNION SELECT clearing_voucher_id FROM opening_balance_clears WHERE company_id = ?1",
            params![company],
            |r| r.get(0),
        )?
        .into_iter()
        .collect())
    }

    /// Interest on overdue bills that has not been charged yet, and whether
    /// some parties have no rate.
    pub fn bill_interest(
        &self,
        company: i64,
        as_of: &str,
        rate: Option<i64>,
        party: Option<i64>,
    ) -> Result<(Vec<BillInterest>, bool)> {
        let day = parse_date(as_of)?;
        let (mut found, mut without) = (Vec::new(), false);
        for bill in self.open_bills(company, as_of)? {
            if bill.on_account || party.is_some_and(|party| party != bill.party_id) {
                continue;
            }
            let Some(due) = bill.due_date.as_ref().or(bill.date.as_ref()) else {
                continue;
            };
            let charged: Option<String> = self.conn.read_row(
                "SELECT MAX(until) FROM interest_charges WHERE company_id = ?1 AND party_id = ?2 AND reference = ?3",
                params![company, bill.party_id, bill.reference],
                |r| r.get(0),
            )?;
            let since = charged.filter(|until| until > due).unwrap_or(due.clone());
            let days = (day - parse_date(&since)?).num_days();
            if days <= 0 {
                continue;
            }
            let own = match rate {
                Some(rate) => Some(rate),
                None => self.ledger_details(company, bill.party_id)?.interest_rate,
            };
            let Some(rate) = own.filter(|rate| *rate > 0) else {
                without = true;
                continue;
            };
            let bottom = 100_000 * 365;
            let top = bill.amount.abs() * i128::from(rate) * i128::from(days);
            found.push(BillInterest {
                party_id: bill.party_id,
                party: bill.party,
                reference: bill.reference,
                since,
                days,
                open: bill.amount.abs(),
                rate,
                interest: (top + bottom / 2) / bottom * bill.amount.signum(),
            });
        }
        Ok((found, without))
    }

    /// Interest on what a ledger such as a loan owed from day to day, with
    /// interest added to the balance at each month's end when it is compounded.
    /// Positive interest is owed to the company.
    pub fn balance_interest(
        &self,
        company: i64,
        ledger: i64,
        period: &Period,
        rate: Option<i64>,
        compound: bool,
    ) -> Result<(ReportTable, i64)> {
        let name = self
            .ledgers(company)?
            .into_iter()
            .find(|one| one.id == ledger)
            .map(|one| one.name)
            .unwrap_or_default();
        let Some(rate) = rate
            .or(self.ledger_details(company, ledger)?.interest_rate)
            .filter(|rate| *rate > 0)
        else {
            return Err(Error::Validation(format!(
                "{name} has no interest rate. Give --rate, or set one with ledger terms --interest-rate"
            )));
        };
        let (first, last) = (parse_date(&period.from)?, parse_date(&period.to)?);
        let mut balance: i64 = self.conn.read_row(
            "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND v.date < ?3",
            params![company, ledger, period.from],
            |r| r.get(0),
        )?;
        let mut moves: BTreeMap<chrono::NaiveDate, i64> = BTreeMap::new();
        for (date, amount) in rows(
            &self.conn,
            "SELECT v.date, SUM(p.amount) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND v.date BETWEEN ?3 AND ?4 GROUP BY v.date",
            params![company, ledger, period.from, period.to],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )? {
            moves.insert(parse_date(&date)?, amount);
        }
        let mut table = ReportTable::new(
            "Interest on a balance",
            &self.company_name(company)?,
            &format!("{name}, {}", period.label()),
            &[
                ("From", Column::Date),
                ("To", Column::Date),
                ("Days", Column::Count),
                ("Balance", Column::Money),
                ("Interest", Column::Money),
            ],
        );
        table.indian_digits = true;
        // Paise times thousandths of a percent times days, divided at the end.
        let (mut total, mut month) = (0_i128, 0_i128);
        let bottom = 100_000_i128 * 365;
        let round = |top: i128| (top.abs() + bottom / 2) / bottom * top.signum();
        let (mut from, mut posted) = (first, 0_i128);
        let mut day = first;
        while day <= last {
            if let Some(amount) = moves.get(&day) {
                balance += amount;
            }
            let next = day + chrono::Days::new(1);
            use chrono::Datelike as _;
            let ends = next.day() == 1;
            let changes = moves.get(&next).is_some_and(|amount| *amount != 0);
            if next > last || changes || (compound && ends) {
                let days = (next - from).num_days();
                let whole = i128::from(balance) + if compound { posted } else { 0 };
                let top = whole * i128::from(rate) * i128::from(days);
                total += if compound { 0 } else { top };
                month += top;
                if whole != 0 {
                    table.push(vec![
                        from.to_string().into(),
                        day.to_string().into(),
                        days.into(),
                        whole.into(),
                        round(top).into(),
                    ]);
                }
                if compound && (ends || next > last) {
                    posted += round(month);
                    month = 0;
                }
                from = next;
            }
            day = next;
        }
        let interest = if compound { posted } else { round(total) };
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                interest.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(format!(
            "{}% a year of 365 days{}. Negative interest is owed by the company.",
            crate::gst::format_percent(rate),
            if compound {
                ", added to the balance at the end of each month"
            } else {
                ""
            }
        ));
        let interest = i64::try_from(interest)
            .map_err(|_| Error::Validation("The interest is too large".into()))?;
        Ok((table, interest))
    }

    /// Charge the interest on overdue bills, one journal for each party. It
    /// runs on from there the next time.
    pub fn charge_interest(
        &mut self,
        company: i64,
        as_of: &str,
        rate: Option<i64>,
        party: Option<i64>,
        received: Option<i64>,
        paid: Option<i64>,
    ) -> Result<Vec<(String, i64, i128)>> {
        let mut parties: BTreeMap<(String, bool, i64), Vec<BillInterest>> = BTreeMap::new();
        for line in self.bill_interest(company, as_of, rate, party)?.0 {
            let receive = line.interest > 0;
            if line.interest != 0 && (if receive { received } else { paid }).is_some() {
                parties
                    .entry((line.party.clone(), receive, line.party_id))
                    .or_default()
                    .push(line);
            }
        }
        let mut posted = Vec::new();
        for ((name, receive, id), lines) in parties {
            let total: i128 = lines.iter().map(|line| line.interest).sum();
            let amount = i64::try_from(total)
                .map_err(|_| Error::Validation("The interest is too large".into()))?;
            let other = if receive { received } else { paid };
            let Some(other) = other else { continue };
            let bills: Vec<&str> = lines.iter().map(|line| line.reference.as_str()).collect();
            let postings = [
                Posting {
                    ledger_id: id,
                    amount,
                },
                Posting {
                    ledger_id: other,
                    amount: -amount,
                },
            ];
            let number = self.next_voucher_number(company, VoucherKind::Journal, as_of)?;
            let voucher = self.post_voucher_with_reference(
                company,
                VoucherKind::Journal,
                &number,
                as_of,
                &format!("Interest up to {as_of} on {}", bills.join(", ")),
                &postings,
            )?;
            for line in &lines {
                self.conn.change(
                    "INSERT INTO interest_charges(company_id, voucher_id, party_id, reference, until) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![company, voucher, id, line.reference, as_of],
                )?;
            }
            posted.push((name, voucher, total));
        }
        Ok(posted)
    }

    /// Ledgers in these groups and the groups below them.
    pub fn ledgers_under(
        &self,
        company: i64,
        groups: &[&str],
    ) -> Result<std::collections::HashSet<i64>> {
        Ok(rows(
            &self.conn,
            "WITH RECURSIVE part(id) AS (
                SELECT g.id FROM account_groups g JOIN json_each(?2) j ON j.value = g.name WHERE g.company_id = ?1
                UNION SELECT g.id FROM account_groups g JOIN part p ON g.parent_id = p.id)
             SELECT id FROM ledgers WHERE company_id = ?1 AND group_id IN (SELECT id FROM part)",
            params![company, serde_json::json!(groups).to_string()],
            |r| r.get(0),
        )?
        .into_iter()
        .collect())
    }

    /// How many masters and vouchers of each kind there are.
    pub fn statistics_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Statistics",
            &self.company_name(company)?,
            &period.label(),
            &[("Records", Column::Text), ("Number", Column::Count)],
        );
        let count =
            |sql: &str| -> Result<i64> { Ok(self.conn.read_row(sql, [company], |r| r.get(0))?) };
        let head = |table: &mut ReportTable, name: &str| {
            table.push_styled(vec![name.into(), Cell::Empty], RowStyle::Group, 0, None);
        };
        let line = |table: &mut ReportTable, name: String, number: i64| {
            table.push_styled(vec![name.into(), number.into()], RowStyle::Normal, 1, None);
        };
        head(&mut table, "Vouchers");
        let mut kinds = rows(
            &self.conn,
            "SELECT COALESCE(t.name, v.kind), COUNT(*) FROM vouchers v LEFT JOIN voucher_details d ON d.voucher_id = v.id
             LEFT JOIN voucher_types t ON t.id = d.voucher_type_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 GROUP BY 1 ORDER BY 1",
            params![company, period.from, period.to],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?;
        for (name, table) in [
            ("Orders", "orders"),
            ("Delivery and receipt notes", "stock_notes"),
            ("Stock journals", "stock_journals"),
        ] {
            let number: i64 = self.conn.read_row(
                &format!(
                    "SELECT COUNT(*) FROM {table} WHERE company_id = ?1 AND date BETWEEN ?2 AND ?3"
                ),
                params![company, period.from, period.to],
                |r| r.get(0),
            )?;
            if number > 0 {
                kinds.push((name.into(), number));
            }
        }
        let total = kinds.iter().map(|(_, number)| number).sum::<i64>();
        for (name, number) in kinds {
            line(&mut table, name, number);
        }
        table.push_styled(
            vec!["All vouchers".into(), total.into()],
            RowStyle::Total,
            0,
            None,
        );
        head(&mut table, "Masters");
        for (name, from) in [
            ("Groups", "account_groups"),
            ("Ledgers", "ledgers"),
            ("Cost centres", "cost_centres"),
            ("Stock groups", "stock_groups"),
            ("Stock items", "stock_items"),
            ("Units", "stock_units"),
            ("Godowns", "stock_locations"),
            ("Employees", "payroll_employees"),
            ("Price lists", "price_lists"),
        ] {
            let known: bool = self.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [from],
                |r| r.get(0),
            )?;
            if known {
                let number = count(&format!(
                    "SELECT COUNT(*) FROM {from} WHERE company_id = ?1"
                ))?;
                line(&mut table, name.into(), number);
            }
        }
        Ok(table)
    }

    /// Whether the file is whole and the books in it add up.
    pub fn check_books(&self) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Check of the books",
            "",
            "",
            &[
                ("Check", Column::Text),
                ("Result", Column::Text),
                ("Detail", Column::Text),
            ],
        );
        let mut add = |name: &str, problems: Vec<String>| {
            let result = if problems.is_empty() {
                "Fine"
            } else {
                "Problem"
            };
            let more = problems.len().saturating_sub(5);
            let mut detail = problems.into_iter().take(5).collect::<Vec<_>>().join("; ");
            if more > 0 {
                detail.push_str(&format!(" and {more} more"));
            }
            table.push(vec![name.into(), result.into(), detail.into()]);
        };
        let texts = |sql: &str| rows(&self.conn, sql, [], |r| r.get::<_, String>(0));
        let mut file = texts("PRAGMA integrity_check")?;
        file.retain(|text| text != "ok");
        add("The database file is undamaged", file);
        let broken = rows(&self.conn, "PRAGMA foreign_key_check", [], |r| {
            Ok(format!(
                "{} points to a missing record in {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(2)?
            ))
        })?;
        add("Records belong together", broken);
        add(
            "Debits equal credits in every voucher",
            texts(
                "SELECT v.kind || ' ' || v.reference || ' of ' || v.date || ' (id ' || v.id || ')' FROM vouchers v
                 JOIN postings p ON p.voucher_id = v.id GROUP BY v.id HAVING SUM(p.amount) != 0",
            )?,
        );
        add(
            "Every voucher has entries",
            texts(
                "SELECT v.kind || ' ' || v.reference || ' of ' || v.date || ' (id ' || v.id || ')' FROM vouchers v
                 WHERE NOT EXISTS(SELECT 1 FROM postings p WHERE p.voucher_id = v.id)",
            )?,
        );
        add(
            "Vouchers and their ledgers are of one company",
            texts(
                "SELECT v.kind || ' ' || v.reference || ' of ' || v.date || ' (id ' || v.id || ')' FROM vouchers v
                 JOIN postings p ON p.voucher_id = v.id JOIN ledgers l ON l.id = p.ledger_id
                 WHERE l.company_id != v.company_id GROUP BY v.id",
            )?,
        );
        add(
            "Dates can be read",
            texts("SELECT kind || ' ' || reference || ' (id ' || id || ')' FROM vouchers WHERE date(date) IS NOT date")?,
        );
        let audit = match self.verify_audit() {
            Ok(_) => Vec::new(),
            Err(error) => vec![error.to_string()],
        };
        add("The audit log is complete", audit);
        Ok(table)
    }

    /// All there is to know about an item before quoting or ordering it.
    pub fn item_enquiry(&self, company: i64, item: i64, as_of: &str) -> Result<ReportTable> {
        let day = parse_date(as_of)?.to_string();
        let name: String = self.conn.read_row(
            "SELECT name FROM stock_items WHERE company_id = ?1 AND id = ?2",
            params![company, item],
            |r| r.get(0),
        )?;
        let mut table = ReportTable::new(
            &name,
            &self.company_name(company)?,
            &format!("At {day}"),
            &[
                ("What", Column::Text),
                ("Date", Column::Date),
                ("Document", Column::Text),
                ("Quantity", Column::Quantity),
                ("Rate", Column::Money),
                ("Amount", Column::Money),
            ],
        );
        table.indian_digits = true;
        let head = |table: &mut ReportTable, name: &str| {
            let mut cells: Vec<Cell> = vec![name.into()];
            cells.extend((0..5).map(|_| Cell::Empty));
            table.push_styled(cells, RowStyle::Group, 0, None);
        };
        let short =
            |what: String, quantity: Option<i128>, rate: Option<i128>, amount: Option<i128>| {
                vec![
                    what.into(),
                    Cell::Empty,
                    Cell::Empty,
                    quantity.into(),
                    rate.into(),
                    amount.into(),
                ]
            };
        head(&mut table, "In stock");
        for (place, batch, quantity) in rows(
            &self.conn,
            "SELECT l.name, COALESCE(b.name, ''), SUM(m.quantity) FROM warehouse_stock_movements m
             JOIN stock_locations l ON l.id = m.location_id LEFT JOIN stock_batches b ON b.id = m.batch_id
             WHERE m.company_id = ?1 AND m.item_id = ?2 AND m.date <= ?3 GROUP BY l.id, m.batch_id HAVING SUM(m.quantity) != 0 ORDER BY l.name, 2",
            params![company, item, day],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )? {
            let place = if batch.is_empty() { place } else { format!("{place}, batch {batch}") };
            table.push_styled(short(place, Some(quantity.into()), None, None), RowStyle::Normal, 1, None);
        }
        let worth = self.stock_worth(company, &day)?;
        let worth = worth.get(&item).copied().unwrap_or_default();
        let cost = worth
            .value
            .filter(|_| worth.quantity > 0)
            .map(|value| (value * 1000 + worth.quantity / 2) / worth.quantity);
        table.push_styled(
            short(
                "All stock, at cost".into(),
                Some(worth.quantity),
                cost,
                worth.value,
            ),
            RowStyle::Total,
            0,
            None,
        );
        let pending = rows(
            &self.conn,
            "SELECT o.kind, SUM(l.quantity - l.fulfilled) FROM order_line_availability l JOIN orders o ON o.id = l.order_id
             WHERE o.company_id = ?1 AND l.item_id = ?2 AND o.closed_at IS NULL AND l.quantity > l.fulfilled GROUP BY o.kind",
            params![company, item],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?;
        for (kind, quantity) in pending {
            let what = if kind == "Sale" {
                "Ordered by customers"
            } else {
                "On order from suppliers"
            };
            table.push(short(what.into(), Some(quantity.into()), None, None));
        }
        if let Some(rule) = self
            .reorder_rule(company, item)?
            .filter(|rule| rule.enabled)
        {
            table.push(short(
                "Order again at".into(),
                Some(rule.level.into()),
                None,
                None,
            ));
        }
        head(&mut table, "Prices");
        for (list, quantity, price) in rows(
            &self.conn,
            "SELECT l.name, p.from_quantity, p.unit_price FROM stock_prices p JOIN price_lists l ON l.id = p.price_list_id
             WHERE p.company_id = ?1 AND p.item_id = ?2 AND p.id = (SELECT q.id FROM stock_prices q WHERE q.price_list_id = p.price_list_id
                AND q.item_id = p.item_id AND q.from_quantity = p.from_quantity AND q.effective_date <= ?3
                ORDER BY q.effective_date DESC, q.id DESC LIMIT 1) ORDER BY l.name, p.from_quantity",
            params![company, item, day],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )? {
            let from = (quantity > 0).then_some(i128::from(quantity));
            table.push_styled(short(list, from, Some(price.into()), None), RowStyle::Normal, 1, None);
        }
        for (kind, title) in [("Purchase", "Last purchases"), ("Sale", "Last sales")] {
            head(&mut table, title);
            for (party, date, number, quantity, amount) in rows(
                &self.conn,
                "SELECT x.name, v.date, v.reference, COALESCE(l.billed_quantity, l.quantity), l.amount FROM invoice_lines l
                 JOIN invoices i ON i.id = l.invoice_id JOIN vouchers v ON v.id = i.voucher_id JOIN ledgers x ON x.id = i.party_ledger_id
                 WHERE i.company_id = ?1 AND l.item_id = ?2 AND i.kind = ?3 AND v.date <= ?4
                 AND NOT EXISTS(SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = i.id) ORDER BY v.date DESC, v.id DESC LIMIT 5",
                params![company, item, kind, day],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        i128::from(r.get::<_, i64>(3)?),
                        i128::from(r.get::<_, i64>(4)?),
                    ))
                },
            )? {
                let rate = (quantity > 0).then(|| (amount * 1000 + quantity / 2) / quantity);
                table.push_styled(
                    vec![
                        party.into(),
                        date.into(),
                        number.into(),
                        quantity.into(),
                        rate.into(),
                        amount.into(),
                    ],
                    RowStyle::Normal,
                    1,
                    None,
                );
            }
        }
        Ok(table)
    }

    /// Money to come and go, from open bills by their due dates, post-dated
    /// vouchers and monthly journals.
    pub fn cash_projection(
        &self,
        company: i64,
        as_of: &str,
        monthly: bool,
        steps: u32,
    ) -> Result<ReportTable> {
        let today = parse_date(as_of)?;
        if !(1..=60).contains(&steps) {
            return Err(Error::Validation("Give 1 to 60 periods".into()));
        }
        let start = |step: u32| -> Result<NaiveDate> {
            if monthly {
                today.checked_add_months(Months::new(step))
            } else {
                today.checked_add_days(Days::new(7 * u64::from(step)))
            }
            .ok_or_else(|| Error::Validation("The date is out of range".into()))
        };
        let mut limits = Vec::new();
        for step in 0..=steps {
            limits.push(start(step)?);
        }
        let last = limits[limits.len() - 1];
        // Bills already late are expected in the first period.
        let slot = |date: NaiveDate| limits.iter().skip(1).position(|limit| date < *limit);
        let count = limits.len() - 1;
        let mut flows = vec![[0_i128; 6]; count];
        let mut later = 0_i128;
        for bill in self.open_bills(company, as_of)? {
            if bill.on_account {
                continue;
            }
            let due = bill.due_date.as_deref().or(bill.date.as_deref());
            match slot(due.map(parse_date).transpose()?.unwrap_or(today)) {
                Some(at) => flows[at][usize::from(bill.amount < 0)] += bill.amount,
                None => later += bill.amount,
            }
        }
        let money = self.ledgers_under(
            company,
            &[
                "Bank Accounts",
                "Cash-in-Hand",
                "Bank OD A/c",
                "Bank OCC A/c",
            ],
        )?;
        let part = |postings: &[Posting]| -> i128 {
            postings
                .iter()
                .filter(|posting| money.contains(&posting.ledger_id))
                .map(|posting| i128::from(posting.amount))
                .sum()
        };
        for held in self.held_vouchers(company)? {
            if held.open() && held.hold == crate::held::Hold::PostDated {
                if let Some(at) = slot(parse_date(&held.date)?) {
                    flows[at][2] += part(&held.postings);
                }
            }
        }
        for (due, amount) in self.unpaid_duties(company, today)? {
            match slot(due) {
                Some(at) => flows[at][4] -= i128::from(amount),
                None => later -= i128::from(amount),
            }
        }
        for salary in self.payroll_register(company, None, Some(as_of), None)? {
            if salary.reversal.is_none() {
                flows[0][5] -= salary.outstanding;
            }
        }
        for journal in self.monthly_journals(company)? {
            let Some(mut next) = journal.next_date() else {
                continue;
            };
            let amount = part(&self.monthly_journal_lines(company, journal.id)?);
            while amount != 0 && next < last {
                if let Some(at) = slot(next) {
                    flows[at][3] += amount;
                }
                next = next + Months::new(1);
            }
        }
        let mut balance: i128 = self
            .balances_in_period(company, None, Some(as_of))?
            .iter()
            .filter(|balance| money.contains(&balance.ledger.id))
            .map(|balance| i128::from(balance.amount))
            .sum();
        let mut table = ReportTable::new(
            "Cash projection",
            &self.company_name(company)?,
            &format!("From {today}"),
            &[
                ("From", Column::Date),
                ("To", Column::Date),
                ("At the start", Column::Money),
                ("From customers", Column::Money),
                ("To suppliers", Column::Money),
                ("Post-dated", Column::Money),
                ("Monthly journals", Column::Money),
                ("Taxes and dues", Column::Money),
                ("Salaries", Column::Money),
                ("At the end", Column::Money),
            ],
        );
        table.indian_digits = true;
        let mut low: Option<(i128, NaiveDate)> = None;
        for (at, flow) in flows.iter().enumerate() {
            let before = balance;
            balance += flow.iter().sum::<i128>();
            if balance < 0 && low.is_none() {
                low = Some((balance, limits[at]));
            }
            let mut cells: Vec<Cell> = vec![
                limits[at].to_string().into(),
                (limits[at + 1] - Days::new(1)).to_string().into(),
                before.into(),
            ];
            cells.extend(flow.iter().map(|amount| Cell::from(*amount)));
            cells.push(balance.into());
            table.push(cells);
        }
        if let Some((_, date)) = low {
            table
                .notes
                .push(format!("Money runs out in the period from {date}."));
        }
        table.notes.push("Late bills and salaries owed are expected in the first period. Taxes and dues are those of months already worked out. Advances and money on account are not set off.".into());
        if later != 0 {
            table.notes.push(format!(
                "Bills and taxes due after {last} come to {} more.",
                crate::format_amount(i64::try_from(later).unwrap_or(i64::MAX))
            ));
        }
        Ok(table)
    }

    /// Income and expenses of cost centres in full, by ledger or by month.
    pub fn centre_detail(
        &self,
        company: i64,
        period: &Period,
        centre: Option<i64>,
        by_month: bool,
    ) -> Result<ReportTable> {
        let what = if by_month { "Month" } else { "Ledger" };
        let mut table = ReportTable::new(
            &format!("Cost centres by {}", what.to_lowercase()),
            &self.company_name(company)?,
            &period.label(),
            &[
                (what, Column::Text),
                ("Income", Column::Money),
                ("Expenses", Column::Money),
                ("Net", Column::Money),
            ],
        );
        let detail = if by_month {
            "strftime('%Y-%m', v.date)"
        } else {
            "l.name"
        };
        let mut last = String::new();
        let mut sum = (0_i128, 0_i128);
        let close = |table: &mut ReportTable, sum: &mut (i128, i128)| {
            let cells = vec![
                "Total".into(),
                sum.0.into(),
                sum.1.into(),
                (sum.0 - sum.1).into(),
            ];
            table.push_styled(cells, RowStyle::Total, 0, None);
            *sum = (0, 0);
        };
        for (name, detail, income, expense) in rows(
            &self.conn,
            &format!(
                "SELECT c.name, {detail}, SUM(CASE WHEN l.category = 'Income' THEN -a.amount * SIGN(p.amount) ELSE 0 END),
                        SUM(CASE WHEN l.category = 'Expense' THEN a.amount * SIGN(p.amount) ELSE 0 END)
                 FROM cost_allocations a JOIN postings p ON p.id = a.posting_id JOIN vouchers v ON v.id = p.voucher_id
                 JOIN ledgers l ON l.id = p.ledger_id JOIN cost_centres c ON c.id = a.centre_id
                 WHERE c.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 AND (?4 IS NULL OR c.id = ?4)
                 AND l.category IN ('Income', 'Expense') GROUP BY c.id, 2 ORDER BY c.name, c.id, 2"
            ),
            params![company, period.from, period.to, centre],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    i128::from(r.get::<_, i64>(2)?),
                    i128::from(r.get::<_, i64>(3)?),
                ))
            },
        )? {
            if name != last {
                if !last.is_empty() {
                    close(&mut table, &mut sum);
                }
                let head = vec![name.as_str().into(), Cell::Empty, Cell::Empty, Cell::Empty];
                table.push_styled(head, RowStyle::Group, 0, None);
                last = name;
            }
            sum.0 += income;
            sum.1 += expense;
            let cells = vec![detail.into(), income.into(), expense.into(), (income - expense).into()];
            table.push_styled(cells, RowStyle::Normal, 1, None);
        }
        if !last.is_empty() {
            close(&mut table, &mut sum);
        }
        Ok(table)
    }

    /// What making a quantity by a recipe costs at today's average costs.
    pub fn recipe_cost_table(
        &self,
        company: i64,
        revision: i64,
        quantity: i64,
        as_of: &str,
        charges: i64,
    ) -> Result<ReportTable> {
        let worth = self.stock_worth(company, as_of)?;
        let made = self
            .material_revisions(company)?
            .into_iter()
            .find(|known| known.id == revision)
            .ok_or_else(|| Error::Validation("There is no such recipe".into()))?;
        let mut table = ReportTable::new(
            &format!(
                "Cost of {} {} {}",
                crate::format_quantity(quantity.into()),
                made.unit,
                made.item
            ),
            &self.company_name(company)?,
            &format!("At {as_of}"),
            &[
                ("Component", Column::Text),
                ("Needed", Column::Quantity),
                ("In stock", Column::Quantity),
                ("Short", Column::Quantity),
                ("Rate", Column::Money),
                ("Cost", Column::Money),
            ],
        );
        let (mut total, mut unknown) = (i128::from(charges), Vec::new());
        for need in self.material_requirements(company, revision, quantity)? {
            let stock = worth.get(&need.item_id).copied().unwrap_or_default();
            let needed = i128::from(need.quantity);
            let rate = match stock.value.filter(|_| stock.quantity > 0) {
                Some(value) => Some((value * 1000 + stock.quantity / 2) / stock.quantity),
                None => self.last_purchase_rate(company, need.item_id, as_of)?,
            };
            let cost = rate.map(|rate| (rate * needed + 500) / 1000);
            let name: String = self.conn.read_row(
                "SELECT name FROM stock_items WHERE id = ?1",
                [need.item_id],
                |r| r.get(0),
            )?;
            if cost.is_none() {
                unknown.push(name.clone());
            }
            total += cost.unwrap_or(0);
            let short = needed - stock.quantity;
            table.push(vec![
                name.into(),
                needed.into(),
                stock.quantity.into(),
                (short > 0).then_some(short).into(),
                rate.into(),
                cost.into(),
            ]);
        }
        let line = |name: &str, rate: Option<i128>, amount: i128| {
            vec![
                name.into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                rate.into(),
                amount.into(),
            ]
        };
        if charges != 0 {
            table.push(line("Other costs", None, charges.into()));
        }
        let each = (total * 1000 + i128::from(quantity) / 2) / i128::from(quantity.max(1));
        table.push_styled(
            line("Total, and for one", Some(each), total),
            RowStyle::Total,
            0,
            None,
        );
        if !unknown.is_empty() {
            table
                .notes
                .push(format!("No cost is known for {}.", unknown.join(", ")));
        }
        Ok(table)
    }

    fn last_purchase_rate(&self, company: i64, item: i64, as_of: &str) -> Result<Option<i128>> {
        Ok(self
            .conn
            .read_row(
                "SELECT l.amount, COALESCE(l.billed_quantity, l.quantity) FROM invoice_lines l JOIN invoices i ON i.id = l.invoice_id
                 JOIN vouchers v ON v.id = i.voucher_id WHERE i.company_id = ?1 AND l.item_id = ?2 AND i.kind = 'Purchase'
                 AND v.date <= ?3 AND l.amount > 0 ORDER BY v.date DESC, v.id DESC LIMIT 1",
                params![company, item, as_of],
                |r| Ok((i128::from(r.get::<_, i64>(0)?), i128::from(r.get::<_, i64>(1)?))),
            )
            .optional()?
            .filter(|(_, quantity)| *quantity > 0)
            .map(|(amount, quantity)| (amount * 1000 + quantity / 2) / quantity))
    }

    /// Add a cheque book of a bank account.
    pub fn add_cheque_book(&self, company: i64, bank: i64, first: &str, last: &str) -> Result<i64> {
        let number = |text: &str| -> Result<i64> {
            text.trim()
                .parse::<i64>()
                .ok()
                .filter(|n| *n >= 0)
                .ok_or_else(|| {
                    Error::Validation("Cheque numbers are digits only, such as 000101".into())
                })
        };
        let (from, to) = (number(first)?, number(last)?);
        if to < from || to - from >= 1000 {
            return Err(Error::Validation(
                "A cheque book has 1 to 1000 leaves".into(),
            ));
        }
        let overlaps: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM cheque_books WHERE ledger_id = ?1 AND first <= ?3 AND last >= ?2)",
            params![bank, from, to],
            |r| r.get(0),
        )?;
        if overlaps {
            return Err(Error::Validation(
                "Some of these cheques are in another book".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO cheque_books(company_id, ledger_id, first, last, width) SELECT ?1, id, ?3, ?4, ?5 FROM ledgers WHERE id = ?2 AND company_id = ?1",
            params![company, bank, from, to, first.trim().len() as i64],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Mark a leaf as spoilt, lost or stopped.
    pub fn spoil_cheque(&self, company: i64, bank: i64, number: &str, reason: &str) -> Result<()> {
        let reason = required(reason, "Reason")?;
        let number: i64 = number
            .trim()
            .parse()
            .map_err(|_| Error::Validation("Cheque numbers are digits only".into()))?;
        let known: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM cheque_books WHERE ledger_id = ?1 AND ?2 BETWEEN first AND last)",
            params![bank, number],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::Validation(
                "This cheque is in no book of the account".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO spoilt_cheques(company_id, ledger_id, number, reason) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(ledger_id, number) DO UPDATE SET reason = excluded.reason",
            params![company, bank, number, reason],
        )?;
        Ok(())
    }

    fn cheques_used(&self, bank: i64) -> Result<BTreeMap<i64, UsedCheque>> {
        Ok(rows(
            &self.conn,
            "SELECT b.instrument_number, v.date, v.reference, b.payee, ABS(b.amount), COALESCE(c.cleared_on, b.bank_date), v.id
             FROM bank_instruments b JOIN vouchers v ON v.id = b.voucher_id
             LEFT JOIN postings p ON p.voucher_id = b.voucher_id AND p.ledger_id = b.ledger_id
             LEFT JOIN bank_clearances c ON c.posting_id = p.id WHERE b.ledger_id = ?1 AND b.amount < 0",
            [bank],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    UsedCheque {
                        date: r.get(1)?,
                        voucher: r.get(2)?,
                        payee: r.get(3)?,
                        amount: r.get::<_, i64>(4)?.into(),
                        cleared: r.get(5)?,
                        id: r.get(6)?,
                    },
                ))
            },
        )?
        .into_iter()
        .filter_map(|(number, used)| Some((number.trim().parse().ok()?, used)))
        .collect())
    }

    /// The next unused leaf of the cheque books of an account.
    pub fn next_cheque(&self, bank: i64) -> Result<String> {
        let used = self.cheques_used(bank)?;
        let spoilt: Vec<i64> = rows(
            &self.conn,
            "SELECT number FROM spoilt_cheques WHERE ledger_id = ?1",
            [bank],
            |r| r.get(0),
        )?;
        for (first, last, width) in rows(
            &self.conn,
            "SELECT first, last, width FROM cheque_books WHERE ledger_id = ?1 ORDER BY id",
            [bank],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, usize>(2)?,
                ))
            },
        )? {
            let free = (first..=last).find(|n| !used.contains_key(n) && !spoilt.contains(n));
            if let Some(number) = free {
                return Ok(format!("{number:0width$}"));
            }
        }
        Err(Error::Validation(
            "No cheque is left in the books of this account. Add one with cheque book".into(),
        ))
    }

    /// Every leaf of the cheque books of an account and what became of it.
    pub fn cheque_register(&self, company: i64, bank: i64, unused: bool) -> Result<ReportTable> {
        let name: String = self.conn.read_row(
            "SELECT name FROM ledgers WHERE id = ?1 AND company_id = ?2",
            params![bank, company],
            |r| r.get(0),
        )?;
        let mut table = ReportTable::new(
            "Cheque register",
            &self.company_name(company)?,
            &name,
            &[
                ("Cheque", Column::Text),
                ("Status", Column::Text),
                ("Date", Column::Date),
                ("Voucher", Column::Text),
                ("Payee", Column::Text),
                ("Amount", Column::Money),
                ("Cleared", Column::Date),
            ],
        );
        let used = self.cheques_used(bank)?;
        let spoilt: BTreeMap<i64, String> = rows(
            &self.conn,
            "SELECT number, reason FROM spoilt_cheques WHERE ledger_id = ?1",
            [bank],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .into_iter()
        .collect();
        let (mut left, mut issued) = (0, 0);
        for (first, last, width) in rows(
            &self.conn,
            "SELECT first, last, width FROM cheque_books WHERE ledger_id = ?1 ORDER BY id",
            [bank],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, usize>(2)?,
                ))
            },
        )? {
            for number in first..=last {
                let leaf = format!("{number:0width$}");
                if let Some(cheque) = used.get(&number) {
                    issued += 1;
                    if !unused {
                        let status = if cheque.cleared.is_some() {
                            "Cleared"
                        } else {
                            "Issued"
                        };
                        table.push_styled(
                            vec![
                                leaf.into(),
                                status.into(),
                                cheque.date.as_str().into(),
                                cheque.voucher.as_str().into(),
                                cheque.payee.as_str().into(),
                                cheque.amount.into(),
                                cheque.cleared.clone().into(),
                            ],
                            RowStyle::Normal,
                            0,
                            Some(cheque.id),
                        );
                    }
                    continue;
                }
                let status = match spoilt.get(&number) {
                    Some(_) if unused => continue,
                    Some(reason) => reason.clone(),
                    None => {
                        left += 1;
                        "Unused".into()
                    }
                };
                let mut cells: Vec<Cell> = vec![leaf.into(), status.into()];
                cells.extend((0..5).map(|_| Cell::Empty));
                table.push(cells);
            }
        }
        table.notes.push(format!("{left} left, {issued} issued."));
        Ok(table)
    }

    /// Everything that has this text or amount: masters, vouchers, bills,
    /// cheques, orders and notes.
    pub fn find_table(&self, company: i64, text: &str, limit: usize) -> Result<ReportTable> {
        let text = required(text, "What to look for")?;
        let mut table = ReportTable::new(
            &format!("Found for \"{text}\""),
            &self.company_name(company)?,
            "",
            &[
                ("What", Column::Text),
                ("Name", Column::Text),
                ("Date", Column::Date),
                ("Amount", Column::Money),
                ("Found in", Column::Text),
                ("Voucher", Column::Count),
            ],
        );
        table.indian_digits = true;
        let like = format!(
            "%{}%",
            text.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let amount = crate::parse_amount(&text.replace(',', ""))
            .ok()
            .filter(|amount| *amount > 0);
        // What it is, its name, date, amount, where the text is, and the
        // voucher.
        let searches = [
            "SELECT 'Ledger', l.name, NULL, NULL, CASE WHEN l.name LIKE ?2 ESCAPE '\\' THEN 'Name' WHEN d.alias LIKE ?2 ESCAPE '\\' THEN 'Alias ' || d.alias
                WHEN p.tax_id LIKE ?2 ESCAPE '\\' THEN 'GSTIN ' || p.tax_id WHEN d.pan LIKE ?2 ESCAPE '\\' THEN 'PAN ' || d.pan
                WHEN d.account_number LIKE ?2 ESCAPE '\\' THEN 'Account ' || d.account_number WHEN p.email LIKE ?2 ESCAPE '\\' THEN 'Email ' || p.email
                WHEN p.phone LIKE ?2 ESCAPE '\\' THEN 'Phone ' || p.phone WHEN p.mobile LIKE ?2 ESCAPE '\\' THEN 'Mobile ' || p.mobile ELSE 'Address' END, NULL
             FROM ledgers l LEFT JOIN ledger_details d ON d.ledger_id = l.id LEFT JOIN ledger_profiles p ON p.ledger_id = l.id
             WHERE l.company_id = ?1 AND ?3 IS NOT 0 AND (l.name LIKE ?2 ESCAPE '\\' OR d.alias LIKE ?2 ESCAPE '\\' OR p.tax_id LIKE ?2 ESCAPE '\\' OR d.pan LIKE ?2 ESCAPE '\\'
                OR d.account_number LIKE ?2 ESCAPE '\\' OR p.email LIKE ?2 ESCAPE '\\' OR p.phone LIKE ?2 ESCAPE '\\' OR p.mobile LIKE ?2 ESCAPE '\\' OR p.address LIKE ?2 ESCAPE '\\')
             ORDER BY l.name LIMIT ?4",
            "SELECT 'Stock item', i.name, NULL, NULL, CASE WHEN i.name LIKE ?2 ESCAPE '\\' THEN 'Name' WHEN c.code LIKE ?2 ESCAPE '\\' THEN 'Barcode ' || c.code ELSE 'Description' END, NULL
             FROM stock_items i LEFT JOIN stock_item_codes c ON c.item_id = i.id AND c.code LIKE ?2 ESCAPE '\\'
             WHERE i.company_id = ?1 AND ?3 IS NOT 0 AND (i.name LIKE ?2 ESCAPE '\\' OR i.description LIKE ?2 ESCAPE '\\' OR c.id IS NOT NULL) GROUP BY i.id ORDER BY i.name LIMIT ?4",
            "SELECT 'Batch', i.name || ', ' || b.name, b.expires_on, NULL, 'Batch', NULL FROM stock_batches b JOIN stock_items i ON i.id = b.item_id
             WHERE b.company_id = ?1 AND ?3 IS NOT 0 AND b.name LIKE ?2 ESCAPE '\\' LIMIT ?4",
            "SELECT 'Employee', e.name, e.start_date, NULL, CASE WHEN e.name LIKE ?2 ESCAPE '\\' THEN 'Name' ELSE 'Code ' || e.code END, NULL FROM payroll_employees e
             WHERE e.company_id = ?1 AND ?3 IS NOT 0 AND (e.name LIKE ?2 ESCAPE '\\' OR e.code LIKE ?2 ESCAPE '\\') LIMIT ?4",
            "SELECT 'Cost centre', name, NULL, NULL, 'Name', NULL FROM cost_centres WHERE company_id = ?1 AND ?3 IS NOT 0 AND name LIKE ?2 ESCAPE '\\' LIMIT ?4",
            "SELECT v.kind, v.reference, v.date, (SELECT SUM(MAX(p.amount, 0)) FROM postings p WHERE p.voucher_id = v.id),
                CASE WHEN v.reference LIKE ?2 ESCAPE '\\' THEN 'Number' ELSE v.narration END, v.id FROM vouchers v
             WHERE v.company_id = ?1 AND ?3 IS NOT 0 AND (v.reference LIKE ?2 ESCAPE '\\' OR v.narration LIKE ?2 ESCAPE '\\') ORDER BY v.date DESC, v.id DESC LIMIT ?4",
            "SELECT v.kind, v.reference, v.date, ABS(p.amount), l.name, v.id FROM postings p JOIN vouchers v ON v.id = p.voucher_id JOIN ledgers l ON l.id = p.ledger_id
             WHERE v.company_id = ?1 AND ?3 > 0 AND p.amount IN (?3, -?3) GROUP BY v.id ORDER BY v.date DESC, v.id DESC LIMIT ?4",
            "SELECT 'Supplier bill', i.external_reference, v.date, (SELECT SUM(MAX(p.amount, 0)) FROM postings p WHERE p.voucher_id = v.id), x.name, v.id FROM invoices i
             JOIN vouchers v ON v.id = i.voucher_id JOIN ledgers x ON x.id = i.party_ledger_id
             WHERE i.company_id = ?1 AND ?3 IS NOT 0 AND i.external_reference LIKE ?2 ESCAPE '\\' ORDER BY v.date DESC LIMIT ?4",
            "SELECT 'Cheque or transfer', b.instrument_number, v.date, ABS(b.amount), b.payee, v.id FROM bank_instruments b JOIN vouchers v ON v.id = b.voucher_id
             WHERE b.company_id = ?1 AND ?3 IS NOT 0 AND (b.instrument_number LIKE ?2 ESCAPE '\\' OR b.payee LIKE ?2 ESCAPE '\\') ORDER BY v.date DESC LIMIT ?4",
            "SELECT 'Statement line', s.description, s.date, s.amount, l.name, NULL FROM bank_statement_entries s JOIN ledgers l ON l.id = s.ledger_id
             WHERE s.company_id = ?1 AND ((?3 IS NOT 0 AND s.description LIKE ?2 ESCAPE '\\') OR (?3 > 0 AND s.amount IN (?3, -?3))) ORDER BY s.date DESC LIMIT ?4",
            "SELECT o.kind || ' order', o.reference, o.date, NULL, x.name, NULL FROM orders o JOIN ledgers x ON x.id = o.party_ledger_id
             WHERE o.company_id = ?1 AND ?3 IS NOT 0 AND (o.reference LIKE ?2 ESCAPE '\\' OR o.notes LIKE ?2 ESCAPE '\\') ORDER BY o.date DESC LIMIT ?4",
            "SELECT 'Quotation', q.reference, q.date, NULL, x.name, NULL FROM quotations q JOIN ledgers x ON x.id = q.party_ledger_id
             WHERE q.company_id = ?1 AND ?3 IS NOT 0 AND (q.reference LIKE ?2 ESCAPE '\\' OR q.notes LIKE ?2 ESCAPE '\\') ORDER BY q.date DESC LIMIT ?4",
            "SELECT CASE n.kind WHEN 'Sale' THEN 'Delivery note' ELSE 'Receipt note' END, n.reference, n.date, NULL, x.name, NULL FROM stock_notes n JOIN ledgers x ON x.id = n.party_ledger_id
             WHERE n.company_id = ?1 AND ?3 IS NOT 0 AND (n.reference LIKE ?2 ESCAPE '\\' OR n.narration LIKE ?2 ESCAPE '\\') ORDER BY n.date DESC LIMIT ?4",
        ];
        let most = i64::try_from(limit).unwrap_or(50);
        let mut seen = std::collections::HashSet::new();
        for search in searches {
            for (what, name, date, sum, place, voucher) in rows(
                &self.conn,
                search,
                params![company, like, amount, most],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )? {
                if voucher.is_some_and(|id| !seen.insert((id, what.clone()))) {
                    continue;
                }
                table.push_styled(
                    vec![
                        what.into(),
                        name.into(),
                        date.into(),
                        sum.into(),
                        place.into(),
                        voucher.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    voucher,
                );
            }
        }
        Ok(table)
    }

    /// Receipts and payments by group and ledger, from the cash and bank at
    /// the start to that at the end.
    pub fn receipts_payments_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let money = self.ledgers_under(company, MONEY_GROUPS)?;
        let at = |from: Option<&str>, to: Option<&str>| -> Result<i128> {
            Ok(self
                .balances_in_period(company, from, to)?
                .iter()
                .filter(|balance| money.contains(&balance.ledger.id))
                .map(|balance| i128::from(balance.amount))
                .sum())
        };
        let closing = at(None, Some(&period.to))?;
        let ids = serde_json::json!(money).to_string();
        let mut table = ReportTable::new(
            "Receipts and payments",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Particulars", Column::Text),
                ("Receipts", Column::Money),
                ("Payments", Column::Money),
            ],
        );
        table.indian_digits = true;
        // Between two of the company's own accounts no money comes or goes.
        let openings = self.all_openings(company)?;
        let postings = rows(
            &self.conn,
            "SELECT v.id, COALESCE(g.name, l.category), l.name, p.amount, l.id, p.ledger_id IN (SELECT value FROM json_each(?4))
             FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             JOIN ledgers l ON l.id = p.ledger_id LEFT JOIN account_groups g ON g.id = l.group_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
             AND EXISTS(SELECT 1 FROM postings m WHERE m.voucher_id = v.id AND m.ledger_id IN (SELECT value FROM json_each(?4)))
             ORDER BY v.id, p.id",
            params![company, period.from, period.to, ids],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    i128::from(r.get::<_, i64>(3)?),
                    r.get::<_, i64>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )?;
        let mut sums = std::collections::BTreeMap::<(String, String, i64), (i128, i128)>::new();
        for voucher in postings.chunk_by(|a, b| a.0 == b.0) {
            if openings.contains(&voucher[0].0) {
                continue;
            }
            let others: Vec<_> = voucher.iter().filter(|line| !line.5).collect();
            let net: i128 = others.iter().map(|line| -line.3).sum();
            // Tax set off or withheld in the same voucher moves no money, so
            // only what does is shared out over the side it went to.
            let side: Vec<_> = others
                .into_iter()
                .filter(|line| -line.3.signum() == net.signum())
                .collect();
            let whole: i128 = side.iter().map(|line| -line.3).sum();
            let (mut so_far, mut given) = (0, 0);
            for line in side {
                so_far -= line.3;
                let share = net * so_far / whole - given;
                given += share;
                let sum = sums
                    .entry((line.1.clone(), line.2.clone(), line.4))
                    .or_default();
                sum.0 += share.max(0);
                sum.1 += (-share).max(0);
            }
        }
        let lines: Vec<(String, String, i128, i128, i64)> = sums
            .into_iter()
            .map(|((group, ledger, id), (received, paid))| (group, ledger, received, paid, id))
            .collect();
        let received: i128 = lines.iter().map(|line| line.2).sum();
        let paid: i128 = lines.iter().map(|line| line.3).sum();
        let opening = closing - received + paid;
        table.push_styled(
            vec![
                "Cash and bank at the start".into(),
                opening.into(),
                Cell::Empty,
            ],
            RowStyle::Total,
            0,
            None,
        );
        let some = |amount: i128| (amount != 0).then_some(amount);
        let mut last = String::new();
        for (group, ledger, received, paid, id) in &lines {
            if *group != last {
                let part = |pick: fn(&(String, String, i128, i128, i64)) -> i128| {
                    lines
                        .iter()
                        .filter(|line| line.0 == *group)
                        .map(pick)
                        .sum::<i128>()
                };
                table.push_styled(
                    vec![
                        group.as_str().into(),
                        some(part(|line| line.2)).into(),
                        some(part(|line| line.3)).into(),
                    ],
                    RowStyle::Group,
                    0,
                    None,
                );
                last.clone_from(group);
            }
            table.push_styled(
                vec![
                    ledger.as_str().into(),
                    some(*received).into(),
                    some(*paid).into(),
                ],
                RowStyle::Normal,
                1,
                Some(*id),
            );
        }
        table.push_styled(
            vec![
                "Cash and bank at the end".into(),
                Cell::Empty,
                closing.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.push_styled(
            vec![
                "Total".into(),
                (opening + received).into(),
                (paid + closing).into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        Ok(table)
    }

    /// How many days each party takes to pay, weighted by amount.
    pub fn payment_days_table(
        &self,
        company: i64,
        period: &Period,
        sale: bool,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            if sale {
                "How soon customers pay"
            } else {
                "How soon suppliers are paid"
            },
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Party", Column::Text),
                ("Payments", Column::Count),
                ("Settled", Column::Money),
                ("Average days", Column::Count),
                ("Longest", Column::Count),
                ("Days allowed", Column::Count),
                ("Paid late", Column::Money),
                ("Late %", Column::Percent),
            ],
        );
        table.indian_digits = true;
        let mut all = (0_i64, 0_i128, 0_i128, 0_i64, 0_i128);
        for (party, id, count, settled, weighted, longest, allowed, late) in rows(
            &self.conn,
            "WITH paid AS (
                SELECT i.party_ledger_id AS party, s.amount, i.due_date, w.date AS paid_on, COALESCE(o.original_date, v.date) AS billed
                FROM invoice_settlements s JOIN invoices i ON i.id = s.invoice_id JOIN vouchers v ON v.id = i.voucher_id
                JOIN vouchers w ON w.id = s.voucher_id LEFT JOIN opening_bills o ON o.invoice_id = i.id
                WHERE s.company_id = ?1 AND i.kind = ?4 AND w.date BETWEEN ?2 AND ?3
                AND NOT EXISTS(SELECT 1 FROM settlement_reversals r WHERE r.settlement_voucher_id = s.voucher_id))
             SELECT l.name, l.id, COUNT(*), SUM(amount), SUM(amount * (julianday(paid_on) - julianday(billed))),
                CAST(MAX(julianday(paid_on) - julianday(billed)) AS INTEGER),
                CAST(ROUND(AVG(julianday(due_date) - julianday(billed))) AS INTEGER), SUM(CASE WHEN paid_on > due_date THEN amount ELSE 0 END)
             FROM paid JOIN ledgers l ON l.id = paid.party GROUP BY l.id ORDER BY l.name",
            params![company, period.from, period.to, if sale { "Sale" } else { "Purchase" }],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    i128::from(r.get::<_, i64>(3)?),
                    r.get::<_, f64>(4)?.round() as i128,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    i128::from(r.get::<_, i64>(7)?),
                ))
            },
        )? {
            all.0 += count;
            all.1 += settled;
            all.2 += weighted;
            all.3 = all.3.max(longest);
            all.4 += late;
            table.push_styled(
                vec![
                    party.into(),
                    count.into(),
                    settled.into(),
                    average(weighted, settled).into(),
                    longest.into(),
                    allowed.into(),
                    late.into(),
                    average(late * 100_000, settled).into(),
                ],
                RowStyle::Normal,
                0,
                Some(id),
            );
        }
        if all.0 > 0 {
            table.push_styled(
                vec![
                    "All".into(),
                    all.0.into(),
                    all.1.into(),
                    average(all.2, all.1).into(),
                    all.3.into(),
                    Cell::Empty,
                    all.4.into(),
                    average(all.4 * 100_000, all.1).into(),
                ],
                RowStyle::Total,
                0,
                None,
            );
        }
        table.notes.push(
            "Days run from the date of the bill to each payment against it, counting larger payments for more.".into(),
        );
        Ok(table)
    }

    /// One line for each voucher, with a column for every ledger or group it
    /// was posted to.
    pub fn columnar_table(
        &self,
        company: i64,
        period: &Period,
        kind: &str,
        by_group: bool,
    ) -> Result<ReportTable> {
        const MOST: usize = 30;
        struct Line {
            id: i64,
            date: String,
            number: String,
            party: String,
            gstin: String,
            total: i128,
            parts: std::collections::HashMap<String, i128>,
        }
        let mut lines: Vec<Line> = Vec::new();
        let mut sizes: std::collections::HashMap<String, (i64, i128)> = Default::default();
        for (id, date, number, party, gstin, own, name, amount, category) in rows(
            &self.conn,
            "WITH listed AS (
                SELECT v.id, v.date, v.reference, COALESCE(i.party_ledger_id,
                    (SELECT p.ledger_id FROM postings p JOIN ledgers l ON l.id = p.ledger_id JOIN ledger_profiles f ON f.ledger_id = l.id
                     WHERE p.voucher_id = v.id AND f.tax_id != '' ORDER BY ABS(p.amount) DESC LIMIT 1),
                    (SELECT p.ledger_id FROM postings p WHERE p.voucher_id = v.id ORDER BY ABS(p.amount) DESC, p.id LIMIT 1)) AS party
                FROM vouchers v LEFT JOIN invoices i ON i.voucher_id = v.id
                LEFT JOIN voucher_details d ON d.voucher_id = v.id LEFT JOIN voucher_types t ON t.id = d.voucher_type_id
                WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
                AND (t.name = ?4 COLLATE NOCASE OR CASE v.kind WHEN 'Transfer' THEN 'Contra' ELSE v.kind END = ?4 COLLATE NOCASE))
             SELECT x.id, x.date, x.reference, w.name, COALESCE(f.tax_id, ''), p.ledger_id = x.party,
                CASE WHEN ?5 THEN COALESCE(g.name, l.category) ELSE l.name END, p.amount, l.category
             FROM listed x JOIN postings p ON p.voucher_id = x.id JOIN ledgers l ON l.id = p.ledger_id JOIN ledgers w ON w.id = x.party
             LEFT JOIN ledger_profiles f ON f.ledger_id = x.party LEFT JOIN account_groups g ON g.id = l.group_id
             ORDER BY x.date, x.id, p.id",
            params![company, period.from, period.to, kind.trim(), by_group],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                    r.get::<_, String>(6)?,
                    i128::from(r.get::<_, i64>(7)?),
                    r.get::<_, String>(8)?,
                ))
            },
        )? {
            if lines.last().is_none_or(|line| line.id != id) {
                lines.push(Line { id, date, number, party, gstin, total: 0, parts: Default::default() });
            }
            let Some(line) = lines.last_mut() else { continue };
            if own {
                line.total += amount;
            } else {
                *line.parts.entry(name.clone()).or_default() += amount;
                // Goods and services come before taxes and the rest.
                let place = i64::from(!matches!(category.as_str(), "Income" | "Expense"));
                let size = sizes.entry(name).or_insert((place, 0));
                size.1 += amount.abs();
            }
        }
        let mut names: Vec<(String, (i64, i128))> = sizes.into_iter().collect();
        names.sort_by(|(a, x), (b, y)| (x.0, -x.1, a).cmp(&(y.0, -y.1, b)));
        let names: Vec<String> = names.into_iter().map(|(name, _)| name).collect();
        let shown = &names[..names.len().min(MOST)];
        let others = names.len() > MOST;
        let mut columns = vec![
            ("Date", Column::Date),
            ("Number", Column::Text),
            ("Party", Column::Text),
            ("GSTIN", Column::Text),
            ("Total", Column::Money),
        ];
        columns.extend(shown.iter().map(|name| (name.as_str(), Column::Money)));
        if others {
            columns.push(("Others", Column::Money));
        }
        let mut table = ReportTable::new(
            &format!("Columnar register, {}", kind.trim()),
            &self.company_name(company)?,
            &period.label(),
            &columns,
        );
        table.indian_digits = true;
        let mut sums = vec![0_i128; columns.len() - 4];
        for line in lines {
            // The side of the party is taken away, so sales and purchases are
            // both above zero.
            let side = if line.total < 0 { -1 } else { 1 };
            let mut amounts = vec![line.total * side];
            amounts.extend(
                shown
                    .iter()
                    .map(|name| -side * line.parts.get(name).copied().unwrap_or(0)),
            );
            if others {
                let known: i128 = amounts[1..].iter().sum();
                let rest = amounts[0] - known;
                amounts.push(rest);
            }
            for (sum, amount) in sums.iter_mut().zip(&amounts) {
                *sum += amount;
            }
            let mut cells = vec![
                line.date.into(),
                line.number.into(),
                line.party.into(),
                line.gstin.into(),
            ];
            cells.extend(
                amounts
                    .into_iter()
                    .map(|amount| Cell::from((amount != 0).then_some(amount))),
            );
            table.push_styled(cells, RowStyle::Normal, 0, Some(line.id));
        }
        let mut cells = vec!["Total".into(), Cell::Empty, Cell::Empty, Cell::Empty];
        cells.extend(sums.into_iter().map(Cell::from));
        table.push_styled(cells, RowStyle::Total, 0, None);
        Ok(table)
    }
}

fn average(sum: i128, parts: i128) -> i64 {
    let parts = parts.max(1);
    i64::try_from((sum + sum.signum() * parts / 2) / parts).unwrap_or(i64::MAX)
}

struct UsedCheque {
    date: String,
    voucher: String,
    payee: String,
    amount: i128,
    cleared: Option<String>,
    id: i64,
}
