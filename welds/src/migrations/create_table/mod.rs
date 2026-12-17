use super::types::{Index, OnDelete, Type};
use crate::Syntax;
use crate::migrations::MigrationWriter;
use crate::migrations::SchemaModel;
use crate::migrations::writers;
use crate::migrations::writers::default_value::DefaultValue;
use crate::model_traits::TableIdent;

impl MigrationWriter for TableBuilder {
    fn down_sql(&self, syntax: Syntax) -> Vec<String> {
        let table = &self.ident;
        vec![writers::drop_table(syntax, table)]
    }

    fn up_sql(&self, syntax: Syntax) -> Vec<String> {
        writers::create_table::from_builder(syntax, self)
    }

    fn apply_to_schema(&self, schema: &mut SchemaModel) -> bool {
        let syntax = schema.syntax();
        let pks = self.primary_keys();
        // a single primary key is written using its ID type (SERIAL, ...)
        let single_pk = pks.len() <= 1;
        let mut columns = Vec::default();
        for pk in &pks {
            let ty = match single_pk {
                true => pk.ty.db_id_type(syntax),
                false => pk.ty.db_type(syntax),
            };
            columns.push(schema.column(&pk.name, &ty, false, true));
        }
        for col in &self.columns {
            let ty = col.ty.db_type(syntax);
            columns.push(schema.column(&col.name, &ty, col.nullable, false));
        }
        schema.add_table(&self.ident, columns);
        true
    }
}

/// Builds a new migration used to create a table
/// This migration can be passed to `migrations::up` to update your database
/// ```
/// use welds::errors::Result;
/// use welds::migrations::{create_table, types::Type, MigrationStep, TableState};
///
/// fn create_dog_table(_state: &TableState) -> Result<MigrationStep> {
///     let m = create_table("dogs")
///         .id(|c| c("id", Type::Uuid))
///         .column(|c| c("name", Type::String))
///         .column(|c| c("age", Type::Int).is_null());
///     // us what every naming convention you like to unique identify each of your migrations
///     Ok(MigrationStep::new("m20250126153703_create_table_dogs", m))
/// }
/// ```
///
pub fn create_table(name: impl Into<String>) -> TableBuilder {
    let name: String = name.into();
    let ident = TableIdent::parse(&name);
    TableBuilder {
        ident,
        pks: Vec::default(),
        columns: Vec::default(),
    }
}

pub struct TableBuilder {
    pub(crate) ident: TableIdent,
    pub(crate) pks: Vec<IdBuilder>,
    pub(crate) columns: Vec<ColumnBuilder>,
}

type ColumnLambda = fn(&str, Type) -> ColumnBuilder;
type TableLambda = fn(&str, Type) -> IdBuilder;

impl TableBuilder {
    pub(crate) fn primary_keys(&self) -> Vec<IdBuilder> {
        if self.pks.is_empty() {
            vec![IdBuilder::default()]
        } else {
            self.pks.clone()
        }
    }

    /// Set the name and type of the primary_key column for the table.
    pub fn id(mut self, lam: fn(TableLambda) -> IdBuilder) -> Self {
        let builder = |name: &str, ty: Type| -> IdBuilder {
            IdBuilder {
                name: name.to_string(),
                ty,
                index: None,
                index_name: None,
            }
        };
        let col = lam(builder);
        self.pks.push(col);
        self
    }

    /// Add a column to the table
    pub fn column(mut self, lam: fn(ColumnLambda) -> ColumnBuilder) -> Self {
        let builder = |name: &str, ty: Type| -> ColumnBuilder {
            ColumnBuilder {
                name: name.to_string(),
                ty,
                nullable: false,
                index: None,
                index_name: None,
                default: None,
            }
        };
        let col = lam(builder);
        self.columns.push(col);
        self
    }
}

pub struct ColumnBuilder {
    pub(crate) name: String,
    pub(crate) ty: Type,
    pub(crate) nullable: bool,
    pub(crate) index: Option<Index>,
    pub(crate) index_name: Option<String>,
    pub(crate) default: Option<Box<dyn DefaultValue>>,
}

impl ColumnBuilder {
    /// Sets this column to be nullable when creating it in the database
    pub fn is_null(mut self) -> Self {
        self.nullable = true;
        self
    }

    /// Create an index for this column in the database with a given name
    pub fn with_index_name(mut self, name: impl Into<String>) -> Self {
        let name: String = name.into();
        self.index_name = Some(name);
        if self.index.is_none() {
            self.index = Some(Index::Default);
        }
        self
    }

    /// Creates default value for the column
    pub fn with_default<T>(mut self, default_value: T) -> Self
    where
        T: DefaultValue + 'static,
    {
        let value: Box<dyn DefaultValue> = Box::new(default_value);
        self.default = Some(value);
        self
    }

    /// Create an index for this column in the database.
    pub fn create_index(mut self) -> Self {
        self.index = Some(Index::Default);
        self
    }

    /// Create an unique constraint for this column when creating it in the databse
    pub fn create_unique_index(mut self) -> Self {
        self.index = Some(Index::Unique);
        self
    }

    /// Automatically Add a foreign key to this column when creating it in the database
    pub fn create_foreign_key(
        mut self,
        table: impl Into<String>,
        column: impl Into<String>,
        on_delete: OnDelete,
    ) -> Self {
        self.index = Some(Index::ForeignKey((table.into(), column.into(), on_delete)));
        self
    }
}

#[derive(Clone)]
pub struct IdBuilder {
    pub(crate) name: String,
    pub(crate) ty: Type,
    pub(crate) index: Option<Index>,
    pub(crate) index_name: Option<String>,
}

impl IdBuilder {
    pub fn is_null(self) -> Self {
        self
    }

    pub fn with_index_name(mut self, name: impl Into<String>) -> Self {
        let name: String = name.into();
        self.index_name = Some(name);
        if self.index.is_none() {
            self.index = Some(Index::Default);
        }
        self
    }

    pub fn create_index(mut self) -> Self {
        self.index = Some(Index::Default);
        self
    }

    pub fn create_unique_index(mut self) -> Self {
        self.index = Some(Index::Unique);
        self
    }

    pub fn create_foreign_key(
        mut self,
        table: impl Into<String>,
        column: impl Into<String>,
        on_delete: OnDelete,
    ) -> Self {
        self.index = Some(Index::ForeignKey((table.into(), column.into(), on_delete)));
        self
    }
}

impl Default for IdBuilder {
    fn default() -> Self {
        Self {
            name: "id".to_string(),
            ty: Type::Int,
            index: None,
            index_name: None,
        }
    }
}

#[cfg(test)]
mod tests;
