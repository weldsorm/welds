use crate::Syntax;
use crate::detect::TableDef;
use crate::migrations::MigrationWriter;
use crate::migrations::SchemaModel;
use crate::migrations::schema_model::sanitize_column;
use crate::migrations::types::Type;
use crate::migrations::writers::add_column;
use crate::migrations::writers::default_value::DefaultValue;
use crate::migrations::writers::drop_column;

pub struct AddColumn {
    tabledef: Option<TableDef>,
    name: String,
    ty: Type,
    null: bool,
    default_value: Option<Box<dyn DefaultValue>>,
}

impl AddColumn {
    pub(crate) fn new(tabledef: Option<TableDef>, name: String, ty: Type) -> Self {
        Self {
            tabledef,
            name,
            null: false,
            ty,
            default_value: None,
        }
    }

    /// Sets the column allow NULL values
    pub fn null(mut self) -> Self {
        self.null = true;
        self
    }

    /// Sets the column prevent NULL values
    pub fn not_null(mut self) -> Self {
        self.null = false;
        self
    }

    pub fn with_default<T>(mut self, default_value: T) -> Self
    where
        T: DefaultValue + 'static,
    {
        self.default_value = Some(Box::new(default_value));
        self
    }
}

impl MigrationWriter for AddColumn {
    fn apply_to_schema(&self, schema: &mut SchemaModel) -> bool {
        // no table, no SQL. nothing changes
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return true,
        };
        let name = sanitize_column(&self.name);
        let ty = self.ty.db_type(schema.syntax());
        let column = schema.column(&name, &ty, self.null, false);
        schema.alter_columns(tabledef.ident(), |cols| cols.push(column));
        true
    }

    fn up_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        let col = self.name.as_str();
        let nullable = self.null;
        let default = self.default_value.as_deref();
        vec![add_column(
            syntax, tabledef, col, &self.ty, nullable, default,
        )]
    }

    fn down_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        vec![drop_column(syntax, tabledef, &self.name)]
    }
}
