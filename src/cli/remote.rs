//! Commands asked for as JSON, by an agent or from another computer.
use super::{commands, parse_json, usage, Command, Failure, Globals, Kind, Output};
use crate::Store;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

type Outcome<T> = std::result::Result<T, Failure>;

/// One command with everything that is set around it.
pub(super) struct Call {
    pub command: &'static Command,
    values: Map<String, Value>,
    globals: Globals,
}

/// Commands that work with files, programs or passphrases of the computer
/// that has the books.
pub(super) fn allowed(command: &Command) -> Outcome<()> {
    let group = command.name.split(' ').next().unwrap_or_default();
    if matches!(group, "database" | "tally" | "serve" | "mcp")
        || matches!(command.name, "attachment save" | "bill folder")
    {
        return Err(Failure {
            message: format!(
                "\"{}\" only works on the computer that has the books",
                command.name
            ),
            code: 1,
        });
    }
    Ok(())
}

impl Call {
    /// Read {"command", "company", "args", "dry_run", ...}. From another
    /// computer, files are only those sent along.
    pub fn read(request: &Value, remote: bool, files: &Map<String, Value>) -> Outcome<Self> {
        let text = |name: &str| -> Outcome<Option<String>> {
            match &request[name] {
                Value::Null => Ok(None),
                Value::String(text) if text.trim().is_empty() => Ok(None),
                Value::String(text) => Ok(Some(text.trim().to_owned())),
                Value::Number(number) => Ok(Some(number.to_string())),
                _ => Err(usage(format!("\"{name}\" must be text"))),
            }
        };
        let flag = |name: &str| match &request[name] {
            Value::Null => Ok(false),
            Value::Bool(yes) => Ok(*yes),
            _ => Err(usage(format!("\"{name}\" must be true or false"))),
        };
        let conditions = match &request["where"] {
            Value::Array(list) => list
                .iter()
                .map(|one| one.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| usage("\"where\" must be a list of texts"))?,
            _ => text("where")?.into_iter().collect(),
        };
        let shape = crate::tables::Shape {
            conditions,
            sort: text("sort")?,
            columns: text("columns")?,
        };
        let name = text("command")?.unwrap_or_default();
        let command = commands()
            .find(|command| command.name == name)
            .ok_or_else(|| usage(format!("There is no command \"{name}\"")))?;
        if matches!(name.as_str(), "serve" | "mcp") {
            return Err(usage(format!("\"{name}\" is running already")));
        }
        let empty = Map::new();
        let mut args = match &request["args"] {
            Value::Null => empty,
            Value::Object(args) => args.clone(),
            _ => return Err(usage("\"args\" must be an object")),
        };
        if remote {
            allowed(command)?;
            for spec in command.args.iter().filter(|a| a.kind == Kind::File) {
                // Underscores are read as hyphens later.
                if args.keys().any(|name| name.replace('_', "-") == spec.name) {
                    return Err(usage(format!("Send the file of \"{}\" along", spec.name)));
                }
                if let Some(path) = files.get(spec.name) {
                    args.insert(spec.name.into(), path.clone());
                }
            }
        }
        let globals = Globals {
            company: text("company")?,
            format: Some("json".into()),
            dry_run: flag("dry_run")?,
            with_held: flag("with_held")?,
            scenario: text("scenario")?,
            registration: text("gst_registration")?,
            shape,
            remote,
            ..Globals::default()
        };
        Ok(Self {
            command,
            values: parse_json(command, &args)?,
            globals,
        })
    }

    pub fn answer(self, store: &mut Store, database: &Path) -> Outcome<Output> {
        super::perform(self.command, self.values, store, database, &self.globals)
    }
}

/// Files sent along with a call. They are gone when this is dropped.
#[derive(Default)]
pub(super) struct Uploads(Vec<PathBuf>);

impl Uploads {
    /// Keep a file and tell where. Only the kind of file is taken from its
    /// name.
    pub fn keep(&mut self, name: &str, bytes: &[u8]) -> Outcome<PathBuf> {
        let kind: String = Path::new(name)
            .extension()
            .and_then(|kind| kind.to_str())
            .unwrap_or("bin")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|e| usage(format!("Cannot name a temporary file: {e}")))?;
        let path = std::env::temp_dir().join(format!(
            "balance-upload-{:032x}.{kind}",
            u128::from_le_bytes(random)
        ));
        self.0.push(path.clone());
        std::fs::write(&path, bytes).map_err(|e| Failure {
            message: format!("Cannot keep the file: {e}"),
            code: 1,
        })?;
        Ok(path)
    }
}

impl Drop for Uploads {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}
