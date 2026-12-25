//! Job work: material sent to a worker who makes something of it, and the
//! other way round, a customer's material that is worked on here.
//!
//! Every movement is a stock journal, so stock in a worker's godown shows in
//! all stock reports, and reversing the journal takes the movement back.
use crate::sharing::Cached as _;
use crate::{
    parse_date, required,
    stock_journals::{
        write_draft, StockJournalDraft, StockJournalKind, StockJournalLineDraft, StockJournalSide,
    },
    Error, Result, Store,
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["job_orders", "job_components", "job_moves"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS job_orders(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            inward INTEGER NOT NULL CHECK(inward IN (0, 1)),
            number TEXT NOT NULL,
            number_key TEXT NOT NULL,
            party_id INTEGER NOT NULL REFERENCES ledgers(id),
            item_id INTEGER NOT NULL REFERENCES stock_items(id),
            quantity INTEGER NOT NULL CHECK(quantity > 0),
            godown_id INTEGER NOT NULL REFERENCES stock_locations(id),
            date TEXT NOT NULL,
            due TEXT,
            process TEXT NOT NULL,
            closed INTEGER NOT NULL DEFAULT 0 CHECK(closed IN (0, 1)),
            UNIQUE(company_id, number_key)
        );
        CREATE TABLE IF NOT EXISTS job_components(
            id INTEGER PRIMARY KEY,
            order_id INTEGER NOT NULL REFERENCES job_orders(id),
            item_id INTEGER NOT NULL REFERENCES stock_items(id),
            quantity INTEGER NOT NULL CHECK(quantity > 0),
            UNIQUE(order_id, item_id)
        );
        CREATE TABLE IF NOT EXISTS job_moves(
            id INTEGER PRIMARY KEY,
            order_id INTEGER NOT NULL REFERENCES job_orders(id),
            journal_id INTEGER NOT NULL REFERENCES stock_journals(id),
            step TEXT NOT NULL CHECK(step IN ('Material', 'Used', 'Finished', 'Returned')),
            item_id INTEGER NOT NULL REFERENCES stock_items(id),
            quantity INTEGER NOT NULL CHECK(quantity > 0)
        );
        CREATE INDEX IF NOT EXISTS job_moves_order ON job_moves(order_id);
        CREATE INDEX IF NOT EXISTS job_moves_journal ON job_moves(journal_id);",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStep {
    /// Material went to the worker, or came from the customer.
    Material,
    /// Material that went into finished goods.
    Used,
    /// Finished goods came back, or went to the customer.
    Finished,
    /// Material came back unused, or went back to the customer.
    Returned,
}
impl JobStep {
    const ALL: [Self; 4] = [Self::Material, Self::Used, Self::Finished, Self::Returned];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Material => "Material",
            Self::Used => "Used",
            Self::Finished => "Finished",
            Self::Returned => "Returned",
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobOrderDraft {
    /// A customer's material worked on here, rather than ours at a worker.
    pub inward: bool,
    pub number: String,
    pub party_id: i64,
    pub item_id: i64,
    pub quantity: i64,
    /// Where the material lies while it is worked on.
    pub godown_id: i64,
    pub date: String,
    pub due: Option<String>,
    pub process: String,
    /// Items and quantities for the whole order.
    pub components: Vec<(i64, i64)>,
}

#[derive(Debug, Clone)]
pub struct JobOrder {
    pub id: i64,
    pub inward: bool,
    pub number: String,
    pub party_id: i64,
    pub party: String,
    pub item_id: i64,
    pub item: String,
    pub quantity: i64,
    pub finished: i64,
    pub godown_id: i64,
    pub godown: String,
    pub date: String,
    pub due: Option<String>,
    pub process: String,
    pub closed: bool,
}

#[derive(Debug, Clone)]
pub struct JobComponent {
    pub item_id: i64,
    pub item: String,
    /// For the whole order. Zero for an item sent without being planned.
    pub needed: i64,
    pub material: i64,
    pub used: i64,
    pub returned: i64,
}
impl JobComponent {
    /// Still lying with the worker, or here for the customer.
    pub fn left(&self) -> i64 {
        self.material - self.used - self.returned
    }
}

#[derive(Debug, Clone)]
pub struct JobMove {
    pub order_id: i64,
    pub journal_id: i64,
    pub date: String,
    pub reference: String,
    pub step: JobStep,
    pub item_id: i64,
    pub item: String,
    pub unit: String,
    pub quantity: i64,
}

/// Movements whose journal was not reversed.
const MOVES: &str = "job_moves m JOIN stock_journals j ON j.id = m.journal_id
     AND NOT EXISTS (SELECT 1 FROM stock_journal_reversals r WHERE r.original_id = j.id)";

/// Finished goods of an order and the material in them.
#[derive(Debug, Clone)]
pub struct JobReceipt {
    pub date: String,
    pub reference: String,
    pub quantity: i64,
    /// Where finished goods of an outward order go.
    pub into: i64,
    /// Material used, when it is not in proportion to the order.
    pub used: Option<Vec<(i64, i64)>>,
    /// Leftovers such as scrap, with what they are worth.
    pub scrap: Vec<(i64, i64, i64)>,
    /// Value of the finished goods.
    pub value: Option<i64>,
}

impl Store {
    pub fn create_job_order(&mut self, company: i64, draft: &JobOrderDraft) -> Result<i64> {
        let date = parse_date(&draft.date)?;
        let due = draft.due.as_deref().map(parse_date).transpose()?;
        if due.is_some_and(|due| due < date) {
            return Err(Error::Validation(
                "The due date cannot be before the order".into(),
            ));
        }
        let number = required(&draft.number, "Order number")?;
        if draft.quantity <= 0 || draft.components.is_empty() {
            return Err(Error::Validation(
                "A job work order needs a quantity and its material".into(),
            ));
        }
        for (index, (item, quantity)) in draft.components.iter().enumerate() {
            if *quantity <= 0 || *item == draft.item_id {
                return Err(Error::Validation(
                    "Give the material other than the finished item, with positive quantities"
                        .into(),
                ));
            }
            if draft.components[..index].iter().any(|(one, _)| one == item) {
                return Err(Error::Validation("An item is given twice".into()));
            }
        }
        let tx = self.conn.transaction()?;
        let owned: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM ledgers WHERE id = ?2 AND company_id = ?1)
                AND EXISTS(SELECT 1 FROM stock_locations WHERE id = ?3 AND company_id = ?1)",
            params![company, draft.party_id, draft.godown_id],
            |r| r.get(0),
        )?;
        for item in draft
            .components
            .iter()
            .map(|(item, _)| *item)
            .chain([draft.item_id])
        {
            let known: bool = tx.read_row(
                "SELECT EXISTS(SELECT 1 FROM stock_items WHERE id = ?2 AND company_id = ?1)",
                [company, item],
                |r| r.get(0),
            )?;
            if !known || !owned {
                return Err(Error::Validation(
                    "The party, godown and items must belong to the selected company".into(),
                ));
            }
        }
        let added = tx.change(
            "INSERT INTO job_orders(company_id, inward, number, number_key, party_id, item_id, quantity, godown_id, date, due, process)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ON CONFLICT DO NOTHING",
            params![
                company, draft.inward, number, number.to_lowercase(), draft.party_id, draft.item_id,
                draft.quantity, draft.godown_id, date.to_string(), due.map(|d| d.to_string()), draft.process.trim()
            ],
        )?;
        if added == 0 {
            return Err(Error::Validation(format!(
                "There is already a job work order {number}"
            )));
        }
        let id = tx.last_insert_rowid();
        for (item, quantity) in &draft.components {
            tx.change(
                "INSERT INTO job_components(order_id, item_id, quantity) VALUES (?1, ?2, ?3)",
                [id, *item, *quantity],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn job_orders(&self, company: i64) -> Result<Vec<JobOrder>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT o.id, o.inward, o.number, o.party_id, l.name, o.item_id, i.name, o.quantity,
                    (SELECT COALESCE(SUM(m.quantity), 0) FROM {MOVES}
                     WHERE m.order_id = o.id AND m.step = 'Finished'),
                    o.godown_id, g.name, o.date, o.due, o.process, o.closed
             FROM job_orders o JOIN ledgers l ON l.id = o.party_id
             JOIN stock_items i ON i.id = o.item_id JOIN stock_locations g ON g.id = o.godown_id
             WHERE o.company_id = ?1 ORDER BY o.date, o.id"
        ))?;
        let orders = statement
            .query_map([company], |r| {
                Ok(JobOrder {
                    id: r.get(0)?,
                    inward: r.get(1)?,
                    number: r.get(2)?,
                    party_id: r.get(3)?,
                    party: r.get(4)?,
                    item_id: r.get(5)?,
                    item: r.get(6)?,
                    quantity: r.get(7)?,
                    finished: r.get(8)?,
                    godown_id: r.get(9)?,
                    godown: r.get(10)?,
                    date: r.get(11)?,
                    due: r.get(12)?,
                    process: r.get(13)?,
                    closed: r.get(14)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(orders)
    }

    pub fn job_order(&self, company: i64, id: i64) -> Result<JobOrder> {
        self.job_orders(company)?
            .into_iter()
            .find(|order| order.id == id)
            .ok_or_else(|| Error::Validation("Job work order not found".into()))
    }

    /// Material of an order and where it is.
    pub fn job_components(&self, order: i64) -> Result<Vec<JobComponent>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "WITH moved AS (SELECT m.item_id, m.step, m.quantity FROM {MOVES}
                            WHERE m.order_id = ?1 AND m.step != 'Finished')
             SELECT i.id, i.name,
                    COALESCE((SELECT quantity FROM job_components WHERE order_id = ?1 AND item_id = i.id), 0),
                    (SELECT COALESCE(SUM(quantity), 0) FROM moved WHERE item_id = i.id AND step = 'Material'),
                    (SELECT COALESCE(SUM(quantity), 0) FROM moved WHERE item_id = i.id AND step = 'Used'),
                    (SELECT COALESCE(SUM(quantity), 0) FROM moved WHERE item_id = i.id AND step = 'Returned')
             FROM stock_items i
             WHERE i.id IN (SELECT item_id FROM job_components WHERE order_id = ?1
                            UNION SELECT item_id FROM moved)
             ORDER BY i.name"
        ))?;
        let components = statement
            .query_map([order], |r| {
                Ok(JobComponent {
                    item_id: r.get(0)?,
                    item: r.get(1)?,
                    needed: r.get(2)?,
                    material: r.get(3)?,
                    used: r.get(4)?,
                    returned: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(components)
    }

    /// Movements of all job work, oldest first.
    pub fn job_moves(&self, company: i64) -> Result<Vec<JobMove>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT m.order_id, j.id, j.date, j.reference, m.step, i.id, i.name, i.unit, m.quantity
             FROM {MOVES} JOIN stock_items i ON i.id = m.item_id
             WHERE j.company_id = ?1 ORDER BY j.date, m.id"
        ))?;
        let moves = statement
            .query_map([company], |r| {
                let step: String = r.get(4)?;
                Ok(JobMove {
                    order_id: r.get(0)?,
                    journal_id: r.get(1)?,
                    date: r.get(2)?,
                    reference: r.get(3)?,
                    step: JobStep::ALL
                        .into_iter()
                        .find(|one| one.as_str() == step)
                        .unwrap_or(JobStep::Material),
                    item_id: r.get(5)?,
                    item: r.get(6)?,
                    unit: r.get(7)?,
                    quantity: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(moves)
    }

    fn open_job(&self, company: i64, id: i64, date: &str) -> Result<JobOrder> {
        let order = self.job_order(company, id)?;
        if order.closed {
            return Err(Error::Validation(format!(
                "Job work order {} is closed",
                order.number
            )));
        }
        if parse_date(date)?.to_string() < order.date {
            return Err(Error::Validation(
                "The date cannot be before the order".into(),
            ));
        }
        Ok(order)
    }

    /// Send material to the worker, or take it in from the customer. With
    /// `back` it goes the other way. `store` is our own godown.
    pub fn move_job_material(
        &mut self,
        company: i64,
        id: i64,
        date: &str,
        reference: &str,
        store: i64,
        items: &[(i64, i64)],
        back: bool,
    ) -> Result<i64> {
        let order = self.open_job(company, id, date)?;
        if items.is_empty() {
            return Err(Error::Validation("There is no material to move".into()));
        }
        if !order.inward && store == order.godown_id {
            return Err(Error::Validation(format!(
                "{} is the worker's godown. Choose one of your own",
                order.godown
            )));
        }
        if back {
            self.check_left(id, items)?;
        }
        let mut lines = Vec::new();
        for (item, quantity) in items {
            let line = |side, location_id, amount| StockJournalLineDraft {
                side,
                item_id: *item,
                location_id,
                batch_id: None,
                quantity: *quantity,
                amount,
            };
            let (from, to) = if back {
                (order.godown_id, store)
            } else {
                (store, order.godown_id)
            };
            // A customer's material has no value in our books.
            if !order.inward || back {
                lines.push(line(StockJournalSide::Source, from, None));
            }
            if !order.inward {
                lines.push(line(StockJournalSide::Destination, to, None));
            } else if !back {
                lines.push(line(StockJournalSide::Destination, to, Some(0)));
            }
        }
        let step = if back {
            JobStep::Returned
        } else {
            JobStep::Material
        };
        let moves: Vec<_> = items.iter().map(|(item, q)| (step, *item, *q)).collect();
        self.post_job(company, &order, date, reference, lines, &moves)
    }

    fn check_left(&self, order: i64, items: &[(i64, i64)]) -> Result<()> {
        let components = self.job_components(order)?;
        for (item, quantity) in items {
            let left = components
                .iter()
                .find(|c| c.item_id == *item)
                .map_or(0, JobComponent::left);
            if *quantity > left {
                return Err(Error::Validation(format!(
                    "Only {} of {} is left with this order",
                    crate::format_quantity(left.into()),
                    components
                        .iter()
                        .find(|c| c.item_id == *item)
                        .map_or("this item", |c| &c.item),
                )));
            }
        }
        Ok(())
    }

    fn job_material_used(&self, order: &JobOrder, receipt: &JobReceipt) -> Result<Vec<(i64, i64)>> {
        if let Some(used) = &receipt.used {
            return Ok(used.clone());
        }
        let whole = i128::from(order.quantity);
        Ok(self
            .job_components(order.id)?
            .iter()
            .map(|c| {
                let part = i128::from(c.needed) * i128::from(receipt.quantity);
                (c.item_id, ((part + whole / 2) / whole) as i64)
            })
            .filter(|(_, quantity)| *quantity > 0)
            .collect())
    }

    /// Average cost of the material in finished goods.
    pub fn job_material_cost(
        &self,
        company: i64,
        order: &JobOrder,
        receipt: &JobReceipt,
    ) -> Result<Option<i64>> {
        let used = self.job_material_used(order, receipt)?;
        self.average_cost_of(company, &receipt.date, &used)
    }

    /// Take in finished goods from the worker, or deliver them to the customer.
    pub fn finish_job(&mut self, company: i64, id: i64, receipt: &JobReceipt) -> Result<i64> {
        let order = self.open_job(company, id, &receipt.date)?;
        if receipt.quantity <= 0 {
            return Err(Error::Validation("Give the finished quantity".into()));
        }
        let used = self.job_material_used(&order, receipt)?;
        self.check_left(id, &used)?;
        let mut lines: Vec<_> = used
            .iter()
            .map(|(item, quantity)| StockJournalLineDraft {
                side: StockJournalSide::Source,
                item_id: *item,
                location_id: order.godown_id,
                batch_id: None,
                quantity: *quantity,
                amount: None,
            })
            .collect();
        if order.inward {
            if !receipt.scrap.is_empty() || receipt.value.is_some() {
                return Err(Error::Validation(
                    "The customer's goods have no value or scrap in these books".into(),
                ));
            }
        } else {
            let scrap: i64 = receipt.scrap.iter().map(|(_, _, value)| value).sum();
            let value = match receipt.value {
                Some(value) => Some(value),
                None => self.average_cost_of(company, &receipt.date, &used)?,
            };
            lines.push(StockJournalLineDraft {
                side: StockJournalSide::Destination,
                item_id: order.item_id,
                location_id: receipt.into,
                batch_id: None,
                quantity: receipt.quantity,
                amount: value.map(|value| (value - scrap).max(0)),
            });
            lines.extend(receipt.scrap.iter().map(|(item, quantity, value)| {
                StockJournalLineDraft {
                    side: StockJournalSide::Destination,
                    item_id: *item,
                    location_id: receipt.into,
                    batch_id: None,
                    quantity: *quantity,
                    amount: Some(*value),
                }
            }));
        }
        let moves: Vec<_> = used
            .iter()
            .map(|(item, q)| (JobStep::Used, *item, *q))
            .chain([(JobStep::Finished, order.item_id, receipt.quantity)])
            .collect();
        self.post_job(
            company,
            &order,
            &receipt.date,
            &receipt.reference,
            lines,
            &moves,
        )
    }

    fn post_job(
        &mut self,
        company: i64,
        order: &JobOrder,
        date: &str,
        reference: &str,
        lines: Vec<StockJournalLineDraft>,
        moves: &[(JobStep, i64, i64)],
    ) -> Result<i64> {
        if moves.iter().any(|(_, _, quantity)| *quantity <= 0) {
            return Err(Error::Validation("Quantities must be positive".into()));
        }
        let draft = StockJournalDraft {
            kind: StockJournalKind::Stock,
            date: parse_date(date)?.to_string(),
            reference: required(reference, "Challan number")?.to_owned(),
            narration: format!("Job work order {} with {}", order.number, order.party),
            lines,
        };
        let tx = self.conn.transaction()?;
        let journal = write_draft(&tx, company, &draft)?;
        for (step, item, quantity) in moves {
            tx.change(
                "INSERT INTO job_moves(order_id, journal_id, step, item_id, quantity) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![order.id, journal, step.as_str(), item, quantity],
            )?;
        }
        tx.commit()?;
        Ok(journal)
    }

    pub fn close_job_order(&mut self, company: i64, id: i64, closed: bool) -> Result<()> {
        let left: Vec<_> = self
            .job_components(id)?
            .into_iter()
            .filter(|c| c.left() > 0)
            .map(|c| c.item)
            .collect();
        if closed && !left.is_empty() {
            return Err(Error::Validation(format!(
                "Take back or use up the rest first: {}",
                left.join(", ")
            )));
        }
        let changed = self
            .conn
            .read_row(
                "UPDATE job_orders SET closed = ?3 WHERE company_id = ?1 AND id = ?2 RETURNING id",
                params![company, id, closed],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        changed
            .map(|_| ())
            .ok_or_else(|| Error::Validation("Job work order not found".into()))
    }

    /// What quantities of items cost at their average on a day. None when the
    /// cost of one is not known.
    pub fn average_cost_of(
        &self,
        company: i64,
        date: &str,
        items: &[(i64, i64)],
    ) -> Result<Option<i64>> {
        let rows = self.stock_valuation_at_average_cost(company, date)?.rows;
        let mut total = 0_i128;
        for (item, quantity) in items {
            let Some((value, stock)) = rows
                .iter()
                .find(|row| row.item.id == *item)
                .and_then(|row| Some((row.value?, row.quantity)))
                .filter(|(_, stock)| *stock > 0)
            else {
                return Ok(None);
            };
            total += (value * i128::from(*quantity) + stock / 2) / stock;
        }
        Ok(i64::try_from(total).ok())
    }
}
