//! Dump migrations as raw SQL instead of running them.
//!
//! The SQL is written for the syntax of the database the client is connected to.
//! Every dumped migration also includes the `INSERT` that records the step in the
//! welds migration log (`_welds_migrations`), so the database ends up in exactly the
//! same state as if `migrations::up` had been used. When the dump contains the first
//! migration in the list, the SQL to create the migration log table is included too, unless
//! the table already exists. (`migrations::up` creates it before running any migrations, so
//! it is still there after the first migration fails)
//!
//! Nothing is persisted while dumping. Some migrations (ones using `change_table`) are
//! built from the current schema of the database, so to produce correct SQL for a
//! migration, the schema must look like it did right before that migration runs.
//!
//! Pending migrations that come before the one being dumped are applied to an in-memory
//! model of the schema (see `MigrationWriter::apply_to_schema`). No SQL is run for them.
//!
//! Two cases still need the real database to change. In both, the changes are made inside
//! a transaction that is always rolled back:
//! - a pending migration before it can't be modeled (`Manual` raw SQL)
//! - the migration being dumped has already been applied (it and everything after it are
//!   rolled back so the schema matches how it was before it ran)
//!
//! NOTE: MySQL can not roll back DDL. When dumping against MySQL, those two cases return an
//! error instead.

use super::{
    MigrationFn, MigrationLog, MigrationStep, SchemaModel, TableState, get_state, migration_table,
};
use crate::Client;
use crate::Syntax;
use crate::TransactStart;
use crate::connections::Transaction;
use crate::errors::{Result, WeldsError};
use crate::migrations::utils::split_sql_commands;
use crate::model_traits::TableIdent;
use crate::writers::{ColumnWriter, TableWriter};
use std::collections::{HashMap, HashSet};

const MIGRATION_TABLE: &str = "_welds_migrations";

/// Returns the raw SQL for a single migration (by name), written for the database the
/// client is connected to.
///
/// The SQL includes recording the migration in the migration log.
/// If the migration is the first one in the list, the SQL to create the
/// migration log table is included as well. It is left out if the migration
/// is still pending and the table already exists.
///
/// Nothing is written to the database.
#[maybe_async::maybe_async]
pub async fn dump(
    client: &dyn TransactStart,
    migrations: &[MigrationFn],
    name: impl Into<String>,
) -> Result<String> {
    let name: String = name.into();
    let mut dumped = dump_inner(client, migrations, Target::Named(&name)).await?;
    match dumped.pop() {
        Some(sql) => Ok(sql),
        None => Err(WeldsError::MigrationError(format!(
            "Could not dump migration '{}': no migration with that name was found",
            name
        ))),
    }
}

/// Returns the raw SQL for every migration that has not yet been applied to the
/// database the client is connected to, in order, as a single script.
///
/// Each migration includes recording itself in the migration log.
/// If the first migration in the list is pending, the SQL to create the
/// migration log table is included as well, unless the table already exists.
///
/// Returns an empty string if there is nothing to migrate.
/// Nothing is written to the database.
#[maybe_async::maybe_async]
pub async fn dump_pending(
    client: &dyn TransactStart,
    migrations: &[MigrationFn],
) -> Result<String> {
    let dumped = dump_inner(client, migrations, Target::Pending).await?;
    Ok(dumped.join("\n"))
}

/// Writes the raw SQL for an already built migration step.
///
/// Includes recording the step in the migration log.
/// When `include_migration_table` is true, the SQL to create the
/// migration log table is written first.
///
/// This does not look at a database. Use `dump` or `dump_pending` to have welds
/// build the migration steps against the schema of the connected database.
pub fn dump_step(syntax: Syntax, step: &MigrationStep, include_migration_table: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!("-- welds migration: {}\n", step.name));

    if include_migration_table {
        out.push_str("-- create the welds migration log table\n");
        for sql in migration_table().up_sql(syntax) {
            push_statement(&mut out, &sql);
        }
    }

    out.push_str("-- migration step\n");
    for sql in step.writer.up_sql(syntax) {
        push_statement(&mut out, &sql);
    }

    out.push_str("-- record the migration in the migration log\n");
    let rollback = step.writer.down_sql(syntax).join("; ");
    push_statement(
        &mut out,
        &migration_log_insert(syntax, step.name, &rollback),
    );
    out
}

enum Target<'a> {
    Named(&'a str),
    Pending,
}

fn push_statement(out: &mut String, sql: &str) {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    if sql.is_empty() {
        return;
    }
    out.push_str(sql);
    out.push_str(";\n");
}

#[maybe_async::maybe_async]
async fn dump_inner(
    client: &dyn TransactStart,
    migrations: &[MigrationFn],
    target: Target<'_>,
) -> Result<Vec<String>> {
    let trans = client.begin().await?;
    // Always roll back. Any changes made while dumping are only used to read the schema.
    let result = dump_in_trans(&trans, migrations, &target).await;
    let rollback = trans.rollback().await;
    let dumped = result?;
    rollback?;
    Ok(dumped)
}

#[maybe_async::maybe_async]
async fn dump_in_trans(
    trans: &Transaction<'_>,
    migrations: &[MigrationFn],
    target: &Target<'_>,
) -> Result<Vec<String>> {
    let syntax = trans.syntax();
    let mut state = get_state(trans).await?;

    // `up` creates the migration log table before it runs any migrations. If the first
    // migration failed, the table is already there and must not be created again.
    let mut create_log_table = !has_migration_table(&state);

    // what has already been applied to this database: name => log id
    let mut applied: HashMap<String, i64> = HashMap::new();
    if !create_log_table {
        let logs = MigrationLog::all()
            .order_by_desc(|x| x.id)
            .run(trans)
            .await?;
        let logs: Vec<(i64, String, String)> = logs
            .iter()
            .map(|l| (l.id, l.name.clone(), l.rollback_sql.clone()))
            .collect();

        // If the migration we want to dump has already been applied, the schema needs to be
        // put back to how it was right before it ran. Roll back it and everything after it.
        if let Target::Named(name) = target {
            if let Some((target_id, _, _)) = logs.iter().find(|(_, n, _)| n == name) {
                let target_id = *target_id;
                ensure_can_simulate(syntax, name, name, true)?;
                // Dumping what originally ran, that included creating the log table
                create_log_table = true;
                // logs are newest first, same order as down_last would roll them back
                for (_, _, rollback_sql) in logs.iter().filter(|(id, _, _)| *id >= target_id) {
                    for sql in split_sql_commands(rollback_sql) {
                        trans.execute(&sql, &[]).await?;
                    }
                }
                state = get_state(trans).await?;
                applied.extend(
                    logs.iter()
                        .filter(|(id, _, _)| *id < target_id)
                        .map(|(id, n, _)| (n.clone(), *id)),
                );
            } else {
                applied.extend(logs.iter().map(|(id, n, _)| (n.clone(), *id)));
            }
        } else {
            applied.extend(logs.iter().map(|(id, n, _)| (n.clone(), *id)));
        }
    }

    let (default_schema, mariadb) = schema_info(trans, syntax).await?;
    let mut model = SchemaModel::new(state, syntax, default_schema, mariadb);

    // The SQL of pending steps that have only been applied to the in-memory model.
    // If a later step has to be run for real, these must run first so the database matches.
    let mut unsynced: Vec<String> = Vec::new();

    let mut seen = HashSet::new();
    let mut dumped = Vec::new();

    for (index, lambda) in migrations.iter().enumerate() {
        let step = lambda(&model.state)?;
        if seen.contains(step.name) {
            Err(WeldsError::DuplicateMigration)?;
        }
        seen.insert(step.name.to_string());

        let include_log_table = index == 0 && create_log_table;
        let is_applied = applied.contains_key(step.name);

        match target {
            Target::Named(name) if step.name == *name => {
                dumped.push(dump_step(syntax, &step, include_log_table));
                return Ok(dumped);
            }
            Target::Pending if !is_applied => {
                dumped.push(dump_step(syntax, &step, include_log_table));
            }
            _ => {}
        }

        if is_applied {
            continue;
        }

        // This step is pending. Later steps are built from the schema after this step runs.
        // Not needed if this is the last step.
        if index + 1 == migrations.len() {
            break;
        }
        let up_sql = step.writer.up_sql(syntax);
        if up_sql.is_empty() {
            continue;
        }

        // First choice: apply the step to the in-memory model of the schema.
        let backup = model.state.clone();
        if step.writer.apply_to_schema(&mut model) {
            unsynced.extend(up_sql);
            continue;
        }
        model.state = backup;

        // This step can't be modeled (raw SQL). Run it inside the transaction (that will be
        // rolled back) and re-read the schema.
        let dumping = match target {
            Target::Named(name) => name.to_string(),
            Target::Pending => "the pending migrations".to_string(),
        };
        ensure_can_simulate(syntax, &dumping, step.name, false)?;
        for sql in unsynced.drain(..).chain(up_sql) {
            trans.execute(&sql, &[]).await?;
        }
        model.state = get_state(trans).await?;
    }

    Ok(dumped)
}

/// Returns the schema new tables are created in, and if the database is MariaDB
#[maybe_async::maybe_async]
async fn schema_info(trans: &Transaction<'_>, syntax: Syntax) -> Result<(Option<String>, bool)> {
    let sql = match syntax {
        Syntax::Sqlite => return Ok((None, false)),
        Syntax::Postgres => "SELECT CAST(current_schema() AS TEXT), CAST(version() AS TEXT)",
        Syntax::Mysql => "SELECT CAST(DATABASE() AS CHAR), CAST(VERSION() AS CHAR)",
        Syntax::Mssql => {
            "SELECT CAST(SCHEMA_NAME() AS NVARCHAR(256)), CAST(@@VERSION AS NVARCHAR(4000))"
        }
    };
    let mut rows = trans.fetch_rows(sql, &[]).await?;
    let row = match rows.pop() {
        Some(row) => row,
        None => return Ok((None, false)),
    };
    let schema: Option<String> = row.get_by_position(0)?;
    let version: Option<String> = row.get_by_position(1)?;
    let mariadb = syntax == Syntax::Mysql
        && version
            .unwrap_or_default()
            .to_lowercase()
            .contains("mariadb");
    Ok((schema, mariadb))
}

fn has_migration_table(state: &TableState) -> bool {
    state.0.iter().any(|t| t.ident().name() == MIGRATION_TABLE)
}

/// MySQL commits DDL immediately, it can not be rolled back.
/// Refuse to make temporary schema changes on MySQL.
fn ensure_can_simulate(
    syntax: Syntax,
    dumping: &str,
    other: &str,
    rollback_self: bool,
) -> Result<()> {
    if syntax != Syntax::Mysql {
        return Ok(());
    }
    let why = if rollback_self {
        format!(
            "'{}' has already been applied to this database. Its SQL is built from the schema as it was before it ran",
            other
        )
    } else {
        format!(
            "it depends on the schema after '{}', which has not been applied to this database and can not be modeled in memory (raw SQL)",
            other
        )
    };
    Err(WeldsError::MigrationError(format!(
        "Unable to dump {}: {}. MySQL can not roll back schema changes, so welds can not safely recreate that schema while dumping.",
        dumping, why
    )))
}

/// The SQL INSERT used to record a migration as applied in the migration log
fn migration_log_insert(syntax: Syntax, name: &str, rollback_sql: &str) -> String {
    let table = TableWriter::new(syntax).write(&TableIdent::parse(MIGRATION_TABLE));
    let col = |c: &str| ColumnWriter::new(syntax).excape(c);
    format!(
        "INSERT INTO {} ({}, {}, {}) VALUES ({}, {}, {})",
        table,
        col("name"),
        col("when_applied"),
        col("rollback_sql"),
        string_literal(syntax, name),
        now_unix_millis(syntax),
        string_literal(syntax, rollback_sql),
    )
}

/// Writes a string as a SQL string literal
fn string_literal(syntax: Syntax, value: &str) -> String {
    match syntax {
        // MySQL treats backslashes as escapes by default
        Syntax::Mysql => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
        Syntax::Mssql => format!("N'{}'", value.replace('\'', "''")),
        Syntax::Postgres | Syntax::Sqlite => format!("'{}'", value.replace('\'', "''")),
    }
}

/// SQL for the number of milliseconds since the unix epoch, evaluated when the SQL runs.
/// Matches what `migrations::up` stores in `when_applied`.
fn now_unix_millis(syntax: Syntax) -> &'static str {
    match syntax {
        Syntax::Postgres => "CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) * 1000 AS BIGINT)",
        Syntax::Mysql => "CAST(UNIX_TIMESTAMP(CURRENT_TIMESTAMP(3)) * 1000 AS SIGNED)",
        Syntax::Sqlite => "CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)",
        Syntax::Mssql => "DATEDIFF_BIG(MILLISECOND, '1970-01-01', SYSUTCDATETIME())",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::Manual;
    use crate::migrations::create_table;
    use crate::migrations::types::Type;

    fn step() -> MigrationStep {
        let m = create_table("dogs")
            .id(|c| c("id", Type::Int))
            .column(|c| c("name", Type::String));
        MigrationStep::new("create_dogs", m)
    }

    #[test]
    fn dump_step_should_record_the_migration() {
        let sql = dump_step(Syntax::Sqlite, &step(), false);
        assert!(sql.contains("CREATE TABLE dogs"));
        assert!(sql.contains("INSERT INTO _welds_migrations"));
        assert!(sql.contains("'create_dogs'"));
        assert!(sql.contains("'DROP TABLE dogs'"));
        assert!(!sql.contains("CREATE TABLE _welds_migrations"));
    }

    #[test]
    fn dump_step_should_include_migration_table_when_asked() {
        for syntax in [
            Syntax::Sqlite,
            Syntax::Postgres,
            Syntax::Mysql,
            Syntax::Mssql,
        ] {
            let sql = dump_step(syntax, &step(), true);
            let create_log = sql.find("CREATE TABLE _welds_migrations").unwrap();
            let create_dogs = sql.find("CREATE TABLE dogs").unwrap();
            let insert = sql.find("INSERT INTO _welds_migrations").unwrap();
            assert!(create_log < create_dogs);
            assert!(create_dogs < insert);
        }
    }

    #[test]
    fn dump_step_should_escape_rollback_sql() {
        let m = Manual::up("SELECT 1").down("UPDATE t SET a = 'x\\y'");
        let step = MigrationStep::new("it's", m);
        let sql = dump_step(Syntax::Postgres, &step, false);
        assert!(sql.contains("'it''s'"));
        assert!(sql.contains("'UPDATE t SET a = ''x\\y'''"));
        let sql = dump_step(Syntax::Mysql, &step, false);
        assert!(sql.contains("'UPDATE t SET a = ''x\\\\y'''"));
        let sql = dump_step(Syntax::Mssql, &step, false);
        assert!(sql.contains("N'it''s'"));
    }
}
