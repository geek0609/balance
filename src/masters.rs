//! Renaming, moving and deleting the masters the books are built from.
use crate::sharing::Cached as _;
use crate::voucher_delete::{collect, delete_rows, links, Link, OWNED};
use crate::{required, Category, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Master {
    Ledger,
    AccountGroup,
    StockItem,
    StockGroup,
    Unit,
    Godown,
    CostCentre,
    Employee,
    PayHead,
    PriceList,
    VoucherType,
    Recipe,
    Budget,
}

/// What belongs to a master and goes with it.
const DETAILS: &[(&str, &str)] = &[
    ("ledger_details", "ledger_id"),
    ("ledger_addresses", "ledger_id"),
    ("item_units", "item_id"),
    ("ledger_profiles", "ledger_id"),
    ("ledger_profile_revisions", "ledger_id"),
    ("ledger_revisions", "ledger_id"),
    ("ledger_term_revisions", "ledger_id"),
    ("ledger_terms", "ledger_id"),
    ("msme_suppliers", "ledger_id"),
    ("party_price_lists", "ledger_id"),
    ("company_ledgers", "ledger_id"),
    ("cash_flow_ledger_rules", "ledger_id"),
    ("stock_item_categories", "item_id"),
    ("stock_item_codes", "item_id"),
    ("stock_item_details", "item_id"),
    ("stock_item_revisions", "item_id"),
    ("stock_prices", "item_id"),
    ("stock_prices", "price_list_id"),
    ("stock_reorder_revisions", "item_id"),
    ("stock_reorder_rules", "item_id"),
    ("standard_stock_costs", "item_id"),
    ("stock_batches", "item_id"),
    ("stock_unit_compounds", "unit_id"),
    ("employee_details", "employee_id"),
    ("attendance", "employee_id"),
    ("work_records", "employee_id"),
    ("leave_records", "employee_id"),
    ("earlier_salaries", "employee_id"),
    ("tax_declarations", "employee_id"),
    ("salary_lines", "employee_id"),
    ("pay_head_uses", "head_id"),
    ("pay_head_slabs", "head_id"),
    ("material_revisions", "bill_id"),
    ("material_components", "revision_id"),
    ("budget_versions", "budget_id"),
    ("budget_targets", "version_id"),
    ("budget_group_targets", "version_id"),
];

/// Uses of a ledger that work the same under any kind of group.
const PLAIN: &[&str] = &[
    "postings",
    "revision_postings",
    "opening_balances",
    "held_voucher_lines",
    "recurring_journal_lines",
    "budget_targets",
];

/// Uses that need a ledger to stay an asset, or to stay a liability.
const ONE_SIDED: &[&str] = &[
    "fixed_assets",
    "payroll_accruals",
    "payroll_employees",
    "payroll_heads",
    "tax_profile_rates",
    "tds_sections",
];

/// Reasons under which an opening quantity is recorded.
const OPENING: &str = "('Opening stock', 'Opening stock from Tally')";

impl Master {
    pub(crate) fn table(self) -> &'static str {
        match self {
            Self::Ledger => "ledgers",
            Self::AccountGroup => "account_groups",
            Self::StockItem => "stock_items",
            Self::StockGroup => "stock_groups",
            Self::Unit => "stock_units",
            Self::Godown => "stock_locations",
            Self::CostCentre => "cost_centres",
            Self::Employee => "payroll_employees",
            Self::PayHead => "payroll_heads",
            Self::PriceList => "price_lists",
            Self::VoucherType => "voucher_types",
            Self::Recipe => "bills_of_materials",
            Self::Budget => "financial_budgets",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ledger => "Ledger",
            Self::AccountGroup => "Account group",
            Self::StockItem => "Stock item",
            Self::StockGroup => "Stock group",
            Self::Unit => "Unit",
            Self::Godown => "Godown",
            Self::CostCentre => "Cost centre",
            Self::Employee => "Employee",
            Self::PayHead => "Pay head",
            Self::PriceList => "Price list",
            Self::VoucherType => "Voucher type",
            Self::Recipe => "Recipe",
            Self::Budget => "Budget",
        }
    }

    fn name_column(self) -> &'static str {
        if self == Self::Unit {
            "symbol"
        } else {
            "name"
        }
    }

    /// What its GST rate is stored under.
    fn rate_owner(self) -> Option<&'static str> {
        match self {
            Self::Ledger => Some("Ledger"),
            Self::AccountGroup => Some("AccountGroup"),
            Self::StockItem => Some("StockItem"),
            Self::StockGroup => Some("StockGroup"),
            _ => None,
        }
    }
}

fn used_in(table: &str) -> String {
    match table {
        "postings"
        | "invoice_settlements"
        | "bill_references"
        | "bank_instruments"
        | "voucher_details" => "vouchers",
        "invoices"
        | "invoice_lines"
        | "invoice_line_allocations"
        | "invoice_adjustments"
        | "invoice_additional_taxes" => "invoices",
        "revision_postings" => "earlier versions of changed vouchers",
        "held_voucher_lines" | "held_vouchers" => "held vouchers",
        "recurring_journal_lines" => "monthly journals",
        "opening_balances" | "opening_balance_clears" => "opening balances",
        "orders" | "order_lines" | "order_revision_lines" => "orders",
        "quotations" | "quotation_lines" => "quotations",
        "stock_notes" | "stock_note_lines" => "delivery or receipt notes",
        "stock_adjustments" => "stock movements",
        "stock_transfers" | "stock_transfer_dispatches" => "stock transfers",
        "stock_counts" | "stock_count_lines" => "stock counts",
        "stock_journal_entries" => "stock journals",
        "stock_items" => "stock items",
        "stock_groups" => "stock groups under it",
        "account_groups" => "account groups under it",
        "stock_locations" => "godowns under it",
        "cost_centres" => "cost centres under it",
        "stock_unit_compounds" => "compound units",
        "ledgers" => "ledgers",
        "cost_allocations" | "cost_allocation_change_lines" => "vouchers",
        "budget_targets" | "budget_group_targets" | "budget_versions" => "budgets",
        "bills_of_materials" | "material_components" => "recipes",
        "job_orders" | "job_moves" | "job_components" => "job work orders",
        "fixed_assets" => "fixed assets",
        "payroll_employees" => "employees",
        "payroll_heads" => "pay heads",
        "payroll_accruals" | "payroll_payments" | "payroll_lines" => "salaries",
        "salary_lines" => "salary structures",
        "party_price_lists" => "the price list of a party",
        "tds_entries" => "tax deductions",
        "tds_sections" => "tax sections",
        "tax_profile_rates" => "tax profiles",
        other if other.starts_with("invoice_revision") => "earlier versions of changed invoices",
        other => return other.replace('_', " "),
    }
    .into()
}

/// Tables that refer to a master, apart from what belongs to it.
fn uses(
    conn: &Connection,
    links: &HashMap<String, Vec<Link>>,
    table: &str,
    row: i64,
) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    for link in links.get(table).into_iter().flatten() {
        let rows = link.rows(conn, table, row)?;
        if rows.is_empty() {
            continue;
        }
        if DETAILS.contains(&(link.child.as_str(), link.columns[0].0.as_str())) {
            for id in rows {
                found.extend(uses(conn, links, &link.child, id)?);
            }
        } else {
            found.insert(link.child.clone());
        }
    }
    Ok(found)
}

fn in_words(uses: &BTreeSet<String>) -> String {
    let words: BTreeSet<String> = uses.iter().map(|table| used_in(table)).collect();
    let mut words: Vec<_> = words.into_iter().take(4).collect();
    let last = words.pop().unwrap_or_default();
    if words.is_empty() {
        last
    } else {
        format!("{} and {last}", words.join(", "))
    }
}

fn name_of(conn: &Connection, company: i64, master: Master, id: i64) -> Result<String> {
    conn.read_row(
        &format!(
            "SELECT {} FROM {} WHERE id = ?1 AND company_id = ?2",
            master.name_column(),
            master.table()
        ),
        params![id, company],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::Validation(format!("{} not found in this company", master.label())))
}

/// Those the app itself looks for by name.
fn built_in(master: Master, name: &str) -> bool {
    match master {
        Master::AccountGroup => crate::GROUPS.iter().any(|(known, ..)| *known == name),
        Master::StockGroup => name == "Primary",
        Master::Godown => name == "Main",
        _ => false,
    }
}

fn changeable(conn: &Connection, company: i64, master: Master, id: i64) -> Result<String> {
    let name = name_of(conn, company, master, id)?;
    if built_in(master, &name) {
        return Err(Error::Validation(format!(
            "{name} is built in and stays as it is"
        )));
    }
    Ok(name)
}

/// Whether a ledger may move between assets, liabilities, income and so on.
pub(crate) fn may_change_kind(
    conn: &Connection,
    ledger: i64,
    from: Category,
    to: Category,
) -> Result<()> {
    let balance_sheet = |kind| matches!(kind, Category::Asset | Category::Liability);
    let links = links(conn)?;
    let mut uses = uses(conn, &links, "ledgers", ledger)?;
    if balance_sheet(from) && balance_sheet(to) {
        uses.retain(|table| ONE_SIDED.contains(&table.as_str()));
        let taxes: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM invoices WHERE tax_ledger_id = ?1)",
            [ledger],
            |r| r.get(0),
        )?;
        if taxes {
            uses.insert("invoices".into());
        }
    } else {
        uses.retain(|table| !PLAIN.contains(&table.as_str()));
        let tied: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM postings p WHERE p.ledger_id = ?1
                AND (p.is_party = 1 OR EXISTS(SELECT 1 FROM cost_allocations c WHERE c.posting_id = p.id)))
              OR EXISTS(SELECT 1 FROM opening_balances WHERE ledger_id = ?1 AND on_account = 1)",
            [ledger],
            |r| r.get(0),
        )?;
        if tied {
            uses.insert("postings".into());
        }
    }
    if uses.is_empty() {
        return Ok(());
    }
    Err(Error::Validation(format!(
        "It is used in {} as {} {}, so the new group must have the same account category",
        in_words(&uses),
        if matches!(
            from,
            Category::Asset | Category::Income | Category::Equity | Category::Expense
        ) {
            "an"
        } else {
            "a"
        },
        from.as_str().to_lowercase()
    )))
}

impl Store {
    pub fn rename_master(
        &mut self,
        company: i64,
        master: Master,
        id: i64,
        name: &str,
    ) -> Result<()> {
        let name = required(name, "Name")?.to_owned();
        // These two keep a history of their names.
        if master == Master::Ledger {
            let group = self
                .ledgers(company)?
                .into_iter()
                .find(|l| l.id == id)
                .and_then(|l| l.group_id)
                .ok_or_else(|| Error::Validation("Put the ledger in a group first".into()))?;
            return self.update_ledger(company, id, &name, group);
        }
        if master == Master::StockItem {
            let (_, group, description) = self.stock_item(company, id)?;
            return self.update_stock_item(company, id, &name, group, &description);
        }
        let tx = self.conn.transaction()?;
        let old = changeable(&tx, company, master, id)?;
        if old == name {
            return Ok(());
        }
        let (table, column) = (master.table(), master.name_column());
        // An item can have recipes of the same names as another item's.
        let near = if master == Master::Recipe {
            "AND item_id = (SELECT item_id FROM bills_of_materials WHERE id = ?1)"
        } else {
            ""
        };
        let names = tx
            .prepare_cached(&format!(
                "SELECT {column} FROM {table} WHERE id != ?1 AND company_id = ?2 {near}"
            ))?
            .query_map(params![id, company], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Two employees can share a name.
        if master != Master::Employee
            && names
                .iter()
                .any(|known| known.trim().to_lowercase() == name.to_lowercase())
        {
            return Err(Error::Validation(format!("{name} already exists")));
        }
        tx.change(
            &format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2"),
            params![name, id],
        )?;
        match master {
            Master::CostCentre | Master::PayHead | Master::Recipe | Master::Budget => {
                tx.change(
                    &format!("UPDATE {table} SET name_key = ?1 WHERE id = ?2"),
                    params![name.to_lowercase(), id],
                )?;
            }
            Master::Unit => {
                tx.change(
                    "UPDATE stock_items SET unit = ?1 WHERE company_id = ?2 AND unit_id IN
                        (SELECT ?3 UNION SELECT unit_id FROM stock_unit_compounds WHERE stock_unit_id = ?3)",
                    params![name, company, id],
                )?;
            }
            _ => {}
        }
        tx.commit()?;
        if master == Master::Unit {
            crate::stock_units::saved_measures(&self.stock_units(company)?)?;
        }
        Ok(())
    }

    /// The name, group and description of an item.
    pub(crate) fn stock_item(&self, company: i64, item: i64) -> Result<(String, i64, String)> {
        self.conn
            .read_row(
                "SELECT name, group_id, description FROM stock_items WHERE id = ?1 AND company_id = ?2",
                [item, company],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| Error::Validation("Stock item not found in this company".into()))
    }

    /// A ledger or item by its other name.
    pub(crate) fn by_alias(&self, master: Master, company: i64, name: &str) -> Result<Option<i64>> {
        let (table, column) = match master {
            Master::StockItem => ("stock_item_details", "item_id"),
            _ => ("ledger_details", "ledger_id"),
        };
        Ok(self
            .conn
            .read_row(
                &format!(
                    "SELECT {column} FROM {table}
                     WHERE company_id = ?1 AND alias = ?2 COLLATE NOCASE AND alias != '' LIMIT 1"
                ),
                params![company, name.trim()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Another name to find a ledger or item by, or none when blank.
    pub fn set_alias(&mut self, company: i64, master: Master, id: i64, alias: &str) -> Result<()> {
        let alias = alias.trim();
        let own = name_of(&self.conn, company, master, id)?;
        let taken = !alias.is_empty()
            && (self.by_alias(master, company, alias)?.is_some_and(|other| other != id)
                || own.to_lowercase() != alias.to_lowercase()
                    && self.conn.read_row(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM {} WHERE company_id = ?1 AND name = ?2 COLLATE NOCASE)",
                            master.table()
                        ),
                        params![company, alias],
                        |r| r.get(0),
                    )?);
        if taken {
            return Err(Error::Validation(format!("{alias} is the name of another")));
        }
        let (table, column) = match master {
            Master::StockItem => ("stock_item_details", "item_id"),
            Master::Ledger => ("ledger_details", "ledger_id"),
            _ => {
                return Err(Error::Validation(
                    "Only ledgers and items have aliases".into(),
                ))
            }
        };
        self.conn.change(
            &format!(
                "INSERT INTO {table}({column}, company_id, alias) VALUES (?1, ?2, ?3)
                 ON CONFLICT({column}) DO UPDATE SET alias = excluded.alias"
            ),
            params![id, company, alias],
        )?;
        Ok(())
    }

    /// Put a group, godown or cost centre under another one, or at the top.
    pub fn move_master(
        &mut self,
        company: i64,
        master: Master,
        id: i64,
        parent: Option<i64>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let name = changeable(&tx, company, master, id)?;
        let table = master.table();
        if parent.is_none() && matches!(master, Master::AccountGroup | Master::StockGroup) {
            return Err(Error::Validation(format!("{name} must be under a group")));
        }
        let mut above = parent;
        while let Some(step) = above {
            if step == id {
                return Err(Error::Validation(format!("{name} cannot be under itself")));
            }
            above = tx
                .read_row(
                    &format!("SELECT parent_id FROM {table} WHERE id = ?1 AND company_id = ?2"),
                    params![step, company],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    Error::Validation(format!("{} not found in this company", master.label()))
                })?;
        }
        if let (Some(parent), Master::AccountGroup | Master::CostCentre) = (parent, master) {
            let same: bool = tx.read_row(
                &format!(
                    "SELECT a.category = b.category FROM {table} a, {table} b WHERE a.id = ?1 AND b.id = ?2"
                ),
                [id, parent],
                |r| r.get(0),
            )?;
            if !same {
                return Err(Error::Validation(
                    "The new parent must have the same category".into(),
                ));
            }
        }
        tx.change(
            &format!("UPDATE {table} SET parent_id = ?1 WHERE id = ?2"),
            params![parent, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Take a master nobody uses out of the books. An opening balance or
    /// opening quantity goes with it. The audit log keeps what it said.
    pub fn delete_master(&mut self, company: i64, master: Master, id: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        let name = changeable(&tx, company, master, id)?;
        let links = links(&tx)?;
        let mut found = Vec::new();
        match master {
            Master::Ledger => {
                if crate::opening::is_control_name(&name) {
                    return Err(Error::Validation(
                        "The opening difference ledger is maintained automatically".into(),
                    ));
                }
                drop_opening(&tx, company, id)?;
                tx.change(
                    "UPDATE print_setups SET bank_id = NULL WHERE bank_id = ?1",
                    [id],
                )?;
            }
            Master::StockItem => {
                let opening = tx
                    .prepare_cached(&format!(
                        "SELECT id FROM stock_adjustments WHERE item_id = ?1 AND reason IN {OPENING}
                         AND NOT EXISTS(SELECT 1 FROM stock_adjustments WHERE item_id = ?1 AND reason NOT IN {OPENING})"
                    ))?
                    .query_map([id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                for row in opening {
                    collect(&tx, &links, OWNED, "stock_adjustments", row, &mut found)?;
                }
            }
            // What a ledger or item was once under is in the audit log.
            Master::AccountGroup => {
                tx.change(
                    "UPDATE ledger_revisions SET group_id = NULL WHERE group_id = ?1",
                    [id],
                )?;
            }
            Master::StockGroup => {
                tx.change("DELETE FROM stock_item_revisions WHERE group_id = ?1", [id])?;
            }
            _ => {}
        }
        // The links are checked together at the end, so the order is free.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        delete_rows(&tx, &found)?;
        let uses = uses(&tx, &links, master.table(), id)?;
        if !uses.is_empty() {
            return Err(Error::Validation(format!(
                "{name} is used in {}, so it cannot be deleted. It can be renamed",
                in_words(&uses)
            )));
        }
        if let Some(owner) = master.rate_owner() {
            tx.change(
                "DELETE FROM tax_rates WHERE company_id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                params![company, owner, id],
            )?;
        }
        let mut found = Vec::new();
        collect(&tx, &links, DETAILS, master.table(), id, &mut found)?;
        delete_rows(&tx, &found)?;
        tx.commit()?;
        Ok(())
    }

    /// Put everything a ledger or item is used for on another one, and delete
    /// it. Its name stays as an alias, so that it is still found.
    pub fn merge_masters(
        &mut self,
        company: i64,
        master: Master,
        from: i64,
        into: i64,
    ) -> Result<usize> {
        self.as_one(true, |store| store.merge(company, master, from, into))
    }

    fn merge(&mut self, company: i64, master: Master, from: i64, into: i64) -> Result<usize> {
        if from == into {
            return Err(Error::Validation("Name two different ones".into()));
        }
        let old = changeable(&self.conn, company, master, from)?;
        let new = changeable(&self.conn, company, master, into)?;
        // Moving between groups would change statements that are out already.
        let (column, same) = match master {
            Master::Ledger => ("group_id", "account group"),
            Master::StockItem => ("unit_id", "unit"),
            _ => {
                return Err(Error::Validation(
                    "Only ledgers and items can be merged".into(),
                ))
            }
        };
        let equal: bool = self.conn.read_row(
            &format!(
                "SELECT (SELECT {column} FROM {0} WHERE id = ?1) IS (SELECT {column} FROM {0} WHERE id = ?2)",
                master.table()
            ),
            [from, into],
            |r| r.get(0),
        )?;
        if !equal {
            return Err(Error::Validation(format!(
                "{old} and {new} have another {same}. Give them the same one first"
            )));
        }
        if master == Master::Ledger {
            if let (Some(a), Some(b)) = (
                self.opening_balance(company, from)?,
                self.opening_balance(company, into)?,
            ) {
                if a.date != b.date || a.on_account != b.on_account {
                    return Err(Error::Validation(format!(
                        "The opening balances of {old} and {new} are of different days or kinds. Put them together with ledger opening first"
                    )));
                }
                let sum = a
                    .amount
                    .checked_add(b.amount)
                    .ok_or_else(|| Error::Validation("The opening balance is too large".into()))?;
                self.remove_opening_balance(company, from)?;
                if sum == 0 {
                    self.remove_opening_balance(company, into)?;
                } else if a.on_account {
                    self.set_opening_on_account_balance(company, into, &a.date, sum)?;
                } else {
                    self.set_opening_balance(company, into, &a.date, sum)?;
                }
            }
        }
        let mut moved = 0;
        for link in links(&self.conn)?.get(master.table()).into_iter().flatten() {
            let Some((column, _)) = link
                .columns
                .iter()
                .find(|(_, to)| to == "id" || to == "rowid")
            else {
                continue;
            };
            let table = &link.child;
            // Settings that each has once stay as those of the one that is kept.
            let once: bool = self.conn.query_row(
                "SELECT COUNT(*) = 1 AND MAX(name) = ?2 FROM pragma_table_info(?1) WHERE pk > 0",
                params![table, column],
                |r| r.get(0),
            )?;
            if once {
                self.conn.execute(
                    &format!(
                        "DELETE FROM \"{table}\" WHERE \"{column}\" = ?1 AND EXISTS(SELECT 1 FROM \"{table}\" WHERE \"{column}\" = ?2)"
                    ),
                    [from, into],
                )?;
            }
            let changed = self
                .conn
                .execute(
                    &format!("UPDATE \"{table}\" SET \"{column}\" = ?2 WHERE \"{column}\" = ?1"),
                    [from, into],
                )
                .map_err(|error| match error.sqlite_error_code() {
                    Some(rusqlite::ErrorCode::ConstraintViolation) => Error::Validation(format!(
                        "{old} and {new} are used together in {}, so they cannot be merged",
                        used_in(table)
                    )),
                    _ => error.into(),
                })?;
            if !once && !table.contains("revision") {
                moved += changed;
            }
        }
        self.delete_master(company, master, from)?;
        let (table, id) = if master == Master::Ledger {
            ("ledger_details", "ledger_id")
        } else {
            ("stock_item_details", "item_id")
        };
        let alias: Option<String> = self
            .conn
            .read_row(
                &format!("SELECT alias FROM {table} WHERE {id} = ?1"),
                [into],
                |r| r.get(0),
            )
            .optional()?;
        if alias.is_none_or(|alias| alias.is_empty()) {
            self.set_alias(company, master, into, &old)?;
        }
        Ok(moved)
    }

    /// Take away a ledger's opening balance as if it had never been entered.
    pub fn remove_opening_balance(&mut self, company: i64, ledger: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        if !drop_opening(&tx, company, ledger)? {
            return Err(Error::Validation("It has no opening balance".into()));
        }
        tx.commit()?;
        Ok(())
    }

    /// Give an item another unit while nothing has been counted in the old one.
    pub fn change_item_unit(&mut self, company: i64, item: i64, unit: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        let name = name_of(&tx, company, Master::StockItem, item)?;
        let now: Option<i64> = tx.read_row(
            "SELECT unit_id FROM stock_items WHERE id = ?1",
            [item],
            |r| r.get(0),
        )?;
        if now == Some(unit) {
            return Ok(());
        }
        let uses = uses(&tx, &links(&tx)?, "stock_items", item)?;
        if !uses.is_empty() {
            return Err(Error::Validation(format!(
                "{name} is used in {}, so its unit stays",
                in_words(&uses)
            )));
        }
        let symbol = crate::inventory::stock_symbol(&tx, company, unit)?;
        tx.change(
            "UPDATE stock_items SET unit = ?1, unit_id = ?2 WHERE id = ?3",
            params![symbol, unit, item],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Change a unit's formal name, or how finely it is measured. Going
    /// coarser is refused once items use it.
    pub fn update_unit(
        &mut self,
        company: i64,
        unit: i64,
        formal_name: Option<&str>,
        places: Option<u8>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        name_of(&tx, company, Master::Unit, unit)?;
        if let Some(name) = formal_name {
            tx.change(
                "UPDATE stock_units SET formal_name = ?1 WHERE id = ?2",
                params![required(name, "Formal name")?, unit],
            )?;
        }
        if let Some(places) = places {
            let now: u8 = tx.read_row(
                "SELECT decimal_places FROM stock_units WHERE id = ?1",
                [unit],
                |r| r.get(0),
            )?;
            let uses = uses(&tx, &links(&tx)?, "stock_units", unit)?;
            if places > 3 {
                return Err(Error::Validation("Decimals must be between 0 and 3".into()));
            }
            if places < now && !uses.is_empty()
                || places != now && uses.contains("stock_unit_compounds")
            {
                return Err(Error::Validation(format!(
                    "It is used in {}, so its decimals stay",
                    in_words(&uses)
                )));
            }
            tx.change(
                "UPDATE stock_units SET decimal_places = ?1 WHERE id = ?2",
                params![places, unit],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn drop_opening(conn: &Connection, company: i64, ledger: i64) -> Result<bool> {
    let voucher: Option<i64> = conn
        .read_row(
            "SELECT voucher_id FROM opening_balances WHERE company_id = ?1 AND ledger_id = ?2",
            [company, ledger],
            |r| r.get(0),
        )
        .optional()?;
    let Some(voucher) = voucher else {
        return Ok(false);
    };
    crate::banking::ensure_no_bank_clearance(conn, company, voucher)?;
    conn.change(
        "DELETE FROM opening_balances WHERE company_id = ?1 AND ledger_id = ?2",
        [company, ledger],
    )?;
    let mut found = Vec::new();
    collect(conn, &links(conn)?, OWNED, "vouchers", voucher, &mut found)?;
    conn.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    delete_rows(conn, &found)?;
    Ok(true)
}
