//! The text of `--help` (tool.md, section "Help").
//!
//! It prints what the declarations say, and nothing that the author did not
//! write: for every parameter its option, its type, whether it is required,
//! its default as the source writes it, and its documentation comment. The
//! primary parameter is marked as the positional argument. The secrets
//! are listed with their types and documentation comments, without a
//! value and without a length (secrets.md, section 7). A parameter of the
//! type `Inventory` stands under `--inventory`, which binds it.

use std::fmt::Write;

use super::{Origin, Parameter, base, element, inventory, on_command_line};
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

    let limits = params.iter().any(|p| matches!(p.origin, Origin::Forks));
    let (secrets, params): (Vec<&Parameter>, Vec<&Parameter>) =
        params.iter().filter(|p| p.named()).partition(|p| p.secret);
    if !params.is_empty() {
        out.push_str("\nParameters:\n");
    }
    let hosts = params.iter().any(|p| inventory::binds(&p.ty));
    for p in params {
        if inventory::binds(&p.ty) {
            let note = match &p.default {
                None => "required".to_owned(),
                Some(d) => format!("default: {d}"),
            };
            let _ = writeln!(out, "  --inventory <path>  ({note})");
            describe(&mut out, p);
            continue;
        }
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
            None if matches!(p.origin, Origin::Host) => {
                notes.push("required here or in vars of each host".to_owned());
            }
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
        describe(&mut out, p);
    }

    if !secrets.is_empty() {
        out.push_str("\nSecrets:\n");
    }
    for p in &secrets {
        let _ = writeln!(out, "  {} <{}>", p.name, p.display_type);
        describe(&mut out, p);
    }

    out.push_str("\nOptions:\n");
    out.push_str("  --args-file <path>  Read arguments from a YAML file, or JSON if the name ends in .json\n");
    out.push_str(
        "  --describe          Print the parameters, the secrets, the tags and the options\n",
    );
    out.push_str("                      as JSON and run nothing\n");
    out.push_str("  --dry-run           Go through the scenario and change nothing\n");
    out.push_str("  --events <format>   Report the run as text, or as JSON lines with json\n");
    out.push_str(
        "  --exit-code         With --dry-run: end with 4 for a difference, 5 for other work left\n",
    );
    if limits {
        out.push_str("  --forks <n>         How many hosts work at the same time\n");
    }
    out.push_str("  -h, --help          Print this help\n");
    out.push_str("  --history <path>    Write the record of the run into this directory\n");
    if hosts {
        out.push_str(
            "  --limit <list>      Select hosts of the inventory by the names of hosts and\n",
        );
        out.push_str(
            "                      groups, separated by commas; !name leaves a name out\n",
        );
    }
    out.push_str("  --list-tags         Print the tags of the scenario and run nothing\n");
    if limits {
        out.push_str("  --max-failures <n>  After how many failed hosts no new host starts\n");
    }
    out.push_str("  --no-history        Write no record of the run\n");
    out.push_str("  --otlp              Send the run to the collector of OpenTelemetry that the\n");
    out.push_str("                      variables OTEL_EXPORTER_OTLP_... name\n");
    out.push_str(
        "  --progress <form>   Report the run as for a terminal, or as lines; auto looks at\n",
    );
    out.push_str("                      standard error\n");
    out.push_str("  --reconnect-timeout <time>\n");
    out.push_str(
        "                      How long to wait for a machine whose connection was lost,\n",
    );
    out.push_str("                      such as 15m\n");
    out.push_str("  --run-handlers <list>\n");
    out.push_str(
        "                      Run these handlers although nothing notified them: names\n",
    );
    out.push_str("                      and positions with commas between them, or all\n");
    out.push_str("  --run-label <key>=<value>\n");
    out.push_str("                      Put a value of the caller into the record of the run\n");
    if !secrets.is_empty() {
        out.push_str("  --secret-env <name>=<variable>\n");
        out.push_str(
            "                      Take the secret from an environment variable, which the\n",
        );
        out.push_str("                      processes of the program do not get\n");
        out.push_str("  --secret-fd <name>=<n>\n");
        out.push_str("                      Read the secret from the open file descriptor n\n");
        out.push_str("  --secret-file <name>=<path>\n");
        out.push_str("                      Read the secret from a file\n");
        out.push_str(
            "  --secrets-fd <n>    Read a JSON object with the values of secrets from the open\n",
        );
        out.push_str("                      file descriptor n\n");
    }
    out.push_str("  --skip-tags <list>  Leave out the steps with one of these tags\n");
    out.push_str(
        "  --tags <list>       Perform only the steps with one of these tags, separated by\n",
    );
    out.push_str("                      commas, and the steps with the tag always\n");
    out.push_str(
        "  --verbose           Show the output of processes, and in the report of a dry\n",
    );
    out.push_str("                      run every element of a long list\n");
    out.push_str("  --version           Print the program name and runtime version\n");
    out
}

/// The documentation comment of a parameter, under its line.
fn describe(out: &mut String, p: &Parameter) {
    for line in p.doc.iter().flat_map(|doc| doc.lines()) {
        let _ = writeln!(out, "      {line}");
    }
}
