//! The generated contract must cover exactly the current pack.

use super::{BEGIN, END, LEADING_FIELDS, contract, replace};
use serde_json::{Value, json};

const REFERENCE: &str = "# ABI
## Exported functions

### Entry

| Function | Meaning |
|---|---|
| `void rcl_abi_1()` | Check the version. |
| `i32 rcl_read(ptr frame)` | Read a value. |

## Symbols of operations

The common fields are `status`, `outcome`, `succeeded`, `failed`, `skipped`,
`changed`, `attempts`, `duration`, `error` and `output`.

| Symbol | Operation | Arguments | Extra result fields | Meaning |
|---|---|---|---|---|
| `rcl_op_echo` | `core/echo` | `text` | | Display the text. |

## Symbols of session types

| Symbol | Session type | Settings | Via | Meaning |
|---|---|---|---|---|
| `rcl_session_hop` | `core/hop` | `via`, `user` | `via` | Hop to a user. |

## Results without an operation

| Name | Extra result fields | Meaning |
|---|---|---|
| `sequence` | `output` | The result of a group. |

## Frames

A step has its own frame.

| Slot | Name | Holds |
|---|---|---|
| 0 | `first` | The index. |
| 2 | `result` | The result. |

## Tables

### `rcl_step`

Describe a step.

| Word | Field | Optional | `value` | `invocation` |
|---|---|---|---|---|
| 0 | `kind` | | 0 | 1 |
| 1 | `op` | yes | null | Pass the symbol. |
";

fn pack() -> Value {
    json!({
        "abi": 1,
        "functions": [
            {"name": "rcl_abi_1", "result": "void", "params": []},
            {"name": "rcl_read", "result": "i32", "params": ["ptr"]},
        ],
        "operations": [{
            "symbol": "rcl_op_echo", "name": "core/echo", "args": ["text"], "result": LEADING_FIELDS
        }],
        "sessions": [{
            "symbol": "rcl_session_hop", "name": "core/hop", "settings": ["via", "user"], "via": "via"
        }],
        "session_kinds": {"managed": 0, "required": 1},
        "tables": [{"name": "rcl_step", "fields": [
            {"name": "kind", "optional": false}, {"name": "op", "optional": true}
        ]}],
        "kinds": {"value": 0, "invocation": 1},
        "properties": {"when": 0, "policy.attempts": 4},
        "type_kinds": {"int": 3, "list": 9},
        "param_origins": {"option": 0, "forks": 3},
        "results": {"sequence": LEADING_FIELDS},
        "step_frame": {"first": 0, "result": 2}
    })
}

#[test]
fn the_readme_lists_named_parameters_operations_and_word_offsets() {
    let contract = contract(&pack(), REFERENCE).unwrap();
    for row in [
        "## ABI 1\n",
        "### Entry\n",
        "`i32 rcl_read(ptr frame)` | Read a value.",
        "`rcl_op_echo` | `core/echo` | `text` | | Display the text.",
        "`rcl_step` | Describe a step. | `kind`, `op?`",
        "`invocation = 1`",
        "Property keys in `rcl_prop.key` are `policy.attempts = 4`, `when = 0`.",
        "Type kinds in `rcl_type.kind` are `int = 3`, `list = 9`.",
        "Parameter origins in `rcl_param.origin` are `forks = 3`, `option = 0`.",
        "Session kinds in `rcl_session.kind` are `managed = 0`, `required = 1`.",
        "| `rcl_session_hop` | `core/hop` | `via`, `user` | `via` | Hop to a user. |",
        "| `sequence` | `output` | The result of a group. |",
        "### Frames\n\nA step has its own frame.",
        "| 2 | `result` | The result. |",
    ] {
        assert!(contract.contains(row), "missing {row}");
    }
}

#[test]
fn the_reference_must_match_the_fresh_pack() {
    for (field, replacement) in [
        ("/abi", json!(2)),
        ("/type_kinds", json!({})),
        ("/properties", json!({})),
        ("/properties/when", json!(4)),
        ("/type_kinds/list", json!("nine")),
        ("/type_kinds/list", json!(3)),
        ("/functions/1/params/0", json!("i32")),
        ("/functions/1/name", json!("rcl_replaced")),
        ("/operations/0/args", json!(["different"])),
        ("/operations/0/result", json!(["result"])),
        ("/tables/0/fields/1/optional", json!(false)),
        ("/tables/0/fields/0/name", json!("renamed")),
        ("/sessions/0/settings", json!(["user"])),
        ("/sessions/0/via", json!(null)),
        ("/sessions/0/name", json!("core/jump")),
        ("/session_kinds", json!({})),
        ("/results", json!({})),
        ("/results/sequence", json!(["result"])),
        ("/step_frame/result", json!(1)),
        ("/step_frame", json!({"first": 0})),
    ] {
        let mut abi = pack();
        *abi.pointer_mut(field).unwrap() = replacement;
        assert!(contract(&abi, REFERENCE).is_err(), "{field}");
    }
}

#[test]
fn every_group_and_entry_needs_documentation() {
    for phrase in [
        "### Entry",
        "Read a value.",
        "Display the text.",
        "Hop to a user.",
        "Describe a step.",
        "The result of a group.",
        "The index.",
    ] {
        let doc = REFERENCE.replace(phrase, "");
        assert!(contract(&pack(), &doc).is_err(), "{phrase}");
    }
}

#[test]
fn regeneration_is_idempotent_and_preserves_surrounding_text() {
    let original = format!("before\n{BEGIN}\nold\n{END}\nafter\n");
    let once = replace(&original, "new\n").unwrap();
    assert_eq!(once, format!("before\n{BEGIN}\n\nnew\n\n{END}\nafter\n"));
    assert_eq!(once, replace(&once, "new\n").unwrap());
}

#[test]
fn missing_reversed_or_duplicate_markers_stop_the_write() {
    for readme in [
        "".into(),
        BEGIN.into(),
        END.into(),
        format!("{END}{BEGIN}"),
        format!("{BEGIN}{BEGIN}{END}"),
        format!("{BEGIN}{END}{END}"),
    ] {
        assert!(replace(&readme, "new").is_err(), "{readme}");
    }
    assert!(replace(&format!("{BEGIN}{END}"), BEGIN).is_err());
}

#[test]
fn no_unchecked_row_reaches_the_readme() {
    for (before, after) in [
        (
            "Read a value. |",
            "Read a value. |\n| void rcl_removed() | Removed. |",
        ),
        (
            "Read a value. |",
            "Read a value. |\nvoid rcl_removed() | Removed.",
        ),
        (
            "Display the text. |",
            "Display the text. |\n| rcl_op_removed | old | | | Removed. |",
        ),
        ("`text` | | Display", "`text`, extra | | Display"),
        ("`i32 rcl_read(ptr frame)`", "i32 rcl_read(ptr frame)"),
    ] {
        let doc = REFERENCE.replace(before, after);
        assert!(contract(&pack(), &doc).is_err(), "{after}");
    }
}

#[test]
fn the_kind_row_matches_both_values_in_the_pack() {
    for change in ["| 2 | 1 |", "| 0 | 2 |", "| 1 | 0 |", "| 0 |"] {
        let doc = REFERENCE.replace("| 0 | 1 |", change);
        assert!(contract(&pack(), &doc).is_err(), "{change}");
    }
    let doc = REFERENCE.replace("| `value` | `invocation` |", "| `value` | `group` |");
    assert!(
        contract(&pack(), &doc).is_err(),
        "a column names another kind"
    );
    let doc = REFERENCE.replace("| 0 | `kind` | | 0 | 1 |", "| 0 | `kind` |");
    assert!(contract(&pack(), &doc).is_err(), "a row without the kinds");
    let mut abi = pack();
    abi["kinds"]["value"] = json!(2);
    assert!(contract(&abi, REFERENCE).is_err());
}
