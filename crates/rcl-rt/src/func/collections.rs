//! The functions of the groups "Collections" and "Maps" of `functions.yaml`
//! (values.md, sections 8.1, 8.2 and 8.5).
//!
//! The checker knows the type of every argument, so a function that gets
//! another kind panics: that is a bug of the checker or of the generated
//! code, not an error of the scenario.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::diag::{Code, EvalError, Pos};
use crate::value::{Kind, Value};

fn list<'a>(v: &'a Value, function: &str) -> &'a [Value] {
    v.as_list()
        .unwrap_or_else(|| panic!("{function} needs a list, got {:?}", v.kind()))
}

fn map<'a>(v: &'a Value, function: &str) -> crate::value::Map<'a> {
    v.as_map()
        .unwrap_or_else(|| panic!("{function} needs a map, got {:?}", v.kind()))
}

fn int(v: &Value, function: &str) -> i64 {
    v.as_int()
        .unwrap_or_else(|| panic!("{function} needs an int, got {:?}", v.kind()))
}

fn count(n: usize) -> Value {
    Value::int(i64::try_from(n).expect("a length fits in an int"))
}

/// `len(x)`: the code points of a string, the octets of bytes, the elements
/// of a list or the entries of a map.
pub fn len(x: &Value) -> Value {
    match x.kind() {
        Kind::String => count(x.as_str().unwrap_or_default().chars().count()),
        Kind::Bytes => count(x.as_bytes().unwrap_or_default().len()),
        Kind::List => count(list(x, "len").len()),
        Kind::Map => count(map(x, "len").len()),
        kind => panic!("len needs a string, bytes, a list or a map, got {kind:?}"),
    }
}

/// `at(items, index)` for a list: the element, or Missing if the index is
/// below 0 or not below the length.
pub fn at_index(items: &Value, index: &Value) -> Value {
    let items = list(items, "at");
    usize::try_from(int(index, "at"))
        .ok()
        .and_then(|i| items.get(i))
        .cloned()
        .unwrap_or(Value::MISSING)
}

/// `at(items, key)` for a map: the value of the key, or Missing.
pub fn at_key(items: &Value, key: &Value) -> Value {
    let key = key
        .as_str()
        .unwrap_or_else(|| panic!("at needs a string key, got {:?}", key.kind()));
    map(items, "at").get(key).cloned().unwrap_or(Value::MISSING)
}

/// `first(items)`: the first element, or Missing for an empty list.
pub fn first(items: &Value) -> Value {
    list(items, "first")
        .first()
        .cloned()
        .unwrap_or(Value::MISSING)
}

/// `last(items)`: the last element, or Missing for an empty list.
pub fn last(items: &Value) -> Value {
    list(items, "last")
        .last()
        .cloned()
        .unwrap_or(Value::MISSING)
}

/// `flatten(items)`: the elements of the lists of a list, one level.
pub fn flatten(items: &Value) -> Value {
    let lists = list(items, "flatten");
    let mut out = Vec::with_capacity(lists.iter().map(|l| list(l, "flatten").len()).sum());
    for l in lists {
        out.extend_from_slice(list(l, "flatten"));
    }
    Value::list(out)
}

/// `concat(first, second, others…)`: the elements of each list, in the order
/// of the arguments. The checker passes two lists or more.
pub fn concat(lists: &[Value]) -> Value {
    let mut out = Vec::with_capacity(lists.iter().map(|l| list(l, "concat").len()).sum());
    for l in lists {
        out.extend_from_slice(list(l, "concat"));
    }
    Value::list(out)
}

/// A hash that agrees with the equality of the language: equal values have
/// equal hashes. A record hashes the names and values of its present fields
/// in any order, because two records with the same fields are equal
/// whatever their types.
fn hash(v: &Value, h: &mut DefaultHasher) {
    let kind = v.kind();
    (kind as u8).hash(h);
    match kind {
        Kind::String => v.as_str().hash(h),
        Kind::Bytes => v.as_bytes().hash(h),
        Kind::Int => v.as_int().hash(h),
        Kind::Float => v.as_float().map(f64::to_bits).hash(h),
        Kind::Bool => v.as_bool().hash(h),
        Kind::Duration => v.as_duration().hash(h),
        Kind::Datetime => v.as_datetime().hash(h),
        Kind::List => {
            let items = v.as_list().expect("a list");
            items.len().hash(h);
            for item in items {
                hash(item, h);
            }
        }
        Kind::Map => {
            let entries = v.as_map().expect("a map");
            entries.len().hash(h);
            for (key, value) in entries.iter() {
                key.hash(h);
                hash(value, h);
            }
        }
        Kind::Record => {
            let mut sum = 0u64;
            let mut count = 0usize;
            for (name, value) in v.as_record().expect("a record").present() {
                count += 1;
                let mut field = DefaultHasher::new();
                name.hash(&mut field);
                hash(value, &mut field);
                sum = sum.wrapping_add(field.finish());
            }
            count.hash(h);
            sum.hash(h);
        }
        _ => {}
    }
}

/// `unique(items)`: the first of several equal elements, in input order.
pub fn unique(items: &Value) -> Value {
    let items = list(items, "unique");
    let mut seen: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    for item in items {
        let mut h = DefaultHasher::new();
        hash(item, &mut h);
        let same = seen.entry(h.finish()).or_default();
        if !same.iter().any(|&i| out[i] == *item) {
            same.push(out.len());
            out.push(item.clone());
        }
    }
    Value::list(out)
}

/// `reverse(items)`: the elements in reverse order.
pub fn reverse(items: &Value) -> Value {
    Value::list(list(items, "reverse").iter().rev().cloned().collect())
}

/// A count of `take` or `drop`, or `RCL4005` at `pos` if it is negative.
fn take_count(pos: Pos, n: &Value, function: &str) -> Result<usize, EvalError> {
    let n = int(n, function);
    // A count above the length means the whole list, and usize holds it.
    usize::try_from(n).map_err(|_| {
        EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            format!("the count of {function} is {n}, below 0"),
        )
    })
}

/// `take(items, count)`: the first `count` elements. A count larger than
/// the length is not an error; a negative one is `RCL4005` at `pos`.
pub fn take(pos: Pos, items: &Value, n: &Value) -> Result<Value, EvalError> {
    let n = take_count(pos, n, "take")?;
    let items = list(items, "take");
    Ok(Value::list(items[..n.min(items.len())].to_vec()))
}

/// `drop(items, count)`: the elements after the first `count`. A count
/// larger than the length is not an error; a negative one is `RCL4005` at
/// `pos`.
pub fn drop(pos: Pos, items: &Value, n: &Value) -> Result<Value, EvalError> {
    let n = take_count(pos, n, "drop")?;
    let items = list(items, "drop");
    Ok(Value::list(items[n.min(items.len())..].to_vec()))
}

/// `chunk(items, size)`: lists of `size` elements in input order; the last
/// one can be shorter. A size below 1 is `RCL4005` at `pos`.
pub fn chunk(pos: Pos, items: &Value, size: &Value) -> Result<Value, EvalError> {
    let n = int(size, "chunk");
    let Some(n) = usize::try_from(n).ok().filter(|&n| n >= 1) else {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            format!("the size of chunk is {n}, below 1"),
        ));
    };
    Ok(Value::list(
        list(items, "chunk")
            .chunks(n)
            .map(|c| Value::list(c.to_vec()))
            .collect(),
    ))
}

/// `keys(items)`: the keys of a map in ascending order.
pub fn keys(items: &Value) -> Value {
    Value::list(
        map(items, "keys")
            .entries()
            .iter()
            .map(|(k, _)| k.clone())
            .collect(),
    )
}

/// `values(items)`: the values of a map in the ascending order of their
/// keys.
pub fn values(items: &Value) -> Value {
    Value::list(
        map(items, "values")
            .entries()
            .iter()
            .map(|(_, v)| v.clone())
            .collect(),
    )
}

/// `merge(first, others…)`: the entries of all maps; for a key that several
/// maps have, the entry of the last one.
pub fn merge(maps: &[Value]) -> Value {
    let mut entries: Vec<(Value, Value)> = Vec::new();
    for m in maps {
        entries.extend(map(m, "merge").entries().iter().cloned());
    }
    // A stable sort keeps the maps in order within a key, so the last
    // entry of each key is the one to keep.
    entries.sort_by(|(a, _), (b, _)| a.as_str().cmp(&b.as_str()));
    let mut out: Vec<(Value, Value)> = Vec::with_capacity(entries.len());
    for entry in entries {
        match out.last_mut() {
            Some(last) if last.0 == entry.0 => *last = entry,
            _ => out.push(entry),
        }
    }
    Value::map(out).expect("the keys are distinct")
}

/// The keys of a `list[string]`.
fn names<'a>(names: &'a Value, function: &str) -> BTreeSet<&'a str> {
    list(names, function)
        .iter()
        .map(|n| {
            n.as_str()
                .unwrap_or_else(|| panic!("{function} needs a list of strings, got {:?}", n.kind()))
        })
        .collect()
}

/// `pick(items, keys)`: the entries whose keys are in the list. Names that
/// are not keys are ignored.
pub fn pick(items: &Value, keys: &Value) -> Value {
    let wanted = names(keys, "pick");
    let entries = map(items, "pick")
        .entries()
        .iter()
        .filter(|(k, _)| wanted.contains(&k.as_str().unwrap_or_default()))
        .cloned()
        .collect();
    Value::map(entries).expect("the keys are distinct")
}

/// `omit(items, keys)`: the entries whose keys are not in the list. Names
/// that are not keys are ignored.
pub fn omit(items: &Value, keys: &Value) -> Value {
    let unwanted = names(keys, "omit");
    let entries = map(items, "omit")
        .entries()
        .iter()
        .filter(|(k, _)| !unwanted.contains(&k.as_str().unwrap_or_default()))
        .cloned()
        .collect();
    Value::map(entries).expect("the keys are distinct")
}

/// `emptyMap()`: a map without entries.
pub fn empty_map() -> Value {
    Value::map(Vec::new()).expect("no keys")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_distinguishes_nested_list_boundaries() {
        fn digest(value: Value) -> u64 {
            let mut h = DefaultHasher::new();
            hash(&value, &mut h);
            h.finish()
        }

        let empty = Value::list(vec![]);
        let nested = Value::list(vec![empty.clone()]);
        let a = Value::list(vec![empty.clone(), nested.clone()]);
        let b = Value::list(vec![nested, empty]);
        assert_ne!(digest(a), digest(b));
    }
}
