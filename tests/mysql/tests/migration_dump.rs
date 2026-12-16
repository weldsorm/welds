//! Tests for dumping migrations as SQL.
//! This is its own test binary so it gets its own database. Other migration tests
//! roll back migrations, which would interfere with these tests.

use welds::connections::mysql::MysqlClient;
use welds::errors::Result;
use welds::migrations::prelude::*;
use welds::{Client, TransactStart};

async fn get_conn() -> MysqlClient {
    match std::env::var("TEST_DATABASE_URL") {
        Ok(cs) => welds::connections::mysql::connect(&cs).await.unwrap(),
        Err(_) => testlib::mysql::conn().await.unwrap().into(),
    }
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
        if i == 0 {
            // NOTE: on MySQL the migration log stores rollback_sql in a VARCHAR(255).
            // Some of these rollbacks are longer than that. widen it for the test
            client
                .execute(
                    "ALTER TABLE _welds_migrations MODIFY rollback_sql LONGTEXT NOT NULL",
                    &[],
                )
                .await
                .unwrap();
        }
    }
    let truth = truth.join("\n");
    assert_eq!(modeled, truth);
}

#[test]
fn modeled_dump_should_match_the_real_database() {
    async_std::task::block_on(async {
        let client = get_conn().await;
        let _ = client.execute("SET FOREIGN_KEY_CHECKS=0", &[]).await;
        for t in DMP_TABLES {
            let _ = client
                .execute(&format!("DROP TABLE IF EXISTS {t}"), &[])
                .await;
        }
        let _ = client.execute("SET FOREIGN_KEY_CHECKS=1", &[]).await;
        let _ = client
            .execute("DELETE FROM _welds_migrations WHERE name LIKE 'dmp_%'", &[])
            .await;

        // MySQL can't roll back DDL. A Manual (raw SQL) step can't be modeled,
        // so dumping anything that depends on it is an error
        let with_manual = dmp_migrations(true);
        let err = dump_pending(&client, &with_manual).await;
        assert!(err.is_err());
        let err = dump(&client, &with_manual, "dmp_15_after_manual").await;
        assert!(err.is_err());
        // steps up to and including the manual step are fine
        dump(&client, &with_manual, "dmp_14_manual").await.unwrap();
        assert!(
            dmp_tables_in_db(&client).await.is_empty(),
            "dumping changed the database"
        );

        // everything else is modeled in memory. no DDL is needed
        modeled_dump_should_match_real(&client, false).await;
    })
}
