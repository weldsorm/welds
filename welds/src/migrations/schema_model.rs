//! An in-memory copy of the database schema.
//!
//! Used while dumping migrations so the schema can be moved forward one migration at a
//! time without running any SQL against the database.
//!
//! The model mirrors what `detect::find_all_tables` would report after the migration ran:
//! types are normalized the same way each database reports them and columns are kept in the
//! same order detect returns them, so migrations built from this model write the same SQL
//! they would if they were built from the real database.

use super::TableState;
use crate::Syntax;
use crate::detect::{ColumnDef, DataType, TableDef};
use crate::model_traits::TableIdent;

/// An in-memory model of the database schema.
///
/// `MigrationWriter::apply_to_schema` updates this model with the changes a migration makes.
pub struct SchemaModel {
    pub(crate) state: TableState,
    pub(crate) syntax: Syntax,
    /// The schema new tables land in when one isn't given. (current_schema, DATABASE(), ...)
    pub(crate) default_schema: Option<String>,
    /// MariaDB reports some types differently than MySQL. (JSON => LONGTEXT)
    pub(crate) mariadb: bool,
}

impl SchemaModel {
    pub(crate) fn new(
        state: TableState,
        syntax: Syntax,
        default_schema: Option<String>,
        mariadb: bool,
    ) -> Self {
        Self {
            state,
            syntax,
            default_schema,
            mariadb,
        }
    }

    /// The syntax of the database being modeled
    pub fn syntax(&self) -> Syntax {
        self.syntax
    }

    /// The current state of the modeled schema
    pub fn state(&self) -> &TableState {
        &self.state
    }

    /// fills in the default schema if the ident doesn't have one
    pub(crate) fn full_ident(&self, ident: &TableIdent) -> TableIdent {
        let mut ident = ident.clone();
        if self.syntax == Syntax::Sqlite {
            return ident;
        }
        if ident.schema.is_none() {
            ident.schema = self.default_schema.clone();
        }
        ident
    }

    fn position(&self, ident: &TableIdent) -> Option<usize> {
        let ident = self.full_ident(ident);
        self.state.0.iter().position(|t| {
            t.ident.name == ident.name && (ident.schema.is_none() || t.ident.schema == ident.schema)
        })
    }

    /// Adds a table to the model, replacing any table with the same ident
    pub(crate) fn add_table(&mut self, ident: &TableIdent, columns: Vec<ColumnDef>) {
        self.drop_table(ident);
        let mut table = TableDef {
            ident: self.full_ident(ident),
            ty: DataType::Table,
            columns,
            has_many: Vec::default(),
            has_one: Vec::default(),
            belongs_to: Vec::default(),
            syntax: self.syntax,
        };
        sort_columns(self.syntax, &mut table.columns);
        self.state.0.push(table);
    }

    /// Removes a table from the model
    pub(crate) fn drop_table(&mut self, ident: &TableIdent) {
        if let Some(index) = self.position(ident) {
            self.state.0.remove(index);
        }
    }

    /// Change the columns of a table. Does nothing if the table isn't in the model
    pub(crate) fn alter_columns(
        &mut self,
        ident: &TableIdent,
        f: impl FnOnce(&mut Vec<ColumnDef>),
    ) {
        let syntax = self.syntax;
        if let Some(index) = self.position(ident) {
            let table = &mut self.state.0[index];
            f(&mut table.columns);
            sort_columns(syntax, &mut table.columns);
        }
    }

    /// Builds a column as detect would report it
    pub(crate) fn column(
        &self,
        name: &str,
        declared_type: &str,
        null: bool,
        primary_key: bool,
    ) -> ColumnDef {
        ColumnDef {
            name: name.to_string(),
            ty: self.detected_type(declared_type),
            null,
            primary_key,
            updatable: true,
        }
    }

    /// Returns the type detect would report for a column created with the given type
    pub(crate) fn detected_type(&self, declared: &str) -> String {
        detected_type(self.syntax, self.mariadb, declared)
    }
}

/// Returns the type detect would report for a column created with the given type
pub(crate) fn detected_type(syntax: Syntax, mariadb: bool, declared: &str) -> String {
    let declared = declared.trim().to_uppercase();

    // Sqlite reports back the type exactly as it was declared
    if syntax == Syntax::Sqlite {
        return declared;
    }

    if let Some(inner) = declared.strip_suffix("[]") {
        return format!("{}[]", detected_type(syntax, mariadb, inner));
    }

    // split the type into its base and size: VARCHAR(255) => (VARCHAR, Some(255))
    let (base, size) = match declared.find('(') {
        Some(i) => {
            let rest = &declared[i + 1..];
            let size = rest.find(')').map(|end| rest[..end].trim().to_string());
            let after = rest
                .find(')')
                .map(|end| rest[end + 1..].trim())
                .unwrap_or("");
            (format!("{} {}", &declared[..i], after), size)
        }
        None => (declared.clone(), None),
    };
    // normalize the whitespace
    let base: String = base.split_whitespace().collect::<Vec<_>>().join(" ");
    let precision: Option<u32> = size.and_then(|s| s.parse().ok());

    match syntax {
        Syntax::Postgres => match base.as_str() {
            "SERIAL" | "SERIAL4" | "INT" | "INTEGER" | "INT4" => "INT4",
            "BIGSERIAL" | "SERIAL8" | "BIGINT" | "INT8" => "INT8",
            "SMALLSERIAL" | "SERIAL2" | "SMALLINT" | "INT2" => "INT2",
            "REAL" | "FLOAT4" => "FLOAT4",
            "DOUBLE PRECISION" | "FLOAT8" => "FLOAT8",
            "FLOAT" => match precision {
                Some(p) if p <= 24 => "FLOAT4",
                _ => "FLOAT8",
            },
            "BOOLEAN" | "BOOL" => "BOOL",
            "VARCHAR" | "CHARACTER VARYING" => "VARCHAR",
            "CHAR" | "CHARACTER" | "BPCHAR" => "BPCHAR",
            "DECIMAL" | "NUMERIC" => "NUMERIC",
            "TIMESTAMP" | "TIMESTAMP WITHOUT TIME ZONE" => "TIMESTAMP",
            "TIMESTAMPTZ" | "TIMESTAMP WITH TIME ZONE" => "TIMESTAMPTZ",
            "TIME" | "TIME WITHOUT TIME ZONE" => "TIME",
            "TIMETZ" | "TIME WITH TIME ZONE" => "TIMETZ",
            "BIT VARYING" | "VARBIT" => "VARBIT",
            other => other,
        }
        .to_string(),
        Syntax::Mysql => {
            // information_schema.data_type doesn't include the sign
            let base = base
                .replace(" UNSIGNED", "")
                .replace(" SIGNED", "")
                .replace(" ZEROFILL", "");
            match base.as_str() {
                "BOOLEAN" | "BOOL" => "TINYINT",
                "INTEGER" => "INT",
                "DEC" | "NUMERIC" | "FIXED" => "DECIMAL",
                "REAL" | "DOUBLE PRECISION" => "DOUBLE",
                "CHARACTER VARYING" => "VARCHAR",
                "CHARACTER" => "CHAR",
                // MariaDB implements JSON as an alias of LONGTEXT
                "JSON" if mariadb => "LONGTEXT",
                other => other,
            }
            .to_string()
        }
        Syntax::Mssql => match base.as_str() {
            "INTEGER" => "INT",
            "DEC" => "DECIMAL",
            "DOUBLE PRECISION" => "FLOAT",
            "FLOAT" => match precision {
                Some(p) if p <= 24 => "REAL",
                _ => "FLOAT",
            },
            "CHARACTER VARYING" | "CHAR VARYING" => "VARCHAR",
            "CHARACTER" => "CHAR",
            "NATIONAL CHARACTER VARYING" | "NATIONAL CHAR VARYING" => "NVARCHAR",
            "NATIONAL CHARACTER" | "NATIONAL CHAR" => "NCHAR",
            "ROWVERSION" => "TIMESTAMP",
            other => other,
        }
        .to_string(),
        Syntax::Sqlite => unreachable!(),
    }
}

/// Sorts the columns in the same order detect returns them.
fn sort_columns(syntax: Syntax, columns: &mut [ColumnDef]) {
    match syntax {
        // ORDER BY is_primary_key, column_name
        // the primary key is its position in the key. keep the pk columns in the order given
        Syntax::Sqlite => columns.sort_by(|a, b| match (a.primary_key, b.primary_key) {
            (false, false) => a.name.cmp(&b.name),
            (true, true) => std::cmp::Ordering::Equal,
            (false, true) => std::cmp::Ordering::Less,
            (true, false) => std::cmp::Ordering::Greater,
        }),
        // ORDER BY is_primary_key desc, column_name
        Syntax::Postgres => {
            columns.sort_by(|a, b| b.primary_key.cmp(&a.primary_key).then(a.name.cmp(&b.name)))
        }
        // same, but these are case insensitive by default
        Syntax::Mysql | Syntax::Mssql => columns.sort_by(|a, b| {
            b.primary_key
                .cmp(&a.primary_key)
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }),
    }
}

/// Make sure a column name is valid. Matches what the migration writers do to column names
pub(crate) fn sanitize_column(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect::<String>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::types::Type;

    // The expected values were taken from what detect reports from real databases
    // (Postgres 16, MariaDB 10.11, Sqlite 3) after creating columns of each type

    fn detected(syntax: Syntax, ty: Type) -> String {
        detected_type(syntax, false, &ty.db_type(syntax))
    }
    fn detected_id(syntax: Syntax, ty: Type) -> String {
        detected_type(syntax, false, &ty.db_id_type(syntax))
    }

    #[test]
    fn postgres_types_should_match_detect() {
        let s = Syntax::Postgres;
        assert_eq!(detected(s, Type::Bool), "BOOL");
        assert_eq!(detected(s, Type::IntSmall), "INT2");
        assert_eq!(detected(s, Type::Int), "INT4");
        assert_eq!(detected(s, Type::IntBig), "INT8");
        assert_eq!(detected(s, Type::String), "TEXT");
        assert_eq!(detected(s, Type::StringSized(40)), "VARCHAR");
        assert_eq!(detected(s, Type::Json), "JSONB");
        assert_eq!(detected(s, Type::Float), "FLOAT4");
        assert_eq!(detected(s, Type::FloatBig), "FLOAT8");
        assert_eq!(detected(s, Type::Binary), "BYTEA");
        assert_eq!(detected(s, Type::Uuid), "UUID");
        assert_eq!(detected(s, Type::Datetime), "TIMESTAMP");
        assert_eq!(detected(s, Type::DatetimeZone), "TIMESTAMPTZ");
        assert_eq!(detected_id(s, Type::Int), "INT4");
        assert_eq!(detected_id(s, Type::IntBig), "INT8");
        assert_eq!(detected_id(s, Type::IntSmall), "INT2");
        assert_eq!(detected_type(s, false, "int[]"), "INT4[]");
    }

    #[test]
    fn mysql_types_should_match_detect() {
        let s = Syntax::Mysql;
        assert_eq!(detected(s, Type::Bool), "TINYINT");
        assert_eq!(detected(s, Type::Int), "INT");
        assert_eq!(detected(s, Type::String), "VARCHAR");
        assert_eq!(detected(s, Type::BinarySized(16)), "VARBINARY");
        assert_eq!(detected(s, Type::Json), "JSON");
        assert_eq!(detected_type(s, true, "JSON"), "LONGTEXT");
        assert_eq!(detected(s, Type::DatetimeZone), "TIMESTAMP");
        assert_eq!(detected_type(s, false, "int unsigned"), "INT");
    }

    #[test]
    fn mssql_types_should_match_detect() {
        let s = Syntax::Mssql;
        assert_eq!(detected(s, Type::Int), "INT");
        assert_eq!(detected(s, Type::String), "NVARCHAR");
        assert_eq!(detected(s, Type::Float), "REAL");
        assert_eq!(detected(s, Type::FloatBig), "FLOAT");
        assert_eq!(detected(s, Type::Binary), "VARBINARY");
        assert_eq!(detected(s, Type::Uuid), "UNIQUEIDENTIFIER");
    }

    #[test]
    fn sqlite_types_should_match_detect() {
        let s = Syntax::Sqlite;
        assert_eq!(detected(s, Type::Int), "INTEGER");
        assert_eq!(detected(s, Type::Bool), "BOOLEAN");
        assert_eq!(detected(s, Type::Datetime), "DATETIME");
        assert_eq!(detected_type(s, false, "varchar(40)"), "VARCHAR(40)");
    }
}
