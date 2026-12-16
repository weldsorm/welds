use welds::errors::Result;
use welds::migrations::prelude::*;

/// Shows how to get the raw SQL of your migrations instead of running them.
/// The SQL is written for the database you are connected to.
#[async_std::main]
async fn main() -> Result<()> {
    let client = welds::connections::connect("sqlite::memory:").await?;
    let migrations: &[MigrationFn] = &[create_peoples_table, add_age_to_people];

    // The SQL for a single migration (by name).
    // The first migration also includes creating the migration log table.
    let sql = dump(&client, migrations, "add_age_to_people").await?;
    println!("{sql}");

    // The SQL for every migration not yet applied to the database, as one script.
    let sql = dump_pending(&client, migrations).await?;
    println!("{sql}");

    Ok(())
}

fn create_peoples_table(_: &TableState) -> Result<MigrationStep> {
    let m = create_table("people")
        .id(|c| c("id", Type::Int))
        .column(|c| c("name", Type::String).create_unique_index());
    Ok(MigrationStep::new("create_peoples_table", m))
}

fn add_age_to_people(state: &TableState) -> Result<MigrationStep> {
    let m = change_table(state, "people")?.add_column("age", Type::Int);
    Ok(MigrationStep::new("add_age_to_people", m))
}
