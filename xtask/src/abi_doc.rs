//! Generate docs/abi-reference.md from a fresh pack. The signatures, operation
//! layouts and table offsets must agree with docs/abi.md before the page can
//! use its parameter names and descriptions.

#[cfg(test)]
mod tests;

use std::fs;

use serde_json::Value;

use crate::pack::{self, Function, Target};
use crate::{Result, host_target, root};

const BEGIN: &str = "<!-- BEGIN GENERATED ABI -->";
const END: &str = "<!-- END GENERATED ABI -->";
/// The generated page. Its links are relative to `docs/`.
const PAGE: &str = "docs/abi-reference.md";

/// Build a new host pack so the command never uses a stale manifest.
pub fn generate(check: bool) -> Result<()> {
    let dir = pack::build(Target::find(&host_target()?)?, pack::Variant::Normal)?;
    let path = dir.join("abi.json");
    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let abi = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    update(&abi, check)
}

/// The pack tests call this in check mode for each target.
pub fn update(abi: &Value, check: bool) -> Result<()> {
    let source = root().join("docs/abi.md");
    let doc = fs::read_to_string(&source).map_err(|e| format!("{}: {e}", source.display()))?;
    let path = root().join(PAGE);
    let old = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let new = replace(&old, &contract(abi, &doc)?)?;
    if old == new {
        println!("ok   {PAGE} matches the pack and docs/abi.md");
        return Ok(());
    }
    if check {
        return Err(format!("{PAGE} is outdated. Run `cargo xtask abi-doc`."));
    }
    fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("updated {PAGE}");
    Ok(())
}

fn replace(page: &str, body: &str) -> Result<String> {
    let error = "docs/abi-reference.md needs exactly one ordered pair of ABI markers";
    if page.matches(BEGIN).count() != 1
        || page.matches(END).count() != 1
        || body.contains(BEGIN)
        || body.contains(END)
    {
        return Err(error.into());
    }
    let (before, tail) = page.split_once(BEGIN).ok_or(error)?;
    let (_, after) = tail.split_once(END).ok_or(error)?;
    Ok(format!(
        "{before}{BEGIN}\n\n{}\n\n{END}{after}",
        body.trim()
    ))
}

fn contract(abi: &Value, doc: &str) -> Result<String> {
    compare(abi, doc)?;
    let version = abi["abi"].as_u64().ok_or("abi.json has no ABI number")?;
    let fns = abi["functions"]
        .as_array()
        .ok_or("abi.json has no functions")?;
    let ops = abi["operations"]
        .as_array()
        .ok_or("abi.json has no operations")?;
    let session_types = abi["sessions"]
        .as_array()
        .ok_or("abi.json has no sessions")?;
    let layouts = abi["tables"].as_array().ok_or("abi.json has no tables")?;
    let marker = format!("rcl_abi_{version}");
    if !fns.iter().any(|f| f["name"] == marker) {
        return Err(format!("abi.json does not export {marker}"));
    }

    // Only copy the checked tables. Their named parameters, groups and
    // explanations supply the information that the bitcode cannot express.
    let groups = section(doc, "Exported functions")?
        .strip_prefix("Exported functions\n")
        .unwrap_or_default()
        .trim();
    if !groups.starts_with("### ") {
        return Err("docs/abi.md must group exported functions under headings".into());
    }
    let (_, operations) = section(doc, "Symbols of operations")?
        .split_once("\n| Symbol |")
        .ok_or("docs/abi.md has no operation table")?;
    let (_, sessions) = section(doc, SESSIONS)?
        .split_once("\n| Symbol |")
        .ok_or("docs/abi.md has no table of session types")?;
    let (_, results) = section(doc, RESULTS)?
        .split_once("\n| Name |")
        .ok_or("docs/abi.md has no table of results without an operation")?;
    let frames = section(doc, "Frames")?
        .strip_prefix("Frames\n")
        .unwrap_or_default()
        .trim();
    let mut out = format!(
        "## ABI {version}\n\n{} functions, {} operation symbols, {} session type symbols and {} tables. \
         All functions use C linkage. `ptr` denotes a pointer. A value occupies 16 bytes. \
         Initialize output slots to Missing (all zeroes) and release them with `rcl_v_drop`. \
         See the [calling convention](abi.md#rules) for ownership and error handling.\n\n\
         {groups}\n\n### Operations\n\n\
         Pass the address of the operation symbol in a step. Each result starts with {}. \
         Operation-specific fields follow in the order shown.\n\n| Symbol |{}\n\n\
         ### Session types\n\n\
         Pass the address of the session type symbol in a session row. \
         The setting under Via is the `via` field of the row, not an argument.\n\n| Symbol |{}\n\n\
         ### Results without an operation\n\n\
         These results start with the common fields. `abi.json` gives them under `results`.\n\n\
         | Name |{}\n\n\
         ### Tables\n\n\
         Each field takes one pointer-sized word. The first word has index 0. \
         A `?` marks an optional word that can be zero. \
         See [field definitions](abi.md#tables) for their types and meanings.\n\n\
         | Table | Purpose | Fields in word order |\n|---|---|---|\n",
        fns.len(),
        ops.len(),
        session_types.len(),
        layouts.len(),
        names(&LEADING_FIELDS),
        operations.trim_end(),
        sessions.trim_end(),
        results.trim_end()
    );
    let descriptions = section(doc, "Tables")?;
    for table in layouts {
        let name = table["name"].as_str().ok_or("missing table name")?;
        let description = descriptions
            .split_once(&format!("\n### `{name}`\n\n"))
            .and_then(|(_, part)| part.split_once("\n\n"))
            .map(|(text, _)| text.trim())
            .filter(|s| !s.is_empty() && !s.contains(['|', '\n']))
            .ok_or_else(|| format!("docs/abi.md needs a one-line description for {name}"))?;
        let fields = table["fields"]
            .as_array()
            .ok_or("missing table fields")?
            .iter()
            .map(|f| {
                let key = f["name"].as_str().ok_or("missing field name")?;
                let suffix = if f["optional"] == true { "?" } else { "" };
                Ok(format!("`{key}{suffix}`"))
            })
            .collect::<Result<Vec<_>>>()?;
        out.push_str(&format!(
            "| `{name}` | {description} | {} |\n",
            fields.join(", ")
        ));
    }
    for (field, title, place) in [
        ("kinds", "Step kinds", "rcl_step.kind"),
        ("properties", "Property keys", "rcl_prop.key"),
        ("type_kinds", "Type kinds", "rcl_type.kind"),
        ("param_origins", "Parameter origins", "rcl_param.origin"),
        ("session_kinds", "Session kinds", "rcl_session.kind"),
    ] {
        let kinds = abi[field]
            .as_object()
            .filter(|map| !map.is_empty())
            .ok_or_else(|| format!("abi.json has no {field}"))?;
        let mut seen = std::collections::BTreeSet::new();
        let mut labels = Vec::new();
        for (name, value) in kinds {
            let code = value
                .as_u64()
                .ok_or_else(|| format!("invalid {field}.{name}"))?;
            if !seen.insert(code) {
                return Err(format!("duplicate number {code} in {field}"));
            }
            labels.push(format!("`{name} = {code}`"));
        }
        out.push_str(&format!(
            "\n{title} in `{place}` are {}.\n",
            labels.join(", ")
        ));
    }
    out.push_str(&format!("\n### Frames\n\n{frames}\n"));
    Ok(out)
}

/// The section of docs/abi.md with the results that belong to no
/// operation.
const RESULTS: &str = "Results without an operation";

/// The section of docs/abi.md with the session types.
const SESSIONS: &str = "Symbols of session types";

fn names(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Compares `abi.json` with docs/abi.md: the functions of "Exported
/// functions" with their types, the operations of "Symbols of operations"
/// with their arguments and result fields, the session types of "Symbols
/// of session types" with their settings, and the fields of the tables in
/// their order with their marks. Nothing else may be in either.
fn compare(abi: &Value, doc: &str) -> Result<()> {
    let mut errors = Vec::new();
    let mut check = |what: &str, mut got: Vec<String>, mut want: Vec<String>, sort: bool| {
        if sort {
            got.sort();
            want.sort();
        }
        if got != want {
            let missing: Vec<_> = want.iter().filter(|w| !got.contains(w)).collect();
            let extra: Vec<_> = got.iter().filter(|g| !want.contains(g)).collect();
            errors.push(format!(
                "the {what} of abi.json and docs/abi.md differ\nonly in docs/abi.md: {missing:#?}\nonly in abi.json: {extra:#?}"
            ));
        }
    };
    check(
        "functions",
        functions(abi),
        documented_functions(doc)?,
        true,
    );
    check(
        "operations",
        operations(abi)?,
        documented_operations(doc)?,
        true,
    );
    check(
        "session types",
        sessions(abi)?,
        documented_sessions(doc)?,
        true,
    );
    check(
        "tables",
        tables(abi),
        documented_tables(doc, &abi["kinds"])?,
        false,
    );
    check("results", results(abi)?, documented_results(doc)?, true);
    check(
        "slots of the frame of a step",
        step_frame(abi)?,
        documented_step_frame(doc)?,
        true,
    );
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// The strings of a JSON array.
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn signature(f: &Function) -> String {
    format!("{} {}({})", f.result, f.name, f.params.join(", "))
}

/// The functions of `abi.json`, as `i32 rcl_run(i32, ptr, ptr)`.
fn functions(abi: &Value) -> Vec<String> {
    let empty = Vec::new();
    abi["functions"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|f| {
            signature(&Function {
                name: f["name"].as_str().unwrap_or_default().to_owned(),
                result: f["result"].as_str().unwrap_or_default().to_owned(),
                params: strings(&f["params"]),
            })
        })
        .collect()
}

/// The operations of `abi.json`, as `rcl_op_exec core/exec (cmd, ...) ->
/// stdout, ...`. The result fields are those after the common fields and
/// `output`, which every result has (docs/abi.md).
fn operations(abi: &Value) -> Result<Vec<String>> {
    let empty = Vec::new();
    let mut out = Vec::new();
    for op in abi["operations"].as_array().unwrap_or(&empty) {
        let symbol = op["symbol"].as_str().unwrap_or_default();
        if let Some(object) = op.as_object() {
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            if keys != ["args", "name", "result", "symbol"] {
                return Err(format!(
                    "abi.json: {symbol} has the keys {keys:?}, not args, name, result and symbol"
                ));
            }
        }
        let result = strings(&op["result"]);
        let head = result.len().min(LEADING_FIELDS.len());
        if result[..head] != LEADING_FIELDS {
            return Err(format!(
                "abi.json: the result of {symbol} does not start with {LEADING_FIELDS:?}: {result:?}"
            ));
        }
        out.push(operation(
            symbol,
            op["name"].as_str().unwrap_or_default(),
            &strings(&op["args"]),
            &result[head..],
        ));
    }
    Ok(out)
}

/// The session types of `abi.json`, as `rcl_session_sudo core/sudo (via,
/// user, ...) via via`, with `-` for a type without such a setting.
fn sessions(abi: &Value) -> Result<Vec<String>> {
    let list = abi["sessions"]
        .as_array()
        .ok_or("abi.json has no sessions")?;
    let mut out = Vec::new();
    for ty in list {
        let symbol = ty["symbol"].as_str().unwrap_or_default();
        if let Some(object) = ty.as_object() {
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            if keys != ["name", "settings", "symbol", "via"] {
                return Err(format!(
                    "abi.json: {symbol} has the keys {keys:?}, not name, settings, symbol and via"
                ));
            }
        }
        out.push(session(
            symbol,
            ty["name"].as_str().unwrap_or_default(),
            &strings(&ty["settings"]),
            ty["via"].as_str(),
        ));
    }
    Ok(out)
}

fn session(symbol: &str, name: &str, settings: &[String], via: Option<&str>) -> String {
    format!(
        "{symbol} {name} ({}) via {}",
        settings.join(", "),
        via.unwrap_or("-")
    )
}

/// The results of `abi.json` that belong to no operation, as `repeated ->
/// items, iterations`: the fields after the common ones.
fn results(abi: &Value) -> Result<Vec<String>> {
    let map = abi["results"]
        .as_object()
        .ok_or("abi.json has no results")?;
    let common = &LEADING_FIELDS[..LEADING_FIELDS.len() - 1];
    let mut out = Vec::new();
    for (name, fields) in map {
        let fields = strings(fields);
        let head = fields.len().min(common.len());
        if fields[..head] != *common {
            return Err(format!(
                "abi.json: the result {name} does not start with {common:?}: {fields:?}"
            ));
        }
        out.push(format!("{name} -> {}", fields[head..].join(", ")));
    }
    Ok(out)
}

/// The slots of the frame of a step of `abi.json`, as `result 2`.
fn step_frame(abi: &Value) -> Result<Vec<String>> {
    let map = abi["step_frame"]
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or("abi.json has no step_frame")?;
    map.iter()
        .map(|(name, slot)| {
            let slot = slot
                .as_u64()
                .ok_or_else(|| format!("abi.json: invalid step_frame.{name}"))?;
            Ok(format!("{name} {slot}"))
        })
        .collect()
}

/// The fields with which every result starts: the common fields as
/// docs/abi.md names them, then `output`.
const LEADING_FIELDS: [&str; 10] = [
    "status",
    "outcome",
    "succeeded",
    "failed",
    "skipped",
    "changed",
    "attempts",
    "duration",
    "error",
    "output",
];

fn operation(symbol: &str, name: &str, args: &[String], fields: &[String]) -> String {
    format!(
        "{symbol} {name} ({}) -> {}",
        args.join(", "),
        fields.join(", ")
    )
}

/// The fields of the tables of `abi.json` in their order, as
/// `rcl_step 1 op optional`.
fn tables(abi: &Value) -> Vec<String> {
    let empty = Vec::new();
    let mut out = Vec::new();
    for table in abi["tables"].as_array().unwrap_or(&empty) {
        let name = table["name"].as_str().unwrap_or_default();
        for (i, f) in table["fields"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .enumerate()
        {
            let mark = if f["optional"] == true {
                "optional"
            } else {
                "required"
            };
            out.push(format!(
                "{name} {i} {} {mark}",
                f["name"].as_str().unwrap_or_default()
            ));
        }
    }
    out
}

/// The section `## <title>` of docs/abi.md.
fn section<'a>(doc: &'a str, title: &str) -> Result<&'a str> {
    doc.split("\n## ")
        .find(|s| s.lines().next() == Some(title))
        .ok_or_else(|| format!("docs/abi.md has no section {title}"))
}

/// The cells of a row of a Markdown table, or nothing for another line.
fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

/// The texts between backticks.
fn ticks(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn inline(text: &str) -> Result<&str> {
    text.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .filter(|s| !s.is_empty() && !s.contains('`'))
        .ok_or_else(|| format!("docs/abi.md: expected a code span in {text:?}"))
}

fn field_names(text: &str) -> Result<Vec<String>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',')
        .map(|s| inline(s.trim()).map(str::to_owned))
        .collect()
}

/// The functions of the table "Exported functions" of docs/abi.md, such as
/// `i32 rcl_run(i32 argc, ptr argv, ptr program)`, with the parameter names
/// left out.
fn documented_functions(doc: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for line in section(doc, "Exported functions")?.lines().skip(1) {
        if line.is_empty()
            || line.starts_with("### ")
            || matches!(line, "| Function | Meaning |" | "|---|---|")
        {
            continue;
        }
        let row =
            cells(line).ok_or_else(|| format!("docs/abi.md: invalid function row {line:?}"))?;
        let [signature_cell, meaning] = row[..] else {
            return Err(format!(
                "docs/abi.md: expected a function and its meaning in {line:?}"
            ));
        };
        if meaning.is_empty() {
            return Err(format!(
                "docs/abi.md: missing description for {signature_cell}"
            ));
        }
        let text = inline(signature_cell)?;
        let (head, params) = text
            .split_once('(')
            .ok_or_else(|| format!("docs/abi.md: {text:?} is not a signature"))?;
        let (result, name) = head
            .split_once(' ')
            .ok_or_else(|| format!("docs/abi.md: {text:?} is not a signature"))?;
        let params = params
            .strip_suffix(')')
            .ok_or_else(|| format!("docs/abi.md: invalid signature {text:?}"))?;
        let params = if params.is_empty() {
            Vec::new()
        } else {
            params
                .split(',')
                .map(|param| {
                    let mut words = param.split_whitespace();
                    match (words.next(), words.next(), words.next()) {
                        (Some(ty), Some(_), None) => Ok(ty.to_owned()),
                        _ => Err(format!(
                            "docs/abi.md: expected a type and name in {param:?}"
                        )),
                    }
                })
                .collect::<Result<_>>()?
        };
        out.push(signature(&Function {
            name: name.to_owned(),
            result: result.to_owned(),
            params,
        }));
    }
    Ok(out)
}

/// The operations of the table of "Symbols of operations" of docs/abi.md,
/// and a check of its sentence about the common fields and `output`.
fn documented_operations(doc: &str) -> Result<Vec<String>> {
    let text = section(doc, "Symbols of operations")?;
    let common = text
        .split("\n\n")
        .find(|p| p.contains("common"))
        .map(ticks)
        .unwrap_or_default();
    if common[..common.len().min(LEADING_FIELDS.len())] != LEADING_FIELDS {
        return Err(format!(
            "docs/abi.md: a result does not start with {LEADING_FIELDS:?}: {common:?}"
        ));
    }
    let mut out = Vec::new();
    let (_, rows) = text.split_once("\n| Symbol | Operation | Arguments | Extra result fields | Meaning |\n|---|---|---|---|---|\n")
        .ok_or("docs/abi.md: missing operation table header")?;
    for line in rows.trim_end().lines() {
        let row =
            cells(line).ok_or_else(|| format!("docs/abi.md: invalid operation row {line:?}"))?;
        let [symbol, name, args, fields, meaning] = row[..] else {
            return Err(format!("docs/abi.md: expected five cells in {line:?}"));
        };
        if meaning.is_empty() {
            return Err(format!("docs/abi.md: missing description for {symbol}"));
        }
        out.push(operation(
            inline(symbol)?,
            inline(name)?,
            &field_names(args)?,
            &field_names(fields)?,
        ));
    }
    Ok(out)
}

/// The session types of the table of "Symbols of session types" of
/// docs/abi.md, as [`sessions`] writes them.
fn documented_sessions(doc: &str) -> Result<Vec<String>> {
    let (_, rows) = section(doc, SESSIONS)?
        .split_once(
            "\n| Symbol | Session type | Settings | Via | Meaning |\n|---|---|---|---|---|\n",
        )
        .ok_or("docs/abi.md: missing the header of the table of session types")?;
    let mut out = Vec::new();
    for line in rows.lines().take_while(|l| l.starts_with('|')) {
        let row =
            cells(line).ok_or_else(|| format!("docs/abi.md: invalid session type row {line:?}"))?;
        let [symbol, name, settings, via, meaning] = row[..] else {
            return Err(format!("docs/abi.md: expected five cells in {line:?}"));
        };
        if meaning.is_empty() {
            return Err(format!("docs/abi.md: missing description for {symbol}"));
        }
        let via = if via.is_empty() {
            None
        } else {
            Some(inline(via)?)
        };
        out.push(session(
            inline(symbol)?,
            inline(name)?,
            &field_names(settings)?,
            via,
        ));
    }
    Ok(out)
}

/// The rows of the table of the section "Results without an operation" of
/// docs/abi.md, as [`results`] writes them.
fn documented_results(doc: &str) -> Result<Vec<String>> {
    let (_, rows) = section(doc, RESULTS)?
        .split_once("\n| Name | Extra result fields | Meaning |\n|---|---|---|\n")
        .ok_or("docs/abi.md: missing the header of the table of results")?;
    let mut out = Vec::new();
    for line in rows.lines().take_while(|l| l.starts_with('|')) {
        let row = cells(line).ok_or_else(|| format!("docs/abi.md: invalid result row {line:?}"))?;
        let [name, fields, meaning] = row[..] else {
            return Err(format!("docs/abi.md: expected three cells in {line:?}"));
        };
        if meaning.is_empty() {
            return Err(format!("docs/abi.md: missing description for {name}"));
        }
        out.push(format!(
            "{} -> {}",
            inline(name)?,
            field_names(fields)?.join(", ")
        ));
    }
    Ok(out)
}

/// The rows of the table of slots in the section "Frames" of docs/abi.md,
/// as [`step_frame`] writes them.
fn documented_step_frame(doc: &str) -> Result<Vec<String>> {
    let (_, rows) = section(doc, "Frames")?
        .split_once("\n| Slot | Name | Holds |\n|---|---|---|\n")
        .ok_or("docs/abi.md: missing the header of the table of slots")?;
    let mut out = Vec::new();
    for line in rows.lines().take_while(|l| l.starts_with('|')) {
        let row = cells(line).ok_or_else(|| format!("docs/abi.md: invalid slot row {line:?}"))?;
        let [slot, name, holds] = row[..] else {
            return Err(format!("docs/abi.md: expected three cells in {line:?}"));
        };
        if holds.is_empty() {
            return Err(format!("docs/abi.md: missing description for {name}"));
        }
        let slot: u64 = slot
            .parse()
            .map_err(|_| format!("docs/abi.md: {slot:?} is not a slot"))?;
        out.push(format!("{} {slot}", inline(name)?));
    }
    Ok(out)
}

/// The fields of the tables of the section "Tables" of docs/abi.md: under
/// each heading such as ``### `rcl_step` ``, the rows that start with the
/// number of a word.
fn documented_tables(doc: &str, kinds: &Value) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for part in section(doc, "Tables")?.split("\n### ").skip(1) {
        let name = ticks(part.lines().next().unwrap_or_default()).concat();
        // The columns after `Optional`: in `rcl_step`, one for each kind.
        let mut columns = Vec::new();
        for line in part.lines() {
            let Some(row) = cells(line) else { continue };
            if row[0] == "Word" {
                columns = row.iter().skip(3).map(|c| ticks(c).concat()).collect();
            }
            let Ok(word) = row[0].parse::<usize>() else {
                continue;
            };
            let field = inline(row.get(1).copied().unwrap_or_default())?;
            if name == "rcl_step" && field == "kind" {
                check_kinds(&columns, row.get(3..).unwrap_or_default(), kinds)?;
            }
            let mark = match row.get(2).copied().unwrap_or_default() {
                "yes" => "optional",
                "" => "required",
                other => {
                    return Err(format!(
                        "docs/abi.md: {name}.{field} is optional {other:?}, not yes or empty"
                    ));
                }
            };
            out.push(format!("{name} {word} {field} {mark}"));
        }
    }
    Ok(out)
}

/// Checks the row `kind` of `rcl_step` in docs/abi.md: a column for each
/// kind of `abi.json`, named by the kind, with its number.
fn check_kinds(columns: &[String], cells: &[&str], kinds: &Value) -> Result<()> {
    let map = kinds.as_object().ok_or("abi.json has no kinds")?;
    let mut named: Vec<&str> = columns.iter().map(String::as_str).collect();
    named.sort_unstable();
    let mut want: Vec<&str> = map.keys().map(String::as_str).collect();
    want.sort_unstable();
    if named != want || cells.len() != columns.len() {
        return Err(format!(
            "docs/abi.md: rcl_step has the kind columns {columns:?}, abi.json gives {want:?}"
        ));
    }
    for (key, text) in columns.iter().zip(cells) {
        if kinds[key].as_u64().is_none_or(|n| n.to_string() != *text) {
            return Err(format!(
                "docs/abi.md: rcl_step.kind for {key} is {text}, abi.json gives {}",
                kinds[key]
            ));
        }
    }
    Ok(())
}
