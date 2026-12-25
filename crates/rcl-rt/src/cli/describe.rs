//! The object of `--describe` (tool.md, section "Description"): what `--help`
//! says, as data for another program.

use super::{Origin, Parameter, TOOL_OPTIONS, inventory, on_command_line};
use crate::event::json::Object;
use crate::event::record::Sources;

/// The version of the format of the object.
const VERSION: u32 = 1;

/// The version of the language that this runtime runs.
const LANGUAGE: u32 = 1;

/// What a program knows about itself.
#[derive(Clone, Copy, Debug)]
pub struct About<'a> {
    /// The name of the program, for its messages.
    pub program: &'a str,
    /// The parameters that the command line binds.
    pub params: &'a [Parameter],
    /// The tags, each once, in ascending order of the bytes.
    pub tags: &'a [String],
    /// The files that the program was built from.
    pub sources: &'a Sources,
}

/// The object, with a line break. `has` says which of the options that the
/// parameters allow there are.
pub(super) fn describe(about: &About<'_>, has: &dyn Fn(&str) -> bool) -> String {
    let (secrets, params): (Vec<&Parameter>, Vec<&Parameter>) = about
        .params
        .iter()
        .filter(|p| p.named())
        .partition(|p| p.secret);
    let mut o = Object::new();
    o.raw("version", &VERSION.to_string());
    o.raw("program", &about.sources.object());
    o.raw("language", &LANGUAGE.to_string());
    o.str("target", &target());
    o.raw("params", &list(params.into_iter().map(parameter)));
    let secret = |p: &Parameter| {
        let mut o = Object::new();
        o.str("name", &p.name);
        o.str("type", &p.display_type);
        documented(o, p).end()
    };
    o.raw("secrets", &list(secrets.into_iter().map(secret)));
    o.strs("tags", about.tags);
    let mut options: Vec<String> = options(about.params)
        .filter(|option| has(option))
        .map(|option| format!("--{option}"))
        .collect();
    options.sort_unstable();
    o.strs("options", &options);
    o.end() + "\n"
}

/// The text of a list of objects.
fn list(objects: impl Iterator<Item = String>) -> String {
    let objects: Vec<String> = objects.collect();
    format!("[{}]", objects.join(","))
}

fn parameter(p: &Parameter) -> String {
    let given = on_command_line(&p.ty);
    let mut o = Object::new();
    o.str("name", &p.name);
    if inventory::binds(&p.ty) {
        o.str("option", "--inventory");
    } else if given {
        o.str("option", &format!("--{}", p.option));
    }
    o.raw("positional", &(p.primary && given).to_string());
    o.str("type", &p.display_type);
    o.raw("required", &p.required().to_string());
    if let Some(default) = &p.default {
        o.str("defaultSource", default);
    }
    documented(o, p).end()
}

fn documented(mut o: Object, p: &Parameter) -> Object {
    if let Some(doc) = &p.doc {
        o.str("doc", doc);
    }
    o
}

/// The options of [`TOOL_OPTIONS`] that a program with these parameters has:
/// those that its help lists.
fn options(params: &[Parameter]) -> impl Iterator<Item = &'static str> {
    let secrets = params.iter().any(|p| p.named() && p.secret);
    let hosts = params.iter().any(|p| p.named() && inventory::binds(&p.ty));
    let limits = params.iter().any(|p| matches!(p.origin, Origin::Forks));
    TOOL_OPTIONS
        .into_iter()
        .filter(move |option| match *option {
            "secret-env" | "secret-file" | "secret-fd" | "secrets-fd" => secrets,
            "inventory" | "limit" => hosts,
            "forks" | "max-failures" => limits,
            _ => true,
        })
}

/// The build target of this program (language.md, section 40.3).
fn target() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        arch => arch,
    };
    format!("{os}/{arch}")
}
