//! The parts of `abi.json` that come from the declarations of the runtime:
//! the tables, the step kinds, the property keys, the operations, the
//! session kinds, the session types, the results that belong to no
//! operation and the slots of the frame of a step (design/architecture.md,
//! section 5.6; design/runtime.md, sections 13.2 and 13.15). The generator
//! of `runcil` builds a table by the names of its fields and names an
//! operation, its arguments and its result fields, and a session type and
//! its settings, by contract, so it holds no layout and no name of its own.

use rcl_rt::abi::tables::Table;
use rcl_rt::engine::OpInfo;
use rcl_rt::session::SessionInfo;
use rcl_rt::value::RecordType;
use serde_json::{Map, Value, json};

/// Every table with the names of its fields in their order, each marked as
/// optional or not.
pub fn tables(tables: &[Table]) -> Value {
    let list: Vec<Value> = tables
        .iter()
        .map(|t| {
            let fields: Vec<Value> = t
                .fields
                .iter()
                .map(|f| json!({"name": f.name, "optional": f.optional}))
                .collect();
            json!({"name": t.name, "fields": fields})
        })
        .collect();
    Value::Array(list)
}

/// The numbers of the step kinds, property keys or type kinds by name.
pub fn kinds(kinds: &[(&str, usize)]) -> Value {
    let map: Map<String, Value> = kinds
        .iter()
        .map(|(name, n)| ((*name).to_owned(), json!(n)))
        .collect();
    Value::Object(map)
}

/// Every operation: its symbol, its name as a plan has it (`core/exec`),
/// its argument names, and the fields of its result in their order. Every
/// result of an operation has this one layout, with `output` after the
/// common fields (design/architecture.md, section 5.7).
pub fn operations(ops: &[(&str, &OpInfo)]) -> Value {
    let list: Vec<Value> = ops
        .iter()
        .map(|(symbol, info)| {
            let result: Vec<&str> = info.result.fields().iter().map(|f| f.as_str()).collect();
            json!({
                "symbol": symbol,
                "name": info.plan_name(),
                "args": info.args,
                "result": result,
            })
        })
        .collect();
    Value::Array(list)
}

/// Every session type: its symbol, its name as a plan has it (`core/sudo`),
/// the names of its settings in the order of the contract, and the name of
/// the setting that holds a session, or null (design/runtime.md, section
/// 13.15).
pub fn sessions(types: &[(&str, &SessionInfo)]) -> Value {
    let list: Vec<Value> = types
        .iter()
        .map(|(symbol, info)| {
            let settings: Vec<&str> = info.settings.iter().map(|s| s.name).collect();
            json!({
                "symbol": symbol,
                "name": info.plan_name(),
                "settings": settings,
                "via": info.via.map(|i| info.settings[i].name),
            })
        })
        .collect();
    Value::Array(list)
}

/// The layouts of the results that belong to no operation, by name: the
/// fields of each in their order.
pub fn results(results: &[(&str, &RecordType)]) -> Value {
    let map: Map<String, Value> = results
        .iter()
        .map(|(name, ty)| {
            let fields: Vec<&str> = ty.fields().iter().map(|f| f.as_str()).collect();
            ((*name).to_owned(), json!(fields))
        })
        .collect();
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    rcl_rt::table! {
        /// `rcl_position` with the field `offset` added after `line`.
        pub struct Probe as rcl_position {
            /// The bytes of the file name.
            pub file: *const u8,
            /// The length of the file name.
            pub file_len: usize,
            /// The line.
            pub line: usize,
            /// The added field: a byte offset, or 0 for none.
            optional offset: usize,
            /// The column.
            pub column: usize,
        }
    }

    /// A field added to a table appears in `abi.json` at its place, with its
    /// mark.
    #[test]
    fn an_added_field_is_at_its_place() {
        let json = super::tables(&[Probe::TABLE]);
        let fields: Vec<(&str, bool)> = json[0]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().unwrap(),
                    f["optional"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(json[0]["name"], "rcl_position");
        assert_eq!(
            fields,
            [
                ("file", false),
                ("file_len", false),
                ("line", false),
                ("offset", true),
                ("column", false),
            ]
        );
        assert_eq!(Probe::WORDS, 5);
    }
}
