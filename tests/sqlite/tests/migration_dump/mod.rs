use super::get_conn;
use welds::detect::find_table;
use welds::errors::Result;
use welds::migrations::prelude::*;
use welds::Client;
use welds::TransactStart;

fn create_peoples_table(_: &TableState) -> Result<MigrationStep> {
    let m = create_table("dump_people")
        .id(|c| c("id", Type::Int))
        .column(|c| c("name", Type::String).create_unique_index());
    Ok(MigrationStep::new("dump_create_people", m))
}

fn create_addresses_table(_: &TableState) -> Result<MigrationStep> {
    let m = create_table("dump_addresses")
        .id(|c| c("id", Type::Int))
        .column(|c| c("name", Type::String));
    Ok(MigrationStep::new("dump_create_addresses", m))
}

fn add_address_to_people(state: &TableState) -> Result<MigrationStep> {
    let m = change_table(state, "dump_people")?.add_column("aaddress_id", Type::Int);
    Ok(MigrationStep::new("dump_add_address_to_people", m))
}

fn rename_and_make_nullable(state: &TableState) -> Result<MigrationStep> {
    let m = change_table(state, "dump_people")?
        .change("aaddress_id")
        .null()
        .rename("address_id");
    Ok(MigrationStep::new("dump_rename_and_make_nullable", m))
}

const ALL: [MigrationFn; 4] = [
    create_peoples_table,
    create_addresses_table,
    add_address_to_people,
    rename_and_make_nullable,
];

/// run a dumped script statement by statement
async fn run_script(client: &dyn Client, script: &str) {
    let no_comments: String = script
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .map(|l| format!("{l}\n"))
        .collect();
    for sql in no_comments.split(";\n") {
        if !sql.trim().is_empty() {
            client.execute(sql, &[]).await.unwrap();
        }
    }
}

async fn log_count(client: &dyn Client) -> i64 {
    let rows = client
        .fetch_rows("SELECT COUNT(*) AS c FROM _welds_migrations", &[])
        .await
        .unwrap();
    rows[0].get("c").unwrap()
}

#[test]
fn dumping_should_not_change_the_database() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let _ = dump_pending(&client, &ALL).await.unwrap();
        let _ = dump(&client, &ALL, "dump_rename_and_make_nullable")
            .await
            .unwrap();
        let people = find_table(None as Option<&str>, "dump_people", &client)
            .await
            .unwrap();
        assert!(people.is_none());
        let log = find_table(None as Option<&str>, "_welds_migrations", &client)
            .await
            .unwrap();
        assert!(log.is_none());
    })
}

#[test]
fn first_migration_should_include_the_migration_table() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let first = dump(&client, &ALL, "dump_create_people").await.unwrap();
        assert!(first.contains("CREATE TABLE _welds_migrations"));
        assert!(first.contains("CREATE TABLE dump_people"));
        assert!(first.contains("INSERT INTO _welds_migrations"));

        let second = dump(&client, &ALL, "dump_create_addresses").await.unwrap();
        assert!(!second.contains("CREATE TABLE _welds_migrations"));
        assert!(second.contains("INSERT INTO _welds_migrations"));
    })
}

#[test]
fn later_migrations_should_be_built_from_the_schema_of_earlier_ones() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        // dump_people does not exist yet. The earlier migrations must be simulated
        let sql = dump(&client, &ALL, "dump_add_address_to_people")
            .await
            .unwrap();
        assert!(sql.contains("aaddress_id"), "{sql}");
        let sql = dump(&client, &ALL, "dump_rename_and_make_nullable")
            .await
            .unwrap();
        assert!(sql.contains("address_id"), "{sql}");
    })
}

#[test]
fn unknown_migration_should_be_an_error() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        assert!(dump(&client, &ALL, "nope").await.is_err());
    })
}

#[test]
fn dumped_pending_script_should_match_running_up() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let script = dump_pending(&client, &ALL).await.unwrap();
        assert_eq!(script.matches("CREATE TABLE _welds_migrations").count(), 1);
        run_script(&client, &script).await;

        let people = find_table(None as Option<&str>, "dump_people", &client)
            .await
            .unwrap()
            .unwrap();
        let cols: Vec<&str> = people.columns().iter().map(|c| c.name()).collect();
        assert!(cols.contains(&"address_id"), "{cols:?}");
        assert_eq!(log_count(&client).await, 4);

        // up sees everything as already applied
        up(&client, &ALL).await.unwrap();
        assert_eq!(log_count(&client).await, 4);
        assert_eq!(dump_pending(&client, &ALL).await.unwrap(), "");

        // the recorded rollback sql works
        let downed = down_last(&client).await.unwrap();
        assert_eq!(downed.as_deref(), Some("dump_rename_and_make_nullable"));
        let people = find_table(None as Option<&str>, "dump_people", &client)
            .await
            .unwrap()
            .unwrap();
        let cols: Vec<&str> = people.columns().iter().map(|c| c.name()).collect();
        assert!(cols.contains(&"aaddress_id"), "{cols:?}");
    })
}

#[test]
fn step_by_step_dumps_should_apply_cleanly() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        for name in [
            "dump_create_people",
            "dump_create_addresses",
            "dump_add_address_to_people",
            "dump_rename_and_make_nullable",
        ] {
            let script = dump(&client, &ALL, name).await.unwrap();
            run_script(&client, &script).await;
        }
        assert_eq!(log_count(&client).await, 4);
    })
}

#[test]
fn dumping_an_applied_migration_should_match_the_original() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let before = dump(&client, &ALL, "dump_add_address_to_people")
            .await
            .unwrap();
        up(&client, &ALL).await.unwrap();
        let after = dump(&client, &ALL, "dump_add_address_to_people")
            .await
            .unwrap();
        assert_eq!(before, after);
        // still fully migrated
        assert_eq!(log_count(&client).await, 4);
        let people = find_table(None as Option<&str>, "dump_people", &client)
            .await
            .unwrap()
            .unwrap();
        let cols: Vec<&str> = people.columns().iter().map(|c| c.name()).collect();
        assert!(cols.contains(&"address_id"), "{cols:?}");
    })
}

#[test]
fn dumping_an_applied_first_migration_should_match_the_original() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let before = dump(&client, &ALL, "dump_create_people").await.unwrap();
        assert!(before.contains("CREATE TABLE _welds_migrations"));
        up(&client, &ALL).await.unwrap();
        let after = dump(&client, &ALL, "dump_create_people").await.unwrap();
        assert_eq!(before, after);
    })
}

#[test]
fn dump_after_the_first_migration_failed_should_apply_cleanly() {
    async_std::task::block_on(async {
        let client = get_conn().await;

        // make the first migration fail. up still creates the migration log table
        client
            .execute("CREATE TABLE dump_people (id INT)", &[])
            .await
            .unwrap();
        assert!(up(&client, &ALL).await.is_err());
        client.execute("DROP TABLE dump_people", &[]).await.unwrap();
        assert_eq!(log_count(&client).await, 0);

        let first = dump(&client, &ALL, "dump_create_people").await.unwrap();
        assert!(!first.contains("CREATE TABLE _welds_migrations"), "{first}");

        let script = dump_pending(&client, &ALL).await.unwrap();
        assert!(
            !script.contains("CREATE TABLE _welds_migrations"),
            "{script}"
        );
        run_script(&client, &script).await;

        assert_eq!(log_count(&client).await, 4);
        assert_eq!(dump_pending(&client, &ALL).await.unwrap(), "");
    })
}

/************************************************
* The SQL written from the in-memory schema model must match the SQL
* written from the real database schema.
*
* modeled: every migration dumped up front against an empty database
* truth:   each migration dumped after the ones before it were really applied
* **********************************************/

macro_rules! mig {
    ($fname:ident, $state:ident, $body:expr) => {
        fn $fname($state: &TableState) -> Result<MigrationStep> {
            let _ = $state;
            Ok(MigrationStep::new(stringify!($fname), $body))
        }
    };
}

mig!(
    dmp_01_people,
    s,
    create_table("dmp_people")
        .id(|c| c("id", Type::Int))
        .column(|c| c("Name", Type::String).create_unique_index())
        .column(|c| c("age", Type::IntSmall).is_null())
        .column(|c| c("born", Type::Datetime))
        .column(|c| c("tz", Type::DatetimeZone).is_null())
        .column(|c| c("score", Type::Float))
        .column(|c| c("big", Type::FloatBig))
        .column(|c| c("flag", Type::Bool))
        .column(|c| c("code", Type::StringSized(12)))
        .column(|c| c("bin_data", Type::Binary))
        .column(|c| c("uid", Type::Uuid))
        .column(|c| c("meta", Type::Json))
        .column(|c| c("day", Type::Date))
        .column(|c| c("at_time", Type::Time))
        .column(|c| c("counter", Type::IntBig))
);
mig!(
    dmp_02_pets,
    s,
    create_table("dmp_pets")
        .id(|c| c("id", Type::IntBig))
        .column(|c| c("owner_id", Type::Int).create_foreign_key(
            "dmp_people",
            "id",
            OnDelete::Cascade
        ))
        .column(|c| c("label", Type::Text))
);
mig!(
    dmp_03_add_cols,
    s,
    Steps::new()
        .add(change_table(s, "dmp_people")?.add_column("aaddress", Type::Int))
        .add(
            change_table(s, "dmp_people")?
                .add_column("nick", Type::String)
                .null()
        )
        .add(change_table(s, "dmp_pets")?.add_column("weight", Type::FloatBig))
);
mig!(
    dmp_04_rename,
    s,
    change_table(s, "dmp_people")?
        .change("aaddress")
        .rename("address_id")
);
mig!(
    dmp_05_null,
    s,
    change_table(s, "dmp_people")?.change("address_id").null()
);
mig!(
    dmp_06_type,
    s,
    change_table(s, "dmp_people")?
        .change("age")
        .to_type(Type::IntBig)
);
mig!(
    dmp_07_rename_type_null,
    s,
    change_table(s, "dmp_pets")?
        .change("weight")
        .rename("mass")
        .to_type(Type::Float)
        .null()
);
mig!(
    dmp_08_index,
    s,
    create_index().table("dmp_pets").column("mass")
);
mig!(
    dmp_09_drop_col,
    s,
    change_table(s, "dmp_people")?
        .change("counter")
        .drop_column()
);
mig!(
    dmp_10_keys,
    s,
    create_table("dmp_keys")
        .id(|c| c("a", Type::Int))
        .id(|c| c("b", Type::StringSized(40)))
        .column(|c| c("v", Type::Int))
);
mig!(dmp_11_drop_keys, s, change_table(s, "dmp_keys")?.drop());
mig!(
    dmp_12_after_drop,
    s,
    change_table(s, "dmp_people")?
        .change("score")
        .not_null()
        .to_type(Type::FloatBig)
);
mig!(dmp_13_drop_pets, s, change_table(s, "dmp_pets")?.drop());
mig!(
    dmp_14_manual,
    s,
    Manual::up("CREATE TABLE dmp_manual ( id INT NOT NULL, note VARCHAR(20) NULL )")
        .down("DROP TABLE dmp_manual")
);
mig!(
    dmp_15_after_manual,
    s,
    change_table(s, "dmp_manual")?.change("note").rename("memo")
);
mig!(dmp_16_drop_people, s, change_table(s, "dmp_people")?.drop());

const DMP_TABLES: [&str; 4] = ["dmp_manual", "dmp_keys", "dmp_pets", "dmp_people"];

fn dmp_migrations(include_manual: bool) -> Vec<MigrationFn> {
    let mut migs: Vec<MigrationFn> = vec![
        dmp_01_people,
        dmp_02_pets,
        dmp_03_add_cols,
        dmp_04_rename,
        dmp_05_null,
        dmp_06_type,
        dmp_07_rename_type_null,
        dmp_08_index,
        dmp_09_drop_col,
        dmp_10_keys,
        dmp_11_drop_keys,
        dmp_12_after_drop,
        dmp_13_drop_pets,
    ];
    if include_manual {
        migs.push(dmp_14_manual);
        migs.push(dmp_15_after_manual);
    }
    migs.push(dmp_16_drop_people);
    migs
}

async fn dmp_tables_in_db(client: &dyn Client) -> Vec<String> {
    welds::detect::find_all_tables(client)
        .await
        .unwrap()
        .iter()
        .map(|t| t.ident().name().to_string())
        .filter(|n| n.starts_with("dmp_"))
        .collect()
}

/// compares the modeled dump with the dump from the real schema
async fn modeled_dump_should_match_real<C: TransactStart + Client>(
    client: &C,
    include_manual: bool,
) {
    let migs = dmp_migrations(include_manual);

    let modeled = dump_pending(client, &migs).await.unwrap();
    assert!(
        dmp_tables_in_db(client).await.is_empty(),
        "dumping changed the database"
    );

    let mut truth = Vec::new();
    for i in 0..migs.len() {
        truth.push(dump_pending(client, &migs[..=i]).await.unwrap());
        up(client, &migs[..=i]).await.unwrap();
    }
    let truth = truth.join("\n");
    assert_eq!(modeled, truth);
}

#[test]
fn modeled_dump_should_match_the_real_database() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        modeled_dump_should_match_real(&client, true).await;
    })
}
