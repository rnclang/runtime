//! The parts of `abi.json` that come from the declarations of the runtime:
//! the tables, the step kinds and the operations (design/architecture.md,
//! section 5.6). The generator of `runcil` builds a table by the names of
//! its fields and names an operation, its arguments and its result fields
//! by contract, so it holds no layout and no name of its own.

use rcl_rt::abi::tables::Table;
use rcl_rt::engine::OpInfo;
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

/// The numbers of the step kinds by name.
pub fn kinds(kinds: &[(&str, usize)]) -> Value {
    let map: Map<String, Value> = kinds
        .iter()
        .map(|(name, n)| ((*name).to_owned(), json!(n)))
        .collect();
    Value::Object(map)
}

/// Every operation: its symbol, its contract name, its argument names, and
/// the fields of its result in their order, without and with an output.
pub fn operations(ops: &[(&str, &OpInfo)]) -> Value {
    let names = |t: &RecordType| -> Vec<&str> { t.fields().iter().map(|f| f.as_str()).collect() };
    let list: Vec<Value> = ops
        .iter()
        .map(|(symbol, info)| {
            json!({
                "symbol": symbol,
                "name": info.name,
                "args": info.args,
                "result": names(info.result),
                "result_with_output": names(info.result_with_output),
            })
        })
        .collect();
    Value::Array(list)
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
