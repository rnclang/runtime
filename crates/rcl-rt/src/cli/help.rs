//! The text of `--help` (tool.md, section "Help").
//!
//! It prints what the declarations say, and nothing that the author did not
//! write: for every parameter its option, its type, whether it is required,
//! its default as the source writes it, and its documentation comment. The
//! primary parameter is marked as the positional argument.

use std::fmt::Write;

use super::{Parameter, base, element, on_command_line};
use crate::value::Type;

/// The help text of a program with the parameters `params`.
pub fn help(program: &str, params: &[Parameter]) -> String {
    let mut out = String::new();
    let primary = params.iter().find(|p| p.primary);
    let _ = write!(out, "Usage: {program} [options]");
    if let Some(p) = primary.filter(|p| on_command_line(&p.ty)) {
        let dots = if element(&p.ty).is_some() { "..." } else { "" };
        let name = format!("<{}>{dots}", p.option);
        if p.required() {
            let _ = write!(out, " [--] {name}");
        } else {
            let _ = write!(out, " [[--] {name}]");
        }
    }
    out.push('\n');

    if !params.is_empty() {
        out.push_str("\nParameters:\n");
    }
    for p in params {
        let value = if matches!(base(&p.ty), Type::Bool) {
            String::new()
        } else {
            format!(" <{}>", p.display_type)
        };
        let _ = write!(out, "  --{}{value}", p.option);
        let mut notes = Vec::new();
        if p.primary && on_command_line(&p.ty) {
            notes.push("positional".to_owned());
        }
        match &p.default {
            None => notes.push("required".to_owned()),
            Some(d) => notes.push(format!("default: {d}")),
        }
        if !on_command_line(&p.ty) {
            notes.push("argument file only".to_owned());
        } else {
            match base(&p.ty) {
                Type::List(_) => notes.push("repeat for each element".to_owned()),
                Type::Map(_) => notes.push("repeat for each key=value entry".to_owned()),
                _ => {}
            }
        }
        let _ = writeln!(out, "  ({})", notes.join(", "));
        if let Some(doc) = &p.doc {
            for line in doc.lines() {
                let _ = writeln!(out, "      {line}");
            }
        }
    }

    out.push_str("\nOptions:\n");
    out.push_str("  --args-file <path>  Read arguments from a YAML file, or JSON if the name ends in .json\n");
    out.push_str("  --events <format>   Report the run as text, or as JSON lines with json\n");
    out.push_str("  -h, --help          Print this help\n");
    out.push_str("  --run-handlers      Make every handler of the run count as notified\n");
    out.push_str("  --verbose           Show the output of processes\n");
    out.push_str("  --version           Print the program name and runtime version\n");
    out
}
