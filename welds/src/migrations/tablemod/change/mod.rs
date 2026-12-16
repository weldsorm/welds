use crate::Syntax;
use crate::detect::TableDef;
use crate::migrations::MigrationWriter;
use crate::migrations::SchemaModel;
use crate::migrations::schema_model::sanitize_column;
use crate::migrations::types::Type;
use crate::migrations::utils::find_column_or_unwrap;
use crate::migrations::writers::add_column;
use crate::migrations::writers::alter_column_type_down;
use crate::migrations::writers::alter_column_type_up;
use crate::migrations::writers::drop_column;
use crate::migrations::writers::rename_column;

pub struct Change {
    pub(super) tabledef: Option<TableDef>,
    pub(super) column_name: String,
    new_name: Option<String>,
    set_null: Option<bool>,
    new_ty: Option<Type>,
}

impl Change {
    pub(crate) fn new(tabledef: Option<TableDef>, column_name: String) -> Change {
        Change {
            tabledef,
            column_name,
            new_name: None,
            set_null: None,
            new_ty: None,
        }
    }

    /// Rename a column on the table  
    pub fn rename(mut self, newname: impl Into<String>) -> Change {
        self.new_name = Some(newname.into());
        self
    }

    /// Change the type of a column on the table
    pub fn to_type(mut self, ty: Type) -> Change {
        self.new_ty = Some(ty);
        self
    }

    /// Change a column in the database to allow for null values
    pub fn null(mut self) -> Change {
        self.set_null = Some(true);
        self
    }

    /// Change a column in the database to prevent null values
    pub fn not_null(mut self) -> Change {
        self.set_null = Some(false);
        self
    }

    /// removes this column from the database
    pub fn drop_column(self) -> DropColumn {
        DropColumn {
            tabledef: self.tabledef,
            column_name: self.column_name,
        }
    }
}

impl MigrationWriter for Change {
    fn apply_to_schema(&self, schema: &mut SchemaModel) -> bool {
        let syntax = schema.syntax();
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return true,
        };
        let col = match tabledef
            .columns()
            .iter()
            .find(|c| c.name() == self.column_name)
        {
            Some(c) => c,
            // up_sql will fail for the missing column. Nothing to model
            None => return true,
        };

        // mirror the logic in up_sql
        let nullable = self.set_null.unwrap_or(col.null());
        let null_changed = self.set_null.is_some() && col.null() != nullable;
        let new_db_type = self.new_ty.as_ref().map(|t| t.db_type(syntax));
        let type_changed = new_db_type
            .as_ref()
            .map(|t| t != col.ty())
            .unwrap_or_default();

        let new_ty = match (&new_db_type, type_changed) {
            (Some(t), true) => Some(schema.detected_type(t)),
            _ => None,
        };
        let new_name = self.new_name.as_deref().map(sanitize_column);
        let old_name = self.column_name.clone();
        let alter = type_changed || null_changed;

        schema.alter_columns(tabledef.ident(), |cols| {
            if let Some(c) = cols.iter_mut().find(|c| c.name == old_name) {
                if let Some(new_name) = new_name {
                    c.name = new_name;
                }
                if alter {
                    c.null = nullable;
                    if let Some(ty) = new_ty {
                        c.ty = ty;
                    }
                }
            }
        });
        true
    }

    fn down_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        let mut commands = Vec::default();
        let ident = tabledef.ident();
        let col = find_column_or_unwrap(tabledef, &self.column_name);
        // None means no change to the null-ability of the column
        let nullable = col.null();
        let null_changed = self.set_null.is_some() && col.null() != nullable;
        // See if the new type is different from the type of the column
        let type_changed = self.new_ty.is_some()
            && self
                .new_ty
                .as_ref()
                .map(|t| t.db_type(syntax) != col.ty())
                .unwrap_or_default();

        // use the Type enum to make sure they type
        // has sizing if needed
        let ty = Type::parse_db_type(syntax, col.ty()).db_type(syntax);

        // The new name of the column after the migration
        let columnname: &str = self
            .new_name
            .as_deref()
            .unwrap_or(self.column_name.as_str());

        // If there is a change, update the column type/null
        if type_changed || null_changed {
            let mut alters =
                alter_column_type_down(syntax, tabledef, col, columnname, ty, nullable);
            commands.append(&mut alters);
        }

        if let Some(new_name) = &self.new_name {
            commands.push(rename_column(syntax, ident, new_name, &self.column_name));
        }
        commands
    }

    fn up_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        let mut commands = Vec::default();
        let ident = tabledef.ident();
        let col = find_column_or_unwrap(tabledef, &self.column_name);
        // None means no change to the null-ability of the column
        let nullable = self.set_null.unwrap_or(col.null());
        let null_changed = self.set_null.is_some() && col.null() != nullable;

        // add the rename SQL it column was renamed
        if let Some(new_name) = &self.new_name {
            commands.push(rename_column(syntax, ident, &self.column_name, new_name));
        }

        // The name of the column from this point forward
        let columnname: &str = self
            .new_name
            .as_deref()
            .unwrap_or(self.column_name.as_str());

        // get what the type should be and if it has changed
        let ty = self
            .new_ty
            .as_ref()
            .map(|t| t.db_type(syntax))
            .unwrap_or(col.ty().to_string());

        // See if the new type is different from the type of the column
        let type_changed = self.new_ty.is_some()
            && self
                .new_ty
                .as_ref()
                .map(|t| t.db_type(syntax) != col.ty())
                .unwrap_or_default();

        // If there is a change, update the column type/null
        if type_changed || null_changed {
            let mut alters = alter_column_type_up(syntax, tabledef, col, columnname, ty, nullable);
            commands.append(&mut alters);
        }

        commands
    }
}

pub struct DropColumn {
    tabledef: Option<TableDef>,
    column_name: String,
}

impl MigrationWriter for DropColumn {
    fn apply_to_schema(&self, schema: &mut SchemaModel) -> bool {
        if let Some(tabledef) = &self.tabledef {
            let name = sanitize_column(&self.column_name);
            schema.alter_columns(tabledef.ident(), |cols| cols.retain(|c| c.name != name));
        }
        true
    }

    fn up_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        vec![drop_column(syntax, tabledef, &self.column_name)]
    }

    fn down_sql(&self, syntax: Syntax) -> Vec<String> {
        let tabledef = match &self.tabledef {
            Some(x) => x,
            None => return vec![],
        };
        let col = find_column_or_unwrap(tabledef, &self.column_name);

        // use the Type enum to make sure they type
        // has sizing if needed
        let ty = Type::parse_db_type(syntax, col.ty());

        let nullable = col.null();
        vec![add_column(
            syntax,
            tabledef,
            &self.column_name,
            &ty,
            nullable,
            None,
        )]
    }
}
