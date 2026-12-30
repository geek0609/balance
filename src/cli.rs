//! The command line interface. Every command is an entry in one table, which
//! also provides the help text, argument checks and the machine-readable list
//! that agents use to discover what is available.
use crate::sharing::Cached as _;
use crate::{parse_date, reports::Period, tables::ReportTable, Error, Result, Store};
use serde_json::{json, Map, Value};
use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
};

mod admin;
mod assets;
mod assist;
mod bills;
mod books;
mod classes;
mod currency;
mod documents;
mod enquiries;
pub mod entry;
pub mod forms;
mod goods;
mod gst;
mod job;
mod lookup;
mod mail;
mod masters;
mod mcp;
pub mod menus;
mod office;
mod pos;
pub mod quick;
pub(crate) use trade::post_held_invoice;
mod remote;
mod reporting;
pub mod serve;
mod sheet;
mod stock;
mod tally;
mod taxes;
mod trade;
mod views;
mod vouchers;

pub struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// 0 done, 1 refused or failed, 2 wrong usage.
    pub code: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    /// YYYY-MM-DD, or "today".
    Date,
    /// A decimal amount such as 1250.50.
    Amount,
    Number,
    Flag,
    Choice(&'static [&'static str]),
    /// A path, or "-" for standard input.
    File,
    /// A name or numeric id.
    Name,
    /// A password, hidden on screen.
    Secret,
    /// Structured text: "value; key=value; ...", or a JSON object.
    Fields,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Date => "date",
            Self::Amount => "amount",
            Self::Number => "number",
            Self::Flag => "flag",
            Self::Choice(_) => "choice",
            Self::File => "file",
            Self::Name => "name or id",
            Self::Secret => "password",
            Self::Fields => "fields",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Arg {
    name: &'static str,
    kind: Kind,
    required: bool,
    many: bool,
    /// Can be given without its name.
    bare: bool,
    help: &'static str,
}

pub(crate) const fn arg(name: &'static str, kind: Kind, help: &'static str) -> Arg {
    Arg {
        name,
        kind,
        required: false,
        many: false,
        bare: false,
        help,
    }
}
impl Arg {
    pub(crate) const fn must(mut self) -> Self {
        self.required = true;
        self
    }
    pub(crate) const fn many(mut self) -> Self {
        self.many = true;
        self
    }
    pub(crate) const fn bare(mut self) -> Self {
        self.bare = true;
        self
    }
}

pub(crate) const FROM: Arg = arg(
    "from",
    Kind::Date,
    "First day. Defaults to the start of the financial year",
);
pub(crate) const TO: Arg = arg("to", Kind::Date, "Last day. Defaults to today");
pub(crate) const AS_OF: Arg = arg("as-of", Kind::Date, "Defaults to today");

pub(crate) struct Command {
    pub name: &'static str,
    pub about: &'static str,
    /// Changes the books, so it accepts --dry-run and can be used in a batch.
    pub writes: bool,
    pub args: &'static [Arg],
    pub run: fn(&mut Context<'_>) -> Result<Output>,
}

pub(crate) enum Output {
    Table(ReportTable),
    Value(Value),
    /// A page to print.
    Page(String),
    /// A text file for another program.
    Text(String),
    /// An email to look over and send.
    Mail(crate::mail::Mail),
}

/// What a command works with.
pub(crate) struct Context<'a> {
    pub store: &'a mut Store,
    pub database: &'a Path,
    company: Option<String>,
    values: Map<String, Value>,
    progress: bool,
    /// Asked for from another computer, whose paths mean nothing here.
    remote: bool,
}

impl<'a> Context<'a> {
    fn new(
        store: &'a mut Store,
        database: &'a Path,
        company: Option<String>,
        values: Map<String, Value>,
    ) -> Self {
        Self {
            store,
            database,
            company,
            values,
            progress: false,
            remote: false,
        }
    }
}

/// The day a report ends on.
fn last_day(context: &Context<'_>) -> Result<String> {
    match context.date("to")? {
        Some(day) => Ok(day),
        None => context.date_or_today("as-of"),
    }
}

impl Context<'_> {
    pub fn text(&self, name: &str) -> &str {
        self.optional(name).unwrap_or_default()
    }
    pub fn optional(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }
    /// The text when the argument was given at all, even to blank it.
    pub fn given(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(Value::as_str).map(str::trim)
    }
    /// The text with any spaces around it.
    pub fn given_exactly(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(Value::as_str)
    }
    pub fn flag(&self, name: &str) -> bool {
        self.values.get(name) == Some(&Value::Bool(true))
    }
    pub fn list(&self, name: &str) -> &[Value] {
        self.values
            .get(name)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }
    pub fn number(&self, name: &str) -> Result<Option<i64>> {
        self.optional(name)
            .map(|text| {
                text.parse()
                    .map_err(|_| Error::Validation(format!("--{name} must be a whole number")))
            })
            .transpose()
    }
    pub fn amount(&self, name: &str) -> Result<Option<i64>> {
        self.optional(name).map(amount).transpose()
    }
    pub fn date(&self, name: &str) -> Result<Option<String>> {
        self.optional(name).map(date).transpose()
    }
    pub fn date_or_today(&self, name: &str) -> Result<String> {
        Ok(self.date(name)?.unwrap_or_else(today))
    }
    pub fn period(&self, company: i64) -> Result<Period> {
        let to = self.date_or_today("to")?;
        let from = match self.date("from")? {
            Some(from) => from,
            None => self.store.financial_year(company, &to)?.from,
        };
        Period::new(&from, &to)
    }
    /// Tell a person at a terminal how a long command is getting on.
    pub fn progress(&self, text: &str) {
        if self.progress {
            eprint!("\r{text:<70}");
        }
    }
    pub fn file(&self, name: &str) -> Result<Vec<u8>> {
        read_input(self.text(name))
    }
}

/// An amount that may be below zero.
pub(crate) fn signed_amount(text: &str) -> Result<i64> {
    match text.trim().strip_prefix('-') {
        Some(rest) => amount(rest).map(|value| -value),
        None => amount(text),
    }
}
pub(crate) fn amount(text: &str) -> Result<i64> {
    crate::parse_amount(&text.replace(',', ""))
}

pub(crate) fn date(text: &str) -> Result<String> {
    if text.eq_ignore_ascii_case("today") {
        return Ok(today());
    }
    if let Some(date) = parse_date(text)
        .ok()
        .map(|date| date.to_string())
        .filter(|date| !date.starts_with("00"))
    {
        return Ok(date);
    }
    let now = parse_date(&today())?;
    quick::month_edge(&text.trim().to_lowercase(), now)
        .or_else(|| quick::spoken_date(text, now))
        .map(|date| date.to_string())
        .ok_or_else(|| {
            Error::Validation(format!(
                "\"{text}\" is not a date. Write 2026-05-31, 31/5/2026, 31 May or yesterday"
            ))
        })
}

/// Seconds the local clock is ahead of UTC.
pub fn local_offset() -> i64 {
    rusqlite::Connection::open_in_memory()
        .and_then(|conn| {
            conn.read_row(
                "SELECT strftime('%s', 'now', 'localtime') - strftime('%s', 'now')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap_or(0)
}

pub(crate) fn today() -> String {
    // SQLite knows the local time zone; the chrono build used here does not.
    rusqlite::Connection::open_in_memory()
        .and_then(|conn| conn.read_row("SELECT date('now', 'localtime')", [], |r| r.get(0)))
        .unwrap_or_default()
}

pub(crate) fn read_input(path: &str) -> Result<Vec<u8>> {
    let fail = |e: std::io::Error| Error::Validation(format!("Cannot read {path}: {e}"));
    if path == "-" {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes).map_err(fail)?;
        Ok(bytes)
    } else {
        std::fs::read(path).map_err(fail)
    }
}

/// "Rent=1200" split at the last equals sign.
pub(crate) fn pair(value: &Value) -> Result<(String, String)> {
    let text = value.as_str().unwrap_or_default();
    text.rsplit_once('=')
        .map(|(name, amount)| (name.trim().to_owned(), amount.trim().to_owned()))
        .filter(|(name, amount)| !name.is_empty() && !amount.is_empty())
        .ok_or_else(|| Error::Validation(format!("Write \"{text}\" as \"name=amount\"")))
}

/// A structured argument. The first part of the text form is stored under
/// `first`. Unknown keys are refused so that typing mistakes are not lost.
pub(crate) fn fields(value: &Value, first: &str, known: &[&str]) -> Result<Map<String, Value>> {
    let map = match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| {
                // A form calls the first column item, whatever it holds.
                let own = if key == "item" && !known.contains(&"item") {
                    first
                } else {
                    key
                };
                (own.to_owned(), scalar(value))
            })
            .collect(),
        _ => {
            let text = value.as_str().unwrap_or_default();
            let mut map = Map::new();
            for (index, part) in text.split(';').map(str::trim).enumerate() {
                match part.split_once('=') {
                    Some((key, value))
                        if index > 0 || key.trim() == first || known.contains(&key.trim()) =>
                    {
                        map.insert(key.trim().to_lowercase(), json!(value.trim()));
                    }
                    _ if index == 0 => {
                        map.insert(first.into(), json!(part));
                    }
                    _ if part.is_empty() => {}
                    _ => {
                        return Err(Error::Validation(format!(
                            "Write \"{part}\" in \"{text}\" as \"key=value\""
                        )))
                    }
                }
            }
            map
        }
    };
    if let Some(key) = map
        .keys()
        .find(|key| *key != first && !known.contains(&key.as_str()))
    {
        return Err(Error::Validation(format!(
            "Unknown detail \"{key}\". Use {first}, {}",
            known.join(", ")
        )));
    }
    Ok(map)
}

pub(crate) fn field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn scalar(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.to_string()),
        other => other.clone(),
    }
}

fn commands() -> impl Iterator<Item = &'static Command> {
    [
        books::COMMANDS,
        trade::COMMANDS,
        entry::COMMANDS,
        currency::COMMANDS,
        pos::COMMANDS,
        sheet::COMMANDS,
        vouchers::COMMANDS,
        documents::COMMANDS,
        stock::COMMANDS,
        masters::COMMANDS,
        mail::COMMANDS,
        goods::COMMANDS,
        job::COMMANDS,
        office::COMMANDS,
        enquiries::COMMANDS,
        quick::COMMANDS,
        assist::COMMANDS,
        bills::COMMANDS,
        assets::COMMANDS,
        reporting::COMMANDS,
        gst::COMMANDS,
        taxes::COMMANDS,
        tally::COMMANDS,
        views::COMMANDS,
        classes::COMMANDS,
        admin::COMMANDS,
    ]
    .into_iter()
    .flatten()
}

fn usage(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        code: 2,
    }
}

struct Failure {
    message: String,
    code: i32,
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        Self {
            message: if message.contains("UNIQUE constraint failed") {
                "A record with this name already exists".into()
            } else {
                message
            },
            code: 1,
        }
    }
}

#[derive(Default, PartialEq)]
struct Globals {
    database: Option<PathBuf>,
    company: Option<String>,
    user: Option<String>,
    format: Option<String>,
    output: Option<PathBuf>,
    dry_run: bool,
    with_held: bool,
    scenario: Option<String>,
    registration: Option<String>,
    shape: crate::tables::Shape,
    help: bool,
    remote: bool,
}

const FORMATS: &[&str] = &["table", "json", "csv", "html", "xlsx", "pdf", "eml"];

pub fn run(args: &[String]) -> Outcome {
    let mut globals = Globals::default();
    let result = execute(args, &mut globals);
    let json = globals.format() == "json";
    match result {
        Ok(stdout) => Outcome {
            stdout,
            stderr: String::new(),
            code: 0,
        },
        Err(failure) => Outcome {
            stdout: Vec::new(),
            stderr: if json {
                format!("{}\n", json!({ "error": failure.message }))
            } else {
                format!("Error: {}\n", failure.message)
            },
            code: failure.code,
        },
    }
}

impl Globals {
    fn company(&self) -> Option<String> {
        let usual = || std::env::var("BALANCE_COMPANY").ok();
        let company = self.company.clone();
        if self.remote {
            company
        } else {
            company.or_else(usual)
        }
    }
    fn format(&self) -> &str {
        match (&self.format, &self.output) {
            (Some(format), _) => format,
            (None, Some(path)) => path
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| FORMATS.contains(extension))
                .unwrap_or("table"),
            (None, None) if std::io::stdout().is_terminal() => "table",
            (None, None) => "json",
        }
    }
}

fn execute(args: &[String], globals: &mut Globals) -> std::result::Result<Vec<u8>, Failure> {
    let rest = take_globals(args, globals)?;
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    if words.is_empty() || words == ["help"] {
        return Ok(overview().into_bytes());
    }
    if words == ["commands"] {
        return Ok(pretty(&catalogue()));
    }
    let Some((command, used)) = find(&words) else {
        let group = words[0];
        let options: Vec<&str> = commands()
            .map(|c| c.name)
            .filter(|name| name.split(' ').next() == Some(group))
            .collect();
        if globals.help && !options.is_empty() || words.len() == 1 && !options.is_empty() {
            return Ok(group_help(group).into_bytes());
        }
        return Err(usage(if options.is_empty() {
            format!("There is no command \"{group}\". Run balance-cli help")
        } else {
            format!("Choose one of: {}", options.join(", "))
        }));
    };
    if globals.help {
        return Ok(command_help(command).into_bytes());
    }
    let values = parse(command, &rest[used..])?;
    match command.name {
        "serve" => return serve::run(globals, &values),
        "mcp" => {
            let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
            mcp::talk(input, output, |request| mcp::local(globals, request))
                .map_err(|e| Error::Validation(format!("The agent went away: {e}")))?;
            return Ok(Vec::new());
        }
        _ => {}
    }
    let (mut store, database) = open_books(globals, starts(globals, command.name))?;
    let output = perform(command, values, &mut store, &database, globals)?;
    render(output, globals)
}

/// The first company makes its books, so that nothing has to be set up before.
fn starts(globals: &Globals, command: &str) -> bool {
    let fresh = |path: &PathBuf| path.is_absolute() && !path.exists();
    command == "database create"
        || command == "company create" && globals.database.as_ref().is_some_and(fresh)
}

/// The books the options and the environment name, with the user signed in.
fn open_books(globals: &Globals, create: bool) -> std::result::Result<(Store, PathBuf), Failure> {
    let database = match &globals.database {
        Some(path) => path.clone(),
        None => default_database()?,
    };
    if let Ok(passphrase) = std::env::var("BALANCE_PASSPHRASE") {
        crate::encryption::give_passphrase(&passphrase);
    }
    let mut store = if globals.database.is_some() && !create {
        Store::open_existing(&database)?
    } else {
        Store::open(&database)?
    };
    if store.needs_sign_in()? {
        let user = globals
            .user
            .clone()
            .or_else(|| std::env::var("BALANCE_USER").ok());
        let (Some(user), Ok(password)) = (user, std::env::var("BALANCE_PASSWORD")) else {
            return Err(Failure {
                message: "These books need a user. Set BALANCE_USER and BALANCE_PASSWORD".into(),
                code: 1,
            });
        };
        store.sign_in(&user, &password)?;
    }
    Ok((store, database))
}

/// Run a command for real, as a rehearsal or with held vouchers.
fn perform(
    command: &Command,
    values: Map<String, Value>,
    store: &mut Store,
    database: &Path,
    globals: &Globals,
) -> std::result::Result<Output, Failure> {
    let _turn = (command.writes && !globals.dry_run)
        .then(|| crate::sharing::take_turn(database))
        .transpose()?;
    if command.writes && globals.dry_run {
        let mut output = try_out(command, store, |store| {
            run_command(command, values, store, database, globals)
        })?;
        if let Output::Value(Value::Object(object)) = &mut output {
            object.insert("dry_run".into(), json!(true));
        }
        Ok(output)
    } else if globals.with_held || globals.scenario.is_some() {
        if command.writes {
            return Err(usage("--with-held and --scenario are for reports"));
        }
        rehearse(store, |copy| {
            let context = Context::new(copy, database, globals.company(), values.clone());
            let (company, day) = (context.company()?, last_day(&context)?);
            copy.unrestricted(|copy| {
                copy.include_held(company, &day, globals.scenario.as_deref())
            })?;
            run_command(command, values, copy, database, globals)
        })
    } else {
        in_one_go(command, store, |store| {
            run_command(command, values, store, database, globals)
        })
    }
}

/// Commands that work on files as a whole or save step by step.
fn stands_alone(command: &Command) -> bool {
    matches!(command.name.split(' ').next(), Some("database" | "tally"))
        || command.name == "user password"
}

/// Run a command in one transaction, so that it is quick, sees one state of
/// the books and never stops half way.
fn in_one_go(
    command: &Command,
    store: &mut Store,
    work: impl FnOnce(&mut Store) -> std::result::Result<Output, Failure>,
) -> std::result::Result<Output, Failure> {
    if stands_alone(command) {
        work(store)
    } else if command.writes {
        store.as_one(true, |store| {
            let output = work(store)?;
            let said = match &output {
                Output::Value(value) => value["message"].as_str(),
                _ => None,
            };
            store.name_change(&match said {
                Some(said) => format!("{}: {said}", command.name),
                None => command.name.to_owned(),
            });
            Ok(output)
        })
    } else {
        store.at_once(work)
    }
}

/// Run a command that changes something and undo it.
fn try_out<T>(
    command: &Command,
    store: &mut Store,
    work: impl FnOnce(&mut Store) -> std::result::Result<T, Failure>,
) -> std::result::Result<T, Failure> {
    if stands_alone(command) {
        rehearse(store, work)
    } else {
        store.as_one(false, work)
    }
}

fn run_command(
    command: &Command,
    values: Map<String, Value>,
    store: &mut Store,
    database: &Path,
    globals: &Globals,
) -> std::result::Result<Output, Failure> {
    let mut context = Context::new(store, database, globals.company(), values);
    context.progress = !globals.remote && std::io::stderr().is_terminal();
    context.remote = globals.remote;
    if let Some(name) = &globals.registration {
        let company = context.company()?;
        let id = context.store.find_gst_registration(company, name)?;
        context.store.use_gst_registration(Some((company, id)))?;
    }
    if !globals.shape.is_empty() && command.writes {
        return Err(usage("where, sort and columns are for reports and lists"));
    }
    let since = command
        .writes
        .then(|| context.store.audit_position())
        .transpose()?;
    let mut output = (command.run)(&mut context)?;
    if let (Some(since), Output::Value(Value::Object(object))) = (since, &mut output) {
        let cautions = context.store.cautions(since)?;
        if !cautions.is_empty() {
            let check = object.entry("check").or_insert_with(|| json!([]));
            if let Value::Array(list) = check {
                list.extend(cautions.into_iter().map(Value::from));
            }
        }
    }
    if !globals.shape.is_empty() {
        let Output::Table(table) = &mut output else {
            return Err(usage("where, sort and columns are for reports and lists"));
        };
        table.shape(&globals.shape)?;
    }
    Ok(output)
}

/// Do the work on a temporary copy of the database, leaving the real one as
/// it is.
fn rehearse<T>(
    store: &Store,
    work: impl FnOnce(&mut Store) -> std::result::Result<T, Failure>,
) -> std::result::Result<T, Failure> {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)
        .map_err(|e| usage(format!("Cannot name a temporary file: {e}")))?;
    let scratch = Scratch(std::env::temp_dir().join(format!(
        "balance-rehearsal-{:016x}.db",
        u64::from_le_bytes(random)
    )));
    store.backup_to(&scratch.0)?;
    let mut copy = Store::open_existing(&scratch.0)?;
    copy.resume(store.signed_in());
    copy.follow_registration(store)?;
    let result = work(&mut copy);
    drop(copy);
    result
}

fn default_database() -> std::result::Result<PathBuf, Failure> {
    if let Some(path) = std::env::var_os("BALANCE_DATABASE") {
        return Ok(path.into());
    }
    let dirs = directories::ProjectDirs::from("org", "Balance", "Balance")
        .ok_or_else(|| usage("Cannot find the application data folder. Use --database"))?;
    std::fs::create_dir_all(dirs.data_local_dir())
        .map_err(|e| usage(format!("Cannot open the application data folder: {e}")))?;
    Ok(dirs.data_local_dir().join("balance.db"))
}

fn take_globals(
    args: &[String],
    globals: &mut Globals,
) -> std::result::Result<Vec<String>, Failure> {
    let mut rest = Vec::new();
    let mut args = args.iter();
    while let Some(word) = args.next() {
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (word.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next().cloned())
                .ok_or_else(|| usage(format!("{name} needs a value")))
        };
        match name {
            "--database" | "--db" => globals.database = Some(value()?.into()),
            "--company" => globals.company = Some(value()?),
            "--as-user" => globals.user = Some(value()?),
            "--output" => globals.output = Some(value()?.into()),
            "--format" => {
                let format = value()?;
                if !FORMATS.contains(&format.as_str()) {
                    return Err(usage(format!(
                        "--format must be one of {}",
                        FORMATS.join(", ")
                    )));
                }
                globals.format = Some(format);
            }
            "--json" => globals.format = Some("json".into()),
            "--dry-run" => globals.dry_run = true,
            "--with-held" => globals.with_held = true,
            "--scenario" => globals.scenario = Some(value()?),
            "--gst-registration" => globals.registration = Some(value()?),
            "--where" => globals.shape.conditions.push(value()?),
            "--sort" => globals.shape.sort = Some(value()?),
            "--columns" => globals.shape.columns = Some(value()?),
            "--help" | "-h" => globals.help = true,
            _ => rest.push(word.clone()),
        }
    }
    Ok(rest)
}

fn find(words: &[&str]) -> Option<(&'static Command, usize)> {
    commands()
        .filter_map(|command| {
            let name: Vec<&str> = command.name.split(' ').collect();
            words.starts_with(&name).then_some((command, name.len()))
        })
        .max_by_key(|(_, length)| *length)
}

/// Read words such as "--date today" into named values.
fn parse(command: &Command, words: &[String]) -> std::result::Result<Map<String, Value>, Failure> {
    let values = gather(command, words)?;
    check(command, &values)?;
    Ok(values)
}

/// Read the options without asking whether any are missing.
fn gather(command: &Command, words: &[String]) -> std::result::Result<Map<String, Value>, Failure> {
    let mut given: Vec<(String, Value)> = Vec::new();
    let mut words = words.iter();
    let mut plain = false;
    while let Some(word) = words.next() {
        if word == "--" && !plain {
            plain = true;
            continue;
        }
        if let Some(name) = word.strip_prefix("--").filter(|_| !plain) {
            let (name, inline) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (name, None),
            };
            let spec = spec(command, name)?;
            let value = if spec.kind == Kind::Flag {
                json!(true)
            } else {
                json!(inline
                    .or_else(|| words.next().cloned())
                    .ok_or_else(|| usage(format!("--{name} needs a value")))?)
            };
            given.push((spec.name.to_owned(), value));
        } else {
            let spec = command
                .args
                .iter()
                .filter(|a| a.bare)
                .find(|a| a.many || !given.iter().any(|(name, _)| name == a.name))
                // A file may be given without its option too.
                .or_else(|| {
                    command.args.iter().find(|a| {
                        a.required
                            && a.kind == Kind::File
                            && !given.iter().any(|(name, _)| name == a.name)
                    })
                })
                .ok_or_else(|| {
                    usage(format!(
                        "\"{word}\" was not expected. Run balance-cli {} --help",
                        command.name
                    ))
                })?;
            given.push((spec.name.to_owned(), json!(word)));
        }
    }
    let mut values = Map::new();
    for (name, value) in given {
        let many = spec(command, &name)?.many;
        match values.get_mut(&name) {
            Some(Value::Array(list)) if many => list.push(value),
            Some(_) => return Err(usage(format!("--{name} can be given only once"))),
            None if many => {
                values.insert(name, json!([value]));
            }
            None => {
                let spec = spec(command, &name)?;
                values.insert(name, settled(spec, value));
            }
        }
    }
    Ok(values)
}

/// Read a JSON object of arguments, as used in a batch.
fn parse_json(
    command: &Command,
    object: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, Failure> {
    let mut values = Map::new();
    for (name, value) in object {
        let name = name.replace('_', "-");
        let spec = spec(command, &name)?;
        let value = match (spec.many, spec.kind, value) {
            (_, _, Value::Null) => continue,
            (true, Kind::Text, Value::Object(_)) => Value::Array(pairs(value)),
            (true, Kind::Text, Value::Array(list)) => {
                Value::Array(list.iter().flat_map(pairs).collect())
            }
            (true, _, Value::Array(list)) => Value::Array(list.iter().map(scalar).collect()),
            (true, _, value) => json!([scalar(value)]),
            (false, Kind::Flag, Value::Bool(_)) => value.clone(),
            (false, _, Value::String(_) | Value::Number(_)) => scalar(value),
            _ => return Err(usage(format!("\"{name}\" has the wrong type of value"))),
        };
        values.insert(spec.name.to_owned(), settled(spec, value));
    }
    check(command, &values)?;
    Ok(values)
}

/// Amounts by name may come as {"Rent": 500} or {"ledger": "Rent", "amount": 500}.
fn pairs(value: &Value) -> Vec<Value> {
    let Value::Object(map) = value else {
        return vec![scalar(value)];
    };
    let text = |value: &Value| scalar(value).as_str().unwrap_or_default().to_owned();
    let named = ["ledger", "name", "item", "bill", "head"]
        .iter()
        .find_map(|key| map.get(*key));
    match (
        named,
        ["amount", "qty", "quantity"]
            .iter()
            .find_map(|key| map.get(*key)),
    ) {
        (Some(name), Some(amount)) => vec![json!(format!("{}={}", text(name), text(amount)))],
        _ => map
            .iter()
            .map(|(name, amount)| json!(format!("{name}={}", text(amount))))
            .collect(),
    }
}

fn spec(command: &Command, name: &str) -> std::result::Result<&'static Arg, Failure> {
    // Names that mean the same are taken as long as only one of them fits.
    const SAME: &[&[&str]] = &[
        &["as-of", "to", "till", "until"],
        &["party", "customer", "supplier", "vendor"],
        &["qty", "quantity"],
        &["narration", "note", "remarks"],
        &["godown", "location", "warehouse"],
        &["number", "reference"],
        &["bank", "bank-ledger", "account"],
        &["supplier-number", "bill-number"],
    ];
    let named = |name: &str| command.args.iter().find(|a| a.name == name);
    if let Some(found) = named(name) {
        return Ok(found);
    }
    let same = SAME
        .iter()
        .find(|same| same.contains(&name))
        .into_iter()
        .flat_map(|same| *same);
    let mut fitting = same.filter_map(|other| named(other));
    if let (Some(only), None) = (fitting.next(), fitting.next()) {
        return Ok(only);
    }
    let options: Vec<String> = command
        .args
        .iter()
        .map(|a| format!("--{}", a.name))
        .collect();
    Err(usage(format!(
        "\"{}\" has no option --{name}. It takes {}. Run balance-cli {} --help",
        command.name,
        if options.is_empty() {
            "none".to_owned()
        } else {
            options.join(", ")
        },
        command.name
    )))
}

/// A choice in the letters it is defined with.
fn settled(spec: &Arg, value: Value) -> Value {
    match (spec.kind, value.as_str()) {
        (Kind::Choice(options), Some(text)) => options
            .iter()
            .find(|option| option.eq_ignore_ascii_case(text.trim()))
            .map_or(value.clone(), |option| json!(option)),
        _ => value,
    }
}

fn check(command: &Command, values: &Map<String, Value>) -> std::result::Result<(), Failure> {
    for spec in command.args {
        let value = values.get(spec.name);
        if spec.required && value.is_none() {
            return Err(usage(format!("--{} is required: {}", spec.name, spec.help)));
        }
        let Some(text) = value.and_then(Value::as_str) else {
            continue;
        };
        let problem = match spec.kind {
            Kind::Choice(options) if !options.contains(&text) => {
                Some(format!("must be one of: {}", options.join(", ")))
            }
            Kind::Date if !text.is_empty() => date(text).err().map(|e| e.to_string()),
            Kind::Amount if !text.is_empty() => amount(text).err().map(|e| e.to_string()),
            _ => None,
        };
        if let Some(problem) = problem {
            return Err(usage(format!("--{}: {problem}", spec.name)));
        }
    }
    Ok(())
}

fn render(output: Output, globals: &Globals) -> std::result::Result<Vec<u8>, Failure> {
    let format = globals.format();
    let bytes =
        match (&output, format) {
            (Output::Table(table), "json") => pretty(&table.to_json()),
            (Output::Table(table), "csv") => table.to_csv()?,
            (Output::Table(table), "html") => table.to_html().into_bytes(),
            (Output::Table(table), "xlsx") => table.to_xlsx()?,
            (Output::Table(table), "pdf") => crate::printing::pdf(&table.to_html())?,
            (Output::Table(table), _) => table.to_text().into_bytes(),
            (Output::Page(html), "html") => html.clone().into_bytes(),
            (Output::Page(html), "pdf") => crate::printing::pdf(html)?,
            (Output::Mail(mail), "eml") => mail.to_eml()?,
            (Output::Mail(mail), "table") => describe(&mail.to_json()).into_bytes(),
            (Output::Mail(mail), "json") => pretty(&mail.to_json()),
            (Output::Mail(_), _) => return Err(usage(
                "This command drafts an email. Add --output FILE.eml and open the file to send it",
            )),
            (Output::Page(_), _) => {
                return Err(usage(
                    "This command makes a page to print. Add --output FILE.pdf or FILE.html",
                ))
            }
            (Output::Text(text), "json") => pretty(&json!({ "text": text })),
            (Output::Text(text), _) => text.clone().into_bytes(),
            (Output::Value(value), "table") => describe(value).into_bytes(),
            (Output::Value(value), "json") => pretty(value),
            (Output::Value(_), _) => {
                return Err(usage(format!(
                    "This command cannot produce {format}. Use json"
                )))
            }
        };
    if let Some(path) = &globals.output {
        crate::tables::write_new(path, &bytes)?;
        return Ok(format!("Saved {}\n", path.display()).into_bytes());
    }
    if matches!(format, "xlsx" | "pdf") {
        return Err(usage(format!("Use --output to name the {format} file")));
    }
    Ok(bytes)
}

fn pretty(value: &Value) -> Vec<u8> {
    format!("{value:#}\n").into_bytes()
}

/// A JSON result as readable text.
fn describe(value: &Value) -> String {
    fn plain(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }
    let Value::Object(object) = value else {
        return format!("{value:#}\n");
    };
    let mut out = String::new();
    for (key, value) in object {
        let key = key.replace('_', " ");
        match value {
            Value::Null => {}
            Value::Array(list) => {
                out += &format!("{key}:\n");
                for entry in list {
                    let text = match entry {
                        Value::Object(fields) => fields
                            .iter()
                            .filter(|(_, v)| !v.is_null())
                            .map(|(k, v)| format!("{}: {}", k.replace('_', " "), plain(v)))
                            .collect::<Vec<_>>()
                            .join(", "),
                        other => plain(other),
                    };
                    out += &format!("  {text}\n");
                }
            }
            Value::String(text) if text.is_empty() => {}
            other => out += &format!("{key}: {}\n", plain(other)),
        }
    }
    out
}

fn overview() -> String {
    let mut out = String::from(
        "Balance on the command line\n\n\
         Usage: balance-cli <command> [options]\n\n",
    );
    let width = commands().map(|c| c.name.len()).max().unwrap_or(0);
    let mut group = "";
    for command in commands() {
        let first = command.name.split(' ').next().unwrap_or_default();
        if first != group {
            if !group.is_empty() {
                out.push('\n');
            }
            group = first;
        }
        out += &format!("  {:width$}  {}\n", command.name, command.about);
    }
    out + GLOBAL_HELP
}

const GLOBAL_HELP: &str = "\nOptions for every command:\n  \
    --company NAME     Company name or id. Not needed when there is only one, or set BALANCE_COMPANY\n  \
    --as-user NAME     Who is working, when the books have users, or set BALANCE_USER. The
                       password is read from BALANCE_PASSWORD
  \
    --database PATH    Another database file, or set BALANCE_DATABASE. Encrypted books read
                       their passphrase from BALANCE_PASSPHRASE\n  \
    --format FORMAT    table, json, csv, html or xlsx. Default: table in a terminal, json otherwise\n  \
    --output FILE      Save the result to a new file\n  \
    --dry-run          Try a change on a temporary copy and report the result\n  \
    --with-held        Show a report as if held vouchers were posted. See held list\n  \
    --scenario NAME    The same with only the held vouchers of a scenario. See scenario save\n  \
    --gst-registration NAME  Work under another GSTIN of the company. See gst registrations\n  \
    --where CONDITION  Keep rows of a report or list, such as \"Debit > 1000\" or \"Party ~ traders\". Can be repeated\n  \
    --sort COLUMN      Sort the rows. -COLUMN puts the largest first\n  \
    --columns A,B      Show only these columns\n  \
    --help             Show the options of a command\n\n\
    \"balance-cli commands\" lists every command and option as JSON.\n\
    Exit codes: 0 done, 1 refused or failed, 2 wrong usage.\n";

fn group_help(group: &str) -> String {
    let list: Vec<_> = commands()
        .filter(|c| c.name.split(' ').next() == Some(group))
        .collect();
    let width = list.iter().map(|c| c.name.len()).max().unwrap_or(0);
    list.iter()
        .map(|c| format!("  {:width$}  {}\n", c.name, c.about))
        .collect()
}

fn command_help(command: &Command) -> String {
    let mut out = format!("{}\n\nUsage: balance-cli {}", command.about, command.name);
    for a in command.args.iter().filter(|a| a.bare) {
        out += &if a.required {
            format!(" <{}>", a.name)
        } else {
            format!(" [{}]", a.name)
        };
    }
    out += " [options]\n\n";
    let names: Vec<String> = command
        .args
        .iter()
        .map(|a| {
            if a.kind == Kind::Flag {
                format!("--{}", a.name)
            } else {
                format!("--{} <{}>", a.name, a.kind.label())
            }
        })
        .collect();
    let width = names.iter().map(String::len).max().unwrap_or(0);
    for (a, name) in command.args.iter().zip(names) {
        let mut help = a.help.to_owned();
        if let Kind::Choice(options) = a.kind {
            help += &format!(". One of: {}", options.join(", "));
        }
        if a.required {
            help += " (required)";
        }
        if a.many {
            help += " (can be repeated)";
        }
        out += &format!("  {name:width$}  {help}\n");
    }
    out + GLOBAL_HELP
}

/// Everything an agent needs to call the commands correctly.
fn catalogue() -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commands": commands().map(|command| json!({
            "name": command.name,
            "about": command.about,
            "writes": command.writes,
            "options": command.args.iter().map(|a| {
                let mut option = json!({
                    "name": a.name,
                    "type": a.kind.label(),
                    "help": a.help,
                    "required": a.required,
                    "repeatable": a.many,
                    "positional": a.bare,
                });
                if let Kind::Choice(options) = a.kind {
                    option["choices"] = json!(options);
                }
                option
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "global_options": ["company", "as-user", "database", "format", "output", "dry-run", "with-held", "scenario", "gst-registration", "where", "sort", "columns"],
    })
}

/// Run many commands from JSON: either an array or one object per line, each
/// {"command": "voucher post", "args": {...}}. The books change only when every
/// entry succeeds.
fn batch(context: &mut Context<'_>) -> Result<Output> {
    let fail =
        |e: serde_json::Error| Error::Validation(format!("The batch is not valid JSON: {e}"));
    let given = context
        .list("entries")
        .iter()
        .map(|entry| match entry {
            Value::String(text) => serde_json::from_str(text).map_err(fail),
            other => Ok(other.clone()),
        })
        .collect::<Result<Vec<Value>>>()?;
    let bytes = match (context.optional("file"), given.is_empty()) {
        (Some(_), true) => context.file("file")?,
        (None, false) => Vec::new(),
        _ => {
            return Err(Error::Validation(
                "Give the entries or a file with them".into(),
            ))
        }
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::Validation("The batch must be UTF-8 text".into()))?;
    let text = text.trim_start_matches('\u{feff}').trim();
    let entries: Vec<Value> = if !given.is_empty() {
        given
    } else if text.starts_with('[') {
        serde_json::from_str(text).map_err(fail)?
    } else {
        serde_json::Deserializer::from_str(text)
            .into_iter()
            .collect::<std::result::Result<_, _>>()
            .map_err(fail)?
    };
    let results = play_all(context, &entries)?;
    Ok(Output::Value(json!({
        "message": format!("{} entries done", results.len()),
        "results": results,
    })))
}

/// Run all entries, or none when one of them is refused.
pub(crate) fn play_all(context: &mut Context<'_>, entries: &[Value]) -> Result<Vec<Value>> {
    let label = |index: usize| match entries[index]["row"].as_u64() {
        Some(row) => format!("Row {row}"),
        None => format!("Entry {}", index + 1),
    };
    let mut steps = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let refuse = |message: String| Error::Validation(format!("{}: {message}", label(index)));
        let name = entry["command"].as_str().unwrap_or_default();
        let command = commands()
            .find(|c| c.name == name)
            .ok_or_else(|| refuse(format!("there is no command \"{name}\"")))?;
        let alone = [
            "batch",
            "undo",
            "redo",
            "proposal approve",
            "proposal set-rule",
        ];
        if !command.writes || alone.contains(&command.name) {
            return Err(refuse(format!("\"{name}\" cannot be used in a batch")));
        }
        if context.remote {
            remote::allowed(command).map_err(|f| refuse(f.message))?;
            if command.args.iter().any(|a| a.kind == Kind::File) {
                return Err(refuse(format!(
                    "\"{name}\" takes a file, so run it on its own"
                )));
            }
        }
        let empty = Map::new();
        let values = parse_json(command, entry["args"].as_object().unwrap_or(&empty))
            .map_err(|failure| refuse(failure.message))?;
        let company = entry["company"].as_str().map(str::to_owned);
        steps.push((command, values, company));
    }
    if steps.is_empty() {
        return Err(Error::Validation("The batch has no entries".into()));
    }
    let default = context.company.clone();
    let database = context.database;
    let remote = context.remote;
    let play = |store: &mut Store| -> std::result::Result<Vec<Value>, Failure> {
        let mut results = Vec::with_capacity(steps.len());
        for (index, (command, values, company)) in steps.iter().enumerate() {
            // Searches are planned by how large the tables were when they were
            // last measured.
            if matches!(index, 200 | 1_000 | 5_000 | 20_000) {
                store.tune();
            }
            let mut context = Context {
                store: &mut *store,
                database,
                company: company.clone().or_else(|| default.clone()),
                values: values.clone(),
                progress: false,
                remote,
            };
            match (command.run)(&mut context) {
                Ok(Output::Value(value)) => results.push(value),
                Ok(Output::Table(table)) => results.push(table.to_json()),
                Ok(Output::Page(text) | Output::Text(text)) => results.push(json!(text)),
                Ok(Output::Mail(mail)) => results.push(mail.to_json()),
                Err(error) => {
                    return Err(Error::Validation(format!(
                        "{}: {}",
                        label(index),
                        Failure::from(error).message
                    ))
                    .into())
                }
            }
        }
        Ok(results)
    };
    context
        .store
        .as_one(true, play)
        .map_err(|f| Error::Validation(format!("{}. Nothing was changed", f.message)))
}

/// Standard answer after creating or changing something.
pub(crate) fn done(id: i64, message: impl Into<String>) -> Result<Output> {
    Ok(Output::Value(
        json!({ "id": id, "message": message.into() }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Desk(PathBuf);
    impl Desk {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("balance-cli-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let desk = Self(path);
            desk.ok(&["database", "create"]);
            desk
        }
        fn call(&self, args: &[&str]) -> (i32, Value) {
            let mut all = vec![
                "--json".to_owned(),
                "--database".into(),
                self.0.display().to_string(),
            ];
            all.extend(args.iter().map(|text| (*text).to_owned()));
            let outcome = run(&all);
            let text = if outcome.code == 0 {
                String::from_utf8(outcome.stdout).unwrap()
            } else {
                outcome.stderr
            };
            (
                outcome.code,
                serde_json::from_str(&text).unwrap_or(json!(text)),
            )
        }
        fn ok(&self, args: &[&str]) -> Value {
            let (code, value) = self.call(args);
            assert_eq!(code, 0, "{args:?}: {value}");
            value
        }
        fn refused(&self, args: &[&str], code: i32, words: &str) {
            let (actual, value) = self.call(args);
            assert_eq!(actual, code, "{args:?}: {value}");
            assert!(value["error"].as_str().unwrap().contains(words), "{value}");
        }
        fn traders(&self) {
            for command in [
                &["company", "create", "Traders"][..],
                &[
                    "company",
                    "update",
                    "--year-start",
                    "2026-04-01",
                    "--books-start",
                    "2026-04-01",
                ],
                &[
                    "ledger",
                    "create",
                    "Bank",
                    "--under",
                    "Bank Accounts",
                    "--opening",
                    "1000",
                ],
                &[
                    "ledger",
                    "create",
                    "Capital",
                    "--under",
                    "Capital Account",
                    "--opening",
                    "2000 Cr",
                ],
                &["ledger", "create", "Sales", "--under", "Sales Accounts"],
                &[
                    "ledger",
                    "create",
                    "Purchases",
                    "--under",
                    "Purchase Accounts",
                ],
                &["ledger", "create", "Asha", "--under", "Sundry Debtors"],
                &["ledger", "create", "Metro", "--under", "Sundry Creditors"],
                &["ledger", "create", "Rent", "--under", "Indirect Expenses"],
                &["unit", "create", "Nos"],
                &[
                    "item",
                    "create",
                    "Bolt",
                    "--unit",
                    "Nos",
                    "--opening-qty",
                    "100",
                    "--opening-value",
                    "1000",
                ],
            ] {
                self.ok(command);
            }
        }
        fn row(&self, args: &[&str], key: &str, name: &str) -> Value {
            self.ok(args)["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row[key] == name)
                .unwrap_or_else(|| panic!("{name} is missing"))
                .clone()
        }
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(self.0.with_extension("db.lock"));
        }
    }

    #[test]
    fn money_from_a_party_settles_bills_and_numbers_restart_every_year() {
        let desk = Desk::new("party");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str, reason: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                reason,
            );
        };
        run(r#"ledger create "Axis OD" --under "Bank OD A/c""#);
        run(r#"ledger create Discount --under "Indirect Expenses""#);
        for year in ["2026", "2027"] {
            for day in ["05", "06"] {
                run(&format!(
                    r#"invoice create --kind sale --party Asha --date {year}-05-{day} --line "Bolt; qty=1; rate=100""#
                ));
            }
            let money = run(&format!(
                r#"party receive --party Asha --bank "Axis OD" --amount 145 --date {year}-05-07 --discount Discount=5 --oldest"#
            ));
            assert_eq!(money["number"], "1");
            assert_eq!(money["against_bills"], "150.00");
            let money = run(&format!(
                r#"party receive --party Asha --bank Bank --amount 60 --date {year}-05-08 --bill 2=50 --narration "By NEFT""#
            ));
            assert_eq!(money["on_account"], "10.00");
            let shown = run(&format!("voucher show {}", money["id"]));
            assert_eq!(shown["narration"], "By NEFT");
            let money = run(&format!(
                "party receive --party Asha --bank Bank --amount 7 --date {year}-05-08"
            ));
            assert_eq!(money["on_account"], "7.00");
        }
        no(
            "party receive --party Asha --bank Bank --bill 9=5",
            "no open bill 9",
        );
        for (date, number) in [("2026-05-09", "Order 1 "), ("2027-05-09", "Order 2 ")] {
            let order = run(&format!(
                r#"order create --kind sale --party Asha --date {date} --line "Bolt; qty=1; rate=100""#
            ));
            assert!(order["message"].as_str().unwrap().contains(number));
        }
        let owed = desk.row(&["ledger", "list"], "name", "Asha");
        assert_eq!(owed["balance"], "-17.00");
    }

    #[test]
    fn sheets_are_entered_whole_or_not_at_all() {
        let desk = Desk::new("sheets");
        desk.traders();
        let file = std::env::temp_dir().join(format!("balance-sheet-{}.csv", std::process::id()));
        let enter = |kind: &str, text: &str| {
            std::fs::write(&file, text).unwrap();
            desk.call(&["sheet", "import", file.to_str().unwrap(), "--as", kind])
        };
        let (code, value) = enter(
            "ledgers",
            "My customers\nName,Group,Opening balance,State\nRavi,Sundry Debtors,250,Kerala\nUma,Sundry Debtors,,\n",
        );
        assert_eq!((code, &value["entered"]), (0, &json!(2)), "{value}");
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Ravi")["balance"],
            "250.00"
        );
        let invoices = "Kind,Number,Date,Party,Item,Quantity,Rate,No GST\n\
            sale,A1,05-06-2026,Ravi,Bolt,2,10,yes\n\
            sale,A1,05-06-2026,Ravi,Bolt,3,20,yes\n\
            sale,A2,06/06/2026,Uma,Bolt,1,10,yes\n";
        let (code, value) = enter("invoices", invoices);
        assert_eq!((code, &value["entered"]), (0, &json!(2)), "{value}");
        assert_eq!(desk.ok(&["invoice", "show", "A1"])["total"], "80.00");
        let vouchers = "Type,Date,Narration,Ledger,Debit,Credit\n\
            payment,07-06-2026,Office,Rent,\"1,200\",\n,,,Bank,,1200\n\
            payment,08-06-2026,Office,Rent,5,\n,,,Bank,,5\n";
        let (code, value) = enter("vouchers", vouchers);
        assert_eq!((code, &value["entered"]), (0, &json!(2)), "{value}");
        // One bad row leaves the books as they were.
        let (code, value) = enter("ledgers", "Name,Under\nGood,Sundry Debtors\nBad,Nowhere\n");
        assert_eq!(code, 1);
        assert!(
            value["error"].as_str().unwrap().starts_with("Row 3"),
            "{value}"
        );
        let names = desk.ok(&["ledger", "list"]).to_string();
        assert!(!names.contains("Good"));
        let (_, value) = enter("ledgers", "Name,Colour\nX,Red\n");
        assert!(
            value["error"].as_str().unwrap().contains("Colour")
                || value["error"].as_str().unwrap().contains("headings"),
            "{value}"
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn foreign_invoices_are_paid_and_revalued() {
        let desk = Desk::new("foreign");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("currency create USD");
        run("currency rate USD --rate 84 --date 2026-05-01");
        run(r#"ledger create "Exchange gain" --under "Indirect Incomes""#);
        let sale = r#"invoice create --kind sale --party Asha --date 2026-05-02 --currency USD --line "Bolt;qty=10;rate=100" --no-gst"#;
        let invoice = run(sale);
        assert_eq!(invoice["total"], "84000.00");
        desk.refused(
            &["invoice", "update", "1", "--narration", "x"],
            1,
            "foreign currency",
        );
        let owed =
            |date: &str| desk.ok(&["currency", "balances", "--as-of", date])["rows"][0].clone();
        assert_eq!(owed("2026-05-02")["foreign_balance"], "1000.00");
        run(
            r#"party receive --party Asha --bank Bank --amount 400 --currency USD --exchange-rate 85 --date 2026-05-10 --bill 1=34000"#,
        );
        run("currency rate USD --rate 86 --date 2026-05-31");
        let row = owed("2026-05-31");
        assert_eq!(row["foreign_balance"], "600.00");
        assert_eq!(row["in_the_books"], "50000.00");
        assert_eq!(row["gain_or_loss"], "1600.00");
        let posted = run(r#"currency revalue --ledger "Exchange gain" --date 2026-05-31"#);
        assert!(posted["message"]
            .as_str()
            .unwrap()
            .contains("Gain of 1600.00"));
        assert_eq!(owed("2026-05-31")["gain_or_loss"], "0.00");
        let books = desk.row(&["ledger", "list"], "name", "Asha");
        assert_eq!(books["balance"], "51600.00");
        // Taken back, the journal no longer counts.
        run(&format!("voucher delete {}", posted["id"]));
        assert_eq!(owed("2026-05-31")["gain_or_loss"], "1600.00");
        let second = run(sale);
        run("invoice reverse 2 --date 2026-05-03 --reason Wrong");
        assert_eq!(second["number"], "2");
        assert_eq!(owed("2026-05-31")["foreign_balance"], "600.00");
        run(r#"invoice return 1 --date 2026-05-20 --reason Faulty --line "Bolt;qty=1""#);
        assert_eq!(owed("2026-05-31")["foreign_balance"], "500.00");
        let page = run("letter reminder --as-of 2026-05-31 --format html");
        assert!(
            page.as_str().unwrap().contains("Payment reminder"),
            "{page}"
        );
        let page = run("letter confirmation Asha --as-of 2026-05-31 --format html");
        assert!(
            page.as_str().unwrap().contains("receivable from you"),
            "{page}"
        );
    }

    #[test]
    fn notes_salaries_and_attachments_can_be_deleted() {
        let desk = Desk::new("unnote");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let count = || {
            desk.ok(&["query", "SELECT (SELECT COUNT(*) FROM vouchers) || ' ' || (SELECT COUNT(*) FROM postings) || ' ' || (SELECT COUNT(*) FROM stock_adjustments) || ' ' || (SELECT SUM(quantity) FROM warehouse_stock_movements) || ' ' || (SELECT COUNT(*) FROM attachments) || ' ' || (SELECT COUNT(*) FROM payroll_accruals) AS n"])["rows"][0]["n"].clone()
        };
        let invoice = run(
            r#"invoice create --kind sale --party Asha --date 2026-06-01 --line "Bolt;qty=5;rate=100" --no-gst"#,
        );
        let voucher = invoice["voucher"].to_string();
        let before = count();
        let note = run(r#"invoice return 1 --date 2026-06-02 --reason Faulty --line "Bolt;qty=2""#);
        assert_ne!(count(), before);
        desk.refused(&["voucher", "delete", &voucher], 1, "note");
        let file = std::env::temp_dir().join(format!("balance-bill-{}.txt", std::process::id()));
        std::fs::write(&file, "bill").unwrap();
        desk.ok(&[
            "attachment",
            "add",
            &note["voucher"].to_string(),
            "--file",
            file.to_str().unwrap(),
        ]);
        let _ = std::fs::remove_file(&file);
        let folder = std::env::temp_dir().display().to_string();
        desk.ok(&["attachment", "save", "1", "--folder", &folder]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "bill");
        let _ = std::fs::remove_file(&file);
        run(&format!("voucher delete {}", note["voucher"]));
        assert_eq!(count(), before);
        run(r#"ledger create Salaries --under "Indirect Expenses""#);
        run(r#"ledger create Payable --under "Current Liabilities""#);
        run("pay-head create Basic --kind earning --ledger Salaries");
        run("employee create Ravi --code E1 --payable Payable");
        run(r#"salary set E1 --from 2026-04-01 --line "Basic;amount=1000""#);
        run("payroll run 2026-06");
        let salary = desk.ok(&["query", "SELECT voucher_id AS n FROM payroll_accruals"])["rows"][0]
            ["n"]
            .clone();
        let salary = salary
            .as_str()
            .map_or_else(|| salary.to_string(), str::to_owned);
        run(&format!("voucher delete {salary}"));
        assert_eq!(count(), before);
        desk.ok(&["audit", "verify"]);
    }

    #[test]
    fn counter_bills_are_priced_scanned_and_paid() {
        let desk = Desk::new("counter");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (name, head) in [("Output CGST", "CGST"), ("Output SGST", "SGST/UTGST")] {
            run(&format!(
                r#"ledger create "{name}" --under "Duties & Taxes" --tax-head {head}"#
            ));
        }
        run("company update --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run(r#"ledger create Cash --under "Cash-in-Hand""#);
        run(r#"ledger create Rounding --under "Indirect Expenses""#);
        run("item create Soap --unit Nos --gst-rate 18 --hsn 3401 --opening-qty 50 --opening-value 500");
        run("price set Soap --price 118 --date 2026-04-01");
        run("item barcode Soap --code 8901234567890");
        run(r#"item category Soap --category "House brand""#);
        let bill = run(
            r#"pos sale --line "8901234567890;qty=2" --tax-included --round-off Rounding --paid Bank=100 --tendered 200 --date 2026-06-01"#,
        );
        assert_eq!(bill["total"], "236.00");
        assert_eq!(bill["change"], "64.00");
        assert_eq!(bill["paid"][1]["amount"], "136.00");
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Cash")["balance"],
            "136.00"
        );
        let customer = desk.row(&["ledger", "list"], "name", "Walk-in customers");
        assert_eq!(customer["balance"], "0.00");
        desk.refused(
            &[
                "pos",
                "sale",
                "--line",
                "Soap;qty=1",
                "--no-gst",
                "--tendered",
                "100",
                "--date",
                "2026-06-01",
            ],
            1,
            "still to be paid",
        );
        let page = desk.ok(&["pos", "receipt", "1", "--format", "html"]);
        assert!(page.as_str().unwrap().contains("236.00"), "{page}");
        let stock = desk.ok(&["report", "stock", "--by", "category", "--to", "2026-06-30"]);
        assert_eq!(stock["rows"][0]["item"], "House brand");
        assert_eq!(stock["rows"][2]["item"], "No category");
        let stock = desk.ok(&[
            "report",
            "stock",
            "--by",
            "category",
            "--only",
            "house brand",
        ]);
        assert_eq!(stock["rows"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_partys_price_list_fills_the_rate() {
        let desk = Desk::new("levels");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("price set Bolt --price 50 --list Dealers --date 2026-04-01");
        run("price set Bolt --price 45 --list Dealers --date 2026-04-01 --from-quantity 10 --discount 10%");
        let sale = |quantity: &str, party: &str| {
            format!(
                r#"invoice create --kind sale --party {party} --date 2026-06-01 --line "Bolt;qty={quantity}" --no-gst"#
            )
        };
        let unlisted = words(&sale("1", "Asha"));
        desk.refused(
            &unlisted.iter().map(String::as_str).collect::<Vec<_>>(),
            1,
            "no price list",
        );
        run("ledger terms Asha --price-list Dealers");
        for (number, quantity, total) in [("1", "9", "450.00"), ("2", "10", "405.00")] {
            run(&sale(quantity, "Asha"));
            assert_eq!(desk.ok(&["invoice", "show", number])["total"], total);
        }
        run("ledger terms Asha --price-list none");
        desk.refused(
            &unlisted.iter().map(String::as_str).collect::<Vec<_>>(),
            1,
            "no price list",
        );
    }

    #[test]
    fn salaries_reach_the_fund_the_insurance_and_the_tax_office() {
        let desk = Desk::new("returns");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (name, group) in [
            ("Salaries", "Indirect Expenses"),
            ("Salary payable", "Current Liabilities"),
            ("PF payable", "Current Liabilities"),
            ("ESI payable", "Current Liabilities"),
            ("TDS payable", "Current Liabilities"),
        ] {
            run(&format!(r#"ledger create "{name}" --under "{group}""#));
        }
        for (name, kind, ledger, used) in [
            ("Basic", "earning", "Salaries", ""),
            ("Allowance", "earning", "Salaries", ""),
            ("PF", "deduction", "PF payable", "pf"),
            ("Tax", "deduction", "TDS payable", "income-tax"),
            (
                "Pension",
                "employer",
                r#"Salaries" --liability "PF payable"#,
                "employer-pension",
            ),
            (
                "Employer PF",
                "employer",
                r#"Salaries" --liability "PF payable"#,
                "employer-pf",
            ),
        ] {
            run(&format!(
                r#"pay-head create "{name}" --kind {kind} --ledger "{ledger}""#
            ));
            if !used.is_empty() {
                run(&format!(r#"pay-head use "{name}" --for {used}"#));
            }
        }
        run(r#"employee create "Asha Rao" --code E1 --payable "Salary payable""#);
        run(
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=100000" --line "Allowance;amount=50000" --line "PF;percent=12;of=Basic;ceiling=15000" --line "Pension;percent=8.33;of=Basic;ceiling=15000" --line "Employer PF;percent=3.67;of=Basic;ceiling=15000""#,
        );
        run("employee details E1 --pan abcde1234f");
        let run_month = |month: &str| run(&format!("payroll run {month} --income-tax"));
        run_month("2026-04");
        desk.refused(&["payroll", "pf-file", "2026-04"], 1, "Give the UAN");
        run("employee details E1 --uan 100200300400 --account 0012345 --ifsc hdfc0000001");
        let file = desk.ok(&["payroll", "pf-file", "2026-04"]);
        assert_eq!(
            file["text"],
            "100200300400#~#ASHA RAO#~#150000#~#15000#~#15000#~#15000#~#1800#~#1250#~#550#~#0#~#0\r\n"
        );
        // 18 lakh a year: 17.25 lakh of income is taxed 1,45,000 and cess.
        let tax = |month: &str| desk.ok(&["payroll", "income-tax", month])["rows"][0].clone();
        assert_eq!(tax("2026-04")["tax_of_the_year"], "150800.00");
        assert_eq!(tax("2026-05")["deducted_so_far"], "12567.00");
        for month in 5..=12 {
            run_month(&format!("2026-{month:02}"));
        }
        for month in ["2027-01", "2027-02", "2027-03"] {
            run_month(month);
        }
        let sheet = desk.ok(&[
            "payroll",
            "sheet",
            "--from",
            "2026-04-01",
            "--to",
            "2027-03-31",
        ]);
        assert_eq!(sheet["rows"][0]["tax"], "150800.00");
        let list = desk.ok(&["payroll", "transfer", "2026-04"]);
        assert_eq!(list["rows"][0]["account_number"], "0012345");
        assert_eq!(list["rows"][0]["amount"], "135633.00");
    }

    #[test]
    fn bills_follow_the_gst_rules() {
        let desk = Desk::new("rules");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str, reason: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                reason,
            );
        };
        run("company update --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run("ledger update Metro --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run(r#"ledger create Cloud --under "Sundry Creditors" --country "United States""#);
        run(r#"ledger create Buyer --under "Sundry Debtors" --country "United States""#);
        run(r#"ledger create "Trade discount" --under "Indirect Expenses""#);
        run(r#"ledger create "Bad debts" --under "Indirect Expenses""#);
        for (side, head) in [
            ("Output", "CGST"),
            ("Output", "SGST"),
            ("Output", "IGST"),
            ("Input", "CGST"),
            ("Input", "SGST"),
            ("Input", "IGST"),
        ] {
            run(&format!(
                r#"ledger create "{side} {head}" --under "Duties & Taxes" --tax-head {}"#,
                if head == "SGST" { "SGST/UTGST" } else { head }
            ));
        }
        run("item create Soap --unit Nos --gst-rate 18 --hsn 34011190");
        run("item create Hosting --unit Nos --gst-rate 18 --hsn 998315 --service");
        let line = |name: &str| {
            let table = run("gst gstr3b --month 2026-06");
            table["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name)
                .unwrap()
                .clone()
        };
        let credit = |of: &str| line(of)["igst"].clone();
        run(
            r#"invoice create --kind purchase --party Cloud --date 2026-06-01 --number C1 --line "Hosting;qty=1;rate=1000""#,
        );
        assert_eq!(credit("(d) Inward, liable to reverse charge"), "180.00");
        assert_eq!(credit("(A)(2) Import of services"), "180.00");
        // A discount on the bill lowers the tax; its place stays when it changes.
        let bill = run(
            r#"invoice create --kind sale --party Asha --date 2026-06-02 --number S1 --place-of-supply Kerala --line "Soap;qty=10;rate=100" --charge "Trade discount=-100""#,
        );
        assert_eq!(bill["total"], "1062.00");
        assert_eq!(bill["taxes"][0]["ledger"], "Output IGST");
        let bill = run(r#"invoice update S1 --line "Soap;qty=20;rate=100""#);
        assert_eq!(bill["taxes"][0]["ledger"], "Output IGST");
        assert_eq!(bill["total"], "2360.00");
        let checks = run("gst check --month 2026-06").to_string();
        assert!(checks.contains("no state"), "{checks}");
        run(r#"party write-off --party Asha --ledger "Bad debts" --bill S1=360 --date 2026-06-30"#);
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Asha")["balance"],
            "2000.00"
        );
        // An export says so, and goes on an e-way bill without a postal code.
        let export = run(
            r#"invoice create --kind sale --party Buyer --date 2026-06-03 --number X1 --line "Soap;qty=1;rate=100""#,
        );
        let page = run("invoice print X1 --format html").to_string();
        assert!(
            page.contains("Supply meant for export under bond"),
            "{page}"
        );
        assert!(page.contains("United States"), "{page}");
        run(&format!("gst record X1 --irn {}", "a".repeat(64)));
        no(
            &format!("voucher delete {}", export["voucher"]),
            "It has an IRN",
        );
        // A composition dealer bears the tax.
        run("company update --registration Composition");
        let bill = run(
            r#"invoice create --kind purchase --party Metro --date 2026-06-04 --number M1 --line "Soap;qty=1;rate=100""#,
        );
        assert_eq!(
            (&bill["total"], &bill["taxes"]),
            (&json!("118.00"), &json!([]))
        );
        assert_eq!(line("(A)(5) All other credit")["cgst"], "0.00");
        run(
            r#"invoice create --kind sale --party Asha --date 2026-06-05 --number B1 --line "Soap;qty=1;rate=100""#,
        );
        let page = run("invoice print B1 --format html").to_string();
        assert!(page.contains("not eligible to collect tax"), "{page}");
        assert!(!page.contains("18%"), "{page}");
    }

    #[test]
    fn assets_are_written_off_sold_and_blocked_for_tax() {
        let desk = Desk::new("assets");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger create Machinery --under \"Fixed Assets\"");
        run("ledger create Depreciation --under \"Indirect Expenses\"");
        run("ledger create \"Written off\" --under \"Fixed Assets\"");
        run("ledger create \"Asset profit\" --under \"Indirect Incomes\"");
        run("voucher post --type payment --number P1 --date 2026-04-01 --debit Machinery=150000 --credit Bank=150000");
        run("asset block Plant --rate 15 --opening 20000 --date 2026-04-01");
        run("asset create Lathe --ledger Machinery --cost 100000 --used-from 2026-04-01 --rate 10 --expense Depreciation --accumulated \"Written off\" --block Plant");
        run("asset create Drill --ledger Machinery --cost 50000 --used-from 2026-12-01 --method slm --life 5 --expense Depreciation --accumulated \"Written off\" --block Plant");
        // Month by month comes to the same as the year in one go.
        run("asset depreciate --to 2026-04-30");
        assert_eq!(
            desk.row(
                &["asset", "list", "--as-of", "2026-04-30"],
                "asset",
                "Lathe"
            )["written_off"],
            "821.92"
        );
        run("asset depreciate --to 2026-05-31");
        run("asset depreciate --to 2027-03-31");
        let row = |name: &str| {
            desk.row(&["asset", "list", "--as-of", "2027-03-31"], "asset", name)["written_off"]
                .clone()
        };
        assert_eq!(row("Lathe"), "10000.00");
        // 121 days of 10,000 a year.
        assert_eq!(row("Drill"), "3315.07");
        desk.refused(
            &["asset", "depreciate", "--to", "2027-03-31"],
            1,
            "no depreciation left",
        );
        let list = run("asset list --as-of 2027-03-31");
        assert_eq!(list["notes"].as_array().unwrap().len(), 0, "{list}");
        // Opening 20,000 and the lathe at 15%, the drill at half of it.
        let tax = run("report tax-depreciation --date 2027-03-31");
        assert_eq!(tax["rows"][0]["depreciation"], "21750.00", "{tax}");
        // The second year starts from what is left: 90,000 for 73 of 366 days at 10%.
        let sale = run("asset sell Lathe --date 2027-06-12 --price 90000 --account Bank --profit-ledger \"Asset profit\"");
        assert_eq!(sale["profit"], "1795.08", "{sale}");
        let schedule = desk.row(
            &[
                "report",
                "depreciation",
                "--from",
                "2027-04-01",
                "--to",
                "2028-03-31",
            ],
            "asset",
            "Lathe",
        );
        assert_eq!(
            (&schedule["for_the_period"], &schedule["closing_value"]),
            (&json!("1795.08"), &json!("0.00")),
            "{schedule}"
        );
        assert_eq!(
            desk.row(
                &["ledger", "list", "--as-of", "2027-06-30"],
                "name",
                "Machinery"
            )["balance"],
            "50000.00"
        );
        desk.refused(&["asset", "remove", "Lathe"], 1, "vouchers first");
        // Deleting the sale puts the asset back.
        let id = sale["id"].to_string();
        desk.ok(&["voucher", "delete", &id]);
        assert_eq!(
            desk.row(
                &["asset", "list", "--as-of", "2027-06-30"],
                "asset",
                "Lathe"
            )["value"],
            "90000.00"
        );
    }

    #[test]
    fn professional_tax_follows_its_slabs() {
        let desk = Desk::new("slabs");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger create Wages --under \"Indirect Expenses\"");
        run("ledger create \"Wages payable\" --under \"Current Liabilities\"");
        run("ledger create \"PT payable\" --under \"Current Liabilities\"");
        run("pay-head create Basic --kind earning --ledger Wages");
        run("pay-head create PT --kind deduction --ledger \"PT payable\"");
        run("pay-head slabs PT --slab 7500=175 --slab 10000=200");
        run("pay-head slabs PT --month 2 --slab 7500=175 --slab 10000=300");
        run("employee create Ravi --code E1 --payable \"Wages payable\" --joined 2026-04-01");
        run("salary set Ravi --from 2026-04-01 --line \"Basic;amount=20000\" --line \"PT;slab=yes\"");
        let tax = |month: &str| {
            run(&format!("payroll run --month {month}"))["salaries"][0]["deductions"].clone()
        };
        assert_eq!(tax("2026-04"), "200.00");
        assert_eq!(tax("2027-02"), "300.00");
        run("attendance set Ravi --month 2026-05 --days 14");
        assert_eq!(tax("2026-05"), "175.00");
        run("attendance set Ravi --month 2026-06 --days 10");
        assert_eq!(tax("2026-06"), "0.00");
        assert!(run("salary show Ravi --as-of 2026-05-01")
            .to_string()
            .contains("Slabs"));
    }

    #[test]
    fn changes_after_filing_become_amendments() {
        let desk = gst_company("filing");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("item create Wheat --unit Nos --hsn 100190 --gst-rate 5");
        run("ledger create Corner --under \"Sundry Debtors\" --state Karnataka");
        let sale = |party: &str, number: &str, date: &str, qty: i64| {
            run(&format!(
                "invoice create --kind sale --party \"{party}\" --number {number} --date {date} --line \"Wheat;qty={qty};rate=100\""
            ))
        };
        sale("Mumbai Co", "A1", "2026-06-05", 10);
        let gone = sale("Mumbai Co", "A2", "2026-06-06", 20);
        sale("Corner", "A3", "2026-06-07", 5);
        run("gst filed --return gstr1 --month 2026-06 --arn AA1 --date 2026-07-11");
        run("gst filed --return gstr3b --month 2026-06 --arn AA2 --date 2026-07-20");
        let filed = run("gst gstr1-file --month 2026-06");
        // One bill changes, one goes, one is entered late and one small sale is added.
        run("invoice update A1 --line \"Wheat;qty=12;rate=100\"");
        desk.ok(&["voucher", "delete", &gone["voucher"].to_string()]);
        sale("Mumbai Co", "A4", "2026-06-20", 1);
        sale("Corner", "A5", "2026-06-21", 1);
        sale("Mumbai Co", "A6", "2026-07-02", 3);
        assert_eq!(run("gst gstr1-file --month 2026-06"), filed);
        let july = run("gst gstr1-file --month 2026-07");
        let rows = july["b2ba"][0]["inv"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{july}");
        let find = |number: &str| rows.iter().find(|r| r["oinum"] == number).unwrap();
        assert_eq!(find("A1")["itms"][0]["itm_det"]["txval"], 1200.0);
        assert_eq!(find("A2")["val"], 0);
        assert_eq!(july["b2b"][0]["inv"].as_array().unwrap().len(), 2, "{july}");
        assert_eq!(
            (
                &july["b2csa"][0]["omon"],
                &july["b2csa"][0]["itms"][0]["txval"]
            ),
            (&json!("062026"), &json!(600.0)),
            "{july}"
        );
        assert!(july.get("b2cs").is_none(), "{july}");
        // June stays as filed and July pays the difference: 200 - 2000 + 100 + 300 at 5% interstate.
        let line = |month: &str| {
            let table = run(&format!("gst gstr3b --month {month}"));
            let row = table["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["particulars"].as_str().unwrap().starts_with("(a)"))
                .unwrap()
                .clone();
            (row["taxable_value"].clone(), row["igst"].clone())
        };
        assert_eq!(line("2026-06"), (json!("3500.00"), json!("150.00")));
        assert_eq!(line("2026-07"), (json!("-1300.00"), json!("-70.00")));
        // Once July is filed there is nothing left to correct.
        run("gst filed --return gstr1 --month 2026-07 --arn AA3 --date 2026-08-11");
        run("gst filed --return gstr3b --month 2026-07 --arn AA4 --date 2026-08-20");
        let august = run("gst gstr1-file --month 2026-08");
        assert!(
            august.get("b2ba").is_none()
                && august.get("b2b").is_none()
                && august.get("b2csa").is_none(),
            "{august}"
        );
        assert_eq!(line("2026-08"), (json!("0.00"), json!("0.00")));
        desk.refused(
            &[
                "gst", "filed", "--return", "gstr1", "--month", "2026-10", "--arn", "X",
            ],
            1,
            "next month first",
        );
        run("gst filed --return gstr1 --undo");
        assert_eq!(run("gst filings")["rows"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_composition_dealer_pays_on_turnover() {
        let desk = gst_company("composition");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("company update --registration Composition");
        run("item create Wheat --unit Nos --hsn 100190 --gst-rate 5");
        run("ledger create Corner --under \"Sundry Debtors\" --state Karnataka");
        run("ledger create \"Turnover tax\" --under \"Indirect Expenses\"");
        run("ledger create \"Main Bank\" --under \"Bank Accounts\"");
        run("invoice create --kind sale --party Corner --number B1 --date 2026-06-05 --line \"Wheat;qty=1000;rate=100\"");
        let form = run("gst cmp08 --from 2026-04-01 --to 2026-06-30 --rate 1");
        assert_eq!(
            (&form["rows"][0]["taxable_value"], &form["rows"][0]["cgst"]),
            (&json!("100000.00"), &json!("500.00")),
            "{form}"
        );
        run("ledger create Mill --under \"Sundry Creditors\" --state Karnataka --gstin 29AAPFU0939F1ZR --registration Regular");
        run("invoice create --kind purchase --party Mill --number P1 --date 2026-07-05 --line \"Wheat;qty=100;rate=50\"");
        let year = run("gst gstr4 --from 2026-04-01 --to 2027-03-31 --rate 1");
        let value = |name: &str| {
            let row = year["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name);
            row.unwrap_or_else(|| panic!("{name}: {year}"))["taxable_value"].clone()
        };
        assert_eq!(value("4A  From registered suppliers"), "5000.00");
        assert_eq!(value("At 5%"), "5000.00");
        assert_eq!(value("2026-04-01 to 2026-06-30"), "100000.00");
        assert_eq!(
            value("6  Sales in the year, at the composition rate"),
            "100000.00"
        );
        let paid = run("gst pay-composition --from 2026-04-01 --to 2026-06-30 --rate 1 --expense \"Turnover tax\" --bank \"Main Bank\" --challan 9 --date 2026-07-18");
        assert_eq!(paid["paid"], "1000.00");
        desk.refused(
            &[
                "gst",
                "pay-composition",
                "--from",
                "2026-04-01",
                "--to",
                "2026-06-30",
                "--rate",
                "1",
                "--expense",
                "Turnover tax",
                "--bank",
                "Main Bank",
                "--challan",
                "9",
            ],
            1,
            "already pays",
        );
    }

    #[test]
    fn the_annual_return_adds_up_the_months() {
        let desk = gst_company("annual");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("item create Wheat --unit Nos --hsn 100190 --gst-rate 5");
        run("ledger create Corner --under \"Sundry Debtors\" --state Karnataka");
        run("invoice create --kind sale --party \"Mumbai Co\" --number B1 --date 2026-06-05 --line \"Wheat;qty=10;rate=100\"");
        run("invoice create --kind sale --party Corner --number B2 --date 2026-09-05 --line \"Wheat;qty=4;rate=100\"");
        let form = run("gst gstr9 --year 2026");
        let row = |start: &str| {
            let rows = form["rows"].as_array().unwrap();
            let row = rows
                .iter()
                .find(|r| r["particulars"].as_str().unwrap().starts_with(start))
                .unwrap_or_else(|| panic!("{form}"));
            (
                row["taxable_value"].clone(),
                row["igst"].clone(),
                row["cgst"].clone(),
            )
        };
        let three = |a: &str, b: &str, c: &str| (json!(a), json!(b), json!(c));
        assert_eq!(row("4A"), three("400.00", "0.00", "10.00"));
        assert_eq!(row("4B"), three("1000.00", "50.00", "0.00"));
        assert_eq!(row("5N"), three("1400.00", "50.00", "10.00"));
        let hsn = run("gst gstr9 --year 2026 --show hsn-out");
        assert_eq!(hsn["rows"][0]["taxable_value"], "1400.00", "{hsn}");
    }

    #[test]
    fn each_cost_category_shares_the_whole_amount() {
        let desk = Desk::new("categories");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("centre create Shop");
        run("centre create Bridge --category Projects");
        run("centre create Piers --under Bridge");
        let bill = run(
            "voucher post --type payment --number P1 --date 2026-06-01 --debit Rent=1000 --credit Bank=1000",
        );
        let id = bill["id"].to_string();
        desk.ok(&[
            "centre",
            "allocate",
            &id,
            "--ledger",
            "Rent",
            "--share",
            "Shop=600",
            "--share",
            "Piers=1000",
        ]);
        let row =
            |name: &str| desk.row(&["centre", "report"], "cost_centre", name)["expenses"].clone();
        assert_eq!(row("Projects: Bridge"), "1000.00");
        assert_eq!(row("Not allocated"), "400.00");
        assert_eq!(row("Not allocated: Projects"), "0.00");
        desk.refused(
            &[
                "centre",
                "allocate",
                &id,
                "--ledger",
                "Rent",
                "--share",
                "Bridge=600",
                "--share",
                "Piers=600",
            ],
            1,
            "exceed",
        );
        desk.refused(
            &[
                "centre",
                "create",
                "Gate",
                "--under",
                "Bridge",
                "--category",
                "Regions",
            ],
            1,
            "same category",
        );
    }

    #[test]
    fn goods_move_through_journals_transit_and_batches() {
        let desk = Desk::new("goods");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("item create Kit --unit Nos");
        run("godown create Yard");
        run("batch create Kit --name K1 --expires 2026-07-01");
        let made = run(
            r#"stock journal --out "Bolt;qty=20" --in "Kit;qty=2;batch=K1;amount=200" --date 2026-06-01"#,
        );
        assert_eq!(made["balances"][0]["after"], "80.000");
        let old = run("batch list --as-of 2026-07-02 --expiring 30");
        assert_eq!(
            (&old["rows"][0]["quantity"], &old["rows"][0]["status"]),
            (&json!("2"), &json!("Expired")),
            "{old}"
        );
        let list = run("stock journals --from 2026-06-01 --to 2026-06-30");
        assert_eq!(list["rows"].as_array().unwrap().len(), 2, "{list}");
        run("stock reverse-journal 1 --reason Mistake --date 2026-06-02");
        let main = run("godown list")["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|r| {
                r["godown"]
                    .as_str()
                    .or(r["name"].as_str())
                    .filter(|n| *n != "Yard")
            })
            .unwrap()
            .to_owned();
        run(&format!(
            r#"stock dispatch Bolt --qty 30 --from "{main}" --to Yard --number LR1 --reason Refill --date 2026-06-03"#
        ));
        assert_eq!(run("stock in-transit")["rows"][0]["on_the_way"], "30");
        run("stock arrive LR1 --qty 25 --date 2026-06-04");
        run("stock arrive LR1 --returned --date 2026-06-05");
        assert_eq!(run("stock in-transit")["rows"].as_array().unwrap().len(), 0);
        // Orders change, and part of a line can be given up.
        run(
            r#"order create --kind sale --party Asha --number O1 --date 2026-06-01 --line "Bolt;qty=10;rate=50""#,
        );
        run(r#"order amend O1 --line "Bolt;qty=12" --reason "Asked for more""#);
        run("order close-line O1 --item Bolt --qty 2 --reason Short --date 2026-06-02");
        run("order reopen-line O1 --item Bolt --reason Found --date 2026-06-03");
        let order = run("order show O1").to_string();
        assert!(order.contains("12"), "{order}");
        // The customer keeps back tax and hands over a certificate for it.
        run(r#"ledger create "TDS receivable" --under "Current Assets""#);
        run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-06-06 --line "Bolt;qty=10;rate=100""#,
        );
        run(
            r#"party receive --party Asha --bank Bank --bill S1=1000 --discount "TDS receivable=20" --date 2026-06-07"#,
        );
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "TDS receivable")["balance"],
            "20.00"
        );
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Asha")["balance"],
            "0.00"
        );
    }

    #[test]
    fn advances_for_services_are_taxed_until_the_bill() {
        let desk = Desk::new("ahead");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("company update --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run("ledger update Asha --state Kerala");
        run(r#"ledger create "Output IGST" --under "Duties & Taxes" --tax-head IGST"#);
        run(r#"ledger create "GST on advances" --under "Current Assets""#);
        run("item create Hosting --unit Nos --gst-rate 18 --hsn 998315 --service");
        run("party receive --party Asha --bank Bank --amount 11800 --date 2026-06-10 --advance-gst 18");
        let line = |month: &str| {
            let table = run(&format!("gst gstr3b --month {month}"));
            let row = &table["rows"][1];
            (row["taxable_value"].clone(), row["igst"].clone())
        };
        let pair = |value: &str, tax: &str| (json!(value), json!(tax));
        assert_eq!(line("2026-06"), pair("10000.00", "1800.00"));
        let file = run("gst gstr1-file --month 2026-06");
        assert_eq!(file["at"][0]["itms"][0]["ad_amt"], json!(10000.0), "{file}");
        desk.refused(
            &[
                "gst",
                "pay",
                "--month",
                "2026-06",
                "--bank",
                "Bank",
                "--challan",
                "1",
                "--date",
                "2026-07-20",
            ],
            1,
            "post-advances",
        );
        run(r#"gst post-advances --month 2026-06 --ledger "GST on advances""#);
        assert_eq!(
            run("gst pay --month 2026-06 --bank Bank --challan 1 --date 2026-07-20")["paid"],
            "1800.00"
        );
        run(
            r#"invoice create --kind sale --party Asha --date 2026-07-25 --number S1 --line "Hosting;qty=1;rate=10000""#,
        );
        run("advance apply 1 --invoice S1 --date 2026-07-25");
        assert_eq!(line("2026-07"), pair("0.00", "0.00"));
        run(r#"gst post-advances --month 2026-07 --ledger "GST on advances""#);
        for ledger in ["GST on advances", "Output IGST", "Asha"] {
            assert_eq!(
                desk.row(&["ledger", "list"], "name", ledger)["balance"],
                "0.00",
                "{ledger}"
            );
        }
    }

    #[test]
    fn credit_and_profit_are_carried_forward() {
        let desk = Desk::new("carried");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        // Opening stock is no difference in the opening balances.
        let trial = run("report trial-balance --from 2026-04-01 --to 2026-06-30");
        assert!(!trial.to_string().contains("Difference"), "{trial}");
        let closing = |trial: &Value, name: &str| {
            trial["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name)
                .map(|row| row["closing"].as_str().unwrap_or("0.00").to_owned())
        };
        assert_eq!(closing(&trial, "Opening stock").as_deref(), Some("1000.00"));
        assert_eq!(closing(&trial, "Total").as_deref(), Some("0.00"));
        run("company update --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run("ledger update Metro --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular");
        run("ledger update Asha --state Karnataka");
        for (name, head, opening) in [
            ("Output CGST", "CGST", ""),
            ("Output SGST", "SGST/UTGST", ""),
            ("Input CGST", "CGST", "--opening 10"),
            ("Input SGST", "SGST/UTGST", ""),
        ] {
            run(&format!(
                r#"ledger create "{name}" --under "Duties & Taxes" --tax-head {head} {opening}"#
            ));
        }
        run("item create Soap --unit Nos --gst-rate 18 --hsn 34011190");
        let trade = |kind: &str, party: &str, quantity: i64, rate: i64, date: &str| {
            run(&format!(
                r#"invoice create --kind {kind} --party {party} --date {date} --line "Soap;qty={quantity};rate={rate}""#
            ))
        };
        trade("purchase", "Metro", 40, 50, "2026-04-05");
        trade("sale", "Asha", 5, 100, "2026-04-06");
        trade("sale", "Asha", 10, 100, "2026-05-06");
        let line = |month: &str, name: &str| {
            let table = run(&format!("gst gstr3b --month {month}"));
            let row = table["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name)
                .unwrap_or_else(|| panic!("{table}"))
                .clone();
            (row["cgst"].clone(), row["sgst"].clone())
        };
        let pair = |central: &str, state: &str| (json!(central), json!(state));
        // 180 of credit and 10 from before, against 45, 90 and then 90.
        assert_eq!(
            line("2026-05", "Credit brought forward"),
            pair("145.00", "135.00")
        );
        assert_eq!(line("2026-05", "Paid in cash"), pair("0.00", "0.00"));
        trade("sale", "Asha", 5, 100, "2026-06-06");
        trade("sale", "Asha", 5, 100, "2026-06-07");
        assert_eq!(line("2026-06", "Paid in cash"), pair("35.00", "45.00"));
        let dues = run("report due-dates --to 2026-07-30");
        let june = dues["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["for"] == "June 2026" && row["what"].as_str().unwrap().contains("3B"))
            .unwrap_or_else(|| panic!("{dues}"));
        assert_eq!(
            (&june["due"], &june["amount"]),
            (&json!("2026-07-20"), &json!("80.00"))
        );
        assert_eq!(
            (&june["status"], &june["interest"]),
            (&json!("Overdue"), &json!("0.39"))
        );
        // Paying each month empties the tax ledgers.
        let pay = |month: &str| {
            run(&format!(
                "gst pay --month {month} --bank Bank --challan 77 --date 2026-07-20"
            ))
        };
        assert_eq!(pay("2026-04")["paid"], "0.00");
        assert_eq!(pay("2026-05")["paid"], "0.00");
        let june = pay("2026-06");
        assert_eq!(june["message"], "GST for 2026-06-01 to 2026-06-30 settled");
        assert_eq!(
            (&june["from_credit"], &june["paid"]),
            (&json!("100.00"), &json!("80.00"))
        );
        for ledger in ["Input CGST", "Input SGST", "Output CGST", "Output SGST"] {
            assert_eq!(
                desk.row(&["ledger", "list"], "name", ledger)["balance"],
                "0.00",
                "{ledger}"
            );
        }
        desk.refused(
            &[
                "gst",
                "pay",
                "--month",
                "2026-06",
                "--bank",
                "Bank",
                "--challan",
                "78",
            ],
            1,
            "already pays this period",
        );
        // Blocked credit is cost, and given back credit can be taken again.
        let car = run(
            r#"invoice create --kind purchase --party Metro --date 2026-07-02 --line "Soap;qty=1;rate=100" --no-credit"#,
        );
        assert_eq!(
            (&car["total"], &car["taxes"]),
            (&json!("118.00"), &json!([]))
        );
        run(
            r#"invoice create --kind purchase --party Metro --date 2026-07-03 --line "Soap;qty=1;rate=100""#,
        );
        assert_eq!(
            line("2026-07", "(B)(1) Blocked, and reversed for good"),
            pair("9.00", "9.00")
        );
        assert_eq!(line("2026-07", "(C) Net credit"), pair("9.00", "9.00"));
        run("gst reverse-credit --why other --ledger Rent --cgst 9 --sgst 9 --date 2026-07-31");
        assert_eq!(
            line("2026-07", "Credit carried forward"),
            pair("0.00", "0.00")
        );
        run("gst reverse-credit --why reclaimed --ledger Rent --cgst 9 --sgst 9 --date 2026-08-31");
        assert_eq!(
            line("2026-09", "Credit brought forward"),
            pair("9.00", "9.00")
        );
        // Income starts at nothing in the next year.
        let trial = run("report trial-balance --from 2027-04-01 --to 2027-04-30 --detail ledgers");
        assert_eq!(closing(&trial, "Sales"), None, "{trial}");
        assert_eq!(closing(&trial, "Total").as_deref(), Some("0.00"));
        let profit = run("report profit-loss --from 2026-04-01 --to 2027-03-31");
        let made = closing(&trial, "Profit & Loss A/c").unwrap();
        assert!(
            made.starts_with('-') && profit.to_string().contains(&made[1..]),
            "{made} {profit}"
        );
        let ledger = run("report ledger Sales --from 2027-04-01 --to 2027-04-30");
        assert_eq!(ledger["rows"][0]["balance"], "0.00");
    }

    #[test]
    fn payroll_follows_the_law_through_the_year() {
        let desk = Desk::new("law");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run(r#"ledger create Salaries --under "Indirect Expenses""#);
        run(r#"ledger create Payable --under "Current Liabilities""#);
        run(r#"ledger create Dues --under "Current Liabilities""#);
        for (name, kind, used) in [
            ("Basic", "earning", ""),
            ("PF", "deduction", "pf"),
            ("Pension", "employer --liability Dues", "employer-pension"),
            ("EPF", "employer --liability Dues", "employer-pf"),
            ("ESI", "deduction", "esi"),
            ("Tax", "deduction", "income-tax"),
        ] {
            let ledger = if kind == "deduction" {
                "Dues"
            } else {
                "Salaries"
            };
            run(&format!(
                "pay-head create {name} --kind {kind} --ledger {ledger}"
            ));
            if !used.is_empty() {
                run(&format!("pay-head use {name} --for {used}"));
            }
        }
        for code in ["E1", "E2"] {
            run(&format!(
                "employee create {code} --code {code} --payable Payable"
            ));
            run(&format!(
                "employee details {code} --uan 100200300400 --pan abcde1234f"
            ));
        }
        let fund = r#"--line "PF;percent=12;of=Basic;ceiling=legal" --line "Pension;percent=8.33;of=Basic;ceiling=legal" --line "EPF;percent=12;of=Basic;ceiling=legal;less=Pension""#;
        run(&format!(
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=180000" {fund}"#
        ));
        let esi = r#"--line "ESI;percent=0.75;of=gross;only-to=21000;round=up""#;
        run(&format!(
            r#"salary set E2 --from 2026-04-01 --line "Basic;amount=16000" {esi}"#
        ));
        run(&format!(
            r#"salary set E2 --from 2026-11-01 --line "Basic;amount=22500" {esi}"#
        ));
        let file = |month: &str| {
            run(&format!("payroll run {month}"));
            desk.ok(&["payroll", "pf-file", month])["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let october = file("2026-10");
        assert!(
            october.contains("#~#25000#~#25000#~#25000#~#3000#~#2083#~#917#~#"),
            "{october}"
        );
        let september = file("2026-09");
        assert!(
            september.contains("#~#19667#~#19667#~#19667#~#2360#~#1638#~#722#~#"),
            "{september}"
        );
        // Insurance goes on until March on the higher pay, and then stops.
        let insured = |month: &str| {
            run(&format!("payroll run {month} --employee E2"))["salaries"][0]["deductions"].clone()
        };
        assert_eq!(insured("2026-11"), "169.00");
        assert_eq!(insured("2027-04"), "0.00");
        // The months before October are not in the books.
        let tax = desk.ok(&["payroll", "income-tax", "2026-12"]);
        assert!(tax["notes"].to_string().contains("earlier-salary"), "{tax}");
        run("employee earlier-salary E1 --year 2026 --salary 1080000 --tax 100000");
        run("payroll run 2026-11 --employee E1");
        run(
            r#"voucher post --type payment --date 2026-10-14 --debit "Dues=9000" --credit "Bank=9000""#,
        );
        let dues = run("report due-dates --from 2026-09-01 --to 2026-12-20").to_string();
        assert!(
            dues.contains("Pay provident fund") && dues.contains("Overdue"),
            "{dues}"
        );
        let page = run("payroll statement E1 --year 2026 --format html").to_string();
        assert!(page.contains("Paid before or elsewhere"), "{page}");
        let tax = desk.ok(&["payroll", "income-tax", "2026-12"]);
        assert_eq!(tax["rows"][0]["salary_of_the_year"], "2340000.00");
    }

    #[test]
    fn receipts_can_be_entered_out_of_order() {
        let desk = Desk::new("late");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run(r#"ledger create Slow --under "Sundry Debtors" --state Karnataka"#);
        run("item create Rice --unit Nos");
        for day in ["01", "02"] {
            run(&format!(
                r#"invoice create --kind sale --party Slow --date 2026-06-{day} --line "Rice;qty=1;rate=100" --no-gst"#
            ));
        }
        run("party receive --party Slow --bank Bank --amount 130 --oldest --date 2026-06-20");
        // The first bill was open on this day, but it has been paid since.
        run("party receive --party Slow --bank Bank --amount 60 --oldest --date 2026-06-10");
        let open = desk.ok(&["query", "SELECT SUM(amount) AS n FROM invoice_settlements"]);
        assert_eq!(open["rows"][0]["n"], "19000");
        let refused = [
            "party", "receive", "--party", "Slow", "--bank", "Bank", "--amount", "100",
        ];
        let refused = [&refused[..], &["--bill", "1=100", "--date", "2026-06-10"]].concat();
        desk.refused(&refused, 1, "no open bill 1");
    }

    #[test]
    fn mistakes_can_be_deleted_with_what_belongs_to_them() {
        let desk = Desk::new("delete");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let count = |sql: &str| desk.ok(&["query", sql])["rows"][0]["n"].clone();
        let everything = "SELECT (SELECT COUNT(*) FROM vouchers) || ' ' || (SELECT COUNT(*) FROM postings) || ' ' || (SELECT COUNT(*) FROM invoices) || ' ' || (SELECT COUNT(*) FROM invoice_lines) || ' ' || (SELECT COUNT(*) FROM gst_lines) || ' ' || (SELECT COUNT(*) FROM invoice_settlements) || ' ' || (SELECT COUNT(*) FROM warehouse_stock_movements) AS n";
        run(r#"ledger create Slow --under "Sundry Debtors" --state Karnataka"#);
        run("item create Rice --unit Nos");
        let before = count(everything);
        let sale = r#"invoice create --kind sale --party Slow --date 2026-06-01 --line "Rice;qty=2;rate=100" --no-gst"#;
        let invoice = run(sale);
        let voucher = invoice["voucher"].to_string();
        run(r#"invoice update 1 --line "Rice;qty=3;rate=100" --no-gst"#);
        let paid =
            run("party receive --party Slow --bank Bank --amount 100 --oldest --date 2026-06-05");
        desk.refused(
            &["voucher", "delete", &voucher],
            1,
            "Delete the receipt or payment first",
        );
        run(&format!("voucher delete {}", paid["id"]));
        run(&format!("voucher delete {voucher}"));
        assert_eq!(count(everything), before);
        // A cancelled number is not given out again.
        let invoice = run(sale);
        assert_eq!(invoice["number"], "1");
        run(&format!(
            "voucher delete {} --keep-number",
            invoice["voucher"]
        ));
        assert_eq!(count(everything), before);
        let invoice = run(sale);
        assert_eq!(invoice["number"], "2");
        let last = invoice["voucher"].to_string();
        run("company lock --through 2026-06-30 --reason Filed");
        desk.refused(&["voucher", "delete", &last], 1, "locked period");
        let trail = desk.ok(&["audit", "list"]).to_string();
        assert!(trail.contains("Removed"), "{trail}");
        desk.ok(&["audit", "verify"]);
    }

    #[test]
    fn credit_limits_hold_and_vouchers_print() {
        let desk = Desk::new("limits");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run(r#"ledger create Slow --under "Sundry Debtors""#);
        run("ledger terms Slow --credit-days 15 --credit-limit 1000");
        run(r#"ledger create Service --under "Direct Incomes""#);
        let sale = |amount: &str| {
            format!(
                r#"invoice create --kind sale --party Slow --date 2026-06-01 --charge Service={amount} --no-gst"#
            )
        };
        run(&sale("900"));
        let bill = desk.ok(&["invoice", "show", "1"]);
        assert_eq!(bill["due_date"], "2026-06-16", "{bill}");
        let over = words(&sale("200"));
        desk.refused(
            &over.iter().map(String::as_str).collect::<Vec<_>>(),
            1,
            "over the credit limit",
        );
        run(&format!("{} --over-limit", sale("200")));
        let paid =
            run("party receive --party Slow --bank Bank --amount 900 --oldest --date 2026-06-05");
        let id = paid["id"].to_string();
        let page = desk.ok(&["voucher", "print", &id, "--format", "html"]);
        let page = page.as_str().unwrap();
        assert!(
            page.contains("Received with thanks from <b>Slow</b>"),
            "{page}"
        );
        assert!(page.contains("Nine Hundred"), "{page}");
        assert!(page.contains("Against bills"), "{page}");
    }

    #[test]
    fn reverse_charge_tax_is_posted_once() {
        let desk = Desk::new("reverse");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for name in ["Input CGST", "Input SGST", "Output CGST", "Output SGST"] {
            let head = if name.ends_with("CGST") {
                "CGST"
            } else {
                "SGST/UTGST"
            };
            run(&format!(
                r#"ledger create "{name}" --under "Duties & Taxes" --tax-head {head}"#
            ));
        }
        run(r#"company update --state Karnataka"#);
        run(r#"ledger create Lawyer --under "Sundry Creditors" --state Karnataka"#);
        run(r#"ledger create "Legal fees" --under "Indirect Expenses" --gst-rate 18 --hsn 9982"#);
        run(
            r#"invoice create --kind purchase --party Lawyer --number L1 --date 2026-06-03 --charge "Legal fees=1000" --reverse-charge"#,
        );
        let due = || desk.ok(&["gst", "reverse-charge", "--month", "2026-06"]);
        assert_eq!(due()["rows"][0]["cgst"], "90.00");
        run("gst post-reverse-charge --month 2026-06");
        assert_eq!(due()["rows"], json!([]));
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Output SGST")["balance"],
            "-90.00"
        );
        desk.refused(
            &["gst", "post-reverse-charge", "--month", "2026-06"],
            1,
            "is posted",
        );
        // A smaller bill takes the difference back.
        run(r#"invoice update L1 --charge "Legal fees=500" --reverse-charge"#);
        assert_eq!(due()["rows"][0]["cgst"], "-45.00");
        run("gst post-reverse-charge --month 2026-06");
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Input CGST")["balance"],
            "45.00"
        );
        // So does a return, whose voucher holds no tax of its own.
        run(r#"invoice return L1 --reduce "Legal fees=200" --date 2026-06-20 --reason less"#);
        assert_eq!(due()["rows"][0]["cgst"], "-18.00", "{}", due());
        run("gst post-reverse-charge --month 2026-06");
        assert_eq!(due()["rows"], json!([]));
        for (name, balance) in [("Input CGST", "27.00"), ("Output SGST", "-27.00")] {
            assert_eq!(
                desk.row(&["ledger", "list"], "name", name)["balance"],
                balance
            );
        }
    }

    #[test]
    fn a_lock_holds_the_type_a_voucher_had() {
        let desk = Desk::new("typelock");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                "locked",
            );
        };
        run("voucher-type save Retail --base sales");
        let paid =
            run("voucher post --type payment --date 2026-05-10 --debit Rent=5 --credit Bank=5")
                ["id"]
                .to_string();
        let sold =
            run("voucher post --type Retail --date 2026-05-10 --debit Asha=5 --credit Sales=5")
                ["id"]
                .to_string();
        run("company lock --type payment --through 2026-06-30 --reason Closed");
        run("company lock --type Retail --through 2026-06-30 --reason Closed");
        no(&format!("voucher update {paid} --type journal"));
        no(&format!(
            "voucher update {paid} --type journal --date 2026-07-10"
        ));
        no(&format!("voucher update {sold} --type sales"));
        no(&format!("voucher delete {sold}"));
        no(&format!("voucher delete {paid}"));
        // Nothing stands in the way of other vouchers, or once it is lifted.
        let other =
            run("voucher post --type journal --date 2026-05-10 --debit Rent=5 --credit Sales=5")
                ["id"]
                .to_string();
        run(&format!("voucher update {other} --narration Shop"));
        run("company lock --type payment --reason Reopened");
        run(&format!("voucher update {paid} --type journal"));
    }

    #[test]
    fn a_changed_voucher_keeps_its_bills_right() {
        let desk = Desk::new("billedit");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                "names bills",
            );
        };
        run(
            r#"voucher post --type journal --date 2026-05-01 --debit Asha=100 --credit Sales=100 --bill "Asha; name=OB1; kind=new""#,
        );
        run(
            r#"voucher post --type journal --date 2026-05-01 --debit Asha=50 --credit Sales=50 --bill "Asha; name=OB2; kind=new""#,
        );
        let got = run(r#"voucher post --type receipt --date 2026-05-02 --debit Bank=100 --credit Asha=100 --bill "Asha; name=OB1""#)["id"].to_string();
        let open = || run("report outstanding --as-of 2026-05-31").to_string();
        assert!(!open().contains("OB1"), "{}", open());
        // The one bill it settles follows the smaller amount.
        run(&format!(
            "voucher update {got} --debit Bank=40 --credit Asha=40"
        ));
        assert!(
            open().contains("60.00") && open().contains("OB1"),
            "{}",
            open()
        );
        run(&format!("voucher update {got} --narration Cheque"));
        assert!(
            open().contains("60.00") && open().contains("OB1"),
            "{}",
            open()
        );
        no(&format!(
            "voucher update {got} --debit Bank=40 --credit Metro=40"
        ));
        no(&format!(
            "voucher update {got} --debit Asha=40 --credit Bank=40 --type payment"
        ));
        let both = run(r#"voucher post --type receipt --date 2026-05-03 --debit Bank=80 --credit Asha=80 --bill "Asha; name=OB1; amount=30" --bill "Asha; name=OB2; amount=50""#)["id"].to_string();
        no(&format!(
            "voucher update {both} --debit Bank=70 --credit Asha=70"
        ));
        // More money than the bills is on account.
        run(&format!(
            "voucher update {both} --debit Bank=90 --credit Asha=90"
        ));
        assert!(open().contains("30.00"), "{}", open());
    }

    #[test]
    fn openings_from_tally_reach_ledgers_that_exist() {
        let desk = Desk::new("openings-exist");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger create Till --under Cash-in-Hand");
        run(r#"ledger create Dev --under "Sundry Debtors" --opening 700"#);
        run("item create Lamp --unit Nos");
        run("item create Fan --unit Nos");
        run("item adjust Fan --qty 3 --reason Found --date 2026-04-01");
        let ledger = |name: &str, parent: &str, opening: &str| {
            format!("<LEDGER NAME=\"{name}\"><PARENT>{parent}</PARENT><OPENINGBALANCE>{opening}</OPENINGBALANCE></LEDGER>")
        };
        let item = |name: &str| {
            format!("<STOCKITEM NAME=\"{name}\"><BASEUNITS>Nos</BASEUNITS><OPENINGBALANCE> 10 Nos</OPENINGBALANCE><OPENINGVALUE>-500.00</OPENINGVALUE></STOCKITEM>")
        };
        let path = std::env::temp_dir().join(format!("openings-{}.xml", std::process::id()));
        std::fs::write(
            &path,
            format!(
                "<ENVELOPE><TALLYMESSAGE>{}{}{}{}</TALLYMESSAGE></ENVELOPE>",
                ledger("Till", "Cash-in-Hand", "-1000.00"),
                ledger("Dev", "Sundry Debtors", "-500.00"),
                item("Lamp"),
                item("Fan")
            ),
        )
        .unwrap();
        let file = path.display().to_string();
        for _ in 0..2 {
            desk.ok(&[
                "tally",
                "migrate",
                "--file",
                &file,
                "--into",
                "Traders",
                "--books-from",
                "2026-04-01",
            ]);
            let balance = |name| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
            assert_eq!(
                (balance("Till"), balance("Dev")),
                (json!("1000.00"), json!("700.00"))
            );
            let stock = run("report stock --from 2026-04-01 --to 2026-05-31");
            let rows = stock["rows"].as_array().unwrap();
            let lamp = rows.iter().find(|row| row["item"] == "Lamp").unwrap();
            assert_eq!(lamp["closing_value"], "500.00", "{stock}");
            let told = run("tally exceptions").to_string();
            assert!(
                told.contains("Opening of Dev") && told.contains("Opening of Fan"),
                "{told}"
            );
            assert!(
                !told.contains("Opening of Till") && !told.contains("Opening of Lamp"),
                "{told}"
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_settled_invoice_can_still_be_corrected() {
        let desk = Desk::new("correct");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str, reason: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                reason,
            );
        };
        run(
            r#"invoice create --kind sale --party Asha --number A1 --date 2026-05-05 --line "Bolt; qty=2; rate=100" --supplier-number X9"#,
        );
        run("invoice settle A1 --bank Bank --amount 150 --date 2026-05-06");
        no(
            r#"invoice update A1 --line "Bolt; qty=1; rate=100""#,
            "less than the 150.00",
        );
        no("invoice update A1 --date 2026-05-07", "first settled");
        no(
            "invoice update A1 --party Metro",
            "with receipts or payments cannot be changed",
        );
        let changed = run(
            r#"invoice update A1 --line "Bolt; qty=3; rate=100" --charge Rent=-20 --number A2"#,
        );
        assert_eq!(changed["total"], "280.00");
        run("invoice update A2 --narration Checked");
        let shown = run("invoice show A2");
        assert_eq!(shown["outstanding"], "130.00");
        assert_eq!(shown["supplier_number"], "X9");
        let stock = desk.row(&["item", "list"], "name", "Bolt");
        assert_eq!(stock["quantity"], "97");
    }

    #[test]
    fn a_month_of_trading_reaches_the_statements() {
        let desk = Desk::new("month");
        desk.traders();
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "purchase",
            "--party",
            "Metro",
            "--date",
            "2026-04-05",
            "--line",
            "Bolt; qty=100; rate=12",
        ]);
        let sale = desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "asha",
            "--date",
            "2026-04-10",
            "--number",
            "INV-009",
            "--line",
            "Bolt; qty=50; rate=20; discount=10%",
        ]);
        assert_eq!(sale["total"], "900.00");
        desk.ok(&[
            "invoice",
            "settle",
            "INV-009",
            "--bank",
            "Bank",
            "--amount",
            "400",
            "--date",
            "2026-04-20",
        ]);
        let rent = desk.ok(&[
            "voucher",
            "post",
            "--type",
            "payment",
            "--date",
            "2026-04-30",
            "--debit",
            "Rent=250",
            "--credit",
            "Bank=250",
        ]);
        let april = ["--from", "2026-04-01", "--to", "2026-04-30"];
        let profit = |name| {
            desk.row(
                &[&["report", "profit-loss"][..], &april].concat(),
                "particulars",
                name,
            )
        };
        // 150 left at an average of 11.00.
        assert_eq!(profit("Closing stock")["amount"], "1650.00");
        assert_eq!(profit("Gross profit")["amount"], "350.00");
        assert_eq!(profit("Net profit")["amount"], "100.00");
        let sheet = |name| {
            desk.row(
                &["report", "balance-sheet", "--as-of", "2026-04-30"],
                "particulars",
                name,
            )
        };
        assert_eq!(sheet("Assets"), {
            let mut funds = sheet("Liabilities");
            funds["particulars"] = json!("Assets");
            funds
        });
        assert_eq!(sheet("Assets")["amount"], "3300.00");
        // The next year brings the profit forward.
        let next = |name| {
            desk.row(
                &["report", "balance-sheet", "--as-of", "2027-04-30"],
                "particulars",
                name,
            )
        };
        assert_eq!(next("Earlier years")["amount"], "100.00");
        assert_eq!(next("Current year")["amount"], "0.00");
        let stock = desk.row(&[&["report", "stock"][..], &april].concat(), "item", "Bolt");
        assert_eq!(
            (
                &stock["opening"],
                &stock["inward"],
                &stock["outward"],
                &stock["closing"]
            ),
            (&json!("100"), &json!("100"), &json!("50"), &json!("150"))
        );
        let due = desk.row(
            &["report", "outstanding", "--as-of", "2026-04-30"],
            "party",
            "Asha",
        );
        assert_eq!(
            (&due["bill"], &due["receivable"]),
            (&json!("INV-009"), &json!("500.00"))
        );
        let id = rent["id"].to_string();
        desk.ok(&[
            "voucher",
            "reverse",
            &id,
            "--reason",
            "Entered twice",
            "--date",
            "2026-04-30",
        ]);
        assert_eq!(profit("Net profit")["amount"], "350.00");
    }

    #[test]
    fn mistakes_change_nothing_and_explain_themselves() {
        let desk = Desk::new("mistakes");
        desk.refused(&["ledger", "list"], 1, "company create");
        desk.traders();
        desk.refused(
            &["ledger", "create", "Rent", "--under", "Indirect Expenses"],
            1,
            "already exists",
        );
        desk.refused(
            &[
                "voucher", "post", "--type", "payment", "--debit", "Rnt=5", "--credit", "Bank=5",
            ],
            1,
            "Did you mean Rent?",
        );
        desk.refused(
            &[
                "voucher", "post", "--type", "payment", "--debit", "Rent=5", "--credit", "Bank=4",
            ],
            1,
            "differ by 1.00",
        );
        desk.refused(
            &["voucher", "post", "--type", "gift"],
            1,
            "Standard types are",
        );
        desk.refused(
            &["voucher", "post", "--typ", "payment"],
            2,
            "no option --typ",
        );
        desk.refused(&["voucher", "post"], 2, "--type is required");
        desk.refused(&["query", "DELETE FROM vouchers"], 1, "read data");
        desk.refused(&["ledger", "list", "--as-of", "2026-02-30"], 2, "--as-of");
        desk.refused(
            &[
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                "Asha",
                "--line",
                "Bolt; qty=1; rat=5",
            ],
            1,
            "Unknown detail \"rat\"",
        );
        let count =
            || desk.ok(&["query", "SELECT COUNT(*) AS n FROM vouchers"])["rows"][0]["n"].clone();
        let before = count();
        let tried = desk.ok(&[
            "voucher",
            "post",
            "--dry-run",
            "--type",
            "payment",
            "--debit",
            "Rent=5",
            "--credit",
            "Bank=5",
        ]);
        assert_eq!(tried["dry_run"], true);
        assert_eq!(count(), before);
        let path = desk.0.with_extension("jsonl");
        let entry = |ledger: &str| json!({"command": "voucher post", "args": {"type": "payment", "debit": [format!("{ledger}=5")], "credit": "Bank=5"}});
        std::fs::write(&path, format!("{}\n{}\n", entry("Rent"), entry("Tea"))).unwrap();
        desk.refused(
            &["batch", &path.display().to_string()],
            1,
            "Entry 2: There is no ledger named \"Tea\"",
        );
        assert_eq!(count(), before);
        std::fs::write(&path, json!([entry("Rent"), entry("Rent")]).to_string()).unwrap();
        assert_eq!(
            desk.ok(&["batch", &path.display().to_string()])["results"][1]["number"],
            "2"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tally_exports_migrate_with_every_balance_checked() {
        let desk = Desk::new("tally");
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tally");
        let mut args = vec![
            "tally".to_owned(),
            "migrate".into(),
            "--name".into(),
            "Copied".into(),
            "--books-from".into(),
            "2026-04-01".into(),
        ];
        for name in [
            "companies",
            "all_masters",
            "voucher_register",
            "ledger_closings",
            "stock_closings",
        ] {
            args.extend([
                "--file".into(),
                folder.join(format!("{name}.xml")).display().to_string(),
            ]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = desk.ok(&args);
        assert_eq!(
            (&result["refused"], &result["balances_different"]),
            (&json!(0), &json!(0))
        );
        assert_eq!(result["balances_checked"], 20);
        // Tally's trial balance for the same company.
        let sheet = |name| {
            desk.row(
                &["report", "balance-sheet", "--as-of", "2026-12-24"],
                "particulars",
                name,
            )["amount"]
                .clone()
        };
        assert_eq!(sheet("Current Assets"), "541747.00");
        assert_eq!(sheet("Closing stock"), "10900.00");
        assert_eq!(sheet("Difference in opening balances"), "-15000.00");
    }

    fn gst_company(name: &str) -> Desk {
        let desk = Desk::new(name);
        for command in [
            &["company", "create", "GST Co"][..],
            &[
                "company",
                "update",
                "--state",
                "Karnataka",
                "--gstin",
                "29AAGCB7383J1Z4",
                "--registration",
                "Regular",
                "--year-start",
                "2026-04-01",
                "--books-start",
                "2026-04-01",
                "--address",
                "12 MG Road, Bengaluru",
                "--pincode",
                "560038",
            ],
            &["ledger", "create", "Sales", "--under", "Sales Accounts"],
            &[
                "ledger",
                "create",
                "Purchases",
                "--under",
                "Purchase Accounts",
            ],
            &[
                "ledger",
                "create",
                "Mumbai Co",
                "--under",
                "Sundry Debtors",
                "--state",
                "Maharashtra",
                "--gstin",
                "27AAPFU0939F1ZV",
                "--registration",
                "Regular",
                "--address",
                "5 Hill Road, Mumbai",
                "--pincode",
                "400050",
            ],
            &[
                "ledger",
                "create",
                "Local",
                "--under",
                "Sundry Debtors",
                "--state",
                "Karnataka",
            ],
            &[
                "ledger",
                "create",
                "Chennai",
                "--under",
                "Sundry Debtors",
                "--state",
                "Tamil Nadu",
            ],
            &[
                "ledger",
                "create",
                "Supplier",
                "--under",
                "Sundry Creditors",
                "--state",
                "Maharashtra",
                "--gstin",
                "27AAPFU0939F1ZV",
                "--registration",
                "Regular",
            ],
            &[
                "ledger",
                "create",
                "Transport",
                "--under",
                "Sundry Creditors",
                "--state",
                "Karnataka",
            ],
            &[
                "ledger",
                "create",
                "Output CGST",
                "--under",
                "Duties & Taxes",
                "--tax-head",
                "CGST",
            ],
            &[
                "ledger",
                "create",
                "Input CGST",
                "--under",
                "Duties & Taxes",
                "--tax-head",
                "CGST",
            ],
            &["ledger", "create", "SGST", "--under", "Duties & Taxes"],
            &["ledger", "create", "IGST", "--under", "Duties & Taxes"],
            &[
                "ledger",
                "create",
                "Freight",
                "--under",
                "Direct Expenses",
                "--hsn",
                "996511",
                "--gst-rate",
                "5",
            ],
            &[
                "ledger",
                "create",
                "Round off",
                "--under",
                "Indirect Expenses",
            ],
            &["unit", "create", "Nos"],
            &[
                "item",
                "create",
                "Lamp",
                "--unit",
                "Nos",
                "--hsn",
                "940540",
                "--gst-rate",
                "18",
                "--opening-qty",
                "100",
                "--opening-value",
                "100000",
            ],
            &[
                "item",
                "create",
                "Rice",
                "--unit",
                "Nos",
                "--hsn",
                "1006",
                "--taxability",
                "Exempt",
                "--opening-qty",
                "100",
                "--opening-value",
                "4000",
            ],
        ] {
            desk.ok(command);
        }
        desk
    }

    #[test]
    fn gst_is_worked_out_and_returned() {
        let desk = gst_company("gst");
        let sale = |party: &str, number: &str, line: &str| {
            desk.ok(&[
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                party,
                "--date",
                "2026-06-05",
                "--number",
                number,
                "--line",
                line,
                "--round-off",
                "Round off",
            ])
        };
        let first = sale("Mumbai Co", "S1", "Lamp; qty=5; rate=1500.55");
        assert_eq!(
            first["taxes"],
            json!([{"ledger": "IGST", "amount": "1350.50"}])
        );
        assert_eq!(first["total"], "8853.00");
        let local = desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "Local",
            "--date",
            "2026-06-06",
            "--number",
            "S2",
            "--line",
            "Lamp; qty=1; rate=1500",
            "--line",
            "Rice; qty=2; rate=60",
        ]);
        assert_eq!(
            local["taxes"],
            json!([{"ledger": "Output CGST", "amount": "135.00"}, {"ledger": "SGST", "amount": "135.00"}])
        );
        sale("Chennai", "S3", "Lamp; qty=70; rate=1500");
        sale("Chennai", "S4", "Lamp; qty=1; rate=1500");
        desk.ok(&[
            "invoice",
            "reverse",
            "S1",
            "--reason",
            "Cancelled",
            "--date",
            "2026-06-20",
            "--number",
            "CN1",
        ]);
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "purchase",
            "--party",
            "Supplier",
            "--date",
            "2026-06-02",
            "--number",
            "P1",
            "--supplier-number",
            "S/0042",
            "--line",
            "Lamp; qty=10; rate=1000",
        ]);
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "purchase",
            "--party",
            "Transport",
            "--date",
            "2026-06-03",
            "--number",
            "P2",
            "--ledger",
            "Purchases",
            "--charge",
            "Freight=2000",
            "--reverse-charge",
        ]);

        let file = desk.ok(&["gst", "gstr1-file", "--month", "2026-06"]);
        assert_eq!(file["fp"], "062026");
        assert_eq!(
            file["b2b"][0]["inv"][0]["itms"][0]["itm_det"],
            json!({"txval": 7502.75, "rt": 18, "iamt": 1350.5, "csamt": 0.0})
        );
        assert_eq!(file["b2cl"][0]["inv"][0]["inum"], "S3");
        assert_eq!(file["b2cs"].as_array().unwrap().len(), 2);
        assert_eq!(file["cdnr"][0]["nt"][0]["nt_num"], "CN1");
        assert_eq!(file["nil"]["inv"][0]["expt_amt"], 120.0);
        // The invoice and its credit note cancel out in the HSN summary.
        assert_eq!(file["hsn"]["hsn_b2b"], Value::Null);
        assert_eq!(file["hsn"]["hsn_b2c"][1]["qty"], 72.0);
        assert_eq!(file["doc_issue"]["doc_det"][0]["docs"][0]["totnum"], 4);

        let summary = |name: &str| {
            desk.row(
                &["gst", "gstr3b", "--month", "2026-06"],
                "particulars",
                name,
            )
        };
        assert_eq!(
            summary("(a) Taxable, other than zero rated and nil rated")["igst"],
            "19170.00"
        );
        assert_eq!(
            summary("(d) Inward, liable to reverse charge")["cgst"],
            "50.00"
        );
        assert_eq!(summary("(A)(5) All other credit")["igst"], "1800.00");
        assert_eq!(summary("Paid in cash")["igst"], "17370.00");
        // The return agrees with the ledgers.
        assert_eq!(
            desk.row(
                &["report", "trial-balance", "--to", "2026-06-30"],
                "particulars",
                "IGST"
            )["closing"],
            "-17370.00"
        );
        assert_eq!(
            desk.ok(&["gst", "check", "--month", "2026-06"])["rows"],
            json!([])
        );

        let theirs = json!({"data": {"gstin": "29AAGCB7383J1Z4", "docdata": {"b2b": [{"ctin": "27AAPFU0939F1ZV", "trdnm": "Supplier Ltd", "inv": [
            {"inum": "s-42", "dt": "02-06-2026", "rev": "N", "itcavl": "Y", "txval": 10000, "igst": 1800, "cgst": 0, "sgst": 0, "cess": 0},
            {"inum": "S-43", "dt": "09-06-2026", "rev": "N", "itcavl": "Y", "txval": 500, "igst": 90, "cgst": 0, "sgst": 0, "cess": 0}]}]}}});
        let path = desk.0.with_extension("json");
        std::fs::write(&path, theirs.to_string()).unwrap();
        let matched = desk.ok(&[
            "gst",
            "match",
            &path.display().to_string(),
            "--month",
            "2026-06",
        ]);
        assert_eq!(matched["rows"][0]["result"], "Not in the books");
        assert_eq!(
            (&matched["rows"][1]["result"], &matched["rows"][1]["number"]),
            (&json!("Matched"), &json!("s-42"))
        );
        // The Invoice Management System.
        let doc = |number: &str, taxable: i64, tax: i64, blocked: &str| {
            json!({"stin": "27AAPFU0939F1ZV", "inum": number, "idt": "02-06-2026", "inv_typ": "R", "srcform": "R1",
                "rtnprd": "062026", "action": "N", "pos": "29", "val": taxable + tax, "txval": taxable, "iamt": tax,
                "camt": 0, "samt": 0, "cess": 0, "ispendactblocked": blocked, "srcfilstatus": "Filed", "hash": "x"})
        };
        let credit = json!({"stin": "27AAPFU0939F1ZV", "nt_num": "CR-9", "nt_dt": "12-06-2026", "inv_typ": "R", "srcform": "R1",
            "rtnprd": "062026", "action": "N", "pos": "29", "val": 118, "txval": 100, "iamt": 18, "camt": 0, "samt": 0, "cess": 0, "ispendactblocked": "N"});
        let load = |last: Value| {
            let theirs = json!({"data": {"rtin": "29AAGCB7383J1Z4", "b2b": [
                doc("s-42", 10000, 1800, "N"), last], "b2bcn": [credit.clone()]}});
            std::fs::write(&path, theirs.to_string()).unwrap();
            desk.ok(&["gst", "ims-load", &path.display().to_string()])
        };
        assert_eq!(load(doc("S-43", 500, 90, "Y"))["documents"], 3);
        let list = desk.ok(&["gst", "ims"]);
        let id = |number: &str| desk.row(&["gst", "ims"], "number", number)["id"].to_string();
        assert_eq!(list["rows"][0]["result"], "Matched", "{list}");
        assert_eq!(list["rows"][1]["result"], "Not in the books");
        assert_eq!(list["rows"][2]["kind"], "Credit note");
        desk.refused(&["gst", "ims-file"], 1, "no answers");
        assert_eq!(
            desk.ok(&["gst", "ims-answer", "--matched", "--action", "accept"])["answered"],
            1
        );
        let (bill, note) = (id("S-43"), id("CR-9"));
        desk.refused(
            &["gst", "ims-answer", &bill, "--action", "reject"],
            1,
            "Say why",
        );
        desk.refused(
            &[
                "gst",
                "ims-answer",
                &bill,
                "--action",
                "pending",
                "--remark",
                "Goods not here",
            ],
            1,
            "kept pending",
        );
        desk.ok(&[
            "gst",
            "ims-answer",
            &bill,
            "--action",
            "reject",
            "--remark",
            "Not ours",
        ]);
        desk.refused(
            &[
                "gst",
                "ims-answer",
                &note,
                "--action",
                "accept",
                "--igst",
                "20",
            ],
            1,
            "more than the tax",
        );
        desk.ok(&[
            "gst",
            "ims-answer",
            &note,
            "--action",
            "accept",
            "--igst",
            "10.50",
        ]);
        let file = desk.ok(&["gst", "ims-file"]);
        assert_eq!(
            (&file["rtin"], &file["reqtyp"]),
            (&json!("29AAGCB7383J1Z4"), &json!("SAVE"))
        );
        let sent = &file["invdata"]["b2b"];
        assert_eq!(
            (&sent[0]["action"], &sent[0]["prev_status"]),
            (&json!("A"), &json!("N"))
        );
        assert_eq!(
            (&sent[1]["action"], &sent[1]["remarks"]),
            (&json!("R"), &json!("Not ours"))
        );
        assert_eq!(sent[0]["hash"], Value::Null);
        let sent = &file["invdata"]["b2bcn"][0];
        assert_eq!(
            (&sent["itcRedReq"], &sent["declIgst"]),
            (&json!("Y"), &json!(10.5))
        );
        // A new list keeps the answers, but not for a bill that was changed.
        assert_eq!(load(doc("S-43", 600, 108, "Y"))["answers_dropped"], 1);
        let open = desk.ok(&["gst", "ims", "--show", "open"]);
        assert_eq!(open["rows"].as_array().unwrap().len(), 1, "{open}");
        assert_eq!(open["rows"][0]["number"], "S-43");
        let missing = desk.ok(&["gst", "ims", "--missing", "--month", "2026-06"]);
        assert!(
            missing["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["number"] != "S-42"),
            "{missing}"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn portal_files_need_complete_details() {
        let desk = gst_company("portal");
        for (party, number) in [("Mumbai Co", "A1"), ("Local", "A2")] {
            desk.ok(&[
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                party,
                "--date",
                "2026-06-05",
                "--number",
                number,
                "--line",
                "Lamp; qty=2; rate=1000",
            ]);
        }
        let file = desk.ok(&["gst", "einvoice", "A1"]);
        assert_eq!(file[0]["ValDtls"]["TotInvVal"], 2360.0);
        assert_eq!(file[0]["BuyerDtls"]["Pos"], "27");
        desk.refused(&["gst", "einvoice", "A2"], 1, "consumers are not reported");
        desk.refused(
            &["gst", "eway", "A1", "--distance", "980"],
            1,
            "vehicle number",
        );
        let bill = desk.ok(&[
            "gst",
            "eway",
            "A1",
            "--distance",
            "980",
            "--vehicle",
            "KA 01 AB 1234",
        ]);
        assert_eq!(bill["billLists"][0]["vehicleNo"], "KA01AB1234");
        desk.refused(&["gst", "record", "A1", "--irn", "123"], 1, "64 characters");
        desk.ok(&[
            "gst",
            "record",
            "A1",
            "--irn",
            &"ab12".repeat(16),
            "--qr",
            "signed text",
        ]);
        desk.refused(&["gst", "einvoice", "A1"], 1, "already has an IRN");
        let outcome = run(&[
            "--database".into(),
            desk.0.display().to_string(),
            "invoice".into(),
            "print".into(),
            "A1".into(),
            "--format".into(),
            "html".into(),
        ]);
        let page = String::from_utf8(outcome.stdout).unwrap();
        for text in [
            "Tax Invoice",
            "Rupees Two Thousand Three Hundred Sixty Only",
            "<svg",
            "27AAPFU0939F1ZV",
        ] {
            assert!(page.contains(text), "{text}");
        }
        // Without a rate the invoice still saves, and the check says so.
        desk.ok(&[
            "item",
            "create",
            "Plain",
            "--unit",
            "Nos",
            "--opening-qty",
            "5",
            "--opening-value",
            "50",
        ]);
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "Local",
            "--date",
            "2026-06-07",
            "--number",
            "A 3",
            "--line",
            "Plain; qty=1; rate=10",
        ]);
        let problems = desk.ok(&["gst", "check", "--month", "2026-06"]);
        assert_eq!(problems["rows"].as_array().unwrap().len(), 2, "{problems}");
        desk.refused(
            &[
                "item",
                "create",
                "Odd",
                "--unit",
                "Nos",
                "--hsn",
                "12",
                "--gst-rate",
                "200",
            ],
            1,
            "out of range",
        );
        assert_eq!(
            desk.ok(&[
                "query",
                "SELECT COUNT(*) AS n FROM stock_items WHERE name = 'Odd'"
            ])["rows"][0]["n"],
            "0"
        );
    }

    /// Words split at spaces, with quotes around names that have them.
    fn words(line: &str) -> Vec<String> {
        line.split('"')
            .enumerate()
            .flat_map(|(at, part)| match at % 2 {
                1 => vec![part.to_owned()],
                _ => part.split_whitespace().map(str::to_owned).collect(),
            })
            .collect()
    }

    #[test]
    fn orders_notes_and_returns_keep_their_tax() {
        let desk = gst_company("orders");
        let say = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        say("quotation create --kind sale --party \"Mumbai Co\" --number Q1 --date 2026-07-01 --line \"Lamp; qty=4; rate=1500\"");
        say("quotation accept Q1 --number SO1 --date 2026-07-02");
        say("note create --kind sale --order SO1 --number DN1 --date 2026-07-03 --line \"Lamp; qty=3\"");
        let first = say("note invoice DN1 --number S10 --date 2026-07-04");
        assert_eq!(
            first["taxes"],
            json!([{"ledger": "IGST", "amount": "810.00"}])
        );
        // Only what the note left open.
        let second = say("order invoice SO1 --number S11 --date 2026-07-05");
        assert_eq!(second["total"], "1770.00");
        assert_eq!(
            desk.row(&["order", "list"], "number", "SO1")["status"],
            "Fulfilled"
        );
        let goods = say("invoice return S10 --number CN1 --date 2026-07-08 --reason Broken --line \"Lamp; qty=1\"");
        assert_eq!(goods["amount"], "1770.00");
        let price = say("invoice return S11 --number CN2 --date 2026-07-08 --reason Discount --reduce Sales=100");
        assert_eq!(price["amount"], "118.00");
        let hsn = desk.row(
            &["gst", "gstr1", "--month", "2026-07", "--show", "hsn"],
            "hsn",
            "940540",
        );
        // The price cut does not bring goods back.
        assert_eq!(
            (&hsn["quantity"], &hsn["taxable_value"], &hsn["igst"]),
            (&json!("3"), &json!("4400.00"), &json!("792.00"))
        );
        let left: Vec<String> = words("invoice return S10 --number CN3 --date 2026-07-09 --reason Broken --line \"Lamp; qty=3\"");
        desk.refused(
            &left.iter().map(String::as_str).collect::<Vec<_>>(),
            1,
            "Only part of Lamp",
        );
    }

    #[test]
    fn an_office_month_from_statement_to_salary() {
        let desk = Desk::new("office");
        desk.traders();
        let say = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "ledger create Charges --under \"Indirect Expenses\"",
            "ledger create Salaries --under \"Indirect Expenses\"",
            "ledger create \"Salary payable\" --under \"Current Liabilities\"",
            "ledger create \"PF payable\" --under \"Current Liabilities\"",
            "voucher post --type payment --date 2026-04-06 --debit Rent=250 --credit Bank=250 --narration Landlord",
            "voucher post --type payment --date 2026-04-07 --debit Rent=100 --credit Bank=100",
            "voucher post --type payment --date 2026-04-07 --debit Rent=100 --credit Bank=100",
        ] {
            say(line);
        }
        let path = desk.0.with_extension("csv");
        std::fs::write(
            &path,
            "Some Bank\n\nDate,Narration,Withdrawal Amt.,Deposit Amt.,Balance\n08/04/26,LANDLORD NEFT,250.00,,750\n08/04/26,CHQ,100.00,,650\n09/04/26,SMS CHARGES,17.70,,632.30\n",
        )
        .unwrap();
        let file = path.display().to_string();
        let import = || desk.ok(&["bank", "import", "Bank", "--file", &file]);
        let first = import();
        // Two payments of 100 fit equally well, so neither is chosen.
        assert_eq!(
            (&first["added"], &first["matched"]),
            (&json!(3), &json!(1)),
            "{first}"
        );
        assert_eq!(
            first["unmatched"][0]["possible_vouchers"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(import()["already_there"], 3);
        std::fs::remove_file(&path).unwrap();
        let line = first["unmatched"][1]["statement"].to_string();
        desk.ok(&[
            "bank",
            "enter",
            "Bank",
            "--statement",
            &line,
            "--ledger",
            "Charges",
        ]);
        let bank = |name| {
            desk.row(
                &["bank", "reconcile", "Bank", "--as-of", "2026-04-30"],
                "particulars",
                name,
            )["amount"]
                .clone()
        };
        assert_eq!(bank("Balance in the books"), "532.30");
        assert_eq!(bank("Balance at the bank"), "732.30");
        for line in [
            "employee create Ravi --code E1 --payable \"Salary payable\"",
            "pay-head create Basic --kind earning --ledger Salaries",
            "pay-head create PF --kind deduction --ledger \"PF payable\"",
            "payroll post --employee E1 --from 2026-04-01 --to 2026-04-30 --pay Basic=500 --pay PF=60",
            "payroll pay 1 --bank Bank --date 2026-04-30",
            "centre create Shop",
            "budget create Plan --from 2026-04-01 --to 2026-04-30 --target Rent=400",
            "recurring create Provision --first 2026-01-31 --debit Rent=10 --credit \"Salary payable=10\"",
        ] {
            say(line);
        }
        let rent = desk.ok(&[
            "query",
            "SELECT MIN(id) AS id FROM vouchers WHERE narration = 'Landlord'",
        ]);
        let rent = rent["rows"][0]["id"].as_str().unwrap().to_owned();
        desk.ok(&[
            "centre", "allocate", &rent, "--ledger", "Rent", "--share", "Shop=250",
        ]);
        let salary = desk.row(&["payroll", "list"], "employee", "Ravi");
        assert_eq!(
            (&salary["net"], &salary["owed"]),
            (&json!("440.00"), &json!("0.00"))
        );
        assert_eq!(
            desk.row(&["centre", "report"], "cost_centre", "Shop")["expenses"],
            "250.00"
        );
        assert_eq!(
            desk.row(&["budget", "report"], "ledger", "Rent")["better_or_worse"],
            "-50.00"
        );
        // The last day of every month, whatever its length.
        let posted = say("recurring post --through 2026-04-30");
        let days: Vec<_> = posted["posted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["date"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            days,
            ["2026-01-31", "2026-02-28", "2026-03-31", "2026-04-30"]
        );
        say("company lock --through 2026-04-30 --reason Filed");
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "payment",
                "--date",
                "2026-04-30",
                "--debit",
                "Rent=5",
                "--credit",
                "Bank=5",
            ],
            1,
            "",
        );
    }

    #[test]
    fn stock_is_made_and_counted() {
        let desk = Desk::new("making");
        desk.traders();
        for line in [
            "item create Frame --unit Nos",
            "recipe create Frame --item Frame --component Bolt=4",
            "recipe make Frame --qty 5 --number M1 --date 2026-04-10 --cost 200",
            "price set Frame --price 75 --date 2026-04-10",
            "item reorder Bolt --level 90 --quantity 50",
        ] {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>());
        }
        let count = desk.ok(&[
            "stock",
            "count",
            "--line",
            "Bolt=78",
            "--number",
            "C1",
            "--date",
            "2026-04-30",
        ]);
        assert_eq!(count["lines"][0]["books"], "80.000");
        assert_eq!(count["lines"][0]["difference"], "-2.000");
        let stock = |name| {
            desk.row(
                &[
                    "report",
                    "stock",
                    "--from",
                    "2026-04-01",
                    "--to",
                    "2026-04-30",
                ],
                "item",
                name,
            )["closing"]
                .clone()
        };
        assert_eq!((stock("Frame"), stock("Bolt")), (json!("5"), json!("78")));
        assert_eq!(
            desk.row(&["price", "list"], "item", "Frame")["price"],
            "75.00"
        );
    }

    #[test]
    fn job_work_moves_material_and_carries_its_cost() {
        let desk = Desk::new("job");
        desk.traders();
        let split = |line: &str| words(line);
        let run = |line: &str| {
            let words = split(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let refused = |line: &str, says: &str| {
            let words = split(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                says,
            );
        };
        for item in ["Cloth", "Shirt", "Trouser", "Rags", "Customer cloth"] {
            run(&format!(r#"item create "{item}" --unit Nos"#));
        }
        run("godown create Tailor");
        run("godown create Workshop");
        run(r#"ledger create Mill --under "Sundry Creditors""#);
        run(
            r#"ledger create Ravi --under "Sundry Creditors" --gstin 29AAGCB7383J1Z4 --state Karnataka"#,
        );
        run(
            r#"invoice create --kind purchase --party Mill --number M1 --date 2026-04-05 --line "Cloth;qty=100;rate=50""#,
        );
        run("job order JW1 --party Ravi --make Shirt --qty 10 --component Cloth=20 --godown Tailor --process Stitching --date 2026-04-10");
        refused(
            "job finish JW1 --qty 1 --date 2026-04-11",
            "Only 0.000 of Cloth is left",
        );
        run("job material JW1 --date 2026-04-11");
        run("job finish JW1 --qty 4 --charges 40 --scrap Rags=1 --scrap-value 5 --date 2026-04-20");
        // 8 of cloth at 50, and 40 for the work, less the scrap.
        let stock = |name: &str| {
            let row = desk.row(
                &[
                    "report",
                    "stock",
                    "--from",
                    "2026-04-01",
                    "--to",
                    "2026-04-30",
                ],
                "item",
                name,
            );
            (row["closing"].clone(), row["closing_value"].clone())
        };
        assert_eq!(stock("Shirt"), (json!("4"), json!("435.00")));
        assert_eq!(stock("Rags"), (json!("1"), json!("5.00")));
        assert_eq!(stock("Cloth"), (json!("92"), json!("4600.00")));
        let left = run("job stock --as-of 2027-05-01");
        assert_eq!(left["rows"][0]["left"], "12", "{left}");
        assert!(left["notes"][0].as_str().unwrap().contains("a year"));
        run("job material JW1 --back --item Cloth=2 --date 2026-04-21");
        refused(
            "job finish JW1 --date 2026-04-22",
            "Only 10.000 of Cloth is left",
        );
        refused("job close JW1", "Take back or use up the rest first: Cloth");
        run("job finish JW1 --qty 5 --date 2026-04-22");
        // Undoing the journal takes the movement back.
        let id =
            run("stock journals --from 2026-04-22 --to 2026-04-22")["rows"][0]["id"].to_string();
        run(&format!(
            "stock reverse-journal {id} --reason Mistake --date 2026-04-22 --number R1"
        ));
        assert_eq!(desk.row(&["job", "list"], "number", "JW1")["finished"], "4");
        run("job finish JW1 --qty 6 --used Cloth=10 --date 2026-04-23");
        run("job close JW1");
        let form = run("gst itc04 --from 2026-04-01 --to 2026-06-30");
        assert_eq!(form["rows"][0]["value"], "1000.00", "{form}");
        assert_eq!(form["rows"][0]["gstin"], "29AAGCB7383J1Z4");
        assert_eq!(form["rows"][1]["sent_with"], "JW1/1");
        // A customer's cloth, which is worth nothing in these books.
        run(
            r#"job order IN1 --inward --party Asha --make Trouser --qty 5 --component "Customer cloth=10" --godown Workshop --date 2026-04-10"#,
        );
        run("job material IN1 --date 2026-04-11");
        assert_eq!(stock("Customer cloth"), (json!("10"), json!("0.00")));
        run("job finish IN1 --qty 3 --date 2026-04-12");
        run("job material IN1 --back --date 2026-04-13");
        run("job close IN1");
        assert_eq!(run("job list")["rows"].as_array().unwrap().len(), 0);
        // Making something here takes the cost of its components, too.
        run("recipe create Trouser --item Trouser --component Cloth=2");
        run("recipe make Trouser --qty 3 --charges 30 --number MK1 --date 2026-04-25");
        assert_eq!(stock("Trouser"), (json!("3"), json!("330.00")));
    }

    #[test]
    fn held_vouchers_count_only_when_asked_for() {
        let desk = Desk::new("held");
        desk.traders();
        desk.ok(&[
            "held",
            "create",
            "--hold",
            "reversing",
            "--type",
            "journal",
            "--date",
            "2026-05-31",
            "--until",
            "2026-05-31",
            "--debit",
            "Rent=700",
            "--credit",
            "Capital=700",
        ]);
        let report = |day: &str, held: bool| {
            let mut args = vec![
                "report",
                "ledger",
                "Rent",
                "--from",
                "2026-05-01",
                "--to",
                day,
            ];
            if held {
                args.push("--with-held");
            }
            desk.ok(&args).to_string().contains("700.00")
        };
        assert!(report("2026-05-31", true));
        assert!(!report("2026-05-31", false));
        assert!(!report("2026-06-01", true));
        let words = |scenario: &str| {
            let args = [
                "report",
                "ledger",
                "Rent",
                "--from",
                "2026-05-01",
                "--to",
                "2026-05-31",
                "--scenario",
                scenario,
            ];
            desk.ok(&args).to_string().contains("700.00")
        };
        desk.ok(&["scenario", "save", "Month end", "--count", "reversing"]);
        desk.ok(&[
            "scenario",
            "save",
            "Drafts",
            "--count",
            "optional",
            "--count",
            "memorandum",
        ]);
        desk.ok(&["scenario", "save", "Payments", "--voucher-type", "Payment"]);
        assert!(words("month end"));
        assert!(!words("Drafts"));
        assert!(!words("Payments"));
        desk.ok(&["scenario", "remove", "Drafts"]);
        assert_eq!(
            desk.ok(&["scenario", "list"])["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        desk.refused(&["held", "post", "1"], 1, "only counts in reports");
        desk.refused(&["held", "drop", "1", "--with-held"], 2, "for reports");
    }

    #[test]
    fn companies_of_a_group_cancel_out() {
        let desk = Desk::new("group");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (company, party, under) in [
            ("North", "South", "Sundry Debtors"),
            ("South", "North", "Sundry Creditors"),
        ] {
            run(&format!("company create {company}"));
            for ledger in [
                format!("{party} --under \"{under}\""),
                "Sales --under \"Sales Accounts\"".into(),
                "Purchases --under \"Purchase Accounts\"".into(),
                "Bank --under \"Bank Accounts\"".into(),
            ] {
                run(&format!("--company {company} ledger create {ledger}"));
            }
        }
        let post = |company: &str, debit: &str, credit: &str, amount: &str| {
            run(&format!(
                "--company {company} voucher post --type journal --date 2026-05-05 --debit {debit}={amount} --credit {credit}={amount}"
            ));
        };
        post("North", "South", "Sales", "500");
        post("South", "Purchases", "North", "480");
        post("South", "Bank", "Sales", "700");
        let report = |statement: &str, name: &str, more: &str| -> Vec<String> {
            let row = run(&format!(
                "combined report --statement {statement} --from 2026-04-01 --to 2026-05-31 {more}"
            ))["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name)
                .unwrap_or_else(|| panic!("{statement} {name}"))
                .clone();
            ["north", "south", "cancelled_out", "total"]
                .iter()
                .map(|key| row[key].as_str().unwrap_or_default().to_owned())
                .collect()
        };
        let cancel = "combined report --cancel --from 2026-04-01 --to 2026-05-31";
        let asked: Vec<_> = words(cancel);
        desk.refused(
            &asked.iter().map(String::as_str).collect::<Vec<_>>(),
            1,
            "company link",
        );
        run("--company North company link South --other-company South");
        run("--company South company link North --other-company North");
        assert_eq!(
            run("--company North company links")["rows"][0]["company"],
            "South"
        );
        for detail in ["ledgers", "tree", "groups"] {
            let more = format!("--cancel --detail {detail}");
            assert_eq!(
                report("profit-loss", "Sales Accounts", &more),
                ["500.00", "700.00", "-500.00", "700.00"]
            );
            assert_eq!(
                report("profit-loss", "Purchase Accounts", &more),
                ["0.00", "480.00", "-480.00", "0.00"]
            );
            assert_eq!(
                report("profit-loss", "Net profit", &more),
                ["500.00", "220.00", "0.00", "720.00"]
            );
            assert_eq!(
                report("profit-loss", "Difference between the companies", &more)[2..],
                ["20.00", "20.00"]
            );
            assert_eq!(
                report("balance-sheet", "Assets", &more)[2..],
                ["-500.00", "700.00"]
            );
            assert_eq!(
                report("balance-sheet", "Liabilities", &more)[2..],
                ["-500.00", "700.00"]
            );
            assert_eq!(
                report("balance-sheet", "Difference between the companies", &more)[2],
                "-20.00"
            );
        }
        // Both sides are off by the same 20, once as a debt and once as a cost.
        assert_eq!(report("trial-balance", "Total", "--cancel")[3], "0.00");
        assert_eq!(report("trial-balance", "South", "--cancel")[3], "0.00");
        assert!(run(cancel).to_string().contains("500.00 Dr for South"));
        post("South", "Purchases", "North", "20");
        assert!(!run(cancel).to_string().contains("Difference between"));
        run("--company North company link South");
        run("--company South company link North");
        assert!(run("--company North company links")["rows"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn overtime_and_pieces_are_paid_and_gratuity_builds_up() {
        let desk = Desk::new("overtime");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create Salaries --under "Indirect Expenses""#,
            r#"ledger create Payable --under "Current Liabilities""#,
            "pay-head create Basic --kind earning --ledger Salaries",
            "pay-head create Extra --kind earning --ledger Salaries",
            "pay-head create Piecework --kind earning --ledger Salaries",
            "employee create Ravi --code E1 --payable Payable --joined 2020-04-01",
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=20800" --line "Extra;percent=200;of=Basic;per=Overtime;month-has=208" --line "Piecework;amount=12.50;per=Pieces""#,
            "attendance work E1 --month 2026-04 --what overtime --quantity 10",
            "attendance work E1 --month 2026-04 --what Pieces --quantity 40",
        ] {
            run(line);
        }
        let sheet = run("attendance list 2026-04");
        assert_eq!(sheet["rows"][0]["pieces"], "40");
        let paid = run("payroll run 2026-04");
        assert_eq!(paid["salaries"][0]["gross"], "23300.00");
        assert_eq!(
            run("payroll run 2026-05")["salaries"][0]["gross"],
            "20800.00"
        );
        let salary = run("salary show E1");
        assert_eq!(salary["rows"][1]["for_each"], "Overtime, 208 a month");
        // Six years at 15 days of 26.
        let owed = run("payroll gratuity --as-of 2026-05-31");
        assert_eq!(owed["rows"][0]["gratuity"], "72000.00");
        assert_eq!(owed["rows"][0]["due_on_leaving"], "Yes");
    }

    #[test]
    fn stock_is_valued_by_the_method_of_each_item() {
        let desk = Desk::new("costing");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "item create Nut --unit Nos --opening-qty 10 --opening-value 100",
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Nut;qty=10;rate=12""#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Nut;qty=5;rate=20""#,
            r#"invoice create --kind purchase --party Metro --number P2 --date 2026-05-20 --line "Nut;qty=10;rate=15""#,
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-06-01 --line "Nut;qty=12;rate=20""#,
            "item standard-cost Nut --cost 11 --date 2026-04-01",
        ] {
            run(line);
        }
        let worth = |how: &str| {
            let table = run(&format!("report stock --to 2026-06-30{how}"));
            let rows = table["rows"].as_array().unwrap().clone();
            rows.iter().find(|row| row["item"] == "Nut").unwrap()["closing_value"].clone()
        };
        for (method, value) in [
            ("average", "160.33"),
            ("fifo", "186.00"),
            ("lifo", "136.00"),
            ("lifo-yearly", "136.00"),
            ("last-purchase", "195.00"),
            ("standard", "143.00"),
            ("zero", "0.00"),
        ] {
            assert_eq!(worth(&format!(" --valued-at {method}")), value, "{method}");
        }
        let closing = || {
            let table = run("report profit-loss --from 2026-04-01 --to 2026-06-30");
            let rows = table["rows"].as_array().unwrap().clone();
            let row = rows.iter().find(|row| {
                row.as_object()
                    .unwrap()
                    .values()
                    .any(|cell| cell == "Closing stock")
            });
            row.unwrap()["amount"].clone()
        };
        // Another item is worth 1000 all along.
        assert_eq!(closing(), "1160.33");
        assert_eq!(
            run("item valuation Nut --method fifo")["rows"][0]["method"],
            "fifo"
        );
        assert_eq!((worth(""), closing()), ("186.00".into(), "1186.00".into()));
        let sheet = run("report balance-sheet --as-of 2026-06-30");
        assert!(sheet.to_string().contains("1186.00"), "{sheet}");
    }

    /// Answers like Tally's port: lists some masters, takes what it is sent
    /// and refuses a ledger called Bad.
    fn stand_in_for_tally() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let number = port.local_addr().unwrap().port();
        let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = taken.clone();
        std::thread::spawn(move || {
            for stream in port.incoming() {
                let mut stream = stream.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0_u8; 65536];
                let text = loop {
                    let read = stream.read(&mut chunk).unwrap();
                    bytes.extend_from_slice(&chunk[..read]);
                    let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&bytes[..at]).to_string();
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .unwrap()
                        .parse()
                        .unwrap();
                    if bytes.len() >= at + 4 + length {
                        let wide: Vec<u16> = bytes[at + 6..]
                            .chunks_exact(2)
                            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                            .collect();
                        break String::from_utf16(&wide).unwrap();
                    }
                };
                let answer = if text.contains("Import Data") {
                    if text.contains("NAME=\"Bad\"") {
                        "<RESPONSE><LINEERROR>Group &apos;X&apos; does not exist!</LINEERROR><CREATED>0</CREATED><ERRORS>1</ERRORS></RESPONSE>"
                    } else {
                        kept.lock().unwrap().push(text);
                        "<RESPONSE><CREATED>1</CREATED><ALTERED>0</ALTERED><ERRORS>0</ERRORS></RESPONSE>"
                    }
                } else if text.contains("BalanceCompanies") {
                    "<ENVELOPE><COMPANY NAME=\"Tally Co\"></COMPANY></ENVELOPE>"
                } else if text.contains("BalanceGroupNames") {
                    "<ENVELOPE><GROUP NAME=\"Sundry Debtors\"/></ENVELOPE>"
                } else if text.contains("BalanceLedgerNames") {
                    "<ENVELOPE><LEDGER NAME=\"Rent\"/><LEDGER NAME=\"R &amp; D\"/></ENVELOPE>"
                } else {
                    "<ENVELOPE></ENVELOPE>"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        (number, taken)
    }

    #[test]
    fn entries_made_here_reach_tally_whole() {
        let desk = Desk::new("back");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create "R & D" --under "Indirect Expenses""#,
            r#"ledger create Freight --under "Direct Expenses""#,
            "centre create North",
            "company update --state Karnataka --gstin 29AAGCB7383J1Z4 --registration Regular",
            r#"ledger create "Output CGST" --under "Duties & Taxes" --tax-head CGST"#,
            r#"ledger create "Output SGST" --under "Duties & Taxes" --tax-head SGST/UTGST"#,
            r#"ledger create "Input CGST" --under "Duties & Taxes" --tax-head CGST"#,
            r#"ledger create "Input SGST" --under "Duties & Taxes" --tax-head SGST/UTGST"#,
            "item create Nut --unit Nos --opening-qty 10 --opening-value 100 --gst-rate 18 --hsn 7318",
            "godown create Shop",
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Nut;qty=100;rate=12" --charge Freight=50"#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Nut;qty=20;rate=20" --line "Nut;qty=5;rate=22.50" --due 2026-06-09"#,
            r#"invoice return --invoice S1 --number C1 --date 2026-05-15 --reason Damaged --line "Nut; qty=2""#,
            "party receive Asha --bank Bank --amount 200 --bill S1=200 --date 2026-05-20",
            "party pay Metro --bank Bank --amount 2000 --date 2026-05-21",
            "item transfer Nut --from Main --to Shop --qty 7 --reason Display --date 2026-05-22",
            r#"voucher post --type journal --debit "R & D=75" --credit Metro=75 --date 2026-05-23 --narration "Trial <1>""#,
            "voucher post --type payment --debit Rent=10 --credit Bank=10 --date 2026-05-24",
        ] {
            run(line);
        }
        let store = crate::Store::open(&desk.0).unwrap();
        let books = store
            .tally_books(1, "2026-04-01", "2027-03-31", false)
            .unwrap();
        let (copy, there) = crate::tally_export::tests::read_back(&books);
        assert_eq!(
            crate::tally_export::tests::standing(&store, 1),
            crate::tally_export::tests::standing(&copy, there)
        );
        run(r#"ledger create Bad --under "Indirect Expenses""#);
        let (port, taken) = stand_in_for_tally();
        let send = |more: &str| run(&format!("tally send --port {port}{more}"));
        let waiting = send(" --check")["rows"].as_array().unwrap().len();
        assert!(taken.lock().unwrap().is_empty());
        let table = send("");
        assert_eq!(table["rows"].as_array().unwrap().len(), waiting);
        let sent = taken.lock().unwrap().join("\n");
        assert!(!sent.contains("LEDGER NAME=\"R &amp; D\""), "Tally has it");
        assert!(sent.contains("LEDGER NAME=\"Freight\""));
        assert!(sent.contains("<SVCURRENTCOMPANY>Tally Co</SVCURRENTCOMPANY>"));
        let rows = table["rows"].as_array().unwrap();
        let bad = rows.iter().find(|row| row["record"] == "Ledger Bad");
        assert_eq!(bad.unwrap()["result"], "Refused: Group 'X' does not exist!");
        // Only a voucher that has changed goes again, under the same identity.
        let list = run("voucher list --from 2026-05-24 --to 2026-05-24");
        let id = list["rows"][0]["id"].to_string();
        run(&format!(
            "voucher update {} --narration Corrected",
            id.trim_matches('"')
        ));
        let again = send(" --check");
        let dated: Vec<_> = again["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["date"] != "" && !row["date"].is_null())
            .collect();
        assert_eq!(dated.len(), 1, "{again}");
    }

    #[test]
    fn lookups_answer_from_the_books() {
        let desk = Desk::new("lookups");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create Interest --under "Indirect Incomes""#,
            "item create Nut --unit Nos",
            "item create Set --unit Nos",
            r#"recipe create Set --item Set --component "Nut=4""#,
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Nut;qty=10;rate=12" --due 2026-06-10"#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Nut;qty=5;rate=2000" --due 2026-05-31"#,
            "centre create North",
            "voucher post --type payment --debit Rent=100 --credit Bank=100 --date 2026-05-02",
            "cheque book Bank --first 000101 --last 000103",
            "cheque spoil Bank --number 000101 --reason Spoilt",
        ] {
            run(line);
        }
        let find = |table: &Value, column: &str, text: &str| -> Value {
            let rows = table["rows"].as_array().unwrap().clone();
            let row = rows.into_iter().find(|row| row[column] == text);
            row.unwrap_or_else(|| panic!("{text} in {table}"))
        };
        // 31 days at 18% on 10000.
        let due = run("report interest --as-of 2026-07-01 --rate 18");
        assert_eq!(due["rows"][0]["to_receive"], "152.88");
        let posted = run("interest charge --income Interest --as-of 2026-07-01 --rate 18");
        assert_eq!(posted["vouchers"][0]["interest"], "152.88");
        let again = run("interest charge --income Interest --as-of 2026-07-01 --rate 18");
        assert_eq!(again["vouchers"], json!([]));
        let later = run("report interest --as-of 2026-07-11 --rate 18");
        assert_eq!(later["rows"][0]["days"], 10, "{later}");
        // Without its journal the interest is due again.
        run(&format!(
            "voucher delete {}",
            posted["vouchers"][0]["voucher"]
        ));
        let due = run("report interest --as-of 2026-07-01 --rate 18");
        assert_eq!(due["rows"][0]["to_receive"], "152.88");

        let item = run("item enquiry Nut --as-of 2026-07-01");
        assert_eq!(find(&item, "what", "All stock, at cost")["quantity"], "5");
        assert_eq!(find(&item, "what", "Metro")["rate"], "12.00");
        assert_eq!(find(&item, "what", "Asha")["rate"], "2000.00");

        // 1000 opening less 100 rent, then 10000 in and 120 out.
        let cash = run("report cash-projection --as-of 2026-05-31 --periods 3");
        assert_eq!(cash["rows"][0]["from_customers"], "10000.00", "{cash}");
        assert_eq!(cash["rows"][1]["to_suppliers"], "-120.00");
        assert_eq!(cash["rows"][2]["at_the_end"], "10780.00");

        let counts = run("report statistics --from 2026-04-01 --to 2027-03-31");
        assert_eq!(find(&counts, "records", "Purchase")["number"], 1);
        let check = run("database check");
        let rows = check["rows"].as_array().unwrap();
        assert!(rows.iter().all(|row| row["result"] == "Fine"), "{check}");

        let cost = run("recipe cost Set --qty 2 --charges 10 --as-of 2026-07-01");
        assert_eq!(cost["rows"][0]["needed"], "8");
        assert_eq!(cost["rows"][0]["short"], "3");
        assert_eq!(cost["rows"][2]["cost"], "106.00");

        run("voucher post --type payment --debit Metro=50 --credit Bank=50 --date 2026-06-02 --cheque next");
        let leaves = run("cheque register Bank");
        let status: Vec<_> = leaves["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["cheque"].as_str().unwrap(),
                    row["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            status,
            [
                ("000101", "Spoilt"),
                ("000102", "Issued"),
                ("000103", "Unused")
            ]
        );
        run("centre allocate 5 --ledger Rent --share North=100");
        let detail = run("centre report --by month --from 2026-04-01 --to 2027-03-31");
        assert_eq!(find(&detail, "month", "2026-05")["expenses"], "100.00");
        let detail = run("centre report --centre North --from 2026-04-01 --to 2027-03-31");
        assert_eq!(find(&detail, "ledger", "Rent")["expenses"], "100.00");
    }

    #[test]
    fn the_last_changes_can_be_undone() {
        let desk = Desk::new("undo");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        // Everything but the audit log and the list of changes.
        let state = || {
            let conn = rusqlite::Connection::open(&desk.0).unwrap();
            let tables: Vec<String> = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*' AND name NOT GLOB 'undo_*' AND name != 'audit_log' ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let mut all = String::new();
            for table in tables {
                let mut statement = conn
                    .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                    .unwrap();
                let columns = statement.column_count();
                let mut rows = statement.query([]).unwrap();
                while let Some(row) = rows.next().unwrap() {
                    let cells: Vec<rusqlite::types::Value> =
                        (0..columns).map(|at| row.get(at).unwrap()).collect();
                    all.push_str(&format!("{table} {cells:?}\n"));
                }
            }
            all
        };
        let lines = [
            "voucher post --type payment --debit Rent=100 --credit Bank=100 --date 2026-05-02",
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Bolt;qty=10;rate=12""#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Bolt;qty=5;rate=20""#,
            "party receive Asha --bank Bank --amount 60 --date 2026-05-12 --oldest",
            "invoice return S1 --date 2026-05-13 --number CN1 --reason Faulty --line \"Bolt;qty=1\"",
            "ledger update Rent --rename Rents",
            "voucher delete RENT",
        ];
        let mut states = vec![state()];
        let mut rent = String::new();
        for line in lines {
            let line = line.replace("RENT", &rent);
            let said = run(&line);
            if rent.is_empty() {
                rent = said["id"].to_string();
            }
            states.push(state());
        }
        let list = run("undo list");
        assert!(list["rows"][0]["change"]
            .as_str()
            .unwrap()
            .starts_with("voucher delete"));
        for before in states[..lines.len()].iter().rev() {
            run("undo");
            assert!(state() == *before);
        }
        for after in &states[1..] {
            run("redo");
            assert!(state() == *after);
        }
        desk.refused(&["redo"], 1, "Nothing was undone");
        run("undo");
        run("ledger create Post --under \"Indirect Expenses\"");
        desk.refused(&["redo"], 1, "Nothing was undone");
        run("undo");
        run("audit verify");
        // A change past the list, such as from another program, stops it.
        Store::open(&desk.0)
            .unwrap()
            .create_company("Other")
            .unwrap();
        desk.refused(&["undo"], 1, "changed since");
    }

    #[test]
    fn entries_are_made_from_sentences() {
        let desk = Desk::new("sentences");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create "HDFC Bank" --under "Bank Accounts""#,
            r#"ledger create "Petty Cash" --under "Cash-in-Hand""#,
            r#"ledger create "Bank Charges" --under "Indirect Expenses""#,
            r#"ledger create "Travel Expenses" --under "Indirect Expenses""#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Bolt;qty=5;rate=20""#,
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-05-11 --line "Bolt;qty=5;rate=30""#,
        ] {
            run(line);
        }
        let show = |text: &str| {
            let answer = desk.ok(&["enter", text, "--show"]);
            (
                answer["command"].as_str().unwrap().to_owned(),
                answer["args"].clone(),
            )
        };
        let same = |text: &str, command: &str, args: Value| {
            assert_eq!(show(text), (command.to_owned(), args), "{text}");
        };
        same(
            "paid 5000 rent from HDFC on 5 may 2026",
            "voucher post",
            json!({"date": "2026-05-05", "type": "payment", "debit": ["Rent=5000.00"], "credit": ["HDFC Bank=5000.00"]}),
        );
        same(
            "Paid Rs. 59 bank charges from hdfc bank on 2026-05-31",
            "voucher post",
            json!({"date": "2026-05-31", "type": "payment", "debit": ["Bank Charges=59.00"], "credit": ["HDFC Bank=59.00"]}),
        );
        same(
            "spent 1.5k travel by petty cash 7/5/2026 for Pune trip",
            "voucher post",
            json!({"date": "2026-05-07", "narration": "Pune trip", "type": "payment", "debit": ["Travel Expenses=1500.00"], "credit": ["Petty Cash=1500.00"]}),
        );
        same(
            "received 150 from asha in hdfc cheque 004512 on 2026-05-20",
            "party receive",
            json!({"date": "2026-05-20", "cheque": "004512", "party": "Asha", "bank": "HDFC Bank", "amount": "150.00", "bill": ["S2=150.00"]}),
        );
        same(
            "got 120 from Asha into hdfc for bills S2 and S1 on 2026-05-20",
            "party receive",
            json!({"date": "2026-05-20", "party": "Asha", "bank": "HDFC Bank", "amount": "120.00", "bill": ["S2=120.00"]}),
        );
        same(
            "received 80 from Asha in HDFC on 2026-05-20",
            "party receive",
            json!({"date": "2026-05-20", "party": "Asha", "bank": "HDFC Bank", "amount": "80.00", "oldest": true}),
        );
        same(
            "deposited 2 lakh in hdfc on 2026-05-20",
            "voucher post",
            json!({"date": "2026-05-20", "type": "contra", "debit": ["HDFC Bank=200000.00"], "credit": ["Petty Cash=200000.00"]}),
        );
        same(
            "transfer 500 from hdfc to petty cash on 2026-05-20",
            "voucher post",
            json!({"date": "2026-05-20", "type": "contra", "debit": ["Petty Cash=500.00"], "credit": ["HDFC Bank=500.00"]}),
        );
        same(
            "debit Rent credit Metro 700 on 2026-05-20 being May rent",
            "voucher post",
            json!({"narration": "May rent", "date": "2026-05-20", "type": "journal", "debit": ["Rent=700.00"], "credit": ["Metro=700.00"]}),
        );
        same(
            "sold 5 nos bolt at 20 to Asha on 2026-05-21 due in 30 days",
            "invoice create",
            json!({"date": "2026-05-21", "credit-days": "30", "kind": "sale", "party": "Asha", "line": ["Bolt; qty=5; rate=20"]}),
        );
        for (text, problem) in [
            ("rent 500", "Start with"),
            ("paid rent from hdfc", "how much"),
            ("paid 500 rent", "from which account"),
            ("paid 500 for snacks from hdfc", "No ledger fits"),
            (
                "received 50 from Asha in hdfc for bill S9",
                "no open bill S9",
            ),
            ("sold bolt to Asha", "how many"),
        ] {
            desk.refused(&["enter", text], 1, problem);
        }
        run(r#"ledger create "HDFC Savings" --under "Bank Accounts""#);
        desk.refused(
            &["enter", "paid 5 rent from hdfc"],
            1,
            "do you mean: HDFC Bank, HDFC Savings",
        );
        run("undo");
        let made = desk.ok(&["enter", "paid 5000 rent from HDFC on 5 may 2026"]);
        assert_eq!(made["command"], "voucher post");
        assert!(
            made["message"].as_str().unwrap().starts_with("Payment "),
            "{made}"
        );
        // Without quotes in a shell, and several at once.
        run("enter received 250 from Asha in HDFC on 2026-06-01");
        run(
            r#"enter "bought 10 bolt at 12 from Metro on 2026-06-01" "paid 120 to Metro from HDFC on 2026-06-02""#,
        );
        let open = run("report outstanding --as-of 2026-06-30");
        assert!(!open.to_string().contains("Metro"), "{open}");
        run("undo");
        let list = run("undo list");
        assert!(
            list["rows"][0]["change"]
                .as_str()
                .unwrap()
                .starts_with("enter: "),
            "{list}"
        );
        let left = run("voucher list --from 31/5/2026 --to 30/6/2026").to_string();
        assert!(
            left.contains("250.00") && !left.contains("120.00"),
            "{left}"
        );
    }

    #[test]
    fn statement_lines_find_their_ledgers() {
        let desk = Desk::new("suggest");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create "Bank Charges" --under "Indirect Expenses""#,
            r#"ledger create "Staff Welfare" --under "Indirect Expenses""#,
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-01 --line "Bolt;qty=5;rate=20""#,
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-05-02 --line "Bolt;qty=5;rate=30""#,
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-03 --line "Bolt;qty=7;rate=11""#,
        ] {
            run(line);
        }
        let file = desk.0.with_extension("csv");
        let import = |rows: &str| {
            std::fs::write(&file, format!("Date,Narration,Withdrawal,Deposit\n{rows}")).unwrap();
            desk.ok(&["bank", "import", "Bank", "--file", file.to_str().unwrap()])
        };
        let first = import("2026-05-04,UPI-SHREE CATERERS-shree@okicici-41233,450,\n");
        assert_eq!(first["unmatched"][0]["suggested"], Value::Null);
        let line = first["unmatched"][0]["statement"].to_string();
        desk.ok(&[
            "bank",
            "enter",
            "Bank",
            "--statement",
            &line,
            "--ledger",
            "Staff Welfare",
        ]);
        let next = import(
            "2026-06-04,UPI-SHREE CATERERS-shree@okicici-99812,500,\n2026-06-05,SMS CHRG APR-JUN,17.70,\n2026-06-06,NEFT ASHA 5512,,150\n2026-06-07,CLG 77,77,\n2026-06-08,UPI-NOBODY,33,\n",
        );
        let of = |table: &Value, text: &str| -> Value {
            let rows = table.as_array().unwrap().clone();
            rows.into_iter()
                .find(|row| row["description"].as_str().unwrap().contains(text))
                .unwrap()
        };
        assert_eq!(
            of(&next["unmatched"], "SHREE")["suggested"]["ledger"],
            "Staff Welfare"
        );
        let table = run("bank suggest Bank");
        assert_eq!(of(&table["rows"], "CHRG")["ledger"], "Bank Charges");
        let asha = of(&table["rows"], "ASHA");
        assert_eq!(
            (&asha["bills"], &asha["sure"]),
            (&json!("S2=150.00"), &json!("Yes"))
        );
        let metro = of(&table["rows"], "CLG");
        assert_eq!(
            (&metro["ledger"], &metro["sure"]),
            (&json!("Metro"), &Value::Null)
        );
        assert_eq!(of(&table["rows"], "NOBODY")["ledger"], Value::Null);
        let done = run("bank enter-suggested Bank");
        assert_eq!(done["left"], 2, "{done}");
        let line = metro["line"].to_string();
        desk.ok(&["bank", "enter-suggested", "Bank", "--line", &line]);
        let open = run("report outstanding --as-of 2026-06-30").to_string();
        assert!(
            open.contains("S1") && !open.contains("S2") && !open.contains("P1"),
            "{open}"
        );
        assert_eq!(
            run("bank suggest Bank")["rows"].as_array().unwrap().len(),
            1
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn proposed_changes_wait_for_approval() {
        let desk = Desk::new("proposals");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let count =
            || run("report statistics --from 2026-04-01 --to 2027-03-31")["rows"].to_string();
        let before = count();
        let propose = |command: &str, args: Value| {
            desk.ok(&[
                "proposal",
                "add",
                command,
                "--args",
                &args.to_string(),
                "--note",
                "From the mail",
            ])
        };
        let rent = json!({"type": "payment", "date": "2026-05-02", "debit": ["Rent=70"], "credit": ["Bank=70"]});
        let one = propose("voucher post", rent.clone());
        assert_eq!(one["expected"], "Payment 1 posted");
        propose(
            "batch",
            json!({"entries": [{"command": "voucher post", "args": rent}, {"command": "ledger create", "args": {"name": "Tea", "under": "Indirect Expenses"}}]}),
        );
        propose(
            "enter",
            json!({"text": ["paid 5 rent from bank on 2026-05-03"]}),
        );
        assert_eq!(count(), before);
        for (command, args, problem) in [
            ("report stock", "{}", "changes nothing"),
            ("user create", "{}", "cannot be proposed"),
            (
                "batch",
                r#"{"entries": [{"command": "user create", "args": {}}]}"#,
                "cannot be proposed",
            ),
            (
                "voucher post",
                r#"{"type": "payment", "debit": ["Rent=5"], "credit": ["Bank=6"]}"#,
                "differ",
            ),
        ] {
            desk.refused(&["proposal", "add", command, "--args", args], 1, problem);
        }
        run("proposal reject 3 --reason Twice");
        let approved = run("proposal approve --all");
        assert_eq!(
            approved["results"][0]["message"], "Payment 1 posted",
            "{approved}"
        );
        assert_eq!(run("proposal list")["rows"], json!([]));
        assert_eq!(
            run("proposal list --all")["rows"].as_array().unwrap().len(),
            3
        );
        assert!(run("ledger list").to_string().contains("Tea"));
        desk.refused(&["proposal", "approve", "1"], 1, "not waiting");
        // One change to take back, with the proposals waiting again.
        run("undo");
        assert_eq!(count(), before);
        assert_eq!(run("proposal list")["rows"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn by_products_share_the_cost_of_production() {
        let desk = Desk::new("by-products");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "item create Wood --unit Nos",
            "item create Table --unit Nos",
            "item create Sawdust --unit Nos",
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Wood;qty=100;rate=10""#,
            r#"recipe create Table --item Table --component Wood=8 --by-product "Sawdust; qty=2; share=10""#,
            "recipe make Table --qty 5 --number M1 --date 2026-05-02 --charges 100",
        ] {
            run(line);
        }
        let row = |item: &str| {
            let stock = run("report stock --to 2026-05-31");
            let rows = stock["rows"].as_array().unwrap().clone();
            rows.into_iter()
                .find(|row| row["item"] == item)
                .unwrap_or_else(|| panic!("{stock}"))
        };
        // 40 of wood at 10 and 100 of charges: a tenth is the sawdust's.
        assert_eq!(row("Table")["closing_value"], "450.00");
        assert_eq!(
            (&row("Sawdust")["closing_value"], &row("Sawdust")["closing"]),
            (&json!("50.00"), &json!("10"))
        );
        // More wood than planned, and no sawdust.
        run(
            r#"recipe make Table --qty 1 --number M2 --date 2026-05-03 --use "Wood;qty=10" --use "Sawdust;qty=0""#,
        );
        assert_eq!(row("Wood")["closing"], "50");
        assert_eq!(row("Sawdust")["closing"], "10");
        let cost = run("recipe cost Table --as-of 2026-05-31");
        assert!(cost.to_string().contains("80.00"), "{cost}");
        desk.refused(
            &[
                "recipe",
                "make",
                "Table",
                "--qty",
                "1",
                "--number",
                "M3",
                "--use",
                "Bolt;qty=1",
            ],
            1,
            "not in the recipe",
        );
    }

    #[test]
    fn anything_is_found_and_vouchers_are_copied() {
        let desk = Desk::new("find");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger update Asha --phone 9876543210");
        let sale = run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-01 --credit-days 10 --line "Bolt;qty=5;rate=20""#,
        );
        run(
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-05-02 --credit-days 10 --line "Bolt;qty=5;rate=30""#,
        );
        let rent = run(
            r#"voucher post --type payment --debit Rent=321.50 --credit Bank=321.50 --date 2026-05-02 --narration "100% of May" --cheque 000777"#,
        );
        let found = |text: &str| {
            run(&format!("find {text}"))["rows"]
                .as_array()
                .unwrap()
                .clone()
        };
        assert_eq!(found("98765")[0]["name"], "Asha");
        assert_eq!(found("bol")[0]["what"], "Stock item");
        assert_eq!(found("321.50")[0]["voucher"], rent["id"]);
        assert_eq!(found("000777")[0]["what"], "Cheque or transfer");
        assert_eq!(found("100%").len(), 1);
        assert_eq!(found("0_7").len(), 0);
        assert!(found("S1")
            .iter()
            .any(|row| row["voucher"] == sale["voucher"]));

        let again = run(&format!("voucher copy {} --date 2026-06-02", rent["id"]));
        let shown = run(&format!("voucher show {}", again["id"]));
        assert_eq!(
            (&shown["date"], &shown["narration"]),
            (&json!("2026-06-02"), &json!("100% of May"))
        );
        assert_eq!(shown["postings"][0]["debit"], "321.50");
        let copy = run(&format!(
            "voucher copy {} --date 2026-06-03",
            sale["voucher"]
        ));
        assert_ne!(copy["number"], "S1");
        let open = run("report outstanding --as-of 2026-06-30").to_string();
        assert!(open.contains("2026-06-13"), "{open}");

        // 100 after 9 days and 50 after 18 days of bills allowed 10.
        run("party receive Asha --bank Bank --amount 100 --date 2026-05-10 --bill S1=100");
        run("party receive Asha --bank Bank --amount 50 --date 2026-05-20 --bill S2=50");
        // Other words for an option, and capitals in a choice, are understood.
        assert_eq!(
            run("report trial-balance --as-of 2026-06-30")["subtitle"],
            run("report trial-balance --to 2026-06-30")["subtitle"]
        );
        run("invoice list --kind Sale --customer Asha");
        desk.refused(
            &["report", "trial-balance", "--colour", "red"],
            2,
            "It takes --",
        );
        let days = run("report payment-days --from 2026-04-01 --to 2027-03-31");
        let asha = &days["rows"][0];
        assert_eq!(
            (&asha["average_days"], &asha["longest"]),
            (&json!(12), &json!(18)),
            "{days}"
        );
        assert_eq!(
            (&asha["paid_late"], &asha["days_allowed"]),
            (&json!("50.00"), &json!(10))
        );

        let money = run("report receipts-payments --from 2026-05-01 --to 2026-05-31");
        let rows = money["rows"].as_array().unwrap();
        let of = |name: &str| rows.iter().find(|row| row["particulars"] == name).unwrap();
        assert_eq!(of("Asha")["receipts"], "150.00");
        assert_eq!(of("Rent")["payments"], "321.50");
        assert_eq!(of("Total")["receipts"], of("Total")["payments"]);
        assert_eq!(of("Cash and bank at the end")["payments"], "828.50");
    }

    #[test]
    fn the_books_say_what_is_left_to_do() {
        let desk = Desk::new("to-do");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-01 --due 2026-05-20 --line "Bolt;qty=5;rate=20""#,
            r#"recurring create Rent --first 2026-05-05 --debit Rent=100 --credit Bank=100"#,
            r#"held create --hold post-dated --type payment --debit Metro=10 --credit Bank=10 --date 2026-05-10"#,
        ] {
            run(line);
        }
        desk.ok(&[
            "proposal",
            "add",
            "voucher post",
            "--args",
            r#"{"type": "payment", "debit": ["Rent=5"], "credit": ["Bank=5"]}"#,
        ]);
        let list = run("todo --as-of 2026-05-31");
        let rows = list["rows"].as_array().unwrap();
        let waits = desk.ok(&["proposal", "list"]);
        assert_eq!(
            waits["rows"][0]["options"],
            "type: payment; debit: Rent=5; credit: Bank=5"
        );
        let of = |command: &str| {
            rows.iter()
                .find(|row| row["command"] == command)
                .unwrap_or_else(|| panic!("{command} in {list}"))
        };
        assert_eq!(of("proposal list")["number"], 1);
        assert_eq!(of("recurring post")["number"], 1);
        assert_eq!(of("held post-due")["number"], 1);
        assert_eq!(
            (&of("report ageing")["amount"], &of("report ageing")["with"]),
            (&json!("100.00"), &json!("side=receivable"))
        );
        // Every line names a command that takes the options it gives.
        for row in rows {
            let mut line: Vec<String> = row["command"]
                .as_str()
                .unwrap()
                .split(' ')
                .map(str::to_owned)
                .collect();
            for option in row["with"]
                .as_str()
                .into_iter()
                .flat_map(|with| with.split(", "))
            {
                line.push(format!("--{option}"));
            }
            if !commands().any(|c| c.name == row["command"] && c.writes) {
                desk.ok(&line.iter().map(String::as_str).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn a_supplier_bill_becomes_a_purchase() {
        let desk = Desk::new("bill");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("company update --gstin 29AAGCB7383J1Z4 --state Karnataka");
        for (head, name) in [
            ("CGST", "Input CGST"),
            ("SGST/UTGST", "Input SGST"),
            ("IGST", "Input IGST"),
        ] {
            desk.ok(&[
                "ledger",
                "create",
                name,
                "--under",
                "Duties & Taxes",
                "--tax-head",
                head,
            ]);
        }
        let bill = |name: &str, rows: &[(i32, i32, &str)]| {
            let path = desk.0.with_file_name(format!("{name}.pdf"));
            std::fs::write(&path, crate::pdf::tests::page(rows)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let mut rows = vec![
            (40, 760, "TAX INVOICE"),
            (40, 740, "Sharma Steels"),
            (40, 725, "GSTIN: 27AAPFU0939F1ZV"),
            (300, 740, "Invoice No."),
            (300, 728, "SS/104"),
            (420, 740, "Dated"),
            (420, 728, "12-May-26"),
            (40, 700, "Buyer GSTIN: 29AAGCB7383J1Z4"),
            (40, 660, "1"),
            (60, 660, "Bolt"),
            (200, 660, "7318"),
            (260, 660, "10 Nos"),
            (330, 660, "100.00"),
            (450, 660, "1,000.00"),
            (60, 640, "IGST @ 18%"),
            (450, 640, "180.00"),
            (60, 620, "Total"),
            (450, 620, "1,180.00"),
        ];
        let file = bill("one", &rows);
        let read = desk.ok(&["bill", "read", &file]);
        assert_eq!(
            (&read["number"], &read["date"]),
            (&json!("SS/104"), &json!("2026-05-12"))
        );
        assert_eq!(
            (&read["total"], &read["adds_up"]),
            (&json!("1180.00"), &json!(true))
        );
        assert!(
            read["problems"][0]
                .as_str()
                .unwrap()
                .contains("27AAPFU0939F1ZV"),
            "{read}"
        );
        desk.refused(&["bill", "enter", &file], 1, "--create-supplier");

        let made = desk.ok(&["bill", "enter", &file, "--create-supplier"]);
        assert_eq!(
            (&made["supplier"], &made["total"]),
            (&json!("Sharma Steels"), &json!("1180.00"))
        );
        assert_eq!(
            desk.ok(&["attachment", "list"])["rows"][0]["file"],
            "one.pdf"
        );
        let voucher = run(&format!("voucher show {}", made["voucher"]));
        assert!(voucher.to_string().contains("Input IGST"), "{voucher}");
        assert!(run("report stock --to 2026-05-31")
            .to_string()
            .contains("1000.00"));
        desk.refused(&["bill", "enter", &file], 1, "entered already");

        // An unknown item on the next one, which is entered by its value.
        rows[4].2 = "SS/105";
        rows[9].2 = "Angle grinder";
        let made = desk.ok(&["bill", "enter", &bill("two", &rows)]);
        assert!(
            made["check"][0].as_str().unwrap().contains("no stock"),
            "{made}"
        );
        rows[4].2 = "SS/106";
        rows[17].2 = "1,190.00";
        desk.refused(
            &["bill", "enter", &bill("three", &rows)],
            1,
            "do not add up",
        );

        let folder = desk.0.with_extension("bills");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, number, total) in [
            ("a", "SS/107", "1,180.00"),
            ("b", "SS/108", "1,190.00"),
            ("c", "SS/104", "1,180.00"),
        ] {
            rows[4].2 = number;
            rows[17].2 = total;
            std::fs::write(
                folder.join(format!("{name}.pdf")),
                crate::pdf::tests::page(&rows),
            )
            .unwrap();
        }
        let folder = folder.to_string_lossy().into_owned();
        let list = desk.ok(&["bill", "folder", &folder]);
        assert_eq!(list["notes"][0], "1 of 3 bills entered.", "{list}");
        assert!(list["rows"][0]["voucher"].is_number());
        assert!(list["rows"][1]["result"]
            .as_str()
            .unwrap()
            .contains("do not add up"));
        assert!(list["rows"][2]["result"]
            .as_str()
            .unwrap()
            .contains("entered already"));
        assert_eq!(
            desk.ok(&["bill", "folder", &folder])["notes"][0],
            "0 of 3 bills entered."
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn duplicates_are_merged_with_all_their_entries() {
        let desk = Desk::new("merge");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create "Asha Stores" --under "Sundry Debtors" --opening 40 --phone 9876543210"#,
            "ledger opening Asha 60",
            r#"item create "Bolt M8" --unit Nos"#,
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Bolt M8;qty=10;rate=5" --line "Bolt;qty=10;rate=7""#,
            r#"invoice create --kind sale --party "Asha Stores" --number S1 --date 2026-05-02 --line "Bolt M8;qty=4;rate=20""#,
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-05-03 --line "Bolt;qty=2;rate=20""#,
        ] {
            run(line);
        }
        desk.refused(&["ledger", "merge", "Rent", "Asha"], 1, "account group");
        desk.refused(&["ledger", "merge", "Asha", "Asha"], 1, "two different");

        let before = run("report trial-balance --as-of 2026-06-30")["rows"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        run(r#"ledger merge "Asha Stores" Asha"#);
        run(r#"item merge "Bolt M8" Bolt"#);
        let after = run("report trial-balance --as-of 2026-06-30");
        assert_eq!(*after["rows"].as_array().unwrap().last().unwrap(), before);
        // 60 and 40 at the start, 80 and 40 billed. The old name still works.
        let asha = run(r#"report ledger "Asha Stores" --to 2026-06-30"#);
        assert!(asha.to_string().contains("220.00"), "{asha}");
        let bolt = run("report stock --to 2026-06-30");
        assert_eq!(bolt["rows"][0]["closing"], "114", "{bolt}");
        assert_eq!(run("ledger show Asha")["phone"], "9876543210");
        assert!(run("audit verify")["message"].as_str().is_some());
        run("undo");
        run("undo");
        assert!(run("ledger list").to_string().contains("Asha Stores"));
    }

    #[test]
    fn a_register_has_a_column_for_every_ledger_and_messages_a_link() {
        let desk = Desk::new("columnar");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create Freight --under "Indirect Incomes""#,
            "ledger update Asha --phone 098765-43210",
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-02 --due 2026-05-12 --line "Bolt;qty=4;rate=20" --charge Freight=15"#,
            r#"invoice create --kind sale --party Asha --number S2 --date 2026-05-03 --due 2026-06-12 --line "Bolt;qty=2;rate=20""#,
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Bolt;qty=10;rate=7""#,
        ] {
            run(line);
        }
        let sales = run("report columnar sales --from 2026-05-01 --to 2026-05-31");
        assert_eq!(sales["rows"].as_array().unwrap().len(), 3, "{sales}");
        let first = &sales["rows"][0];
        assert_eq!(
            (&first["party"], &first["total"]),
            (&json!("Asha"), &json!("95.00"))
        );
        assert_eq!(
            (&first["sales"], &first["freight"]),
            (&json!("80.00"), &json!("15.00"))
        );
        assert_eq!(sales["rows"][2]["sales"], "120.00");
        let bought = run("report columnar purchase --from 2026-05-01 --to 2026-05-31 --groups");
        assert_eq!(bought["rows"][0]["purchase_accounts"], "70.00", "{bought}");

        let all = run("message reminder Asha --as-of 2026-05-31");
        assert_eq!(all["to"], "+919876543210");
        assert!(all["text"].as_str().unwrap().contains("₹135.00"), "{all}");
        assert!(all["link"]
            .as_str()
            .unwrap()
            .starts_with("https://wa.me/919876543210?text=Dear%20Asha"));
        let late = run("message reminder Asha --as-of 2026-05-31 --overdue 0");
        assert!(late["text"].as_str().unwrap().contains("₹95.00"), "{late}");
        assert!(run("message invoice S2")["text"]
            .as_str()
            .unwrap()
            .contains("3 May 2026"));
        desk.refused(
            &["message", "invoice", "S2", "--phone", "12345"],
            1,
            "country code",
        );
        desk.refused(&["message", "reminder", "Metro"], 1, "nothing to pay");
    }

    #[test]
    fn a_company_is_deleted_and_the_other_stays() {
        let desk = Desk::new("company-delete");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let before = run("report trial-balance --company Traders --to 2026-06-30");
        for line in [
            r#"company create "Try out""#,
            r#"ledger create Bank --under "Bank Accounts" --opening 500 --company "Try out""#,
            r#"ledger create Asha --under "Sundry Debtors" --company "Try out""#,
            r#"ledger create Sales --under "Sales Accounts" --company "Try out""#,
            r#"unit create Nos --company "Try out""#,
            r#"item create Bolt --unit Nos --company "Try out""#,
            r#"invoice create --kind sale --party Asha --number T1 --line "Bolt;qty=5;rate=20" --company "Try out""#,
            r#"party receive Asha --bank Bank --amount 50 --bill T1=50 --company "Try out""#,
        ] {
            run(line);
        }
        desk.refused(&["company", "delete", "try out"], 1, "exactly");
        desk.refused(&["company", "delete", "Try out"], 1, "--vouchers 3");
        run(r#"company delete "Try out" --vouchers 3"#);
        assert_eq!(run("company list")["rows"].as_array().unwrap().len(), 1);
        assert_eq!(run("report trial-balance --to 2026-06-30"), before);
        let check = run("database check");
        assert!(!check.to_string().contains("rong"), "{check}");
        run("audit verify");
    }

    #[test]
    fn unusual_entries_are_pointed_out_and_edits_keep_cost_shares() {
        let desk = Desk::new("cautions");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let check = |answer: &Value| answer["check"].to_string();
        run("ledger terms Asha --credit-limit 100");
        run("centre create North");
        run("centre create South");
        let sale = run(
            r#"voucher post --type sales --date 2026-05-01 --debit Asha=150 --credit Sales=150"#,
        );
        assert!(
            check(&sale).contains("over the credit limit of 100.00"),
            "{sale}"
        );
        let pay = run(
            "voucher post --type payment --date 2026-05-02 --debit Rent=5000 --credit Bank=5000",
        );
        assert!(
            check(&pay).contains("Bank is overdrawn by 4,000.00"),
            "{pay}"
        );
        let again = run(
            "voucher post --type payment --date 2026-05-02 --debit Rent=5000 --credit Bank=5000",
        );
        assert!(
            check(&again).contains("has the same payment of 5,000.00 for Rent"),
            "{again}"
        );
        let short = run(
            r#"invoice create --kind sale --party Asha --date 2026-05-03 --over-limit --line "Bolt;qty=500;rate=1""#,
        );
        assert!(check(&short).contains("Bolt is short by 400"), "{short}");
        run(
            r#"invoice create --kind purchase --party Metro --date 2026-05-03 --supplier-number A1 --line "Bolt;qty=1;rate=1""#,
        );
        let twice = run(
            r#"invoice create --kind purchase --party Metro --date 2026-05-04 --supplier-number a1 --line "Bolt;qty=1;rate=1""#,
        );
        assert!(check(&twice).contains("entered already"), "{twice}");

        // The shares stay when the voucher is edited, and follow the amount.
        let id = pay["id"].to_string();
        run(&format!(
            "centre allocate --voucher {id} --ledger Rent --share North=3000 --share South=2000"
        ));
        run(&format!("voucher update {id} --narration Shop"));
        run(&format!(
            "voucher update {id} --debit Rent=1000 --credit Bank=1000"
        ));
        let report = run("centre report --to 2026-06-30").to_string();
        assert!(
            report.contains("600.00") && report.contains("400.00"),
            "{report}"
        );

        // Money statements know the usual groups and what was there before.
        let flow = run("report cash-flow --to 2026-06-30");
        assert_eq!(flow["rows"][0]["balance"], "1000.00", "{flow}");
        let paid = run("report receipts-payments --to 2026-06-30");
        assert_eq!(paid["rows"][0]["receipts"], "1000.00", "{paid}");
        assert!(!paid.to_string().contains("Opening"), "{paid}");
        run("ledger cash-flow Rent --as investing");
        assert!(run("report cash-flow --to 2026-06-30")
            .to_string()
            .contains("Investing activities"));
        let funds = run("report funds-flow --to 2026-06-30");
        let total = funds["rows"].as_array().unwrap().last().unwrap();
        assert_eq!(total["source"], total["use"], "{funds}");
        assert!(!funds.to_string().contains("Capital"), "{funds}");

        // One type can be locked on its own.
        run(r#"company lock --type sales --through 2026-05-31 --reason Filed"#);
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "sales",
                "--date",
                "2026-05-20",
                "--debit",
                "Asha=1",
                "--credit",
                "Sales=1",
            ],
            1,
            "locked through 2026-05-31",
        );
        run("voucher post --type sales --date 2026-06-01 --debit Asha=1 --credit Sales=1");
        run("company lock --type sales --reason Reopened");
        run("voucher post --type sales --date 2026-05-20 --debit Asha=1 --credit Sales=1");

        // Numbers given by hand do not lead another series on.
        run("voucher-type save MJ --base journal --numbering manual");
        run("voucher post --type MJ --number X1 --date 2026-06-01 --debit Rent=1 --credit Sales=1");
        let next =
            run("voucher post --type journal --date 2026-06-01 --debit Rent=1 --credit Sales=1");
        assert_eq!(next["number"], "1", "{next}");
        desk.refused(
            &[
                "ledger",
                "create",
                "X",
                "--under",
                "Sundry Debtors",
                "--gstin",
                "29AAFCK4521L1Z0",
            ],
            1,
            "not a valid GSTIN",
        );
    }

    #[test]
    fn a_company_starts_ready_and_users_have_limits() {
        let desk = Desk::new("limits-2");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("company create Kaveri --gstin 29AAGCB7383J1Z4 --ledgers");
        assert_eq!(run("company show")["state"], "Karnataka");
        run("ledger create HDFC --under \"Bank Accounts\" --opening 50000");
        run("ledger create Rent --under \"Indirect Expenses\"");
        let stray = run(
            r#"voucher post --type payment --debit "Bank Charges=500" --debit "Input CGST=45" --debit "Input SGST=45" --credit HDFC=590"#,
        );
        assert!(
            stray["check"].to_string().contains("in no return"),
            "{stray}"
        );
        assert!(
            run(&format!("gst check --from 2026-04-01 --to {}", today()))
                .to_string()
                .contains("in no return")
        );

        let mut store = Store::open(&desk.0).unwrap();
        let company = store.companies().unwrap()[0].id;
        store
            .create_user("Asha", "long enough", crate::access::Role::Owner)
            .unwrap();
        let dev = store
            .create_user("Dev", "long enough", crate::access::Role::Entry)
            .unwrap();
        let limits = crate::controls::UserLimits {
            types: vec!["Payment".into()],
            days_back: Some(3),
            amount: Some(100_000),
        };
        store.set_user_limits(dev, &limits).unwrap();
        assert_eq!(store.user_limits(dev).unwrap(), limits);
        store.sign_in("Dev", "long enough").unwrap();
        assert!(store.set_user_limits(dev, &Default::default()).is_err());
        let ledger = |store: &Store, name: &str| {
            store
                .ledgers(company)
                .unwrap()
                .into_iter()
                .find(|l| l.name == name)
                .unwrap()
                .id
        };
        let (rent, bank) = (ledger(&store, "Rent"), ledger(&store, "HDFC"));
        let mut post = |kind: crate::VoucherKind, date: &str, amount: i64| -> Result<i64> {
            store.as_one(true, |store| {
                store.post_voucher_draft(
                    company,
                    crate::VoucherDraft {
                        kind,
                        reference: "",
                        date,
                        narration: "",
                        party_lines: &[],
                        postings: &[
                            crate::Posting {
                                ledger_id: rent,
                                amount,
                            },
                            crate::Posting {
                                ledger_id: bank,
                                amount: -amount,
                            },
                        ],
                    },
                )
            })
        };
        let now = today();
        post(crate::VoucherKind::Payment, &now, 100_000).unwrap();
        let says = |result: Result<i64>| result.unwrap_err().to_string();
        assert!(says(post(crate::VoucherKind::Payment, &now, 100_001)).contains("over your limit"));
        assert!(says(post(crate::VoucherKind::Journal, &now, 1)).contains("only enter Payment"));
        assert!(says(post(crate::VoucherKind::Payment, "2026-04-01", 1)).contains("days back"));

        // Turning another type into one's own is no way round the limit.
        let paid = post(crate::VoucherKind::Payment, &now, 100).unwrap();
        store.sign_in("Asha", "long enough").unwrap();
        let ravi = store
            .create_user("Ravi", "long enough", crate::access::Role::Accountant)
            .unwrap();
        let limits = crate::controls::UserLimits {
            types: vec!["Journal".into()],
            ..Default::default()
        };
        store.set_user_limits(ravi, &limits).unwrap();
        store.sign_in("Ravi", "long enough").unwrap();
        let mut change = |voucher: i64, narration: &str| -> Result<()> {
            store.as_one(true, |store| {
                store.update_voucher_with_reference(
                    company,
                    voucher,
                    crate::VoucherKind::Journal,
                    "J1",
                    &now,
                    narration,
                    &[
                        crate::Posting {
                            ledger_id: rent,
                            amount: 100,
                        },
                        crate::Posting {
                            ledger_id: bank,
                            amount: -100,
                        },
                    ],
                )
            })
        };
        let refused = change(paid, "").unwrap_err().to_string();
        assert!(refused.contains("only enter Journal"), "{refused}");
    }

    #[test]
    fn invoices_take_packings_addresses_notes_and_landed_costs() {
        let desk = Desk::new("extras");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"company create Kaveri --gstin 29AAGCB7383J1Z4 --address "4 Main Road, Bengaluru" --pincode 560001 --ledgers"#,
            r#"ledger create Asha --under "Sundry Debtors" --state Karnataka --address "1 Hill Road, Mysuru" --pincode 570001"#,
            r#"ledger create Metro --under "Sundry Creditors" --state Karnataka"#,
            r#"ledger create Freight --under "Direct Expenses""#,
            "unit create Nos",
            "item create Shirt --unit Nos --hsn 6205 --opening-qty 100 --opening-value 1000",
            r#"gst set-rate --item Shirt --hsn 6205 --gst-rate 5 --above-price 2500 --above-rate 18 --from 2026-04-01"#,
            "item unit Shirt --unit Box --holds 12",
            r#"ledger address Asha --name Chennai --address "9 Beach Road, Chennai" --state "Tamil Nadu" --pincode 600001"#,
        ] {
            run(line);
        }
        let show = |line: &str| {
            let made = run(line);
            (
                made["total"].as_str().unwrap().to_owned(),
                made["voucher"].to_string(),
                made["number"].as_str().unwrap().to_owned(),
            )
        };
        let sale = "invoice create --kind sale --party Asha --date 2026-05-01";
        // Two boxes of twelve at 1200 a box.
        let (total, _, number) = show(&format!(
            r#"{sale} --line "Shirt;qty=2 Box;rate=1200;note=Blue, size 40" --ship-to Chennai"#
        ));
        assert_eq!(total, "2520.00");
        let way = run(&format!(
            "gst eway {number} --vehicle KA01AB1234 --distance 350"
        ));
        let bill = &way["billLists"][0];
        assert_eq!(
            (
                &bill["transType"],
                &bill["toPincode"],
                &bill["actualToStateCode"],
                &bill["toStateCode"]
            ),
            (&json!(2), &json!(600001), &json!(33), &json!(29)),
            "{way}"
        );
        // The dearer piece has the higher rate, and a price may hold its tax.
        assert_eq!(
            show(&format!(r#"{sale} --line "Shirt;qty=1;rate=3000""#)).0,
            "3540.00"
        );
        assert_eq!(
            show(&format!(r#"{sale} --line "Shirt;qty=2;rate-with-tax=105""#)).0,
            "210.00"
        );
        assert_eq!(
            show(&format!(
                r#"{sale} --line "Shirt;qty=1;rate-with-tax=3540""#
            ))
            .0,
            "3540.00"
        );
        // Billed for nine of ten, and a charge of two percent without tax.
        assert_eq!(
            show(&format!(
                r#"{sale} --line "Shirt;qty=10;billed=9;rate=100" --charge Freight=2%"#
            ))
            .0,
            "963.00"
        );
        let stock = run("report stock --to 2026-05-01");
        assert_eq!(stock["rows"][0]["closing"], "62", "{stock}");

        // Freight on a purchase is part of what the goods cost.
        run(r#"item create Lamp --unit Nos"#);
        let bought = run(
            r#"invoice create --kind purchase --party Metro --date 2026-05-02 --line "Lamp;qty=10;rate=100" --goods-cost Freight=200 --no-gst"#,
        );
        assert_eq!(bought["total"], "1200.00");
        let stock = run("report stock --to 2026-05-02");
        assert_eq!(stock["rows"][0]["closing_value"], "1200.00", "{stock}");
        // Editing keeps what was not given again.
        let mut store = Store::open(&desk.0).unwrap();
        let company = store.companies().unwrap()[0].id;
        let voucher = store.trade_vouchers(company).unwrap()[0].0;
        let printed = store.tax_document_html(company, voucher).unwrap();
        for text in ["Blue, size 40", "9 Beach Road", "2 Box"] {
            assert!(printed.contains(text), "{text}");
        }
        let super::entry::SavedEntry::Invoice(values) =
            super::entry::saved_entry(&mut store, company, voucher).unwrap()
        else {
            panic!("the invoice cannot be edited");
        };
        assert_eq!(values["line"][0]["unit"], "Box", "{values:?}");
        assert_eq!(values["line"][0]["note"], "Blue, size 40");
        desk.refused(
            &[
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                "Asha",
                "--line",
                "Shirt;qty=1 Bag;rate=1",
            ],
            1,
            "no unit Bag",
        );
    }

    #[test]
    fn vouchers_follow_their_kind_and_mark_bills() {
        let desk = Desk::new("kinds");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "contra",
                "--debit",
                "Bank=1",
                "--credit",
                "Capital=1",
            ],
            1,
            "Capital is neither",
        );
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "payment",
                "--debit",
                "Rent=1",
                "--credit",
                "Capital=1",
            ],
            1,
            "needs a cash or bank",
        );
        run(
            r#"voucher post --type journal --date 2026-05-01 --debit Asha=900 --credit Sales=900 --bill "Asha; name=OLD-1; kind=new; due=2026-05-10""#,
        );
        run(
            r#"voucher post --type receipt --date 2026-05-02 --debit Bank=400 --credit Asha=400 --bill "Asha; name=old-1""#,
        );
        let open = run("report outstanding --as-of 2026-05-31").to_string();
        assert!(
            open.contains("OLD-1") && open.contains("500.00") && open.contains("2026-05-10"),
            "{open}"
        );
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "journal",
                "--debit",
                "Rent=5",
                "--credit",
                "Asha=5",
                "--bill",
                "Asha; name=NONE",
            ],
            1,
            "no open bill NONE",
        );

        run(r#"ledger create Lender --under "Unsecured Loans""#);
        run("ledger terms Lender --interest-rate 12");
        run("voucher post --type receipt --date 2026-05-01 --debit Bank=36500 --credit Lender=36500");
        run("voucher post --type payment --date 2026-05-11 --debit Lender=6500 --credit Bank=6500");
        // Ten days on 36500 and twenty one on 30000 at 12 percent.
        let interest = run("report balance-interest Lender --from 2026-05-01 --to 2026-05-31");
        assert_eq!(interest["rows"][2]["interest"], "-327.12", "{interest}");
        run("interest post Lender --to-ledger Rent --from 2026-05-01 --to 2026-05-31");

        run("note create --kind sale --party Asha --number D1 --date 2026-05-03 --line Bolt;qty=2;rate=50");
        run("note create --kind sale --party Asha --number D2 --date 2026-05-04 --line Bolt;qty=3;rate=50");
        let both = run("note invoice D1 --also D2 --date 2026-05-05 --ledger Sales --no-gst");
        assert_eq!(both["total"], "250.00", "{both}");
        run("order create --kind sale --party Asha --number S1 --date 2026-05-05 --line Bolt;qty=2;rate=50;discount=10%");
        assert_eq!(
            run("order invoice S1 --date 2026-05-06 --ledger Sales --no-gst")["total"],
            "90.00"
        );
        run(r#"ledger create Cash --under "Cash-in-Hand""#);
        let paid = run(
            r#"voucher post --type payment --date 2026-05-07 --debit Rent=20000 --credit Cash=20000"#,
        );
        assert!(paid["check"].to_string().contains("paid in cash"), "{paid}");
    }

    #[test]
    fn a_month_changed_after_payment_is_noticed() {
        let desk = Desk::new("late-2");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"company create Kaveri --gstin 29AAGCB7383J1Z4 --ledgers"#,
            r#"ledger create Asha --under "Sundry Debtors" --state Karnataka"#,
            r#"ledger create Bank --under "Bank Accounts" --opening 100000 --opening-date 2026-04-01"#,
            "unit create Nos",
            "item create Bolt --unit Nos --hsn 7318 --opening-qty 100 --opening-value 1000",
            "gst set-rate --item Bolt --hsn 7318 --gst-rate 18 --from 2026-04-01",
            "invoice create --kind sale --party Asha --date 2026-05-05 --line Bolt;qty=1;rate=1000",
            "gst pay --month 2026-05 --bank Bank --challan 1 --date 2026-06-18",
        ] {
            run(line);
        }
        let due = || run("report due-dates --from 2026-05-01 --to 2026-06-30").to_string();
        assert!(!due().contains("changed after it was paid"), "{}", due());
        run(
            "invoice create --kind sale --party Asha --date 2026-05-28 --line Bolt;qty=1;rate=2000",
        );
        assert!(
            due().contains("changed after it was paid") && due().contains("360.00"),
            "{}",
            due()
        );
    }

    #[test]
    fn invoices_go_by_every_number_people_know() {
        let desk = Desk::new("known-numbers");
        desk.traders();
        let line = "item=Bolt;qty=2;rate=50";
        // A voucher first, so that voucher and invoice ids differ.
        desk.ok(&[
            "voucher",
            "post",
            "--type",
            "payment",
            "--date",
            "2026-05-01",
            "--debit",
            "Rent=10",
            "--credit",
            "Bank=10",
        ]);
        let sale = desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "Asha",
            "--date",
            "2026-05-02",
            "--number",
            "7",
            "--line",
            line,
        ]);
        let buy = [
            "invoice",
            "create",
            "--kind",
            "purchase",
            "--party",
            "Metro",
            "--date",
            "2026-05-03",
            "--supplier-number",
            "NC/118",
            "--line",
            line,
        ];
        let bought = desk.ok(&[&buy[..], &["--number", "7"]].concat());
        assert_ne!(sale["id"], sale["voucher"]);

        desk.refused(&["invoice", "show", "7"], 1, "sale 7");
        assert_eq!(
            desk.ok(&["invoice", "show", "purchase 7"])["party"],
            "Metro"
        );
        assert_eq!(desk.ok(&["invoice", "show", "sale 7"])["party"], "Asha");
        assert_eq!(desk.ok(&["invoice", "show", "nc/118"])["id"], bought["id"]);
        for name in [
            format!("#{}", sale["id"]),
            format!("voucher {}", sale["voucher"]),
            "sale 7".into(),
        ] {
            let page = desk
                .ok(&["invoice", "print", &name, "--format", "html"])
                .to_string();
            assert!(page.contains("Asha"), "{name}");
        }

        // The number on the supplier's bill settles it, and entering it twice is told.
        let again = desk
            .ok(&[&buy[..], &["--number", "8"]].concat())
            .to_string();
        assert!(again.contains("entered already, as 7"), "{again}");
        desk.refused(
            &[
                "party",
                "pay",
                "--party",
                "Metro",
                "--bank",
                "Bank",
                "--date",
                "2026-05-04",
                "--bill",
                "XX=5",
            ],
            1,
            "Open: ",
        );
        desk.ok(&[
            "party",
            "pay",
            "--party",
            "Metro",
            "--bank",
            "Bank",
            "--date",
            "2026-05-04",
            "--bill",
            "NC/118=40",
        ]);
        assert_eq!(
            desk.ok(&["invoice", "show", "purchase 7"])["outstanding"],
            "60.00"
        );

        // Another party takes over the same lines.
        desk.ok(&["ledger", "create", "Ravi", "--under", "Sundry Debtors"]);
        desk.ok(&["invoice", "update", "sale 7", "--party", "Ravi"]);
        let moved = desk.ok(&["invoice", "show", "sale 7"]);
        assert_eq!(
            (moved["party"].as_str(), moved["total"].as_str()),
            (Some("Ravi"), Some("100.00"))
        );
        let gone = desk
            .ok(&["voucher", "delete", &sale["voucher"].to_string()])
            .to_string();
        assert!(gone.contains("Sales 7 of 2026-05-02 for 100.00"), "{gone}");
    }

    #[test]
    fn agents_may_write_amounts_as_an_object() {
        let list = |value: Value| pairs(&value);
        assert_eq!(list(json!({"Rent": 500})), [json!("Rent=500")]);
        assert_eq!(
            list(json!({"ledger": "Rent", "amount": "5.50"})),
            [json!("Rent=5.50")]
        );
        assert_eq!(list(json!("Rent=5")), [json!("Rent=5")]);
    }

    #[test]
    fn a_month_of_salaries_and_dues_is_paid_in_one_go() {
        let desk = Desk::new("month-dues");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "ledger create Salaries --under \"Indirect Expenses\"",
            "ledger create \"Salary payable\" --under \"Current Liabilities\"",
            "ledger create \"PF payable\" --under \"Duties & Taxes\"",
            "ledger create \"PT payable\" --under \"Duties & Taxes\"",
            "employee create Ravi --code E1 --payable \"Salary payable\"",
            "employee create Mina --code E2 --payable \"Salary payable\"",
            "pay-head create Basic --kind earning --ledger Salaries",
            "pay-head create PF --kind deduction --ledger \"PF payable\"",
            "pay-head create PT --kind deduction --ledger \"PT payable\"",
            "pay-head use PF --for pf",
            "pay-head use PT --for professional-tax",
            "payroll post --employee E1 --from 2026-04-01 --to 2026-04-30 --date 2026-04-30 --pay Basic=300 --pay PF=36 --pay PT=2",
            "payroll post --employee E2 --from 2026-04-01 --to 2026-04-30 --date 2026-04-30 --pay Basic=200 --pay PF=24 --pay PT=2",
            "payroll post --employee E1 --from 2026-05-01 --to 2026-05-31 --date 2026-05-31 --pay Basic=300 --pay PF=36",
        ] {
            run(line);
        }
        let ahead = run("report cash-projection --as-of 2026-05-01 --by month --periods 2");
        let first = &ahead["rows"][0];
        assert_eq!(first["salaries"], "-436.00", "{ahead}");
        assert_eq!(first["taxes_and_dues"], "-64.00", "{ahead}");

        let paid = run("payroll pay --month 2026-04 --bank Bank --date 2026-05-02");
        assert_eq!(paid["paid"].as_array().unwrap().len(), 2, "{paid}");
        assert!(
            paid["message"].as_str().unwrap().contains("436.00"),
            "{paid}"
        );
        desk.refused(
            &[
                "payroll",
                "pay",
                "--month",
                "2026-04",
                "--bank",
                "Bank",
                "--date",
                "2026-05-02",
            ],
            1,
            "No salary is owed",
        );

        // Only April is paid over, though May is already posted.
        let pf = run("payroll deposit 2026-04 --what pf --bank Bank --date 2026-05-12").to_string();
        assert!(pf.contains("60.00 paid"), "{pf}");
        desk.refused(
            &[
                "payroll",
                "deposit",
                "2026-04",
                "--what",
                "pf",
                "--bank",
                "Bank",
                "--date",
                "2026-05-12",
            ],
            1,
            "Nothing is left",
        );
        let may =
            run("payroll deposit 2026-05 --what pf --bank Bank --date 2026-06-12").to_string();
        assert!(may.contains("36.00 paid"), "{may}");
        let tax =
            run("payroll deposit 2026-04 --what professional-tax --bank Bank --date 2026-05-09")
                .to_string();
        assert!(tax.contains("4.00 paid"), "{tax}");
    }

    #[test]
    fn a_bank_line_settles_the_bills_it_pays() {
        let desk = Desk::new("line-bills");
        desk.traders();
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "Asha",
            "--date",
            "2026-05-02",
            "--number",
            "S1",
            "--line",
            "Bolt; qty=2; rate=50",
        ]);
        let path = desk.0.with_extension("lines.csv");
        std::fs::write(
            &path,
            "Date,Description,Amount\n2026-05-05,NEFT ASHA,70\n2026-05-06,NEFT ASHA AGAIN,45\n",
        )
        .unwrap();
        desk.ok(&["bank", "import", "Bank", "--file", path.to_str().unwrap()]);
        std::fs::remove_file(&path).unwrap();
        let lines = desk.ok(&["bank", "lines", "Bank", "--open", "--as-of", "2026-05-31"]);
        let id = |at: usize| lines["rows"][at]["id"].to_string();
        desk.ok(&[
            "bank",
            "enter",
            "Bank",
            "--statement",
            &id(0),
            "--ledger",
            "Asha",
            "--bill",
            "S1=70",
        ]);
        assert_eq!(desk.ok(&["invoice", "show", "S1"])["outstanding"], "30.00");
        // What no bill takes stays on account and can be used later.
        desk.ok(&[
            "bank",
            "enter",
            "Bank",
            "--statement",
            &id(1),
            "--ledger",
            "Asha",
            "--oldest",
        ]);
        assert_eq!(desk.ok(&["invoice", "show", "S1"])["outstanding"], "0.00");
        let left = desk.ok(&["advance", "list", "--as-of", "2026-05-31"]);
        assert_eq!(left["rows"][0]["left"], "15.00", "{left}");
        let open = desk.ok(&["bank", "lines", "Bank", "--open", "--as-of", "2026-05-31"]);
        assert!(open["rows"].as_array().unwrap().is_empty(), "{open}");
    }

    #[test]
    fn payments_without_tax_go_on_the_statements() {
        let desk = Desk::new("untaxed");
        desk.traders();
        let call = |line: &str| {
            let words = words(line);
            desk.call(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let run = |line: &str| {
            let (code, value) = call(line);
            assert_eq!(code, 0, "{line}: {value}");
            value
        };
        for line in [
            r#"ledger create "TDS Payable" --under "Duties & Taxes""#,
            r#"ledger create Globex --under "Sundry Creditors" --country Singapore"#,
            r#"tds setup --ledger "TDS Payable""#,
            r#"tds section "Payments abroad" --rate 20.8 --no-pan-rate 20.8 --code 1057 --ledger "TDS Payable""#,
            r#"company update --address "12 Long Bazaar Street" --state Maharashtra --pincode 411005 --email office@traders.example --phone 2055501234"#,
            r#"tds deductor --tan pnet01234f --pan AABCT1234C --kind company --person "S. Rao" --designation Director --person-pan ABCPR1234K"#,
            "tds foreign-party Globex --status company",
        ] {
            run(line);
        }
        let file = |form: &str| {
            call(&format!(
                "tds return-file --form {form} --quarter Q1 --year 2026"
            ))
        };
        let records = |form: &str| -> Vec<Vec<String>> {
            let (code, value) = file(form);
            assert_eq!(code, 0, "{value}");
            value["text"]
                .as_str()
                .unwrap()
                .lines()
                .map(|line| line.split('^').map(str::to_owned).collect())
                .collect()
        };
        let abroad = r#"tds deduct --section "Payments abroad" --party Globex --nature other"#;

        // Free of tax under a treaty, on a nil challan. Without a PAN that is reason C.
        run(&format!(
            "{abroad} --amount 70000 --date 2026-05-03 --treaty-rate 0"
        ));
        let all = records("144");
        assert_eq!(all.len(), 4);
        assert_eq!(all[2][5], "Y");
        assert_eq!(all[2][11], "0.00");
        assert_eq!([&all[2][12], &all[2][14], &all[2][16]], ["", "", ""]);
        assert_eq!(all[2][18], "30062026");
        assert_eq!([&all[3][19], &all[3][23]], ["70000.00", "0.00"]);
        assert_eq!([&all[3][26], &all[3][27]], ["", "0.0000"]);
        assert_eq!(all[3][31], "C");
        run(r#"tds remove --section "Payments abroad" --party Globex --date 2026-05-03"#);
        assert_ne!(
            call(r#"tds remove --section "Payments abroad" --party Globex --date 2026-05-03"#).0,
            0
        );

        // Beside one with tax, which has a challan of its own.
        run(&format!(
            "{abroad} --amount 50000 --date 2026-05-04 --treaty-rate 0 --reason Z"
        ));
        run(&format!("{abroad} --amount 100000 --date 2026-05-05"));
        run(
            r#"tds deposit --section "Payments abroad" --up-to 2026-06-30 --bank Bank --challan 34 --branch-code 0510001 --date 2026-07-06"#,
        );
        let all = records("144");
        assert_eq!(all[1][3], "2");
        assert_eq!([&all[2][4], &all[2][5]], ["1", "N"]);
        assert_eq!([&all[4][4], &all[4][5]], ["1", "Y"]);
        assert_eq!([&all[5][19], &all[5][31]], ["50000.00", "Z"]);

        // At home a bill below the limit is left out, and one with a reason is not.
        run("tds deduct --section Contracts --party Metro --amount 5000 --date 2026-05-02");
        assert!(file("140").1.to_string().contains("No tax"));
        run("tds deduct --section Contracts --party Metro --amount 6000 --date 2026-05-02 --reason G");
        assert!(file("140").1.to_string().contains("does not explain"));
        let several = call("tds remove --section Contracts --party Metro --date 2026-05-02");
        assert!(several.1.to_string().contains("--amount"));
        run("tds remove --section Contracts --party Metro --date 2026-05-02 --amount 6000");
        run("tds deduct --section Contracts --party Metro --amount 6000 --date 2026-05-02 --reason Y");
        let all = records("140");
        assert_eq!(all.len(), 4);
        assert_eq!([&all[3][19], &all[3][31]], ["6000.00", "Y"]);
    }

    #[test]
    fn payments_abroad_go_on_form_144() {
        let desk = Desk::new("abroad");
        desk.traders();
        let call = |line: &str| {
            let words = words(line);
            desk.call(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let run = |line: &str| {
            let (code, value) = call(line);
            assert_eq!(code, 0, "{line}: {value}");
            value
        };
        run(r#"ledger create "TDS Payable" --under "Duties & Taxes""#);
        run(r#"ledger create Globex --under "Sundry Creditors""#);
        run(r#"tds setup --ledger "TDS Payable""#);
        run(
            r#"tds section "Payments abroad" --rate 20.8 --no-pan-rate 20.8 --code 1057 --ledger "TDS Payable""#,
        );
        run(
            r#"company update --address "12 Long Bazaar Street" --state Maharashtra --pincode 411005 --email office@traders.example --phone 2055501234"#,
        );
        run(
            r#"tds deductor --tan pnet01234f --pan AABCT1234C --kind company --person "S. Rao" --designation Director --person-pan ABCPR1234K"#,
        );
        let deduct = r#"tds deduct --section "Payments abroad" --party Globex --amount 100000 --date 2026-05-02"#;
        assert!(call(deduct).1.to_string().contains("--nature"));
        assert!(call(&format!("{deduct} --nature 71"))
            .1
            .to_string()
            .contains("royalty"));
        assert!(call(&format!(
            "{deduct} --nature royalty --treaty-rate 10 --tax 5"
        ))
        .1
        .to_string()
        .contains("not both"));
        run(&format!(
            "{deduct} --nature dividend --treaty-rate 10 --remittance-form 123456789012345"
        ));
        run(&format!("{deduct} --nature technical-fees --grossed-up"));
        run("tds deduct --section Contracts --party Metro --amount 40000 --date 2026-05-02");
        run(
            r#"tds deposit --section "Payments abroad" --up-to 2026-06-30 --bank Bank --challan 34 --branch-code 0510001 --date 2026-07-06"#,
        );
        run(
            r#"tds deposit --section Contracts --up-to 2026-06-30 --bank Bank --challan 35 --branch-code 0510001 --date 2026-07-06"#,
        );
        let file = |form: &str| {
            call(&format!(
                "tds return-file --form {form} --quarter Q1 --year 2026"
            ))
        };
        let problems = file("144").1.to_string();
        for part in ["--status", "--country", "--tax-id", "address", "phone"] {
            assert!(problems.contains(part), "{part}: {problems}");
        }
        run(
            r#"ledger update Globex --country Singapore --address "1 Harbour Road" --email pay@globex.example --phone "+65 5550 1234""#,
        );
        run("tds foreign-party Globex --status company --tax-id 201912345K");
        let records = |form: &str| -> Vec<Vec<String>> {
            let (code, value) = file(form);
            assert_eq!(code, 0, "{value}");
            value["text"]
                .as_str()
                .unwrap()
                .lines()
                .map(|line| line.split('^').map(str::to_owned).collect())
                .collect()
        };
        let get = |record: &[String], fields: &[usize]| -> Vec<String> {
            fields.iter().map(|at| record[at - 1].clone()).collect()
        };
        let all = records("144");
        assert_eq!(all.len(), 5);
        assert_eq!(get(&all[0], &[3]), ["NS1"]);
        assert_eq!(get(&all[1], &[5, 47]), ["144", "30800.00"]);
        let fields = [8, 12, 14, 15, 16, 17, 21, 24, 28, 30, 31, 32];
        assert_eq!(
            get(&all[3], &fields),
            [
                "PANNOTAVBL",
                "1",
                "N",
                "1057",
                "16",
                "221",
                "N",
                "10000.00",
                "10.0000",
                "B",
                "123456789012345",
                "C"
            ]
        );
        assert_eq!(
            get(&all[3], &[37, 38, 39, 41]),
            [
                "1 Harbour Road",
                "pay@globex.example",
                "6555501234",
                "201912345K"
            ]
        );
        assert_eq!(
            get(&all[4], &fields),
            [
                "PANNOTAVBL",
                "1",
                "N",
                "1057",
                "21",
                "221",
                "Y",
                "20800.00",
                "20.8000",
                "A",
                "",
                "C"
            ]
        );
        // The utility refuses the address where it does not need it.
        assert_eq!(get(&all[4], &[37, 38, 39, 41]), ["", "", "", ""]);
        // The form for residents leaves them out.
        let home = records("140");
        assert_eq!(home.len(), 4);
        assert_eq!(get(&home[3], &[9]), ["Metro"]);
    }

    #[test]
    fn quarterly_tax_statements_follow_the_layout() {
        let desk = Desk::new("statements");
        desk.traders();
        let call = |line: &str| {
            let words = words(line);
            desk.call(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let run = |line: &str| {
            let (code, value) = call(line);
            assert_eq!(code, 0, "{line}: {value}");
            value
        };
        for ledger in [
            "\"TDS Payable\"",
            "\"TCS Payable\"",
            "\"Tax on salaries\"",
            "Payable",
        ] {
            run(&format!(
                "ledger create {ledger} --under \"Duties & Taxes\""
            ));
        }
        run(r#"ledger create Wages --under "Indirect Expenses""#);
        run(r#"tds setup --ledger "TDS Payable" --tcs-ledger "TCS Payable""#);
        run("ledger update Metro --pan AAAFM1234K");
        run("ledger update Asha --pan ABCPA6778G");
        run(r#"tds deduct --section Contracts --party Metro --amount 40000 --date 2026-05-02"#);
        run(
            r#"tds deduct --section "Professional fees" --party Rent --amount 60000 --date 2026-06-02 --tax 3000 --certificate ab12345678"#,
        );
        run(
            r#"tds deduct --section "Sale of scrap" --party Asha --amount 21000 --date 2026-05-02"#,
        );
        let file = |form: &str| {
            call(&format!(
                "tds return-file --form {form} --quarter Q1 --year 2026"
            ))
        };
        let (code, problems) = file("140");
        assert_eq!(code, 1);
        let problems = problems.to_string();
        for part in ["TAN", "PIN code", "Metro: tax of 800.00", "not deposited"] {
            assert!(problems.contains(part), "{part}: {problems}");
        }
        run(
            r#"company update --address "12 Long Bazaar Street, Second Floor, Shivaji Nagar" --state Maharashtra --pincode 411005 --email office@traders.example --phone "+91 20 5550 1234""#,
        );
        run(
            r#"tds deductor --tan pnet01234f --pan AABCT1234C --kind company --person "S. Rao" --designation Director --person-pan ABCPR1234K"#,
        );
        run(
            r#"tds deposit --tax tds --up-to 2026-06-30 --bank Bank --challan 32 --branch-code 0510001 --date 2026-07-06 --interest 50 --fee 200 --cost-ledger Rent"#,
        );
        run(
            r#"tds deposit --tax tcs --up-to 2026-06-30 --bank Bank --challan 00033 --branch-code 0510001 --date 2026-07-06"#,
        );
        let records = |form: &str| -> Vec<Vec<String>> {
            let (code, value) = file(form);
            assert_eq!(code, 0, "{value}");
            let text = value["text"].as_str().unwrap();
            assert!(text.ends_with("\r\n"));
            let records: Vec<Vec<String>> = text
                .lines()
                .map(|line| line.split('^').map(str::to_owned).collect())
                .collect();
            for (index, record) in records.iter().enumerate() {
                assert_eq!(record[0], (index + 1).to_string());
                let fields = match record[1].as_str() {
                    "FH" => 18,
                    "BH" => 72,
                    "CD" => 30,
                    "DD" => 45,
                    other => panic!("{other}"),
                };
                assert_eq!(record.len(), fields);
            }
            records
        };
        // Fields are counted from one in the layout.
        let get = |record: &[String], fields: &[usize]| -> Vec<String> {
            fields.iter().map(|at| record[at - 1].clone()).collect()
        };
        let all = records("140");
        assert_eq!(all.len(), 5);
        assert_eq!(
            get(&all[0], &[3, 4, 7, 8, 9]),
            ["NS1", "R", "D", "PNET01234F", "1"]
        );
        assert_eq!(
            get(
                &all[1],
                &[4, 5, 13, 15, 16, 17, 18, 21, 22, 26, 27, 30, 32, 47, 52]
            ),
            [
                "1",
                "140",
                "PNET01234F",
                "AABCT1234C",
                "202728",
                "202627",
                "Q1",
                "12 Long Bazaar Street,",
                "Second Floor, Shivaji",
                "19",
                "411005",
                "2055501234",
                "K",
                "4050.00",
                "N"
            ]
        );
        assert_eq!(
            get(
                &all[2],
                &[5, 6, 8, 9, 10, 11, 12, 13, 15, 17, 19, 21, 22, 23, 24]
            ),
            [
                "2", "N", "3800.00", "50.00", "200.00", "0.00", "4050.00", "C", "0510001", "00032",
                "06072026", "3800.00", "3800.00", "200", "50.00"
            ]
        );
        assert_eq!(
            get(
                &all[3],
                &[4, 5, 6, 8, 9, 15, 18, 19, 20, 24, 25, 27, 28, 32]
            ),
            [
                "1",
                "1",
                "O",
                "AAAFM1234K",
                "Metro",
                "1024",
                "Y",
                "02052026",
                "40000.00",
                "800.00",
                "800.00",
                "02052026",
                "2.0000",
                ""
            ]
        );
        assert_eq!(
            get(&all[4], &[8, 24, 28, 32, 33]),
            ["PANNOTAVBL", "3000.00", "5.0000", "A", "AB12345678"]
        );
        assert_eq!(get(&all[1], &[49]), [""]);
        let sold = records("143");
        assert_eq!(get(&sold[0], &[3]), ["TC1"]);
        assert_eq!(
            get(&sold[3], &[8, 11, 12, 14, 15, 20, 24, 28]),
            [
                "ABCPA6778G",
                "N",
                "2",
                "N",
                "1073",
                "21000.00",
                "420.00",
                "2.0000"
            ]
        );
        let check = run("tds return-check --quarter Q1 --year 2026 --last-token 123");
        assert!(check["notes"].to_string().contains("15 digits"), "{check}");

        run("pay-head create Basic --kind earning --ledger Wages");
        run(r#"pay-head create Tax --kind deduction --ledger "Tax on salaries""#);
        run("pay-head use Tax --for income-tax");
        run("employee create Ravi --code E1 --payable Payable");
        run("employee details E1 --pan ABCPR9999Q");
        run(
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=200000" --line "Tax;amount=20000""#,
        );
        for month in ["2026-04", "2026-05"] {
            run(&format!("payroll run {month}"));
        }
        run("payroll pay-tax 2026-04 --bank Bank --challan 40 --branch-code 0510001 --date 2026-05-06");
        assert_eq!(
            call("payroll pay-tax 2026-04 --bank Bank --challan 41 --date 2026-05-06").0,
            1
        );
        assert!(file("138")
            .1
            .to_string()
            .contains("2026-05 is not deposited"));
        run("payroll pay-tax 2026-05 --bank Bank --challan 41 --branch-code 0510001 --date 2026-06-06");
        let paid = records("138");
        assert_eq!(get(&paid[0], &[3]), ["SL1"]);
        assert_eq!(get(&paid[1], &[49]), ["0"]);
        assert_eq!(
            get(&paid[4], &[8, 12, 17]),
            ["20000.00", "20000.00", "00041"]
        );
        assert_eq!(
            get(&paid[5], &[4, 5, 8, 9, 15, 20, 24, 28, 29]),
            [
                "1",
                "2",
                "ABCPR9999Q",
                "Ravi",
                "1002",
                "200000.00",
                "20000.00",
                "",
                "06062026"
            ]
        );
        assert_eq!(
            call("tds return-file --form 138 --quarter Q4 --year 2026").0,
            1
        );
    }

    #[test]
    fn trade_reports_and_dues_to_small_suppliers() {
        let desk = Desk::new("trade");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "unit create Kg",
            "item create Wire --unit Kg",
            "invoice create --kind purchase --party Metro --number P1 --date 2026-04-05 --line \"Bolt; qty=100; rate=12\" --line \"Wire; qty=10; rate=50\"",
            "invoice create --kind sale --party Asha --number S1 --date 2026-04-10 --line \"Bolt; qty=50; rate=20\" --line \"Wire; qty=4; rate=80\"",
            "invoice return --invoice S1 --number C1 --date 2026-06-15 --reason Damaged --line \"Bolt; qty=5\"",
            "invoice return --invoice P1 --number D1 --date 2026-06-16 --reason Damaged --line \"Wire; qty=1\"",
            "item reorder Wire --level 10 --quantity 5",
            "party pay --party Metro --bank Bank --bill P1=700 --date 2026-05-10",
            "party pay --party Metro --bank Bank --bill P1=300 --date 2026-06-20",
            "invoice create --kind purchase --party Metro --number P2 --date 2026-07-01 --line \"Wire; qty=1; rate=1000\"",
            "party pay --party Metro --bank Bank --bill P2=400 --date 2026-08-01",
        ] {
            run(line);
        }
        let table = |line: &str| run(line)["rows"].as_array().unwrap().clone();
        let to = "--from 2026-04-01 --to 2026-06-30";
        let bills = table(&format!("report profit {to}"));
        assert_eq!(bills.len(), 3);
        assert_eq!(
            (&bills[0]["cost"], &bills[0]["profit"]),
            (&json!("750.00"), &json!("570.00"))
        );
        assert_eq!(bills[1]["profit"], "-45.00");
        let items = table(&format!("report profit --by item {to}"));
        assert_eq!(items[0]["quantity"], "45");
        assert_eq!(items[0]["profit"], "405.00");
        assert_eq!(items[2]["profit"], "525.00");
        let goods = table(&format!("report trade {to}"));
        assert_eq!(goods[1]["bought"], "9");
        assert_eq!(goods[1]["purchases"], "450.00");
        assert_eq!(goods[1]["average_price"], "80.00");
        assert_eq!(
            table(&format!("report trade --by party --item Wire {to}")).len(),
            3
        );
        let months = table(&format!("report register sales {to}"));
        assert_eq!(
            [&months[0]["amount"], &months[1]["vouchers"]],
            [&json!("1320.00"), &json!(0)]
        );
        let months = table(&format!("report ledger Asha --monthly {to}"));
        assert_eq!(
            [&months[2]["balance"], &months[3]["balance"]],
            ["1320.00", "1220.00"]
        );
        assert_eq!(table("report reorder")[0]["to_order"], "5");
        let store = Store::open(&desk.0).unwrap();
        let company = store.companies().unwrap()[0].id;
        let figures = store.key_figures(company, "2026-06-30").unwrap();
        let rows = table("report profit-loss --to 2026-06-30");
        assert_eq!(
            rows.last().unwrap()["amount"],
            crate::format_amount(figures.profit as i64)
        );
        assert_eq!(figures.profit, 52_500);
        let rows = table("report balance-sheet --as-of 2026-06-30");
        let assets = rows.iter().find(|row| row["particulars"] == "Assets");
        assert_eq!(
            assets.unwrap()["amount"],
            crate::format_amount(figures.assets as i64)
        );

        assert_eq!(table("report msme --as-of 2026-09-30").len(), 1);
        run("ledger msme Metro --size small --udyam udyam-mh-01-0001234 --activity services");
        let dues = table("report msme --as-of 2026-09-30 --bank-rate 6");
        assert_eq!(
            [
                &dues[0]["pay_by"],
                &dues[0]["days_late"],
                &dues[0]["late"],
                &dues[1]["late"]
            ],
            [
                &json!("2026-04-20"),
                &json!(163),
                &json!("650.00"),
                &json!("600.00")
            ]
        );
        let form = &table("report msme-form --from 2026-04-01 --to 2026-09-30")[0];
        assert_eq!(
            [
                &form["paid_within_45_days"],
                &form["paid_after_45_days"],
                &form["owed_up_to_45_days"],
                &form["owed_over_45_days"]
            ],
            ["1100.00", "350.00", "0.00", "1250.00"]
        );
        run("ledger msme Metro --size small --activity trading");
        assert_eq!(table("report msme --as-of 2026-09-30").len(), 1);
        desk.refused(
            &[
                "ledger", "msme", "Metro", "--size", "small", "--udyam", "12",
            ],
            1,
            "UDYAM-MH",
        );

        let payments = "bank payments Bank --from 2026-05-01 --to 2026-06-30";
        assert_eq!(table(payments).len(), 1);
        desk.refused(
            &["ledger", "update", "Metro", "--ifsc", "HDFC123"],
            1,
            "IFSC",
        );
        run("ledger update Metro --account-number \"1234 5678\" --ifsc hdfc0001234");
        let sent = table(payments);
        assert_eq!(
            [
                &sent[0]["account_number"],
                &sent[0]["method"],
                &sent[2]["amount"]
            ],
            ["12345678", "NEFT", "1000.00"]
        );
        // Customers are told to pay into the company's bank, not a supplier's.
        run(
            "invoice create --kind sale --party Asha --number PAY1 --line \"Bolt; qty=1; rate=10\"",
        );
        let page = || {
            let page = run("invoice print PAY1 --format html");
            page.as_str().unwrap().to_owned()
        };
        assert!(!page().contains("Pay to"));
        run("ledger update Bank --account-number 555000111 --ifsc hdfc0004321");
        run("ledger create Second --under \"Bank Accounts\" --account-number 777000222");
        assert!(page().contains("555000111") && !page().contains("12345678"));
        run("company print-setup --bank Second");
        assert!(page().contains("777000222") && !page().contains("555000111"));
        desk.refused(
            &["company", "print-setup", "--bank", "Metro"],
            1,
            "under Bank Accounts",
        );
    }

    #[test]
    fn every_gstin_has_its_own_returns() {
        let desk = gst_company("gstins");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let rows = |line: &str| run(line)["rows"].as_array().unwrap().clone();
        run("gst set-registration Mumbai --gstin 27AAGCB7383J1Z8 --address \"9 Marine Drive, Mumbai\" --pincode 400020");
        desk.refused(
            &[
                "gst",
                "set-registration",
                "Delhi",
                "--gstin",
                "07AAGCB7383J1Z4",
            ],
            1,
            "not valid",
        );
        run("ledger create Bank --under \"Bank Accounts\"");
        let bill = |number: &str, more: &str| {
            run(&format!("invoice create --kind sale --party \"Mumbai Co\" --number {number} --date 2026-06-05 --line \"Lamp; qty=2; rate=500\" {more}"));
        };
        bill("K1", "");
        bill("M1", "--gst-registration mumbai");
        bill("M2", "--gst-registration 27AAGCB7383J1Z8");
        run("invoice return --invoice M2 --number N1 --date 2026-06-20 --reason Broken --line \"Lamp; qty=1\"");
        let total = |more: &str, column: &str| {
            let rows = rows(&format!("gst gstr1 --month 2026-06 --show hsn {more}"));
            rows.last().unwrap()[column]
                .as_str()
                .unwrap_or("")
                .to_owned()
        };
        // From Karnataka it is interstate, from Mumbai it is not.
        assert_eq!([total("", "igst"), total("", "cgst")], ["180.00", "0.00"]);
        let mumbai = "--gst-registration Mumbai";
        assert_eq!(
            [
                total(mumbai, "taxable_value"),
                total(mumbai, "igst"),
                total(mumbai, "cgst")
            ],
            ["1500.00", "0.00", "135.00"]
        );
        let file = run(&format!("gst gstr1-file --month 2026-06 {mumbai}"));
        assert_eq!(file["gstin"], "27AAGCB7383J1Z8");
        let page = run("invoice print M1 --format html");
        let page = page.as_str().unwrap();
        assert!(
            page.contains("27AAGCB7383J1Z8") && page.contains("Marine Drive"),
            "{page}"
        );

        // Both months can be filed, and each GSTIN pays its own tax.
        for more in ["", mumbai] {
            run(&format!(
                "gst filed --return gstr1 --month 2026-06 --arn A1 --date 2026-07-10 {more}"
            ));
            run(&format!(
                "gst pay --month 2026-06 --bank Bank --challan 77 --date 2026-07-18 {more}"
            ));
        }
        assert_eq!(rows("gst filings").len(), 1);
        assert_eq!(rows("gst registrations")[1]["vouchers"], 4);
        for ledger in ["IGST", "\"Output CGST\"", "SGST"] {
            let rows = rows(&format!("report ledger {ledger} --to 2026-07-31"));
            assert_eq!(rows.last().unwrap()["balance"], "0.00", "{ledger}");
        }
        desk.refused(&["gst", "remove-registration", "Mumbai"], 1, "so it stays");
        // A change keeps the GSTIN and its kind of tax.
        run("invoice update M1 --line \"Lamp; qty=3; rate=500\"");
        assert_eq!(total(mumbai, "cgst"), "180.00");
        desk.refused(
            &[
                "invoice",
                "update",
                "M1",
                "--narration",
                "x",
                "--gst-registration",
                "main",
            ],
            1,
            "another GSTIN",
        );
        let due = rows("report due-dates --from 2026-06-01 --to 2026-07-30 --all");
        assert!(
            due.iter().any(|row| row["for"] == "June 2026, Mumbai"),
            "{due:?}"
        );
    }

    #[test]
    fn masters_can_be_changed_and_deleted_while_unused() {
        let desk = Desk::new("masters");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str, reason: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                reason,
            );
        };
        // Groups.
        run("group create North --under \"Sundry Debtors\"");
        run("group create Delhi --under North");
        run("ledger create Zed --under Delhi --alias Z1 --opening 500 --gst-rate 18");
        no("group delete Delhi", "ledgers");
        no("group delete North", "account groups under it");
        no("group update North --under Delhi", "under itself");
        no(
            "group update North --under \"Sales Accounts\"",
            "same category",
        );
        no(
            "group update \"Sundry Debtors\" --rename Customers",
            "built in",
        );
        no("group update Delhi --rename north", "already exists");
        run("group update Delhi --rename \"New Delhi\" --under \"Sundry Debtors\"");
        run("group delete North");
        // Ledgers, by alias too.
        run("ledger update z1 --rename \"Zed & Sons\"");
        no("ledger create Other --under North --alias Z1", "North");
        no("ledger update Asha --alias Z1", "name of another");
        run("ledger opening Z1 0");
        no("ledger opening Z1 0", "no opening balance");
        run("ledger opening Z1 700");
        run("ledger delete Z1");
        no("ledger show Z1", "no ledger");
        run("group delete \"New Delhi\"");
        let trial = run("report trial-balance --to 2026-12-31");
        assert!(!trial.to_string().contains("Zed"));
        run("invoice create --kind sale --party Asha --date 2026-05-05 --line \"Bolt; qty=1; rate=100\" --number S1");
        no("ledger delete Asha", "invoices");
        no("item delete Bolt", "invoices");
        no("unit delete Nos", "stock items");
        // Entered under the wrong head.
        run("ledger create Fuel --under \"Current Assets\"");
        run("voucher post --type payment --date 2026-05-01 --debit Fuel=50 --credit Bank=50");
        run("ledger update Fuel --under \"Indirect Expenses\"");
        let row = desk.row(&["ledger", "list"], "name", "Fuel");
        assert_eq!(row["group"], "Indirect Expenses");
        run("ledger update Bank --under \"Bank OD A/c\"");
        no(
            "ledger update Asha --under \"Indirect Expenses\"",
            "same account category",
        );
        // Items and their units, godowns and groups.
        run("unit create Pcs");
        run("unit create Bag");
        run("stock-group create Metal");
        run("item create Nut --unit Pcs --opening-qty 5 --opening-value 50 --alias N1");
        no("item update Nut --unit Bag", "stock movements");
        run("item update N1 --rename \"Hex nut\" --group Metal --gst-rate 18 --hsn 7318 --supply goods");
        no("stock-group delete Metal", "stock items");
        run("unit update Pcs --rename Pc --decimals 2");
        let row = desk.row(&["item", "list"], "name", "Hex nut");
        assert_eq!(row["unit"], "Pc");
        run("item create Cap --unit Pc");
        run("item update Cap --unit Bag");
        run("item delete \"Hex nut\"");
        run("item delete Cap");
        run("unit delete Pc");
        run("stock-group delete Metal");
        run("godown create Yard");
        run("godown create Shed --under Yard");
        no("godown update Yard --under Shed", "under itself");
        no("godown update Main --rename Shop", "built in");
        run("godown update Shed --top --rename Barn");
        run("godown delete Yard");
        run("item adjust Bolt --qty 1 --value 10 --reason Found --godown Barn");
        no("godown delete Barn", "stock movements");
        // The rest.
        run("centre create Projects");
        run("centre create Site --under Projects");
        run("centre update Site --top");
        run("centre delete Projects");
        run("price set Bolt --price 90 --list Retail --date 2026-04-01");
        run("price-list update Retail --rename Walk-in");
        run("price-list delete Walk-in");
        run("ledger create Payable --under \"Current Liabilities\"");
        run("employee create Ravi --code E1 --payable Payable");
        run("employee update e1 --rename \"Ravi K\" --left 2026-09-30");
        let row = desk.row(&["employee", "list"], "code", "E1");
        assert_eq!(row["left"], "2026-09-30");
        run("pay-head create Basic --kind earning --ledger Rent");
        no("ledger delete Rent", "pay heads");
        run("pay-head update Basic --rename \"Basic pay\"");
        run("pay-head delete \"Basic pay\"");
        run("employee delete E1");
        run("voucher-type save Counter --base sales");
        run("voucher-type delete Counter");
        run("budget create Plan --from 2026-04-01 --to 2027-03-31 --target Rent=1000");
        no("ledger delete Rent", "budgets");
        run("budget delete Plan");
        run("ledger delete Rent");
        let log = run("audit list").to_string();
        assert!(log.contains("Rent"), "{log}");
    }

    #[test]
    fn papers_for_payments_and_emails() {
        let desk = Desk::new("papers");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger update Metro --email metro@example.com --account-number 123456789012 --ifsc HDFC0001234");
        run("ledger create Discount --under \"Indirect Incomes\"");
        run("ledger create Cash --under Cash-in-Hand --opening 5000");
        run("invoice create --kind purchase --party Metro --date 2026-05-05 --number P1 --supplier-number M-77 --line \"Bolt; qty=10; rate=100\"");
        let paid = run("party pay Metro --amount 1190 --bill P1=990 --discount Discount=10 --bank Bank --date 2026-05-20 --cheque 000123");
        let id = paid["id"].to_string();
        run(&format!("cheque set {id} --number UTR9 --mode neft"));
        let page = run(&format!("voucher advice {id} --format html"));
        let page = page.as_str().unwrap();
        for text in [
            "M-77",
            "₹1,190.00",
            "by NEFT UTR9",
            "account ending 9012",
            "Less Discount",
            "-10.00",
            "On account",
            "210.00",
        ] {
            assert!(page.contains(text), "{text}: {page}");
        }
        desk.refused(&["voucher", "advice", "1"], 1, "payment voucher");
        let mail = run(&format!("email advice {id}"));
        assert_eq!(mail["to"], "metro@example.com");
        assert!(mail["message"].as_str().unwrap().contains("1,190.00"));
        run("invoice create --kind sale --party Asha --date 2026-05-06 --number S1 --line \"Bolt; qty=1; rate=500\"");
        desk.refused(&["email", "invoice", "S1"], 1, "no email address");
        desk.refused(
            &["email", "invoice", "S1", "--email", "asha"],
            1,
            "not an email address",
        );
        let mail = run("email invoice S1 --email asha@example.com --subject Hello");
        assert_eq!(mail["subject"], "Hello");
        assert_eq!(mail["attachments"][0], "Invoice S1.pdf");
        run("email statement Asha --email asha@example.com --from 2026-04-01 --to 2026-05-31");
        run("email reminder Asha --email asha@example.com --as-of 2026-12-31");
        // Cheques and cash wait for the bank.
        let got = run("party receive Asha --amount 500 --bank Bank --date 2026-05-21 --cheque 555");
        run(&format!(
            "cheque set {} --number 555 --drawn-on \"SBI Fort\"",
            got["id"]
        ));
        run("voucher post --type contra --date 2026-05-21 --debit Bank=700 --credit Cash=700");
        let slip = run("bank deposit-slip Bank --from 2026-05-01 --to 2026-05-31");
        let rows = slip["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "{slip}");
        assert_eq!(rows[0]["drawn_on"], "SBI Fort");
        assert_eq!(rows[2]["amount"], "1200.00");
        run(&format!(
            "bank clear Bank --voucher {} --date 2026-05-23 --reason Slip",
            got["id"]
        ));
        let slip = run("bank deposit-slip Bank --from 2026-05-01 --to 2026-05-31");
        assert_eq!(slip["rows"].as_array().unwrap().len(), 2, "{slip}");
    }

    #[test]
    fn statements_stand_side_by_side_by_month() {
        let desk = Desk::new("columns");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (month, qty) in [("04", 2), ("05", 3), ("07", 4)] {
            run(&format!("invoice create --kind sale --party Asha --date 2026-{month}-10 --line \"Bolt; qty={qty}; rate=50\""));
            run(&format!("voucher post --type payment --date 2026-{month}-11 --debit Rent={qty} --credit Bank={qty}"));
        }
        let find = |table: &Value, name: &str| {
            table["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["particulars"] == name)
                .unwrap_or_else(|| panic!("{name}: {table}"))
                .clone()
        };
        let by_month = run("report profit-loss --from 2026-04-01 --to 2026-07-15 --by month");
        let net = find(&by_month, "Net profit");
        // Bolts cost 10 each.
        assert_eq!(net["apr_2026"], "78.00", "{by_month}");
        assert_eq!(net["may_2026"], "117.00");
        assert_eq!(net["jun_2026"], "0.00");
        assert_eq!(net["2026_07_01_to_2026_07_15"], "156.00");
        assert_eq!(net["2026_04_01_to_2026_07_15"], "351.00");
        assert_eq!(by_month["subtitle"], "2026-04-01 to 2026-07-15");
        let sheet = run("report balance-sheet --as-of 2026-09-30 --by quarter");
        let assets = find(&sheet, "Closing stock");
        assert_eq!(assets["2026_06_30"], "950.00");
        assert_eq!(assets["2026_09_30"], "910.00");
        assert_eq!(sheet["subtitle"], "As at 2026-09-30");
        let moved = run("report trial-balance --from 2026-04-01 --to 2026-09-30 --by quarter");
        let rent = find(&moved, "Rent");
        assert_eq!(rent["2026_04_01_to_2026_06_30"], "5.00", "{moved}");
        assert_eq!(rent["total"], "9.00");
        let stood = run("report trial-balance --from 2026-04-01 --to 2026-09-30 --by quarter --show closing --group \"Bank Accounts\"");
        let bank = find(&stood, "Bank");
        assert_eq!(bank["2026_06_30"], "995.00", "{stood}");
        assert_eq!(bank["2026_09_30"], "991.00");
        desk.refused(
            &[
                "report",
                "trial-balance",
                "--from",
                "2020-04-01",
                "--to",
                "2026-09-30",
                "--by",
                "month",
            ],
            1,
            "36 columns",
        );
    }

    #[test]
    fn mistaken_orders_and_stock_papers_can_be_deleted() {
        let desk = Desk::new("papers-gone");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let no = |line: &str, reason: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                reason,
            );
        };
        let left = |name: &str| {
            desk.row(&["item", "list"], "name", name)["quantity"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        run("quotation create --kind sale --party Asha --number Q1 --date 2026-04-02 --line \"Bolt; qty=5; rate=50\"");
        run("quotation accept Q1 --number O1 --date 2026-04-03");
        run("note create --kind sale --party Asha --number D1 --date 2026-04-05 --order O1 --line \"Bolt; qty=2\"");
        assert_eq!(left("Bolt"), "98");
        no("order delete O1", "Delete the note first");
        run("note invoice D1 --number S1 --date 2026-04-06 --line \"Bolt; qty=2; rate=50\"");
        no("note delete D1", "Delete the invoice first");
        let id = desk.row(
            &[
                "voucher",
                "list",
                "--from",
                "2026-04-01",
                "--to",
                "2026-04-30",
            ],
            "number",
            "S1",
        )["id"]
            .to_string();
        run(&format!("voucher delete {id}"));
        run("note delete D1");
        assert_eq!(left("Bolt"), "100");
        run("order delete O1");
        run("quotation accept Q1 --number O2 --date 2026-04-03");
        run("quotation delete Q1");
        run("order show O2");
        run("order delete O2");
        // Stock.
        run("item create Nut --unit Nos");
        run("godown create Yard");
        run("stock journal --out \"Bolt; qty=10\" --in \"Nut; qty=10\" --number J1 --date 2026-04-07");
        assert_eq!((left("Bolt"), left("Nut")), ("90".into(), "10".into()));
        run("stock delete-journal J1");
        assert_eq!((left("Bolt"), left("Nut")), ("100".into(), "0".into()));
        run("recipe create Pack --item Nut --makes 1 --component Bolt=2 --reason New");
        run("recipe make Pack --qty 5 --number M1 --date 2026-04-08");
        run("stock count --line Bolt=80 --number C1 --date 2026-04-09");
        run("item adjust Bolt --qty -3 --reason Lost --date 2026-04-10");
        run("stock dispatch Bolt --qty 4 --from Main --to Yard --number T1 --date 2026-04-11 --reason Move");
        no("recipe delete Pack", "production");
        let entries = run("stock entries --from 2026-04-02 --to 2026-04-30");
        let entries = entries["rows"].as_array().unwrap().clone();
        let kinds: Vec<_> = entries
            .iter()
            .map(|row| row["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["production", "count", "adjustment", "dispatch"]);
        for row in entries.iter().rev() {
            run(&format!(
                "stock delete {} {}",
                row["kind"].as_str().unwrap(),
                row["id"]
            ));
        }
        assert_eq!((left("Bolt"), left("Nut")), ("100".into(), "0".into()));
        run("recipe delete Pack");
        run("item delete Nut");
        run("batch create Bolt --name B1");
        run("batch delete --item Bolt B1");
        no("stock delete count 99", "not found");
        assert_eq!(
            run("report stock --to 2026-04-30")["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn any_report_can_be_filtered_and_sorted() {
        let desk = Desk::new("shape");
        desk.traders();
        for (date, amount) in [
            ("2026-04-02", "50"),
            ("2026-04-03", "900"),
            ("2026-05-04", "70.50"),
        ] {
            let debit = format!("Rent={amount}");
            let credit = format!("Bank={amount}");
            desk.ok(&[
                "voucher", "post", "--type", "payment", "--date", date, "--debit", &debit,
                "--credit", &credit,
            ]);
        }
        let book = [
            "report",
            "ledger",
            "Rent",
            "--from",
            "2026-04-01",
            "--to",
            "2026-05-31",
        ];
        let with = |more: &[&str]| desk.ok(&[&book[..], more].concat());
        let rows = |value: &Value| value["rows"].as_array().unwrap().clone();
        let big = with(&[
            "--where",
            "Debit > 60",
            "--sort",
            "-debit",
            "--columns",
            "Date,Debit",
        ]);
        assert_eq!(rows(&big)[0]["debit"], "900.00", "{big}");
        assert_eq!(rows(&big)[1]["debit"], "70.50");
        assert_eq!(rows(&big)[0].get("balance"), None);
        assert!(big["notes"][0].as_str().unwrap().contains("Debit > 60"));
        let may = with(&["--where", "date>=2026-05-01", "--where", "Debit<100"]);
        assert_eq!(rows(&may)[0]["debit"], "70.50", "{may}");
        let named = desk.ok(&["ledger", "list", "--where", "asha"]);
        assert_eq!(rows(&named)[0]["name"], "Asha");
        // The same under a name.
        let line = "report ledger Rent --where 'Debit > 60' --sort -Debit";
        desk.ok(&["view", "save", "Big rent", "--report", line]);
        let view = desk.ok(&[
            "view",
            "run",
            "big rent",
            "--from",
            "2026-05-01",
            "--to",
            "2026-05-31",
        ]);
        assert_eq!(rows(&view)[0]["debit"], "70.50", "{view}");
        for (line, reason) in [
            ("ledger delete Rent", "cannot be a view"),
            ("report ledger Rent --output x.csv", "Give the others"),
            ("report ledger", "is required"),
            ("report ledger 'Rent", "not closed"),
        ] {
            desk.refused(&["view", "save", "Bad", "--report", line], 1, reason);
        }
        desk.refused(
            &["view", "run", "big rent", "--as-of", "2026-05-01"],
            1,
            "no --as-of",
        );
        desk.ok(&["view", "delete", "Big rent"]);
        assert!(rows(&desk.ok(&["view", "list"])).is_empty());
        desk.refused(&["ledger", "list", "--where", "Size > 3"], 1, "Use one of");
        desk.refused(
            &[
                "group",
                "create",
                "X",
                "--under",
                "Capital Account",
                "--sort",
                "a",
            ],
            2,
            "for reports",
        );
    }

    #[test]
    fn a_class_shares_a_voucher_over_cost_centres() {
        let desk = Desk::new("classes");
        desk.traders();
        desk.ok(&["centre", "create", "North"]);
        desk.ok(&["centre", "create", "South"]);
        desk.refused(
            &["centre", "class", "Offices", "--share", "North=60"],
            1,
            "100 percent",
        );
        desk.ok(&[
            "centre", "class", "Offices", "--share", "North=60", "--share", "South=40",
        ]);
        desk.ok(&[
            "voucher",
            "post",
            "--type",
            "payment",
            "--date",
            "2026-04-05",
            "--debit",
            "Rent=100.01",
            "--credit",
            "Bank=100.01",
            "--centre-class",
            "offices",
        ]);
        let report = desk
            .ok(&[
                "centre",
                "report",
                "--from",
                "2026-04-01",
                "--to",
                "2026-04-30",
            ])
            .to_string();
        assert!(
            report.contains("60.00") && report.contains("40.01"),
            "{report}"
        );
        desk.ok(&["centre", "delete-class", "Offices"]);
        // Usual options under a name. What is typed wins.
        desk.ok(&["ledger", "create", "Freight", "--under", "Indirect Incomes"]);
        desk.ok(&[
            "voucher-class",
            "save",
            "Local",
            "--for",
            "invoice",
            "--options",
            "--ledger Sales --charge Freight=20",
        ]);
        desk.refused(
            &[
                "voucher-class",
                "save",
                "Bad",
                "--for",
                "invoice",
                "--options",
                "--number 5",
            ],
            1,
            "cannot keep",
        );
        let sale = |more: &[&str]| {
            let line = [
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                "Asha",
                "--date",
                "2026-04-06",
                "--line",
                "Bolt; qty=1; rate=50",
                "--class",
                "local",
            ];
            desk.ok(&[&line[..], more].concat())["total"].clone()
        };
        assert_eq!(sale(&[]), "70.00");
        assert_eq!(sale(&["--charge", "Freight=5"]), "55.00");
    }

    #[test]
    fn many_invoices_print_as_one_document() {
        let desk = gst_company("print-run");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (number, day) in [("P1", "05"), ("P2", "06"), ("P3", "20")] {
            run(&format!("invoice create --kind sale --party \"Mumbai Co\" --number {number} --date 2026-06-{day} --line \"Lamp; qty=2; rate=500\""));
        }
        let print = |more: &str| {
            let page = run(&format!("invoice print-run --format html {more}"));
            let page = page.as_str().unwrap().to_owned();
            let sheets = page.matches("class=\"sheet\"").count();
            assert_eq!(page.matches("break-after:page").count(), sheets - 1);
            assert_eq!(page.matches("<body>").count(), 1);
            (sheets, page)
        };
        let (sheets, page) = print("--from 2026-06-01 --to 2026-06-10 --party \"Mumbai Co\"");
        assert_eq!(sheets, 2);
        assert!(page.contains("P1") && page.contains("P2") && !page.contains("P3"));
        assert_eq!(print("P3 P1").0, 2);
        run("invoice reverse P2 --reason Wrong --date 2026-06-07");
        assert_eq!(print("--from 2026-06-01 --to 2026-06-30").0, 2);
        desk.refused(
            &[
                "invoice",
                "print-run",
                "--from",
                "2026-07-01",
                "--to",
                "2026-07-02",
            ],
            1,
            "no invoices",
        );
    }

    #[test]
    fn profit_by_gstin_adds_up_to_the_company() {
        let desk = gst_company("gstin-profit");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("gst set-registration Mumbai --gstin 27AAGCB7383J1Z8");
        run("invoice create --kind sale --party \"Mumbai Co\" --number K1 --date 2026-06-05 --line \"Lamp; qty=2; rate=500\"");
        run("invoice create --kind sale --party \"Mumbai Co\" --number M1 --date 2026-06-06 --line \"Lamp; qty=3; rate=500\" --gst-registration Mumbai");
        let period = "--from 2026-04-01 --to 2026-06-30";
        let split = run(&format!("gst profit-loss {period}"));
        let split = split["rows"].as_array().unwrap();
        let whole = run(&format!("report profit-loss {period}"));
        let whole = whole["rows"].as_array().unwrap();
        assert_eq!(split.len(), whole.len());
        let paise = |value: &Value| {
            let text = value.as_str().unwrap_or("0").replace([',', '.'], "");
            text.parse::<i64>().unwrap()
        };
        for (parts, one) in split.iter().zip(whole) {
            assert_eq!(parts["particulars"], one["particulars"]);
            assert_eq!(parts["total"], one["amount"], "{parts}");
            let sum = paise(&parts["main"]) + paise(&parts["mumbai"]) + paise(&parts["stock"]);
            assert_eq!(sum, paise(&parts["total"]), "{parts}");
        }
        let sales = split.iter().find(|r| r["particulars"] == "Sales").unwrap();
        assert_eq!([&sales["main"], &sales["mumbai"]], ["1000.00", "1500.00"]);
    }

    #[test]
    fn a_gstin_can_number_its_invoices_apart() {
        let desk = gst_company("gstin-series");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let bill = |more: &str| {
            run(&format!("invoice create --kind sale --party \"Mumbai Co\" --date 2026-06-05 --line \"Lamp; qty=1; rate=500\" {more}"));
            let rows = run("invoice list --from 2026-06-01 --to 2026-06-30");
            let rows = rows["rows"].as_array().unwrap().clone();
            rows.iter()
                .map(|r| r["number"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        run("gst set-registration Mumbai --gstin 27AAGCB7383J1Z8");
        // Without a prefix there is one series, and its numbers stay used.
        bill("");
        assert!(bill("--gst-registration Mumbai").contains(&"2".to_owned()));
        run("gst set-registration Mumbai --invoice-prefix MH/{fy}/");
        for number in ["MH/26-27/1", "MH/26-27/2", "MH/26-27/3"] {
            assert!(bill("--gst-registration Mumbai").contains(&number.to_owned()));
        }
        let all = bill("");
        assert!(all.contains(&"3".to_owned()), "{all:?}");
        assert_eq!(all.len(), 6);
        let again = run("voucher renumber sales --from 2026-04-01 --dry-run");
        // Every number stays in the series of its own GSTIN.
        for change in again["changes"].as_array().unwrap() {
            let main = change["voucher"] == 1 || change["voucher"] == 6;
            let new = change["new"].as_str().unwrap();
            assert_eq!(new.starts_with("MH/26-27/"), !main, "{again}");
        }
        for (prefix, words) in [
            ("MH26", "End the invoice prefix"),
            ("MAHARASHTRA/{fy}/", "too long"),
        ] {
            desk.refused(
                &[
                    "gst",
                    "set-registration",
                    "Mumbai",
                    "--invoice-prefix",
                    prefix,
                ],
                1,
                words,
            );
        }
    }

    #[test]
    fn the_command_list_is_consistent() {
        let mut names: Vec<_> = commands().map(|c| c.name).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total);
        for command in commands() {
            assert!(!command.about.ends_with('.'), "{}", command.name);
            let globals = [
                "company",
                "database",
                "format",
                "output",
                "dry-run",
                "with-held",
                "scenario",
                "gst-registration",
                "where",
                "sort",
                "columns",
                "json",
                "help",
            ];
            for option in command.args {
                assert!(
                    !globals.contains(&option.name),
                    "{} {}",
                    command.name,
                    option.name
                );
            }
            assert!(command_help(command).contains(command.about));
        }
        assert_eq!(catalogue()["commands"].as_array().unwrap().len(), total);
    }

    #[test]
    fn stock_by_godown_agrees_with_the_stock_report() {
        let desk = Desk::new("godowns");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "godown create Shop",
            "godown create Yard",
            "item adjust Bolt --qty 7 --value 3.33 --reason Found --date 2026-05-01",
            "item transfer Bolt --from Main --to Shop --qty 33 --reason Display --date 2026-05-02",
            "item transfer Bolt --from Main --to Yard --qty 11 --reason Space --date 2026-05-02",
            "stock dispatch Bolt --from Main --to Shop --qty 5 --number L1 --reason Display --date 2026-05-03",
        ] {
            run(line);
        }
        let dates = "--from 2026-04-01 --to 2026-05-31";
        let plain = run(&format!("report stock {dates}"));
        let plain = plain["rows"].as_array().unwrap();
        let split = run(&format!("report stock --by godown {dates}"));
        let split = split["rows"].as_array().unwrap();
        let cents = |value: &Value| crate::parse_amount(value.as_str().unwrap()).unwrap();
        assert_eq!(
            split.last().unwrap()["value"],
            plain.last().unwrap()["closing_value"]
        );
        let bolts: Vec<_> = split.iter().filter(|row| row["item"] == "Bolt").collect();
        let whole = plain.iter().find(|row| row["item"] == "Bolt").unwrap();
        assert!(bolts.len() >= 3, "{split:?}");
        assert_eq!(
            bolts.iter().map(|row| cents(&row["value"])).sum::<i64>(),
            cents(&whole["closing_value"])
        );
        assert_eq!(
            bolts.iter().map(|row| cents(&row["quantity"])).sum::<i64>(),
            cents(&whole["closing"])
        );
        let shop = run(&format!("report stock --by godown --only Shop {dates}"));
        assert_eq!(shop["rows"].as_array().unwrap().len(), 3);
        assert_eq!(cents(&shop["rows"][1]["quantity"]), 3300);
    }

    #[test]
    fn compound_units_are_made_and_used_on_invoice_lines() {
        let desk = Desk::new("compound");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("unit create Box");
        run(r#"unit create "Box of 12 Nos" --one Box --holds 12 --of Nos"#);
        run(r#"item create Pin --unit "Box of 12 Nos""#);
        desk.refused(&["unit", "create", "Case", "--one", "Box"], 1, "--holds");
        run(
            r#"invoice create --kind purchase --party Metro --number P1 --date 2026-05-01 --line "Pin;qty=2 Box;rate=120""#,
        );
        let stock = run("report stock --from 2026-04-01 --to 2026-05-31");
        let rows = stock["rows"].as_array().unwrap();
        let pin = rows.iter().find(|row| row["item"] == "Pin").unwrap();
        assert_eq!(
            crate::parse_amount(pin["closing"].as_str().unwrap()).unwrap(),
            2400
        );
        assert_eq!(pin["closing_value"], "240.00");
    }

    #[test]
    fn extra_cost_of_a_transfer_adds_to_the_stock_value() {
        let desk = Desk::new("transfer-cost");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("godown create Shop");
        let moved = run("item transfer Bolt --from Main --to Shop --qty 40 --reason Display --date 2026-05-02 --extra-cost 50");
        let worth = |more: &str| {
            let table = run(&format!(
                "report stock --from 2026-04-01 --to 2026-05-31{more}"
            ));
            let last = table["rows"].as_array().unwrap().last().unwrap().clone();
            last.get("closing_value")
                .unwrap_or(&last["value"])
                .as_str()
                .unwrap()
                .to_owned()
        };
        for more in ["", " --valued-at fifo", " --valued-at lifo", " --by godown"] {
            assert_eq!(worth(more), "1050.00", "{more}");
        }
        assert_eq!(worth(" --valued-at last-purchase"), "1000.00");
        let sheet = run("report balance-sheet --as-of 2026-05-31");
        assert!(sheet.to_string().contains("1050.00"), "{sheet}");
        // Goods that come back bring their share of the cost.
        run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-05 --line "Bolt;qty=50;rate=20""#,
        );
        assert_eq!(worth(""), "525.00");
        run("invoice reverse S1 --reason Cancelled --date 2026-05-06");
        assert_eq!(worth(""), "1050.00");
        // Half the goods leave with half of the cost.
        run("item adjust Bolt --qty -50 --reason Lost --date 2026-05-10");
        assert_eq!(worth(""), "525.00");
        assert_eq!(worth(" --by godown"), "525.00");
        run(&format!("stock delete transfer {}", moved["id"]));
        assert_eq!(worth(""), "500.00");
    }

    #[test]
    fn order_lines_carry_their_godown_to_the_invoice() {
        let desk = Desk::new("order-godown");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("godown create Shop");
        run("item transfer Bolt --from Main --to Shop --qty 40 --reason Display --date 2026-05-02");
        run(
            r#"order create --kind sale --party Asha --number O1 --date 2026-05-03 --line "Bolt;qty=10;rate=20;godown=Shop""#,
        );
        assert_eq!(run("order show O1")["lines"][0]["godown"], "Shop");
        run(r#"order invoice O1 --number S0 --date 2026-05-04 --line "Bolt;qty=4;rate=20""#);
        run("order invoice O1 --number S1 --date 2026-05-04");
        let shop = run("report stock --by godown --only Shop --from 2026-04-01 --to 2026-05-31");
        assert_eq!(
            crate::parse_amount(shop["rows"][1]["quantity"].as_str().unwrap()).unwrap(),
            3000
        );
        run(
            r#"order create --kind sale --party Asha --number O2 --date 2026-05-03 --line "Bolt;qty=1;rate=20;godown=Shop""#,
        );
        run("order delete O2");
        run(
            r#"order create --kind sale --party Asha --number O3 --date 2026-05-03 --line "Bolt;qty=9;rate=20;godown=Shop""#,
        );
        run(
            r#"note create --kind sale --order O3 --number N3 --date 2026-05-04 --line "Bolt;qty=4""#,
        );
        let shop = run("report stock --by godown --only Shop --from 2026-04-01 --to 2026-05-31");
        assert_eq!(
            crate::parse_amount(shop["rows"][1]["quantity"].as_str().unwrap()).unwrap(),
            2600
        );
    }

    #[test]
    fn unpaid_leave_lowers_the_salary_and_paid_leave_runs_out() {
        let desk = Desk::new("leave");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let refused = |line: &str, why: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                why,
            );
        };
        for line in [
            r#"ledger create Salaries --under "Indirect Expenses""#,
            r#"ledger create Payable --under "Current Liabilities""#,
            "pay-head create Basic --kind earning --ledger Salaries",
            "employee create Ravi --code E1 --payable Payable --joined 2026-04-01",
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=30000""#,
            "leave type Casual --pay paid --yearly 5",
            "leave type Absent --pay unpaid",
            "leave set E1 --month 2026-04 --type Casual --days 3",
            "leave set E1 --month 2026-04 --type Absent --days 1.5",
        ] {
            run(line);
        }
        let sheet = run("attendance list 2026-04");
        assert_eq!(sheet["rows"][0]["days_paid"], "28.5");
        // 28.5 of 30 days. Paid leave costs nothing.
        let paid = run("payroll run 2026-04");
        assert_eq!(paid["salaries"][0]["gross"], "28500.00");
        let books = run("report trial-balance --as-of 2026-04-30").to_string();
        assert!(books.contains("28500.00"), "{books}");
        run("leave set E1 --month 2026-05 --type Casual --days 1");
        let paid = run("payroll run 2026-05");
        assert_eq!(paid["salaries"][0]["gross"], "30000.00");
        for days in ["0", "1"] {
            for month in ["2026-04", "2026-05"] {
                refused(
                    &format!("leave set E1 --month {month} --type Absent --days {days}"),
                    "is already posted",
                );
            }
        }
        refused(
            "leave set E1 --month 2026-06 --type Casual --days 1.5",
            "1 days of Casual left",
        );
        refused(
            "leave set E1 --month 2026-06 --type Absent --days 31",
            "only 30 days",
        );
        run("attendance set E1 --month 2026-06 --days 20");
        refused(
            "leave set E1 --month 2026-06 --type Absent --days 1",
            "already recorded",
        );
        refused(
            "attendance set E1 --month 2026-04 --days 20",
            "Unpaid leave",
        );
        let left = |day: &str| {
            let table = run(&format!("leave balance --as-of {day}"));
            let rows = table["rows"].as_array().unwrap();
            let row = rows.iter().find(|row| row["leave"] == "Casual").unwrap();
            row["left"].clone()
        };
        assert_eq!(left("2026-04-30"), "2");
        assert_eq!(left("2027-03-31"), "1");
        // A new year starts afresh.
        assert_eq!(left("2027-04-01"), "5");
    }

    #[test]
    fn held_invoices_move_stock_only_when_posted_or_asked_for() {
        let desk = Desk::new("heldstock");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("item create Teak --unit Nos");
        run("ledger create Mill --under \"Sundry Creditors\"");
        let entry = "invoice create --kind purchase --party Mill --date 2026-04-05 --no-gst --line \"Teak;qty=10;rate=50\"";
        let books = |extra: &str| {
            let trial = run(&format!("report trial-balance --as-of 2026-04-30{extra}"));
            let stock = run(&format!("report stock --to 2026-04-30{extra}"));
            (trial["rows"].to_string(), stock["rows"].to_string())
        };
        let before = books("");
        let held = run(&format!("{entry} --hold optional --number P-1"))["id"].to_string();
        assert_eq!(books(""), before);
        let asked = books(" --with-held");
        assert!(
            asked.0.contains("500.00") && asked.1.contains("500.00"),
            "{asked:?}"
        );
        assert_eq!(books(""), before);
        assert_eq!(run("held list")["rows"][0]["amount"], "500.00");
        run(&format!("held post {held}"));
        // Approved, it is the same as what the reports showed with it.
        assert_eq!(books(""), asked);
        assert_eq!(books(" --with-held"), asked);
        desk.refused(&["held", "post", &held], 1, "already posted");
        // A limit does not stop a report, only the approval.
        run("ledger create Shop --under \"Sundry Debtors\"");
        run("ledger terms Shop --credit-limit 100");
        let sale = "invoice create --kind sale --party Shop --date 2026-04-06 --no-gst --line \"Teak;qty=1;rate=90\" --hold optional";
        let first = run(sale)["id"].to_string();
        let second = run(sale)["id"].to_string();
        assert!(books(" --with-held").0.contains("180.00"));
        run(&format!("held post {first}"));
        assert!(books(" --with-held").0.contains("180.00"));
        desk.refused(&["held", "post", &second], 1, "credit limit");
        run(&format!("held drop {second}"));
        let asked = books("");
        let dropped = run(&format!("{entry} --hold optional"))["id"].to_string();
        run(&format!("held drop {dropped}"));
        assert_eq!(books(" --with-held"), asked);
    }

    #[test]
    fn settling_a_foreign_bill_posts_the_exchange_gain_or_loss() {
        let desk = Desk::new("realised");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let balance = |name: &str| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
        run("currency create USD");
        run("currency rate USD --rate 84 --date 2026-05-01");
        run(r#"ledger create Exchange --under "Indirect Incomes""#);
        run(
            r#"invoice create --kind sale --party Asha --date 2026-05-02 --currency USD --line "Bolt;qty=10;rate=100" --no-gst"#,
        );
        let paid = run("party receive --party Asha --bank Bank --currency USD --exchange-rate 85 --date 2026-05-10 --bill 1=400 --exchange-ledger Exchange");
        assert_eq!(paid["amount"], "34000.00");
        assert_eq!(paid["against_bills"], "33600.00");
        assert!(paid["message"].as_str().unwrap().contains("gain of 400.00"));
        assert_eq!(balance("Exchange"), "-400.00");
        assert_eq!(balance("Asha"), "50400.00");
        run("party receive --party Asha --bank Bank --amount 600 --oldest --currency USD --exchange-rate 83 --date 2026-05-20 --exchange-ledger Exchange");
        assert_eq!(balance("Exchange"), "200.00");
        assert_eq!(balance("Asha"), "0.00");
        assert_eq!(balance("Bank"), "84800.00");
        assert_eq!(desk.ok(&["invoice", "show", "1"])["outstanding"], "0.00");
        let page = desk.ok(&[
            "voucher",
            "print",
            &paid["id"].to_string(),
            "--format",
            "html",
        ]);
        assert!(
            page.as_str().unwrap().contains("from <b>Asha</b>"),
            "{page}"
        );
        // Nothing is left for a revaluation to post.
        let again = run("currency revalue --ledger Exchange --date 2026-05-31");
        assert!(again["message"].as_str().unwrap().contains("already"));
        // Taking the receipt back takes the gain back.
        run(&format!(
            "invoice unsettle {} --reason Wrong --date 2026-05-31",
            paid["id"]
        ));
        assert_eq!(balance("Exchange"), "600.00");
        assert_eq!(balance("Asha"), "33600.00");
        run("currency rate USD --rate 84 --date 2026-06-01");
        run(
            r#"invoice create --kind purchase --party Metro --number M1 --date 2026-06-01 --currency USD --line "Bolt;qty=1;rate=100" --no-gst"#,
        );
        let paid = run("party pay --party Metro --bank Bank --currency USD --exchange-rate 86 --date 2026-06-10 --bill M1=100 --exchange-ledger Exchange");
        assert!(paid["message"].as_str().unwrap().contains("loss of 200.00"));
        assert_eq!(balance("Exchange"), "800.00");
        assert_eq!(balance("Metro"), "0.00");
    }

    #[test]
    fn an_opening_balance_splits_into_bills() {
        let desk = Desk::new("splitopening");
        desk.traders();
        desk.ok(&["ledger", "opening", "Asha", "900"]);
        let split = |second: &str| {
            desk.call(&[
                "ledger",
                "opening-bills",
                "Asha",
                "--bill",
                "A1; amount=500; date=2026-02-10; due=2026-03-12",
                "--bill",
                second,
            ])
        };
        let (code, value) = split("A2; amount=300; date=2026-03-01");
        assert_eq!(code, 1);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("add up to 800.00"),
            "{value}"
        );
        let (code, value) = split("A2; amount=400; date=2026-03-01; due=2026-04-15");
        assert_eq!(code, 0, "{value}");
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Asha")["balance"],
            "900.00"
        );
        desk.ok(&[
            "party",
            "receive",
            "--party",
            "Asha",
            "--bank",
            "Bank",
            "--bill",
            "A1=500",
            "--date",
            "2026-04-10",
        ]);
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Asha")["balance"],
            "400.00"
        );
    }

    #[test]
    fn credit_limits_count_notes() {
        let desk = Desk::new("notelimit");
        desk.traders();
        desk.ok(&["ledger", "terms", "Asha", "--credit-limit", "1000"]);
        let note = |kind: &'static str, up: &'static str, down: &'static str| {
            vec![
                "voucher",
                "post",
                "--type",
                kind,
                "--date",
                "2026-06-01",
                "--debit",
                up,
                "--credit",
                down,
            ]
        };
        desk.ok(&note("debit-note", "Asha=900", "Sales=900"));
        let more = note("debit-note", "Asha=300", "Sales=300");
        desk.refused(&more, 1, "over the credit limit");
        desk.ok(&note("credit-note", "Sales=250", "Asha=250"));
        desk.ok(&more);
        let mut over = note("debit-note", "Asha=100", "Sales=100");
        desk.refused(&over, 1, "over the credit limit");
        over.push("--over-limit");
        desk.ok(&over);
    }

    #[test]
    fn a_class_charges_a_percentage_of_the_goods() {
        let desk = Desk::new("classpercent");
        desk.traders();
        desk.ok(&["ledger", "create", "Freight", "--under", "Indirect Incomes"]);
        desk.ok(&[
            "voucher-class",
            "save",
            "Local",
            "--for",
            "invoice",
            "--options",
            "--charge Freight=2% --no-gst",
        ]);
        let made = desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "Asha",
            "--date",
            "2026-06-01",
            "--class",
            "Local",
            "--line",
            "Bolt;qty=10;rate=100",
        ]);
        assert_eq!(made["total"], "1020.00");
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Freight")["balance"],
            "-20.00"
        );
    }

    #[test]
    fn the_gstr1_answer_is_short_and_agrees_with_the_full_one() {
        let desk = gst_company("short-gstr1");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("invoice create --kind sale --party \"Mumbai Co\" --number S1 --date 2026-07-04 --line \"Lamp; qty=2; rate=1500\"");
        let short = run("gst gstr1 --month 2026-07");
        let full = run("gst gstr1 --month 2026-07 --show summary");
        let (short, full) = (
            short["rows"].as_array().unwrap(),
            full["rows"].as_array().unwrap(),
        );
        assert!(short.len() < full.len());
        assert_eq!(short.len(), 2);
        assert_eq!(short.last(), full.last());
        assert!(short.iter().all(|row| full.contains(row)));
        assert_eq!(
            run("gst gstr1 --month 2026-07 --lines"),
            run("gst gstr1 --month 2026-07 --show documents")
        );
    }

    #[test]
    fn outstanding_bills_show_the_suppliers_number() {
        let desk = Desk::new("supplier-number");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run(
            r#"invoice create --kind purchase --party Metro --number P1 --supplier-number MT/77 --date 2026-05-01 --line "Bolt;qty=10;rate=12""#,
        );
        run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Bolt;qty=5;rate=20""#,
        );
        let open = ["report", "outstanding", "--as-of", "2026-05-31"];
        let bill = desk.row(&open, "bill", "P1");
        assert_eq!(bill["supplier_number"], "MT/77");
        assert_eq!(bill["payable"], "120.00");
        assert!(desk.row(&open, "bill", "S1")["supplier_number"]
            .as_str()
            .unwrap_or_default()
            .is_empty());
    }

    #[test]
    fn changes_to_encrypted_books_can_be_undone() {
        let desk = Desk::new("undo-encrypted");
        desk.traders();
        let list = || {
            desk.ok(&[
                "voucher",
                "list",
                "--from",
                "2026-04-01",
                "--to",
                "2027-03-31",
            ])
        };
        let post = [
            "voucher",
            "post",
            "--type",
            "payment",
            "--debit",
            "Rent=100",
            "--credit",
            "Bank=100",
            "--date",
            "2026-05-02",
        ];
        desk.ok(&["database", "encrypt", "--passphrase", "first horse"]);
        assert!(crate::encryption::is_encrypted(&desk.0));
        let empty = list();
        desk.ok(&post);
        let posted = list();
        assert_ne!(empty, posted);
        desk.ok(&["undo"]);
        assert_eq!(list(), empty);
        desk.ok(&["redo"]);
        assert_eq!(list(), posted);
        // A new passphrase, or none, does not lose the list of changes.
        desk.ok(&["database", "encrypt", "--passphrase", "second horse"]);
        desk.ok(&["undo"]);
        assert_eq!(list(), empty);
        desk.ok(&["redo"]);
        desk.ok(&["database", "decrypt"]);
        desk.ok(&["undo"]);
        assert_eq!(list(), empty);
        desk.ok(&["audit", "verify"]);
    }

    #[test]
    fn vouchers_are_renumbered_by_date() {
        let desk = Desk::new("renumber");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (day, number) in [
            ("2026-06-10", "1"),
            ("2026-05-02", "2"),
            ("2026-07-05", "9"),
        ] {
            run(&format!("voucher post --type payment --debit Rent=100 --credit Bank=100 --date {day} --number {number}"));
        }
        let numbers = || -> Vec<(String, String)> {
            let list = run("report day-book --from 2026-04-01 --to 2027-03-31");
            let mut found: Vec<_> = list["rows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["type"] == "Payment")
                .map(|row| {
                    (
                        row["date"].as_str().unwrap().to_owned(),
                        row["number"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            found.sort();
            found
        };
        let only = |list: &[(String, String)]| -> Vec<String> {
            list.iter().map(|(_, n)| n.clone()).collect()
        };
        let before = numbers();
        assert_eq!(only(&before), ["2", "1", "9"]);
        let balances = run("report trial-balance --from 2026-04-01 --to 2027-03-31");
        let seen = run("voucher renumber payment --from 2026-04-01 --dry-run");
        assert_eq!(seen["changes"].as_array().unwrap().len(), 3);
        assert_eq!(numbers(), before);
        let done = run("voucher renumber payment --from 2026-04-01");
        assert_eq!(done["changes"], seen["changes"]);
        assert_eq!(only(&numbers()), ["1", "2", "3"]);
        assert_eq!(
            run("report trial-balance --from 2026-04-01 --to 2027-03-31"),
            balances
        );
        assert!(run("voucher renumber payment --from 2026-04-01")["changes"]
            .as_array()
            .unwrap()
            .is_empty());
        // Nothing changed the second time, so one step goes back.
        run("undo");
        assert_eq!(numbers(), before);

        // Numbers before the first day stay, and the rest follow them.
        run("voucher renumber payment --from 2026-06-01");
        assert_eq!(only(&numbers()), ["2", "3", "4"]);
        run("undo");
        let refused = |words: &str| {
            desk.refused(
                &["voucher", "renumber", "payment", "--from", "2026-04-01"],
                1,
                words,
            );
            assert_eq!(numbers(), before);
        };
        let company = 1;
        let mut store = Store::open(&desk.0).unwrap();
        store
            .set_period_lock(company, Some("2026-05-31"), "Checked")
            .unwrap();
        refused("locked up to 2026-05-31");
        store.set_period_lock(company, None, "Again").unwrap();
        drop(store);
        rusqlite::Connection::open(&desk.0)
            .unwrap()
            .execute("INSERT INTO gst_filings(company_id, kind, from_date, to_date, filed_on, arn, contents) VALUES (1, 'gstr1', '2026-05-01', '2026-05-31', '2026-06-10', 'X', '{}')", [])
            .unwrap();
        refused("return up to 2026-05-31 is filed");
    }

    #[test]
    fn renumbering_keeps_bills_and_suppliers_numbers() {
        let desk = Desk::new("renumber-bills");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run(
            r#"invoice create --kind sale --party Asha --number 8 --date 2026-05-10 --line "Bolt;qty=5;rate=20""#,
        );
        run(
            r#"invoice create --kind sale --party Asha --number 7 --date 2026-05-11 --line "Bolt;qty=5;rate=30""#,
        );
        run("party receive Asha --bank Bank --amount 60 --date 2026-05-12 --oldest");
        let open = ["report", "outstanding", "--as-of", "2026-05-31"];
        assert_eq!(desk.row(&open, "bill", "8")["receivable"], "40.00");
        run("voucher renumber sales --from 2026-04-01");
        assert_eq!(desk.row(&open, "bill", "1")["receivable"], "40.00");
        assert_eq!(desk.row(&open, "bill", "2")["receivable"], "150.00");

        run(
            r#"invoice create --kind purchase --party Metro --number M9 --date 2026-05-01 --line "Bolt;qty=10;rate=12""#,
        );
        desk.refused(
            &["voucher", "renumber", "purchase", "--from", "2026-04-01"],
            1,
            "supplier's own number is not entered",
        );
        assert_eq!(desk.row(&open, "bill", "M9")["payable"], "120.00");
    }

    #[test]
    fn second_names_work_in_entries_and_reports() {
        let desk = Desk::new("second-names");
        desk.traders();
        desk.ok(&["ledger", "update", "Asha", "--alias", "A1"]);
        desk.ok(&["item", "update", "Bolt", "--alias", "B1"]);
        desk.ok(&[
            "invoice",
            "create",
            "--kind",
            "sale",
            "--party",
            "A1",
            "--number",
            "S1",
            "--date",
            "2026-05-10",
            "--line",
            "B1;qty=5;rate=20",
        ]);
        let open = |party: &str| {
            desk.ok(&[
                "report",
                "outstanding",
                "--as-of",
                "2026-05-31",
                "--party",
                party,
            ])
        };
        assert_eq!(open("a1"), open("Asha"));
        let period = ["--from", "2026-04-01", "--to", "2026-05-31"];
        let ledger = |name: &str| desk.ok(&[&["report", "ledger", name][..], &period].concat());
        assert_eq!(ledger("A1"), ledger("Asha"));
        let item = |name: &str| desk.ok(&[&["item", "movements", name][..], &period].concat());
        assert_eq!(item("B1"), item("Bolt"));
    }

    #[test]
    fn profit_and_loss_has_the_heads_of_schedule_three() {
        let desk = Desk::new("schedule-profit");
        desk.traders();
        for line in [
            "group create Finance_costs --under Indirect_Expenses",
            "group create Tax_expense --under Indirect_Expenses",
            "ledger create Interest --under Finance_costs",
            "ledger create Income_tax --under Tax_expense",
            "ledger create Commission --under Indirect_Incomes",
            "voucher post --type receipt --date 2026-05-01 --debit Bank=900 --credit Sales=900",
            "voucher post --type receipt --date 2026-05-02 --debit Bank=100 --credit Commission=100",
            "voucher post --type payment --date 2026-05-03 --debit Rent=200 --credit Bank=200",
            "voucher post --type payment --date 2026-05-04 --debit Interest=50 --credit Bank=50",
            "voucher post --type payment --date 2026-05-05 --debit Income_tax=70 --credit Bank=70",
            "invoice create --kind purchase --party Metro --number M1 --date 2026-05-06 --line Bolt;qty=10;rate=12",
            "invoice create --kind sale --party Asha --number S1 --date 2026-05-07 --line Bolt;qty=5;rate=30",
        ] {
            let words: Vec<String> = line.split(' ').map(|word| word.replace('_', " ")).collect();
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>());
        }
        let usual = [
            "report",
            "profit-loss",
            "--from",
            "2026-04-01",
            "--to",
            "2026-05-31",
        ];
        let layout = [&usual[..], &["--layout", "schedule-iii"]].concat();
        let get = |name: &str| desk.row(&layout, "particulars", name)["amount"].clone();
        for (name, amount) in [
            ("Revenue from operations", "1050.00"),
            ("Other income", "100.00"),
            ("Total income", "1150.00"),
            ("Purchases of stock-in-trade", "120.00"),
            ("Finance costs", "50.00"),
            ("Other expenses", "200.00"),
            ("Tax expense", "70.00"),
        ] {
            assert_eq!(get(name), amount, "{name}");
        }
        assert_ne!(get("Changes in inventories"), "0.00");
        let same = |usual: &[&str], layout: &[&str]| {
            let mut a = desk.row(usual, "particulars", "Net profit");
            let mut b = desk.row(layout, "particulars", "Profit for the period");
            a["particulars"] = json!("");
            b["particulars"] = json!("");
            assert_eq!(a, b);
        };
        same(&usual, &layout);
        for more in [&["--compare"][..], &["--by", "month"]] {
            same(&[&usual[..], more].concat(), &[&layout[..], more].concat());
        }
    }

    #[test]
    fn boxes_and_order_godowns_reach_notes_and_stock_entries() {
        let desk = Desk::new("boxes");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "unit create Box",
            r#"unit create "Box of 12 Nos" --one Box --holds 12 --of Nos"#,
            r#"item create Pin --unit "Box of 12 Nos""#,
            "godown create Shop",
            r#"item adjust Pin --qty "10 Box" --value 1200 --reason Found --date 2026-05-01"#,
            r#"item adjust Pin --qty "-1 Box" --reason Lost --date 2026-05-01"#,
            r#"item transfer Pin --from Main --to Shop --qty "5 Box" --reason Display --date 2026-05-02"#,
            r#"order create --kind sale --party Asha --number O1 --date 2026-05-03 --line "Pin;qty=3 Box;rate=240;godown=Shop""#,
        ] {
            run(line);
        }
        let shown = run("order show O1");
        assert_eq!(shown["total"], "720.00");
        assert_eq!(shown["lines"][0]["rate"], "20.00");
        let shop = || {
            let table =
                run("report stock --by godown --only Shop --from 2026-04-01 --to 2026-05-31");
            crate::parse_amount(table["rows"][1]["quantity"].as_str().unwrap()).unwrap()
        };
        assert_eq!(shop(), 6000);
        run(
            r#"note create --kind sale --order O1 --number D1 --date 2026-05-04 --line "Pin;qty=1 Box""#,
        );
        assert_eq!(shop(), 4800);
        run("note create --kind sale --order O1 --number D2 --date 2026-05-05");
        assert_eq!(shop(), 2400);
        desk.refused(
            &[
                "order",
                "create",
                "--kind",
                "sale",
                "--party",
                "Asha",
                "--line",
                "Pin;qty=1 Box;rate=100",
            ],
            1,
            "divide evenly",
        );
    }

    #[test]
    fn freight_on_dispatches_and_arrivals_adds_to_the_stock_value() {
        let desk = Desk::new("dispatch-cost");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let worth = |more: &str| {
            let table = run(&format!(
                "report stock --from 2026-04-01 --to 2026-05-31{more}"
            ));
            let last = table["rows"].as_array().unwrap().last().unwrap().clone();
            last.get("closing_value")
                .unwrap_or(&last["value"])
                .as_str()
                .unwrap()
                .to_owned()
        };
        run("godown create Shop");
        run("stock dispatch Bolt --from Main --to Shop --qty 40 --number L1 --reason Display --date 2026-05-02 --extra-cost 50");
        assert_eq!(worth(""), "1050.00");
        run("stock arrive L1 --date 2026-05-04 --extra-cost 10");
        assert_eq!(worth(""), "1060.00");
        assert_eq!(worth(" --by godown"), "1060.00");
        let sent = run("stock dispatch Bolt --from Main --to Shop --qty 5 --number L2 --reason Display --date 2026-05-05 --extra-cost 7");
        assert_eq!(worth(""), "1067.00");
        run(&format!("stock delete dispatch {}", sent["id"]));
        assert_eq!(worth(""), "1060.00");
    }

    #[test]
    fn an_opening_balance_splits_into_bills_and_an_advance() {
        let desk = Desk::new("splitsides");
        desk.traders();
        let balance = |name: &str| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
        desk.ok(&["ledger", "opening", "Asha", "300"]);
        let bill = "A1; amount=500; date=2026-02-10";
        desk.refused(
            &[
                "ledger",
                "opening-bills",
                "Asha",
                "--bill",
                bill,
                "--bill",
                "Adv1; amount=100 Cr; date=2026-03-01",
            ],
            1,
            "add up to 400.00",
        );
        desk.ok(&[
            "ledger",
            "opening-bills",
            "Asha",
            "--bill",
            bill,
            "--bill",
            "Adv1; amount=200 Cr; date=2026-03-01",
        ]);
        assert_eq!(balance("Asha"), "300.00");
        desk.ok(&[
            "party",
            "receive",
            "--party",
            "Asha",
            "--bank",
            "Bank",
            "--bill",
            "A1=500",
            "--date",
            "2026-04-10",
        ]);
        assert_eq!(balance("Asha"), "-200.00");
        desk.ok(&["ledger", "opening", "Metro", "100 Dr"]);
        desk.ok(&[
            "ledger",
            "opening-bills",
            "Metro",
            "--bill",
            "M1; amount=400; date=2026-02-10",
            "--bill",
            "Adv2; amount=500 Dr; date=2026-03-01",
        ]);
        assert_eq!(balance("Metro"), "100.00");
    }

    #[test]
    fn a_voucher_class_adds_a_percentage() {
        let desk = Desk::new("voucherpercent");
        desk.traders();
        desk.ok(&["ledger", "create", "Freight", "--under", "Indirect Incomes"]);
        desk.ok(&[
            "voucher-class",
            "save",
            "Carried",
            "--for",
            "voucher",
            "--options",
            "--credit Freight=2%",
        ]);
        desk.ok(&[
            "voucher",
            "post",
            "--type",
            "journal",
            "--class",
            "Carried",
            "--date",
            "2026-06-01",
            "--debit",
            "Asha=1020",
            "--credit",
            "Sales=1000",
        ]);
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Freight")["balance"],
            "-20.00"
        );
        desk.refused(
            &[
                "voucher",
                "post",
                "--type",
                "journal",
                "--class",
                "Carried",
                "--date",
                "2026-06-01",
                "--debit",
                "Asha=1000",
                "--credit",
                "Sales=1000",
            ],
            1,
            "differ by 20.00",
        );
    }

    #[test]
    fn changing_a_note_checks_the_credit_limit() {
        let desk = Desk::new("noteupdate");
        desk.traders();
        desk.ok(&["ledger", "terms", "Asha", "--credit-limit", "1000"]);
        let note = desk.ok(&[
            "voucher",
            "post",
            "--type",
            "debit-note",
            "--date",
            "2026-06-01",
            "--debit",
            "Asha=900",
            "--credit",
            "Sales=900",
        ]);
        let id = note["id"].to_string();
        desk.ok(&[
            "voucher",
            "update",
            &id,
            "--debit",
            "Asha=1000",
            "--credit",
            "Sales=1000",
        ]);
        let mut more = vec![
            "voucher",
            "update",
            &id,
            "--debit",
            "Asha=1100",
            "--credit",
            "Sales=1100",
        ];
        desk.refused(&more, 1, "over the credit limit");
        more.push("--over-limit");
        desk.ok(&more);
    }

    #[test]
    fn a_revalued_bill_is_settled_without_counting_the_gain_twice() {
        let desk = Desk::new("revalued");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let balance = |name: &str| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
        run("currency create USD");
        run("currency rate USD --rate 80 --date 2026-05-01");
        run(r#"ledger create Exchange --under "Indirect Incomes""#);
        run(
            r#"invoice create --kind sale --party Asha --date 2026-05-02 --currency USD --line "Bolt;qty=1;rate=100" --no-gst"#,
        );
        run("currency rate USD --rate 85 --date 2026-05-31");
        run("currency revalue --ledger Exchange --date 2026-05-31");
        assert_eq!(balance("Exchange"), "-500.00");
        run("party receive --party Asha --bank Bank --currency USD --exchange-rate 85 --date 2026-06-10 --bill 1=100 --exchange-ledger Exchange");
        assert_eq!(balance("Exchange"), "-500.00");
        assert_eq!(balance("Asha"), "0.00");
        assert_eq!(balance("Bank"), "9500.00");
    }

    #[test]
    fn parties_on_the_other_side_change_heads_in_schedule_three() {
        let desk = Desk::new("schedule-parties");
        desk.traders();
        for line in [
            "voucher post --type receipt --date 2026-05-01 --debit Bank=80 --credit Asha=80",
            "voucher post --type payment --date 2026-05-02 --debit Metro=30 --credit Bank=30",
        ] {
            desk.ok(&line.split(' ').collect::<Vec<_>>());
        }
        let usual = ["report", "balance-sheet", "--as-of", "2026-05-31"];
        let layout = [&usual[..], &["--layout", "schedule-iii"]].concat();
        let cents = |args: &[&str], name: &str| -> i64 {
            let amount = desk.row(args, "particulars", name)["amount"].clone();
            amount.as_str().unwrap().replace('.', "").parse().unwrap()
        };
        assert_eq!(cents(&layout, "Other current liabilities"), 8000);
        assert_eq!(cents(&layout, "Short-term loans and advances"), 3000);
        let assets = cents(&layout, "Assets");
        assert_eq!(assets, cents(&layout, "Equity and liabilities"));
        assert_eq!(assets, cents(&usual, "Assets") + 11000);
        assert!(!desk.ok(&layout).to_string().contains("Trade "));
    }

    #[test]
    fn two_gstins_cannot_share_an_invoice_prefix() {
        let desk = gst_company("gstin-prefix");
        let set = ["gst", "set-registration"];
        let mumbai = [
            "Mumbai",
            "--gstin",
            "27AAGCB7383J1Z8",
            "--invoice-prefix",
            "MH/{fy}/",
        ];
        desk.ok(&[&set[..], &mumbai].concat());
        // Its own prefix can be given again.
        desk.ok(&[&set[..], &mumbai].concat());
        let pune = ["Pune", "--gstin", "27AAPFU0939F1ZV", "--invoice-prefix"];
        desk.refused(
            &[&set[..], &pune, &["mh/{fy}/"]].concat(),
            1,
            "Another series has this invoice prefix",
        );
        desk.ok(&[&set[..], &pune, &["PN/{fy}/"]].concat());
    }

    #[test]
    fn a_gstin_can_number_its_notes_apart() {
        let desk = gst_company("gstin-notes");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        desk.refused(
            &[
                "gst",
                "set-registration",
                "Mumbai",
                "--gstin",
                "27AAGCB7383J1Z8",
                "--invoice-prefix",
                "MH/",
                "--credit-note-prefix",
                "MH/",
            ],
            1,
            "prefix of their own",
        );
        run("gst set-registration Mumbai --gstin 27AAGCB7383J1Z8 --credit-note-prefix MHC/{fy}/");
        for (number, more) in [
            ("K1", ""),
            ("M1", "--gst-registration Mumbai"),
            ("M2", "--gst-registration Mumbai"),
        ] {
            run(&format!("invoice create --kind sale --party \"Mumbai Co\" --number {number} --date 2026-06-05 --line \"Lamp; qty=2; rate=500\" {more}"));
        }
        // The note goes by the GSTIN of its invoice, without asking for it.
        let back = |number: &str| {
            run(&format!(
                "invoice return {number} --date 2026-06-20 --reason Broken --line \"Lamp; qty=1\""
            ))["number"]
                .clone()
        };
        assert_eq!(back("M1"), "MHC/26-27/1");
        assert_eq!(back("K1"), "1");
        run("invoice reverse M2 --reason Wrong --date 2026-06-21");
        assert_eq!(back("M1"), "MHC/26-27/3");
        assert_eq!(back("K1"), "2");
    }

    #[test]
    fn a_used_invoice_prefix_stays() {
        let desk = gst_company("gstin-kept-prefix");
        let set = |prefix: &'static str| {
            [
                "gst",
                "set-registration",
                "Mumbai",
                "--gstin",
                "27AAGCB7383J1Z8",
                "--invoice-prefix",
                prefix,
            ]
        };
        desk.ok(&set("MU/"));
        // Nothing has it yet, so it can change.
        desk.ok(&set("MH/{fy}/"));
        let bill = |more: &[&str]| {
            let line = [
                "invoice",
                "create",
                "--kind",
                "sale",
                "--party",
                "Mumbai Co",
                "--date",
                "2026-06-05",
                "--line",
                "Lamp; qty=1; rate=500",
            ];
            desk.ok(&[&line[..], more].concat());
        };
        bill(&["--gst-registration", "Mumbai"]);
        for prefix in ["", "MU/"] {
            desk.refused(
                &set(prefix),
                1,
                "Invoices use this prefix already, so it stays",
            );
        }
        desk.ok(&set("MH/{fy}/"));
        bill(&[]);
        let rows = desk.ok(&[
            "invoice",
            "list",
            "--from",
            "2026-06-01",
            "--to",
            "2026-06-30",
        ]);
        let rows = rows["rows"].as_array().unwrap();
        assert!(rows.iter().any(|r| r["number"] == "1"), "{rows:?}");
    }

    #[test]
    fn held_invoices_work_out_gst_and_survive_new_names() {
        let desk = gst_company("heldgst");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("item create Wheat --unit Nos --hsn 100190 --gst-rate 5");
        let sale = "invoice create --kind sale --party Local --date 2026-04-06 --line \"Wheat;qty=10;rate=100\" --charge Freight=40";
        let books = |extra: &str| {
            run(&format!("report trial-balance --as-of 2026-04-30{extra}"))["rows"].clone()
        };
        let empty = books("");
        let held = run(&format!("{sale} --hold optional"))["id"].to_string();
        assert_eq!(books(""), empty);
        run("ledger update Local --rename Corner");
        run("ledger update Freight --rename Carriage");
        run("item update Wheat --rename Grain");
        let asked = books(" --with-held");
        let voucher = run(&format!("held post {held}"))["id"].to_string();
        assert_eq!(books(""), asked);
        // The same invoice entered in the usual way has the same tax and total.
        let posted = run("invoice list")["rows"][0].clone();
        let direct = run(
            "invoice create --kind sale --party Corner --date 2026-04-06 --line \"Grain;qty=10;rate=100\" --charge Carriage=40",
        );
        assert!(!direct["taxes"].as_array().unwrap().is_empty());
        assert!(
            posted
                .to_string()
                .contains(direct["total"].as_str().unwrap()),
            "{posted} {direct}"
        );
        // Deleting it leaves the held record as dropped, not to be posted again.
        run(&format!("voucher delete {voucher}"));
        let left = run("held list --all")["rows"].clone();
        assert_eq!(left[0]["state"], "Dropped", "{left}");
    }

    #[test]
    fn unused_leave_goes_on_to_the_next_year_up_to_its_limit() {
        let desk = Desk::new("carry");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let refused = |line: &str, why: &str| {
            let words = words(line);
            desk.refused(
                &words.iter().map(String::as_str).collect::<Vec<_>>(),
                1,
                why,
            );
        };
        run("ledger create Payable --under \"Current Liabilities\"");
        run("employee create Ravi --code E1 --payable Payable --joined 2020-04-01");
        refused(
            "leave type Absent --pay unpaid --carry-forward 2",
            "Only paid leave",
        );
        run("leave type Casual --pay paid --yearly 5 --carry-forward 2");
        let allowed =
            |day: &str| run(&format!("leave balance --as-of {day}"))["rows"][0]["allowed"].clone();
        run("leave set E1 --month 2026-05 --type Casual --days 1");
        assert_eq!(allowed("2026-06-30"), "5");
        assert_eq!(allowed("2027-04-01"), "7");
        refused(
            "leave set E1 --month 2027-05 --type Casual --days 7.5",
            "7 days of Casual left",
        );
        run("leave set E1 --month 2027-05 --type Casual --days 6");
        assert_eq!(allowed("2028-04-01"), "6");
    }

    #[test]
    fn leave_of_those_who_join_during_a_year_follows_the_months() {
        let desk = Desk::new("prorata");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger create Payable --under \"Current Liabilities\"");
        run("employee create Ravi --code E1 --payable Payable --joined 2026-10-15");
        run("leave type Casual --pay paid --yearly 11 --carry-forward 3 --pro-rata");
        let allowed =
            |day: &str| run(&format!("leave balance --as-of {day}"))["rows"][0]["allowed"].clone();
        // October to March is six months of twelve.
        assert_eq!(allowed("2026-12-31"), "5.5");
        run("leave set E1 --month 2026-11 --type Casual --days 4.5");
        assert_eq!(allowed("2027-04-01"), "12");
        run("leave type Casual --pay paid --yearly 11");
        assert_eq!(allowed("2026-12-31"), "11");
    }

    #[test]
    fn renumbering_keeps_branch_series_and_opening_bills() {
        let desk = gst_company("renumber-branches");
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("gst set-registration Mumbai --gstin 27AAGCB7383J1Z8 --invoice-prefix MH/{fy}/");
        run("ledger create Old --under \"Sundry Debtors\" --opening 500");
        run("ledger opening-bills Old --bill \"1;amount=500;date=2026-02-10\"");
        let bill = |number: &str, day: &str, more: &str| {
            run(&format!("invoice create --kind sale --party \"Mumbai Co\" --number {number} --date {day} --line \"Lamp; qty=2; rate=500\" {more}"));
        };
        bill("9", "2026-06-05", "");
        bill("8", "2026-06-06", "");
        bill("MH/26-27/5", "2026-06-07", "--gst-registration Mumbai");
        bill("MH/26-27/4", "2026-06-08", "--gst-registration Mumbai");
        let changes = run("voucher renumber sales --from 2026-04-01")["changes"].clone();
        let new: Vec<_> = changes
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["new"].as_str().unwrap())
            .collect();
        // Each GSTIN keeps its own series, and the opening bill its number.
        assert_eq!(new, ["1", "2", "MH/26-27/1", "MH/26-27/2"]);
        let open = ["report", "outstanding", "--as-of", "2026-06-30"];
        assert_eq!(desk.row(&open, "party", "Old")["bill"], "1");
    }

    #[test]
    fn undo_puts_transfers_and_opening_bills_back() {
        let desk = Desk::new("undo-new-features");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("godown create Shop");
        let godowns = run("godown list").to_string();
        let main = if godowns.contains("Main Location") {
            "Main Location"
        } else {
            "Main"
        };
        let stock = || run("report stock --by godown --from 2026-04-01 --to 2026-05-31");
        let sheet = || run("report balance-sheet --layout schedule-iii --as-of 2026-05-31");
        let before = (stock(), sheet());
        run(&format!("item transfer Bolt --from \"{main}\" --to Shop --qty 40 --reason Display --date 2026-05-02 --extra-cost 50"));
        let after = (stock(), sheet());
        assert!(after != before);
        run("undo");
        assert_eq!((stock(), sheet()), before);
        run("redo");
        assert_eq!((stock(), sheet()), after);

        run("ledger create Old --under \"Sundry Creditors\" --opening \"300 Cr\"");
        let open = || run("report outstanding --as-of 2026-05-31 --party Old");
        let trial = || run("report trial-balance --from 2026-04-01 --to 2026-05-31");
        let (bills, balances) = (open(), trial());
        run("ledger opening-bills Old --bill \"A1;amount=100;date=2026-02-01\" --bill \"A2;amount=200;date=2026-02-02\"");
        assert_eq!(trial(), balances);
        assert!(open() != bills);
        run("undo");
        assert_eq!(open(), bills);
        run("redo");
        assert_eq!(trial(), balances);
        run("audit verify");
    }

    #[test]
    fn a_posted_held_voucher_can_be_deleted() {
        let desk = Desk::new("delete-held");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let balances = || run("report trial-balance --from 2026-04-01 --to 2026-05-31");
        let before = balances();
        run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Bolt;qty=5;rate=20" --hold optional"#,
        );
        let voucher = run("held post 1")["id"].to_string();
        let posted = balances();
        assert!(posted != before);
        run(&format!("voucher delete {voucher}"));
        assert_eq!(balances(), before);
        assert!(run("held list")["rows"].as_array().unwrap().is_empty());
        assert_eq!(run("held list --all")["rows"].as_array().unwrap().len(), 1);
        desk.refused(&["held", "post", "1"], 1, "");
        run("undo");
        assert_eq!(balances(), posted);
    }

    #[test]
    fn unpaid_leave_waits_for_the_salary_to_be_deleted() {
        let desk = Desk::new("leave-after-salary");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create Salaries --under "Indirect Expenses""#,
            r#"ledger create Payable --under "Current Liabilities""#,
            "pay-head create Basic --kind earning --ledger Salaries",
            "employee create Ravi --code E1 --payable Payable --joined 2026-04-01",
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=30000""#,
            "leave type Absent --pay unpaid",
            "payroll run 2026-04",
        ] {
            run(line);
        }
        let leave = "leave set E1 --month 2026-04 --type Absent --days 3";
        let split = words(leave);
        let split: Vec<_> = split.iter().map(String::as_str).collect();
        desk.refused(&split, 1, "already posted");
        // Another month is free, and so is this one without its salary.
        run("leave set E1 --month 2026-05 --type Absent --days 1");
        run("undo");
        run("undo");
        run(leave);
        let paid = run("payroll run 2026-04");
        assert_eq!(paid["salaries"][0]["gross"], "27000.00");
    }

    #[test]
    fn boxes_reach_journals_arrivals_and_amended_orders() {
        let desk = Desk::new("more-boxes");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            "godown create Shop",
            "item unit Bolt --unit Box --holds 12",
            r#"stock journal --out "Bolt;qty=1 Box" --date 2026-05-01"#,
            r#"stock dispatch Bolt --from Main --to Shop --qty "3 Box" --number L1 --reason Display --date 2026-05-02"#,
            r#"stock arrive L1 --qty "2 Box" --date 2026-05-03"#,
            r#"order create --kind sale --party Asha --number O1 --date 2026-05-03 --line "Bolt;qty=1;rate=20""#,
            r#"order amend O1 --line "Bolt;qty=2 Box;rate=240" --reason More"#,
        ] {
            run(line);
        }
        let shown = run("order show O1");
        assert_eq!(shown["total"], "480.00");
        let table = run("report stock --by godown --only Shop --from 2026-04-01 --to 2026-05-31");
        assert_eq!(
            crate::parse_amount(table["rows"][1]["quantity"].as_str().unwrap()).unwrap(),
            2400
        );
    }

    #[test]
    fn actual_cost_reports_include_freight_between_godowns() {
        let desk = Desk::new("actual-freight");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("godown create Shop");
        run("item transfer Bolt --from Main --to Shop --qty 40 --reason Display --date 2026-05-02 --extra-cost 50");
        run("item adjust Bolt --qty 20 --value 260 --reason Found --date 2026-05-05");
        run(
            r#"invoice create --kind sale --party Asha --number S1 --date 2026-05-10 --line "Bolt;qty=30;rate=20""#,
        );
        let store = crate::Store::open(&desk.0).unwrap();
        let day = "2026-05-31";
        use crate::actual_cost::ActualCostMethod::{Fifo, WeightedAverage};
        for (method, name) in [(Fifo, "fifo"), (WeightedAverage, "average")] {
            let table = run(&format!(
                "report stock --from 2026-04-01 --to {day} --valued-at {name}"
            ));
            let last = table["rows"].as_array().unwrap().last().unwrap().clone();
            let whole =
                i128::from(crate::parse_amount(last["closing_value"].as_str().unwrap()).unwrap());
            let report = store
                .stock_valuation_at_actual_cost(1, day, method)
                .unwrap();
            assert_eq!(report.known_value, whole, "{name}");
            // What was sold took the rest of the cost.
            let sold = store
                .sales_at_actual_cost(1, None, Some(day), method)
                .unwrap();
            assert_eq!(sold.cost_of_sales + whole, 131_000, "{name}");
        }
        let fifo = store
            .stock_valuation_at_actual_cost(1, day, Fifo)
            .unwrap()
            .known_value;
        let aged = store.stock_ageing(1, day, [10, 20, 30]).unwrap();
        let bands = aged.rows[0].breakdown.as_ref().unwrap().bands;
        assert_eq!(
            bands
                .iter()
                .map(|band| band.fifo_value.unwrap())
                .sum::<i128>(),
            fifo
        );
    }

    #[test]
    fn a_failing_held_voucher_does_not_stop_the_others() {
        let desk = Desk::new("helddue");
        desk.traders();
        for date in ["2026-05-10", "2026-05-20"] {
            desk.ok(&[
                "held",
                "create",
                "--hold",
                "post-dated",
                "--type",
                "payment",
                "--debit",
                "Metro=10",
                "--credit",
                "Bank=10",
                "--date",
                date,
            ]);
        }
        desk.ok(&[
            "company",
            "lock",
            "--through",
            "2026-05-15",
            "--reason",
            "Filed",
        ]);
        let made = desk.ok(&["held", "post-due", "--as-of", "2026-05-31"]);
        assert_eq!(made["vouchers"].as_array().unwrap().len(), 1, "{made}");
        assert_eq!(made["failed"][0]["held"], 1, "{made}");
        assert!(
            made["message"]
                .as_str()
                .unwrap()
                .contains("Held voucher 1: "),
            "{made}"
        );
        assert_eq!(
            desk.row(&["ledger", "list"], "name", "Metro")["balance"],
            "10.00"
        );
        desk.refused(
            &["held", "post-due", "--as-of", "2026-05-31"],
            1,
            "None was posted",
        );
    }

    #[test]
    fn a_foreign_bill_of_a_journal_is_settled_and_differences_are_listed() {
        let desk = Desk::new("foreignref");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let balance = |name: &str| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
        run("currency create USD");
        run("currency rate USD --rate 80 --date 2026-05-01");
        run(r#"ledger create Exchange --under "Indirect Incomes""#);
        run("currency post USD --type journal --date 2026-05-02 --debit Asha=100 --credit Sales=100 --bill Asha=J1");
        run("party receive --party Asha --bank Bank --currency USD --exchange-rate 85 --date 2026-05-10 --bill J1=40 --exchange-ledger Exchange");
        assert_eq!(balance("Exchange"), "-200.00");
        assert_eq!(balance("Asha"), "4800.00");
        run("currency rate USD --rate 82 --date 2026-05-31");
        let row = || {
            desk.row(
                &["currency", "differences", "--as-of", "2026-05-31"],
                "party",
                "Asha",
            )
        };
        assert_eq!(row()["realised"], "200.00");
        assert_eq!(row()["unrealised"], "120.00");
        assert_eq!(row()["not_yet_posted"], "120.00");
        run("currency revalue --ledger Exchange --date 2026-05-31");
        assert_eq!(row()["total"], "320.00");
        assert_eq!(row()["not_yet_posted"], "0.00");
        assert_eq!(balance("Exchange"), "-320.00");
    }

    #[test]
    fn an_overdrawn_bank_is_a_borrowing_in_schedule_three() {
        let desk = Desk::new("schedule-overdrawn");
        desk.traders();
        let pay =
            "voucher post --type payment --date 2026-05-01 --debit Rent=1500 --credit Bank=1500";
        desk.ok(&pay.split(' ').collect::<Vec<_>>());
        let usual = ["report", "balance-sheet", "--as-of", "2026-05-31"];
        let layout = [&usual[..], &["--layout", "schedule-iii"]].concat();
        let cents = |args: &[&str], name: &str| -> i64 {
            let amount = desk.row(args, "particulars", name)["amount"].clone();
            amount.as_str().unwrap().replace('.', "").parse().unwrap()
        };
        assert_eq!(cents(&layout, "Short-term borrowings"), 50000);
        let assets = cents(&layout, "Assets");
        assert_eq!(assets, cents(&layout, "Equity and liabilities"));
        assert_eq!(assets, cents(&usual, "Assets") + 50000);
    }

    #[test]
    fn the_trial_balance_takes_a_budget_of_a_cost_centre() {
        let desk = Desk::new("centre-budget");
        desk.traders();
        let ok = |line: &str| desk.ok(&line.split(' ').collect::<Vec<_>>());
        ok("centre create Shop");
        let rent =
            ok("voucher post --type payment --date 2026-04-05 --debit Rent=500 --credit Bank=500");
        let id = rent["id"].to_string();
        ok(&format!(
            "centre allocate {id} --ledger Rent --share Shop=250"
        ));
        ok("budget create Plan --from 2026-04-01 --to 2026-04-30 --target Rent=300 --centre Shop");
        let table = "report trial-balance --from 2026-04-01 --to 2026-04-30 --budget Plan";
        let table: Vec<&str> = table.split(' ').collect();
        let rent = desk.row(&table, "particulars", "Rent");
        assert_eq!(rent["debit"], "500.00");
        assert_eq!(rent["budget"], "300.00");
        assert_eq!(rent["better_or_worse"], "50.00");
        let report = desk.row(&["budget", "report"], "ledger", "Rent");
        assert_eq!(report["better_or_worse"], rent["better_or_worse"]);
        assert_eq!(
            desk.row(&table, "particulars", "Total")["better_or_worse"],
            "50.00"
        );
    }

    #[test]
    fn companies_combine_under_the_heads_of_schedule_three() {
        let desk = Desk::new("schedule-combined");
        desk.traders();
        let ok = |line: &str| {
            let words: Vec<String> = line.split(' ').map(|word| word.replace('_', " ")).collect();
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        ok("voucher post --type payment --date 2026-05-01 --debit Rent=200 --credit Bank=200");
        ok("company create South");
        ok("--company South ledger create Till --under Cash-in-Hand");
        ok("--company South ledger create Loan --under Secured_Loans");
        ok("--company South ledger create Fees --under Indirect_Incomes");
        ok("--company South voucher post --type receipt --date 2026-05-01 --debit Till=700 --credit Loan=700");
        ok("--company South voucher post --type receipt --date 2026-05-02 --debit Till=50 --credit Fees=50");
        let period = "--from 2026-04-01 --to 2026-05-31";
        let find = |table: &Value, name: &str| -> (usize, Value) {
            let rows = table["rows"].as_array().unwrap();
            let at = rows
                .iter()
                .position(|row| row["particulars"] == name)
                .unwrap_or_else(|| panic!("{name}: {table}"));
            (at, rows[at]["total"].clone())
        };
        let usual = ok(&format!("combined report {period}"));
        let sheet = ok(&format!("combined report {period} --layout schedule-iii"));
        let (assets, total) = find(&sheet, "Assets");
        assert_eq!(total, find(&usual, "Assets").1);
        assert_eq!(total, find(&sheet, "Equity and liabilities").1);
        let (loans, amount) = find(&sheet, "Long-term borrowings");
        assert_eq!(amount, "700.00");
        assert!(loans < assets && assets < find(&sheet, "Cash and cash equivalents").0);
        let profit = format!("combined report --statement profit-loss {period}");
        let usual = ok(&profit);
        let heads = ok(&format!("{profit} --layout schedule-iii"));
        assert_eq!(
            find(&heads, "Profit for the period").1,
            find(&usual, "Net profit").1
        );
        assert!(find(&heads, "Other income").0 < find(&heads, "Total income").0);
        desk.refused(
            &["combined", "report", "--cancel", "--layout", "schedule-iii"],
            1,
            "without --cancel",
        );
    }

    #[test]
    fn many_notes_print_as_one_document() {
        let desk = Desk::new("note-run");
        desk.traders();
        for (number, date) in [
            ("DN1", "2026-05-03"),
            ("DN2", "2026-05-04"),
            ("DN3", "2026-05-20"),
        ] {
            desk.ok(&[
                "note",
                "create",
                "--kind",
                "sale",
                "--party",
                "Asha",
                "--number",
                number,
                "--date",
                date,
                "--line",
                "Bolt; qty=2; rate=50",
            ]);
        }
        let print = |to: &str| {
            let page = desk.ok(&[
                "note",
                "print-run",
                "--from",
                "2026-05-01",
                "--to",
                to,
                "--format",
                "html",
            ]);
            page.as_str().unwrap().to_owned()
        };
        let page = print("2026-05-10");
        assert!(page.contains("DN1") && page.contains("DN2") && !page.contains("DN3"));
        assert!(page.contains("border-collapse"), "the style is kept");
        assert_eq!(page.matches("<body>").count(), 1);
        assert_eq!(page.matches("break-after:page").count(), 1);
        desk.ok(&[
            "note",
            "reverse",
            "DN2",
            "--date",
            "2026-05-21",
            "--reason",
            "Wrong",
        ]);
        let page = print("2026-05-31");
        assert!(page.contains("DN3") && !page.contains("DN2"));
        desk.refused(
            &[
                "note",
                "print-run",
                "--kind",
                "purchase",
                "--from",
                "2026-05-01",
                "--to",
                "2026-05-31",
            ],
            1,
            "no notes",
        );
    }

    #[test]
    fn statements_of_all_customers_print_as_one_document() {
        let desk = Desk::new("statement-run");
        desk.traders();
        for name in ["Ravi", "Quiet"] {
            desk.ok(&["ledger", "create", name, "--under", "Sundry Debtors"]);
        }
        for (party, number, date, qty) in [
            ("Asha", "S1", "2026-04-10", "3"),
            ("Asha", "S2", "2026-05-10", "2"),
            ("Ravi", "S3", "2026-05-11", "1"),
        ] {
            let line = format!("Bolt; qty={qty}; rate=50");
            desk.ok(&[
                "invoice", "create", "--kind", "sale", "--party", party, "--number", number,
                "--date", date, "--line", &line,
            ]);
        }
        let period = ["--from", "2026-05-01", "--to", "2026-05-31"];
        let page = desk.ok(&[&["letter", "statement", "--format", "html"][..], &period].concat());
        let page = page.as_str().unwrap();
        assert_eq!(page.matches("break-after:page").count(), 1);
        assert!(!page.contains("Quiet") && !page.contains("Metro"));
        let sheets: Vec<_> = page
            .split("<h1>Statement of account</h1>")
            .skip(1)
            .collect();
        assert_eq!(sheets.len(), 2);
        // Each closes with the balance of the ledger report.
        for (sheet, (party, closing)) in sheets.iter().zip([("Asha", "250.00"), ("Ravi", "50.00")])
        {
            assert!(sheet.contains(party), "{sheet}");
            assert!(sheet.contains(&format!("{closing} Dr")), "{sheet}");
            let report = desk.ok(&[&["report", "ledger", party][..], &period].concat());
            let report = report.to_string();
            assert!(report.contains(closing), "{report}");
        }
        desk.refused(
            &[&["letter", "statement", "--kind", "supplier"][..], &period].concat(),
            1,
            "no statements",
        );
    }

    #[test]
    fn payroll_returns_follow_the_month_the_leave_and_what_is_owed() {
        let desk = Desk::new("returns-2");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for line in [
            r#"ledger create Salaries --under "Indirect Expenses""#,
            r#"ledger create Payable --under "Current Liabilities""#,
            r#"ledger create Insurance --under "Current Liabilities""#,
            r#"ledger create Till --under "Cash-in-Hand""#,
            "pay-head create Basic --kind earning --ledger Salaries",
            "pay-head create ESI --kind deduction --ledger Insurance",
            "pay-head use ESI --for esi",
            "employee create Ravi --code E1 --payable Payable --joined 2026-04-01",
            "employee details E1 --esi-number 1234567890",
            r#"salary set E1 --from 2026-04-01 --line "Basic;amount=15000" --line "ESI;amount=100""#,
            "leave type Absent --pay unpaid",
            "leave set E1 --month 2026-04 --type Absent --days 2",
            "payroll run 2026-04 --date 2026-05-03",
        ] {
            run(line);
        }
        let sheet = run("payroll esi 2026-04");
        let days = sheet["rows"][0]["no_of_days"].to_string();
        assert_eq!(days.trim_matches('"'), "28", "{sheet}");
        run("payroll pay 1 --bank Till --amount 3900 --date 2026-05-04");
        assert_eq!(
            run("payroll transfer 2026-04")["rows"][0]["amount"],
            "10000.00"
        );
        run("payroll pay --month 2026-04 --bank Till --date 2026-05-05");
        let rows = run("payroll transfer 2026-04")["rows"].to_string();
        assert!(!rows.contains("Ravi"), "{rows}");
    }

    #[test]
    fn a_tds_deposit_goes_where_the_deduction_was_posted() {
        let desk = Desk::new("tds-ledger-changed");
        desk.traders();
        let run = |line: &str| {
            let words = words(line);
            desk.ok(&words.iter().map(String::as_str).collect::<Vec<_>>())
        };
        run("ledger create Before --under \"Duties & Taxes\"");
        run("ledger create After --under \"Duties & Taxes\"");
        run("tds setup --ledger Before");
        run("ledger update Metro --pan AAAFM1234K");
        run("tds deduct --section Contracts --party Metro --amount 40000 --date 2026-05-02");
        let balance = |name: &str| desk.row(&["ledger", "list"], "name", name)["balance"].clone();
        assert_ne!(balance("Before"), "0.00");
        run("tds section Contracts --ledger After");
        run("tds deposit --section Contracts --up-to 2026-05-31 --bank Bank --challan 34 --branch-code 0510001 --date 2026-06-06");
        assert_eq!(balance("Before"), "0.00");
        assert_eq!(balance("After"), "0.00");
    }
}
