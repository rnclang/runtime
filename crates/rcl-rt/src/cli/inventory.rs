//! The hosts of a run (inventory.md, sections 2 to 4): `--inventory` names a
//! file of hosts, `--limit` selects some of them, and a parameter of the
//! type `Inventory` gets them.
//!
//! The file is YAML, or JSON if its name ends in `.json`. It is decoded as
//! strictly as the language: a number where a string is expected is an
//! error. Every error of the file is reported with its place, as
//! `file:line:column`, and nothing runs.
//!
//! `runcil` converts an inventory of Ansible (section 8) and gives the program
//! the result with `--runcil:inventory`. The places are then those in the files
//! of Ansible.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::ArgError;
use crate::diag::Code;
use crate::event::Position;
use crate::func::document::{Located, Node, Place, Resolved, resolve, to_value};
use crate::func::{json, yaml};
use crate::value::{Type, Value};

/// The type `Inventory` of the prelude, by its name in a plan.
const INVENTORY: &str = "core/Inventory";

/// The type `Host` of the prelude.
pub(super) const HOST: &str = "core/Host";

/// Whether `--inventory` and `--limit` bind a parameter of the type `ty`.
pub(super) fn binds(ty: &Type) -> bool {
    matches!(ty, Type::Record(record, _) if record.name() == INVENTORY)
}

/// The selected hosts with their places in the file, for a run through the
/// wrapper (inventory.md, section 7.2).
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    /// The hosts in ascending order of their names.
    pub hosts: Vec<Selected>,
    /// The plays of a playbook with more than one, in their order. Empty for
    /// one scenario, which runs on every host.
    pub plays: Vec<Play>,
}

/// A play of a playbook.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Play {
    /// The names of its hosts.
    pub hosts: BTreeSet<String>,
    /// The names of its parameters.
    pub params: BTreeSet<String>,
}

/// A selected host.
#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    /// Its name.
    pub name: String,
    /// The place of the name under `hosts`.
    pub at: Position,
    /// The entries of `vars`, of the host and of its groups.
    pub vars: Vec<Var>,
}

/// An entry of `vars`.
#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    /// The name of the entry.
    pub name: String,
    /// Its value.
    pub value: Value,
    /// The place of the value.
    pub at: Position,
    /// The group that gives it. `None` for an entry of the host itself.
    pub group: Option<String>,
}

/// An inventory of Ansible after its conversion by `runcil`: one JSON object
/// with these members (architecture.md, section 3.3).
struct Converted {
    /// The path that `--inventory` of `runcil` names.
    path: String,
    /// An inventory file.
    text: String,
    /// Where the lines of `text` come from, in their order: `[line, file, at]`
    /// is the line `at` of `file`, for the lines from `line` up to that of the
    /// next element. Empty if `text` is the file at `path` itself.
    places: Vec<(u32, Position)>,
    /// The hosts that the plays select.
    hosts: BTreeSet<String>,
    /// The hosts of the plays on this machine that `text` can leave out.
    local: Vec<String>,
    /// See [`Selection::plays`].
    plays: Vec<Play>,
}

impl Converted {
    /// `None` for a text of another layout.
    fn parse(text: &str) -> Option<Converted> {
        type Members<'a> = BTreeMap<&'a str, Located<'a>>;
        fn string(node: Located<'_>) -> Option<String> {
            match node.node {
                Node::Str(text) => Some(text.to_string()),
                _ => None,
            }
        }
        fn line(node: Located<'_>) -> Option<u32> {
            match node.node {
                Node::Number(n) => n.parse().ok(),
                _ => None,
            }
        }
        fn members_of(node: Located<'_>) -> Members<'_> {
            node.members().map(|(k, _, v)| (k, v)).collect()
        }
        fn array<'a>(members: &Members<'a>, name: &str) -> Option<Vec<Located<'a>>> {
            let member = *members.get(name)?;
            matches!(member.node, Node::Array(_)).then(|| member.items().collect())
        }
        fn names(members: &Members<'_>, name: &str) -> Option<BTreeSet<String>> {
            array(members, name)?.into_iter().map(string).collect()
        }
        let document = json::parse_placed(text).ok()?;
        let members = members_of(document.root());
        let plays = array(&members, "plays")?.into_iter().map(|play| {
            let play = members_of(play);
            Some(Play {
                hosts: names(&play, "hosts")?,
                params: names(&play, "params")?,
            })
        });
        let places = array(&members, "places")?.into_iter().map(|place| {
            let [from, file, at] = place.items().collect::<Vec<_>>().try_into().ok()?;
            Some((line(from)?, Position::new(string(file)?, line(at)?, 1)))
        });
        Some(Converted {
            path: string(*members.get("path")?)?,
            text: string(*members.get("text")?)?,
            places: places.collect::<Option<_>>()?,
            hosts: names(&members, "hosts")?,
            local: names(&members, "local")?.into_iter().collect(),
            plays: plays.collect::<Option<_>>()?,
        })
    }
}

/// The value of the type `ty`, `Inventory`: the hosts that `limit` selects
/// from the file at `path` with the content `text`. The places of the hosts
/// come with it. Without a path, `text` is a [`Converted`] inventory.
pub(super) fn read(
    ty: &Type,
    path: Option<&str>,
    text: &str,
    limit: Option<&str>,
) -> Result<(Value, Selection), Vec<ArgError>> {
    let converted = match path {
        Some(_) => None,
        None => Some(Converted::parse(text).ok_or_else(|| {
            vec![ArgError::new(
                "the converted inventory has another layout: runcil and the program do not fit \
                 together",
            )]
        })?),
    };
    let (path, text) = match (&converted, path) {
        (Some(c), _) => (&*c.path, &*c.text),
        (None, path) => (path.unwrap_or_default(), text),
    };
    let mut file = File {
        path: path.into(),
        places: converted.as_ref().map_or(&[], |c| &c.places),
        errors: Vec::new(),
    };
    // One that runcil wrote is YAML.
    let document = if file.places.is_empty() && path.ends_with(".json") {
        json::parse_placed(text)
    } else {
        yaml::parse_placed(text)
    };
    let document = match document {
        Ok(document) => document,
        Err(e) => {
            file.coded(e.place.unwrap_or(Place::START), e.code, &e.message);
            return Err(file.errors());
        }
    };
    let (mut hosts, groups) = file.hosts(document.root());
    for name in converted.iter().flat_map(|c| &c.local) {
        let Err(place) = hosts.binary_search_by(|host| host.name.cmp(name)) else {
            continue;
        };
        if groups.contains(name.as_str()) {
            let text = format!(
                "{name} is the name of a group, and a play on this machine has it as a host"
            );
            file.error(Place::START, &text);
        }
        hosts.insert(place, Host::local(name, file.at(Place::START)));
    }
    if !file.errors.is_empty() {
        return Err(file.errors());
    }
    let mut selected = select(path, limit, &hosts, &groups)?;
    if let Some(converted) = &converted {
        selected.retain(|h| converted.hosts.contains(h.name));
    }
    let Type::Record(inventory, fields) = ty else {
        unreachable!("the parameter has the type Inventory");
    };
    let Type::List(host) = &fields[0].ty else {
        unreachable!("an Inventory has the field hosts, a list");
    };
    let hosts = selected.iter().map(|h| h.value(host)).collect();
    let selection = Selection {
        hosts: selected.iter().map(|h| h.selected()).collect(),
        plays: converted.map(|c| c.plays).unwrap_or_default(),
    };
    Ok((
        Value::record(inventory, vec![Value::list(hosts)]),
        selection,
    ))
}

/// `vars` of a host or of a group by the names.
type Vars<'a> = BTreeMap<&'a str, Var>;

/// A host of the file, with the values of `defaults` and of its groups.
struct Host<'a> {
    name: &'a str,
    at: Position,
    address: Option<Value>,
    port: Value,
    user: Option<Value>,
    groups: BTreeSet<&'a str>,
    vars: Vars<'a>,
}

impl<'a> Host<'a> {
    /// A host that the file does not have. No session goes to it.
    fn local(name: &'a str, at: Position) -> Host<'a> {
        Host {
            name,
            at,
            address: None,
            port: Value::int(22),
            user: None,
            groups: BTreeSet::new(),
            vars: Vars::new(),
        }
    }

    /// The value of the type `ty`, `Host`.
    fn value(&self, ty: &Type) -> Value {
        let Type::Record(host, _) = ty else {
            unreachable!("an Inventory holds records of the type Host");
        };
        let field = |name: &str| match name {
            "name" => Value::str(self.name),
            "address" => self.address.clone().unwrap_or(Value::MISSING),
            "port" => self.port.clone(),
            "user" => self.user.clone().unwrap_or(Value::MISSING),
            "groups" => Value::list(self.groups.iter().map(|g| Value::str(g)).collect()),
            "vars" => map(self.vars.iter().map(|(name, v)| (*name, v.value.clone()))),
            _ => unreachable!("a Host has no field {name}"),
        };
        let fields = host.fields().iter().map(|f| field(f.as_str()));
        Value::record(host, fields.collect())
    }

    fn selected(&self) -> Selected {
        Selected {
            name: self.name.to_owned(),
            at: self.at.clone(),
            vars: self.vars.values().cloned().collect(),
        }
    }
}

/// A map from entries of an object, whose keys stand once.
fn map<'a>(entries: impl Iterator<Item = (&'a str, Value)>) -> Value {
    Value::map(entries.map(|(k, v)| (Value::str(k), v)).collect())
        .expect("a reader refuses a key that stands twice")
}

/// The file of an inventory, and the errors that were found in it.
struct File<'a> {
    path: Arc<str>,
    /// See [`Converted::places`]. Empty for a file that a person wrote.
    places: &'a [(u32, Position)],
    errors: Vec<(Place, String)>,
}

impl File<'_> {
    /// The position of a place in the file, or that from which it comes.
    fn at(&self, Place { line, column }: Place) -> Position {
        let next = self.places.partition_point(|(from, _)| *from <= line);
        match next.checked_sub(1) {
            Some(i) => self.places[i].1.clone(),
            None => Position::new(Arc::clone(&self.path), line, column),
        }
    }

    fn error(&mut self, at: Place, message: &str) {
        self.errors.push((at, message.to_owned()));
    }

    /// The errors in the order of their places. An error in a value that
    /// aliases repeat is one error.
    fn errors(mut self) -> Vec<ArgError> {
        self.errors.sort_by_key(|(at, _)| (at.line, at.column));
        self.errors.dedup();
        let errors = self.errors.iter();
        let errors = errors.map(|(at, message)| format!("{}: {message}", self.at(*at)));
        errors.map(ArgError::new).collect()
    }

    fn coded(&mut self, at: Place, code: Code, message: &str) {
        self.error(at, &format!("{code} {message}"));
    }

    /// The error of a value that does not fit.
    fn unfit(&mut self, at: Place, message: &str) {
        self.coded(at, Code::INVALID_EXTERNAL_DATA, message);
    }

    /// The hosts of the file in ascending order of their names, and the
    /// names of all groups.
    fn hosts<'a>(&mut self, root: Located<'a>) -> (Vec<Host<'a>>, BTreeSet<&'a str>) {
        let parts = self.keys(root, &["hosts", "groups", "defaults"]);
        if matches!(root.node, Node::Object(_)) && !parts.contains_key("hosts") {
            self.unfit(root.place(), "the key hosts is missing");
        }
        let defaults = parts
            .get("defaults")
            .map(|d| self.keys(*d, &["port", "user"]))
            .unwrap_or_default();
        let port = defaults.get("port").map(|p| self.port(*p));
        let user = defaults.get("user").map(|u| self.string(*u));
        let hosts = self.mapping(parts.get("hosts"));
        let names: BTreeSet<&str> = hosts.iter().map(|(name, ..)| *name).collect();
        let mut groups = BTreeMap::new();
        for (name, at, group) in self.mapping(parts.get("groups")) {
            self.group(name, at, &names);
            let group = self.keys(group, &["vars"]);
            groups.insert(name, self.vars(group.get("vars"), Some(name)));
        }
        let mut decoded = BTreeMap::new();
        for (name, at, host) in hosts {
            self.name(name, at, "host");
            let host = self.keys(host, &["address", "port", "user", "groups", "vars"]);
            let own = self.groups(host.get("groups"), &names);
            let mut vars = Vars::new();
            for group in &own {
                vars.extend(groups.entry(*group).or_default().clone());
            }
            vars.extend(self.vars(host.get("vars"), None));
            let host = Host {
                name,
                at: self.at(at),
                address: host.get("address").map(|a| self.string(*a)),
                port: (host.get("port").map(|p| self.port(*p)))
                    .or_else(|| port.clone())
                    .unwrap_or(Value::int(22)),
                user: (host.get("user").map(|u| self.string(*u))).or_else(|| user.clone()),
                groups: own,
                vars,
            };
            decoded.insert(name, host);
        }
        (
            decoded.into_values().collect(),
            groups.into_keys().collect(),
        )
    }

    /// The members of a mapping. Nothing for a value of another kind, which
    /// is an error, and for a value that the file does not give.
    fn mapping<'a>(&mut self, node: Option<&Located<'a>>) -> Vec<(&'a str, Place, Located<'a>)> {
        let Some(node) = node else {
            return Vec::new();
        };
        if !matches!(node.node, Node::Object(_)) {
            self.value(*node, &Type::Map(Box::new(Type::Any)));
        }
        node.members().collect()
    }

    /// The members of a mapping with the keys `known`.
    fn keys<'a>(&mut self, node: Located<'a>, known: &[&str]) -> BTreeMap<&'a str, Located<'a>> {
        let mut members = BTreeMap::new();
        for (key, at, value) in self.mapping(Some(&node)) {
            if known.contains(&key) {
                members.insert(key, value);
            } else {
                self.unfit(
                    at,
                    &format!("the key {key:?} is not one of {}", known.join(", ")),
                );
            }
        }
        members
    }

    /// The name of a host or of a group.
    fn name(&mut self, name: &str, at: Place, what: &str) {
        let fits = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        if name.is_empty() || !name.bytes().all(fits) {
            self.error(
                at,
                &format!(
                    "{name:?} is no name of a {what}: a name holds ASCII letters, digits, \
                     \".\", \"-\" and \"_\", and at least one of them"
                ),
            );
        }
    }

    /// The name of a group, which is not the name of a host.
    fn group(&mut self, name: &str, at: Place, hosts: &BTreeSet<&str>) {
        self.name(name, at, "group");
        if hosts.contains(name) {
            self.error(at, &format!("{name} is the name of a host and of a group"));
        }
    }

    /// The groups that a host names.
    fn groups<'a>(
        &mut self,
        node: Option<&Located<'a>>,
        hosts: &BTreeSet<&str>,
    ) -> BTreeSet<&'a str> {
        let mut groups = BTreeSet::new();
        let Some(node) = node else {
            return groups;
        };
        if !matches!(node.node, Node::Array(_)) {
            self.value(*node, &Type::List(Box::new(Type::String)));
        }
        for item in node.items() {
            let (Node::Str(name) | Node::Plain(name), false) =
                (item.node, self.string(item).is_null())
            else {
                continue;
            };
            self.group(name, item.place(), hosts);
            if !groups.insert(name.as_str()) {
                self.error(item.place(), &format!("the host names {name} twice"));
            }
        }
        groups
    }

    fn vars<'a>(&mut self, node: Option<&Located<'a>>, group: Option<&str>) -> Vars<'a> {
        let members = self.mapping(node).into_iter();
        let entries = members.map(|(name, _, v)| {
            let entry = Var {
                name: name.to_owned(),
                value: self.any(v),
                at: self.at(v.place()),
                group: group.map(str::to_owned),
            };
            (name, entry)
        });
        entries.collect()
    }

    /// A value of `vars`. Each error in it is reported.
    fn any(&mut self, node: Located<'_>) -> Value {
        match node.node {
            Node::Array(_) => Value::list(node.items().map(|v| self.any(v)).collect()),
            Node::Object(_) => map(node.members().map(|(k, _, v)| (k, self.any(v)))),
            _ => self.value(node, &Type::Any),
        }
    }

    fn port(&mut self, node: Located<'_>) -> Value {
        let port = self.value(node, &Type::Int);
        if port.as_int().is_some_and(|n| !(1..=65535).contains(&n)) {
            self.unfit(node.place(), "a port is a number from 1 to 65535");
        }
        port
    }

    /// A string. A scalar of YAML that is a number or a truth value is none
    /// (inventory.md, section 2.4).
    fn string(&mut self, node: Located<'_>) -> Value {
        if let Node::Plain(text) = node.node
            && !matches!(resolve(text), Resolved::Null | Resolved::Str)
        {
            self.unfit(
                node.place(),
                &format!("expected string, found {text}: put the value in quotes, as {text:?}"),
            );
            return Value::NULL;
        }
        self.value(node, &Type::String)
    }

    /// A value of the type `ty`, or null after an error.
    fn value(&mut self, node: Located<'_>, ty: &Type) -> Value {
        to_value(node.node, ty, "").unwrap_or_else(|e| {
            self.coded(node.place(), e.code, &e.message);
            Value::NULL
        })
    }
}

/// The hosts that `limit` selects, in their order (inventory.md, section 3).
fn select<'h, 'a>(
    path: &str,
    limit: Option<&str>,
    hosts: &'h [Host<'a>],
    groups: &BTreeSet<&str>,
) -> Result<Vec<&'h Host<'a>>, Vec<ArgError>> {
    let mut errors = Vec::new();
    let mut selected = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    for entry in limit.iter().flat_map(|l| l.split(',')) {
        let (name, names) = match entry.strip_prefix('!') {
            Some(name) => (name, &mut excluded),
            None => (entry, &mut selected),
        };
        if name.is_empty() {
            errors.push(ArgError::new("--limit: an entry of the list has no name"));
        } else if !groups.contains(name) && hosts.iter().all(|h| h.name != name) {
            errors.push(ArgError::new(format!(
                "--limit: {name:?} is no host and no group of {path}"
            )));
        }
        names.insert(name);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let named = |host: &Host<'_>, names: &BTreeSet<&str>| {
        names.contains(host.name) || !host.groups.is_disjoint(names)
    };
    let chosen = hosts
        .iter()
        .filter(|h| (selected.is_empty() || named(h, &selected)) && !named(h, &excluded));
    Ok(chosen.collect())
}
