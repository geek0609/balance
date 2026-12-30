//! Where the commands sit in menus and what they are called there, shared by
//! the desktop and the browser app.

/// The commands of a screen under their headings, with the names shown.
pub type Menu = &'static [(&'static str, &'static [(&'static str, &'static str)])];

pub const REPORTS: Menu = &[
    (
        "Statements",
        &[
            ("report balance-sheet", "Balance sheet"),
            ("report profit-loss", "Profit and loss"),
            ("report trial-balance", "Trial balance"),
            ("report cash-flow", "Cash flow"),
            ("report funds-flow", "Funds flow"),
            ("report cash-projection", "Cash projection"),
            ("report receipts-payments", "Receipts and payments"),
            ("report ratios", "Ratios"),
            ("view run", "Saved views"),
            ("view save", "Save a view"),
            ("combined report", "Several companies"),
            ("company link", "Ledger for another company"),
            ("company links", "Ledgers for other companies"),
        ],
    ),
    (
        "Books",
        &[
            ("report day-book", "Day book"),
            ("report ledger", "Ledger statement"),
            ("report register", "Registers by month"),
            ("report columnar", "Columnar register"),
            ("report statistics", "Statistics"),
            ("find", "Find anything"),
            ("todo", "To do"),
            ("ledger list", "Ledger balances"),
            ("ledger opening-bills", "Opening bills of a party"),
            ("report exceptions", "Exceptions"),
            ("held list", "Held vouchers"),
            ("held post", "Post a held voucher"),
            ("voucher renumber", "Renumber vouchers"),
            ("attachment list", "Attachments"),
        ],
    ),
    (
        "Money owed",
        &[
            ("report outstanding", "Outstanding bills"),
            ("report payment-days", "How soon parties pay"),
            ("report ageing", "Ageing"),
            ("report interest", "Interest on late bills"),
            ("advance list", "Advances"),
            ("currency balances", "Foreign currency"),
            ("letter reminder", "Payment reminders"),
            ("letter confirmation", "Balance confirmations"),
            ("letter statement", "Statements for all customers"),
            ("email reminder", "Email a reminder"),
            ("message reminder", "WhatsApp a reminder"),
            ("email statement", "Email a statement"),
        ],
    ),
    (
        "Buying and selling",
        &[
            ("report profit", "Profit on sales"),
            ("report trade", "Purchases and sales"),
            ("report reorder", "Items to order"),
            ("report msme", "Dues to small enterprises"),
            ("report msme-form", "MSME Form 1"),
            ("ledger msme", "Mark a small enterprise"),
        ],
    ),
    (
        "Stock",
        &[
            ("report stock", "Stock summary"),
            ("report stock-ageing", "Stock ageing"),
            ("item enquiry", "Item enquiry"),
            ("item valuation", "Valuation methods"),
            ("recipe cost", "Cost of a recipe"),
            ("item movements", "Item movements"),
            ("item list", "Quantities"),
            ("order pending", "Pending orders"),
            ("job list", "Job work orders"),
            ("job stock", "Material under job work"),
            ("price list", "Price list"),
            ("unit create", "Add a unit or box"),
        ],
    ),
    (
        "Office",
        &[
            ("centre report", "Cost centres"),
            ("budget report", "Budget"),
            ("payroll list", "Salaries"),
            ("payroll sheet", "Pay sheet"),
            ("payroll slip", "Payslip"),
            ("attendance list", "Attendance"),
            ("attendance work", "Overtime, hours and pieces"),
            ("leave balance", "Leave taken and left"),
            ("leave set", "Record leave"),
            ("leave type", "Types of leave"),
            ("payroll gratuity", "Gratuity"),
            ("payroll pf-file", "Provident fund file"),
            ("payroll esi", "ESI contribution"),
            ("payroll income-tax", "Income tax on salaries"),
            ("payroll transfer", "Bank transfer list"),
            ("employee details", "UAN, PAN and bank account"),
            ("pay-head use", "What a pay head is for"),
        ],
    ),
];

pub const GST: Menu = &[
    (
        "Returns",
        &[
            ("gst gstr3b", "GSTR-3B"),
            ("gst gstr1", "GSTR-1"),
            ("gst check", "Check documents"),
            ("gst reverse-charge", "Reverse charge to post"),
            ("gst post-reverse-charge", "Post reverse charge"),
            ("gst match", "Match GSTR-2B"),
        ],
    ),
    (
        "Suppliers' documents (IMS)",
        &[
            ("gst ims", "Documents and answers"),
            ("gst ims-load", "Load the portal's list"),
            ("gst ims-answer", "Accept, reject or hold"),
            ("gst ims-file", "File with the answers"),
        ],
    ),
    (
        "Files for the portal",
        &[
            ("gst gstr1-file", "GSTR-1 file"),
            ("gst gstr3b-file", "GSTR-3B file"),
            ("gst einvoice", "E-invoice file"),
            ("gst eway", "E-way bill file"),
            ("gst record", "Save IRN and e-way number"),
        ],
    ),
    (
        "TDS and TCS",
        &[
            ("tds list", "Tax deducted or collected"),
            ("tds deduct", "Record a bill"),
            ("tds deposit", "Deposit with a challan"),
            ("payroll pay-tax", "Deposit tax on salaries"),
            (
                "payroll deposit",
                "Pay provident fund, ESI or professional tax",
            ),
            ("tds return-check", "Check a quarterly statement"),
            ("tds return-file", "Quarterly statement file"),
            ("tds deductor", "TAN and person responsible"),
            ("tds foreign-party", "Party abroad"),
            ("tds remove", "Remove a bill without tax"),
            ("tds sections", "Sections and rates"),
            ("tds section", "Change a section"),
            ("tds setup", "Add common sections"),
        ],
    ),
    (
        "Setup",
        &[
            ("gst rates", "Rates"),
            ("gst set-rate", "Set a rate"),
            ("gst registrations", "GSTINs of the company"),
            ("gst set-registration", "Add a GSTIN"),
            ("gst profit-loss", "Profit and loss by GSTIN"),
            ("invoice print", "Print a tax invoice"),
            ("invoice print-run", "Print many invoices"),
            ("note print-run", "Print many delivery notes"),
            ("email invoice", "Email an invoice"),
            ("company print-setup", "Logo, terms and UPI on invoices"),
        ],
    ),
];

pub const BANK: Menu = &[
    (
        "Statements",
        &[
            ("bank import", "Import a statement"),
            ("bank lines", "Statement lines"),
            ("bank match", "Match"),
            ("bank suggest", "Suggested ledgers"),
            ("bank enter-suggested", "Enter what is sure"),
            ("bank enter", "Enter a missing voucher"),
            ("bank reconcile", "Reconciliation"),
            ("bank clear", "Set a clearing date"),
            ("bank unmatch", "Undo a match"),
        ],
    ),
    (
        "Payments",
        &[
            ("bank payments", "Payments to send"),
            ("voucher advice", "Payment advice"),
            ("bank deposit-slip", "Deposit slip"),
            ("ledger update", "Account of a supplier"),
        ],
    ),
    (
        "Cheques",
        &[
            ("cheque list", "Cheques and transfers"),
            ("cheque set", "Record a cheque"),
            ("cheque print", "Print a cheque"),
            ("cheque book", "Add a cheque book"),
            ("cheque register", "Cheque books"),
            ("cheque spoil", "Spoilt or stopped cheque"),
        ],
    ),
];

pub const ACCESS: Menu = &[
    (
        "Users",
        &[
            ("user list", "Users and roles"),
            ("user create", "Add a user"),
            ("user limit", "Limits of a user"),
            ("user update", "Change a role"),
            ("user password", "Set a password"),
        ],
    ),
    (
        "Approvals",
        &[
            ("proposal list", "Waiting for approval"),
            ("proposal approve", "Approve"),
            ("proposal reject", "Turn down"),
            ("proposal set-rule", "What agents may do"),
        ],
    ),
    (
        "Audit log",
        &[
            ("undo list", "Changes to undo"),
            ("audit list", "Changes"),
            ("audit verify", "Check for tampering"),
        ],
    ),
    (
        "Encryption",
        &[
            ("database encrypt", "Encrypt or change the passphrase"),
            ("database decrypt", "Remove the encryption"),
        ],
    ),
];

pub fn label(name: &str) -> String {
    match name {
        "hsn" | "gstin" | "pan" | "irn" | "sql" | "ifsc" => name.to_uppercase(),
        "qty" => "Quantity".into(),
        "as-of" => "As at".into(),
        "gst-rate" => "GST rate %".into(),
        "no-gst" => "No GST".into(),
        "place-of-supply" => "Place of supply".into(),
        "line" => "Lines".into(),
        _ => sentence(name),
    }
}

/// The name of a command on screen.
pub fn title(command: &str) -> String {
    for (name, title) in [
        ("voucher show", "Voucher"),
        ("bill enter", "Purchase from a PDF or photo"),
        ("bill read", "Read a bill"),
        ("todo", "To do"),
        ("find", "Find anything"),
        ("voucher-class save", "Voucher class"),
        ("voucher-class list", "Voucher classes"),
        ("centre class", "Cost centre class"),
        ("centre classes", "Cost centre classes"),
    ] {
        if command == name {
            return title.into();
        }
    }
    [REPORTS, GST, BANK, ACCESS]
        .into_iter()
        .flatten()
        .flat_map(|(_, items)| *items)
        .find(|(name, _)| *name == command)
        .map_or_else(
            || sentence(&command.replacen(' ', ": ", 1)),
            |(_, title)| (*title).into(),
        )
}

pub fn sentence(text: &str) -> String {
    let text = text.replace(['-', '_'], " ");
    let mut letters = text.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// The command that reads a file with this ending.
pub fn reader_of(extension: &str) -> Option<&'static str> {
    match extension {
        "pdf" | "png" | "jpg" | "jpeg" | "tif" | "tiff" => Some("bill enter"),
        "csv" | "xls" | "xlsx" | "txt" => Some("bank import"),
        _ => None,
    }
}

/// Where a click on a row leads.
pub fn follow(command: &str) -> Option<(&'static str, &'static str)> {
    match command {
        "report trial-balance"
        | "report profit-loss"
        | "report balance-sheet"
        | "report outstanding"
        | "report payment-days"
        | "report receipts-payments"
        | "report ageing"
        | "budget report"
        | "ledger list" => Some(("report ledger", "ledger")),
        "report msme" | "report msme-form" => Some(("report ledger", "ledger")),
        "report stock" | "report reorder" | "item list" => Some(("item movements", "item")),
        "report columnar" | "report day-book" | "report ledger" | "voucher list"
        | "bank reconcile" => Some(("voucher show", "voucher")),
        "invoice list" => Some(("invoice show", "invoice")),
        "proposal list" => Some(("proposal approve", "proposal")),
        _ => None,
    }
}
