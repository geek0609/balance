//! Users and the audit log.
use super::{arg, done, lookup::pick, Arg, Command, Context, Kind::*, Output};
use crate::{
    access::Role,
    controls::UserLimits,
    tables::{ColumnKind as Column, ReportTable},
    Error, Result,
};
use serde_json::{json, Value};

const ROLES: &[&str] = &["owner", "accountant", "entry", "viewer"];
const USER: Arg = arg("user", Text, "User name").must().bare();
const PASSWORD: Arg = arg(
    "password",
    Secret,
    "New password. Better set as BALANCE_NEW_PASSWORD, because other programs can see options",
);

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "user list",
        about: "People who can open the books, and their roles",
        writes: false,
        args: &[],
        run: |c| {
            let mut table = ReportTable::new(
                "Users",
                "",
                "",
                &[
                    ("Name", Column::Text),
                    ("Role", Column::Text),
                    ("Can sign in", Column::Text),
                    ("May enter", Column::Text),
                    ("Days back", Column::Count),
                    ("Largest voucher", Column::Money),
                ],
            );
            for user in c.store.users()? {
                let limits = c.store.user_limits(user.id)?;
                table.push(vec![
                    user.name.into(),
                    user.role.as_str().into(),
                    if user.active { "Yes" } else { "No" }.into(),
                    limits.types.join(", ").into(),
                    limits.days_back.into(),
                    limits.amount.into(),
                ]);
            }
            table.notes.push(
                "Owners can do everything. Accountants keep the books but cannot manage users or period locks. Entry can add but not alter or reverse. Viewers only read."
                    .into(),
            );
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "user create",
        about: "Add a user. After the first one, an owner, the books only open with a password",
        writes: true,
        args: &[
            arg("name", Text, "User name").must().bare(),
            arg("role", Choice(ROLES), "What they can do").must(),
            PASSWORD,
        ],
        run: |c| {
            let role = Role::parse(c.text("role"))?;
            let name = c.text("name").to_owned();
            let id = c.store.create_user(&name, &password(c)?, role)?;
            done(id, format!("User {name} created"))
        },
    },
    Command {
        name: "user update",
        about: "Change a user's role, or stop them from signing in",
        writes: true,
        args: &[
            USER,
            arg("role", Choice(ROLES), "What they can do"),
            arg("active", Choice(&["yes", "no"]), "Whether they can sign in"),
        ],
        run: |c| {
            let id = find(c)?;
            let user = c
                .store
                .users()?
                .into_iter()
                .find(|user| user.id == id)
                .ok_or_else(|| Error::Validation("There is no such user".into()))?;
            let role = c.optional("role").map_or(Ok(user.role), Role::parse)?;
            let active = c
                .optional("active")
                .map_or(user.active, |text| text == "yes");
            c.store.update_user(id, role, active)?;
            done(id, format!("User {} updated", user.name))
        },
    },
    Command {
        name: "user limit",
        about: "Say which vouchers a user may enter, how far back and up to what amount. What is left out is not limited. Without options it lifts all limits",
        writes: true,
        args: &[
            USER,
            arg("type", Text, "Voucher type the user may enter, such as Sales").many(),
            arg("days-back", Number, "How many days back a voucher may be dated. 0 is today only"),
            arg("amount", Amount, "Largest voucher"),
        ],
        run: |c| {
            let id = find(c)?;
            let limits = UserLimits {
                types: c.list("type").iter().filter_map(Value::as_str).map(|name| name.trim().to_owned()).collect(),
                days_back: c.number("days-back")?,
                amount: c.amount("amount")?,
            };
            if limits.days_back.is_some_and(|days| days < 0) || limits.amount.is_some_and(|amount| amount <= 0) {
                return Err(Error::Validation("A limit must not be negative".into()));
            }
            c.store.set_user_limits(id, &limits)?;
            done(id, if limits == UserLimits::default() { "The limits are lifted" } else { "Limits saved" })
        },
    },
    Command {
        name: "user password",
        about: "Set a password. Owners can set anyone's, others need their current one",
        writes: true,
        args: &[
            USER,
            PASSWORD,
            arg(
                "current",
                Secret,
                "Your current password, unless you are an owner",
            ),
        ],
        run: |c| {
            let id = find(c)?;
            let new = password(c)?;
            let current = c
                .optional("current")
                .map(str::to_owned)
                .or_else(|| std::env::var("BALANCE_PASSWORD").ok());
            c.store.set_password(id, current.as_deref(), &new)?;
            done(id, "Password changed")
        },
    },
    Command {
        name: "database encrypt",
        about: "Encrypt the books with a passphrase, or change it. Without the passphrase nobody can open them again",
        writes: true,
        args: &[arg(
            "passphrase",
            Secret,
            "At least 8 characters. Better set as BALANCE_NEW_PASSPHRASE, because other programs can see options",
        )],
        run: |c| {
            let passphrase = c
                .given_exactly("passphrase")
                .map(str::to_owned)
                .or_else(|| std::env::var("BALANCE_NEW_PASSPHRASE").ok())
                .ok_or_else(|| {
                    Error::Validation("Give a passphrase, or set BALANCE_NEW_PASSPHRASE".into())
                })?;
            c.store.set_passphrase(Some(&passphrase))?;
            Ok(Output::Value(json!({
                "message": "The books are encrypted. Keep the passphrase safe: nobody can open them without it",
                "note": "Backups made before keep their earlier passphrase, or none. Delete them once a new one is made.",
            })))
        },
    },
    Command {
        name: "database decrypt",
        about: "Remove the encryption, so that the books open without a passphrase",
        writes: true,
        args: &[],
        run: |c| {
            c.store.set_passphrase(None)?;
            Ok(Output::Value(json!({ "message": "The books are no longer encrypted" })))
        },
    },
    Command {
        name: "audit list",
        about: "Who changed what and when, newest first",
        writes: false,
        args: &[
            arg("from", Date, "First day"),
            arg("to", Date, "Last day"),
            arg("user", Text, "One user"),
            arg("voucher", Number, "Everything done to one voucher"),
            arg("limit", Number, "Most entries to show. Defaults to 1000"),
        ],
        run: |c| {
            let company = c.company()?;
            let (from, to) = (c.date("from")?, c.date("to")?);
            Ok(Output::Table(c.store.audit_table(
                company,
                from.as_deref(),
                to.as_deref(),
                c.optional("user"),
                c.number("voucher")?,
                c.number("limit")?.unwrap_or(1000),
            )?))
        },
    },
    Command {
        name: "undo",
        about: "Take back the last change, as long as nothing else was changed since",
        writes: true,
        args: &[],
        run: |c| {
            let what = c.store.undo(false)?;
            Ok(Output::Value(json!({ "message": format!("Undone: {what}") })))
        },
    },
    Command {
        name: "redo",
        about: "Do again what was undone last",
        writes: true,
        args: &[],
        run: |c| {
            let what = c.store.undo(true)?;
            Ok(Output::Value(json!({ "message": format!("Done again: {what}") })))
        },
    },
    Command {
        name: "undo list",
        about: "The changes that can be undone, newest first, and those that can be done again",
        writes: false,
        args: &[],
        run: |c| Ok(Output::Table(c.store.undo_table()?)),
    },
    Command {
        name: "audit verify",
        about: "Check that no entry of the audit log was altered or removed",
        writes: false,
        args: &[],
        run: |c| {
            let (entries, seal) = c.store.verify_audit()?;
            Ok(Output::Value(json!({
                "message": "The audit log is complete",
                "entries": entries,
                "last_seal": seal,
                "note": "Keep the number of entries and the last seal somewhere else. They show later that nothing was cut off the end.",
            })))
        },
    },
];

fn find(c: &Context<'_>) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .users()?
        .into_iter()
        .map(|user| (user.id, user.name))
        .collect();
    pick("user", c.text("user"), &list)
}

fn password(c: &Context<'_>) -> Result<String> {
    // Spaces at the ends belong to the password.
    c.given_exactly("password")
        .map(str::to_owned)
        .or_else(|| std::env::var("BALANCE_NEW_PASSWORD").ok())
        .ok_or_else(|| Error::Validation("Give a password, or set BALANCE_NEW_PASSWORD".into()))
}
