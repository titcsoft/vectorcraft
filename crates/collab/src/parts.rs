//! The lists and maps of the document as entries of their own, so that two people who add, change or
//! delete different swatches, symbols or artboards at once both keep what they did.
//!
//! An entry's key is a path, `swatch_groups/Greys/swatches/Black`, in which `~` is `~0` and `/` is
//! `~1`. The entry of a list itself holds the keys of its items in their order. An item it does not
//! name comes last, by key: someone added it at the moment another person wrote the order. An item
//! of which only something in it is left (one person deleted a group while another put a swatch
//! into it) reads as an item with nothing else.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

/// What tells an item of a list from the others.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum By {
    /// Its id, or its name while it has none.
    Id,
    Name,
    /// The first thing in it.
    First,
    /// All of it: another one that is the same is as good.
    Whole,
    /// It is an entry of a map.
    Key,
}

pub(crate) const PARTS: [(&str, By); 38] = [
    ("artboards", By::Id),
    ("artboard_ruler_origins", By::Key),
    ("assets", By::Id),
    ("char_styles", By::Name),
    ("composite_fonts", By::Name),
    ("graph_designs", By::Name),
    ("graphic_styles", By::Id),
    ("guides", By::Whole),
    ("kinsoku_sets", By::Name),
    ("materials", By::Name),
    ("mojikumi_sets", By::Name),
    ("para_styles", By::Name),
    ("patterns", By::Name),
    ("repeater_styles", By::Key),
    ("saved_selections", By::Name),
    ("slices", By::Id),
    ("svg_filters", By::Name),
    ("swatch_groups", By::Name),
    ("swatch_groups/swatches", By::Name),
    ("swatches", By::Name),
    ("symbols", By::Name),
    ("text_threads", By::First),
    ("unknown", By::Key),
    ("unknown/brushSeedNames", By::Key),
    ("unknown/brushes", By::Name),
    ("unknown/packagingRoles", By::Key),
    ("unknown/pluginData", By::Key),
    ("unknown/symbolExportType", By::Key),
    ("unknown/symbolNineSlice", By::Key),
    ("unknown/symbolPixelAligned", By::Key),
    ("unknown/symbolRegistration", By::Key),
    ("unknown/symbolSetDensity", By::Key),
    ("unknown/symbolSizes", By::Key),
    ("unknown/symbolVariants", By::Key),
    ("variables/bindings", By::Key),
    ("variables/datasets", By::Name),
    ("variables/variables", By::Name),
    ("views", By::Name),
];

/// The most steps a path has: a list, its item, a list in that, its item.
const DEPTH: usize = 4;

fn kind(path: &str) -> Option<By> {
    PARTS.iter().find(|(p, _)| *p == path).map(|(_, by)| *by)
}

fn escaped(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn plain(step: &str) -> String {
    step.replace("~1", "/").replace("~0", "~")
}

fn key_of(item: &Value, by: By) -> String {
    let name = || item.get("name").and_then(Value::as_str).map(str::to_string);
    let key = match by {
        By::Id => item.get("id").filter(|id| id.as_u64() != Some(0)).map(Value::to_string).or_else(name),
        By::Name => name(),
        By::First => item.get(0).map(Value::to_string),
        By::Whole | By::Key => None,
    };
    key.unwrap_or_else(|| item.to_string())
}

/// Puts the document's field `name` into `out`, each part of it that has an entry of its own apart.
pub(crate) fn split(name: &str, value: Value, out: &mut BTreeMap<String, String>) {
    put(name, escaped(name), value, out);
}

fn put(path: &str, at: String, value: Value, out: &mut BTreeMap<String, String>) {
    match (kind(path), value) {
        (Some(By::Key), Value::Object(entries)) => {
            for (key, v) in entries {
                let at = format!("{at}/{}", escaped(&key));
                match format!("{path}/{key}") {
                    part if kind(&part).is_some() => put(&part, at, v, out),
                    _ => drop(out.insert(at, v.to_string())),
                }
            }
        }
        (Some(by), Value::Array(items)) if by != By::Key => {
            let (mut order, mut taken, mut times) = (Vec::new(), HashSet::new(), HashMap::new());
            for item in items {
                let name = key_of(&item, by);
                let mut key = name.clone();
                // A second item of the same name, as some files have.
                let n = times.entry(name.clone()).or_insert(1);
                while !taken.insert(key.clone()) {
                    *n += 1;
                    key = format!("{name}\n{n}");
                }
                put_item(path, format!("{at}/{}", escaped(&key)), item, out);
                order.push(key);
            }
            out.insert(at, json!(order).to_string());
        }
        (_, v) => put_item(path, at, v, out),
    }
}

fn put_item(path: &str, at: String, mut value: Value, out: &mut BTreeMap<String, String>) {
    if let Value::Object(fields) = &mut value {
        for (part, _) in PARTS {
            if let Some(name) = part.strip_prefix(path).and_then(|rest| rest.strip_prefix('/'))
                && let Some(v) = fields.remove(name)
            {
                put(part, format!("{at}/{name}"), v, out);
            }
        }
    }
    out.insert(at, value.to_string());
}

#[derive(Default)]
struct Part {
    value: Option<Value>,
    parts: BTreeMap<String, Part>,
}

/// The document's fields from the entries [`split`] made of them, by path.
pub(crate) fn join(entries: impl IntoIterator<Item = (String, Value)>) -> Map<String, Value> {
    let mut all = Part::default();
    for (path, value) in entries {
        if path.split('/').count() <= DEPTH {
            let part = path.split('/').fold(&mut all, |part, step| part.parts.entry(plain(step)).or_default());
            part.value = Some(value);
        }
    }
    all.parts.into_iter().map(|(name, part)| (name.clone(), whole(&name, part))).collect()
}

fn is_order(v: &Value) -> bool {
    v.as_array().is_some_and(|keys| keys.iter().all(Value::is_string))
}

fn whole(path: &str, mut part: Part) -> Value {
    match (kind(path), part.value.take_if(|_| part.parts.is_empty())) {
        // No list or map after all, as a file can have it among the parts VectorCraft does not know.
        // Anywhere else the document would not read.
        (Some(by), Some(v)) if path.starts_with("unknown/") && (by == By::Key || !is_order(&v)) => v,
        (Some(By::Key), _) => {
            let of = |key: String, p: Part| match format!("{path}/{key}") {
                part if kind(&part).is_some() => Some((key, whole(&part, p))),
                _ => p.value.map(|v| (key, v)),
            };
            part.parts.into_iter().filter_map(|(key, p)| of(key, p)).collect::<Map<_, _>>().into()
        }
        (Some(by), _) => {
            let order: Vec<String> = part.value.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
            // Of an item someone deleted, only an order that another person wrote can be left.
            part.parts.retain(|_, p| p.value.is_some() || p.parts.values().any(|list| !list.parts.is_empty()));
            let named: Vec<(String, Part)> = order.into_iter().filter_map(|key| part.parts.remove_entry(&key)).collect();
            let none = |key: &str| if by == By::Name { json!({"name": key}) } else { json!({}) };
            named.into_iter().chain(part.parts).map(|(key, p)| item(path, none(&key), p)).collect::<Vec<_>>().into()
        }
        (None, value) => item(path, json!({}), Part { value: value.or(part.value), parts: part.parts }),
    }
}

/// `part` as an item, of which `none` stands for what is not in its parts when it is gone.
fn item(path: &str, none: Value, part: Part) -> Value {
    let mut value = part.value.unwrap_or(none);
    if let Value::Object(fields) = &mut value {
        // What has entries of its own is only read from those.
        fields.retain(|name, _| kind(&format!("{path}/{name}")).is_none());
        for (name, p) in part.parts {
            let path = format!("{path}/{name}");
            if kind(&path).is_some() {
                fields.insert(name, whole(&path, p));
            }
        }
        // An item does not read without the lists in it.
        for (part, _) in PARTS.iter().filter(|(_, by)| *by != By::Key) {
            if let Some(name) = part.strip_prefix(path).and_then(|rest| rest.strip_prefix('/')) {
                fields.entry(name).or_insert_with(|| json!([]));
            }
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(name: &str, v: &Value) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        split(name, v.clone(), &mut out);
        out
    }

    fn joined(entries: &BTreeMap<String, String>) -> Map<String, Value> {
        join(entries.iter().map(|(k, v)| (k.clone(), serde_json::from_str(v).expect("json"))))
    }

    #[test]
    fn what_is_split_joins_to_the_same() {
        for (name, v) in [
            ("swatches", json!([{"name": "b", "v": 1}, {"name": "a/~b", "v": 2}, {"name": "b", "v": 3}, {"v": 4}])),
            ("swatches", json!([])),
            ("swatch_groups", json!([{"name": "g/h", "swatches": [{"name": "x"}, {"name": "x/y"}]}, {"name": "e", "swatches": []}])),
            ("graphic_styles", json!([{"id": 7, "name": "s"}, {"name": "7"}, {"id": 0, "name": "t"}])),
            ("guides", json!([{"pos": 1.5}, {"pos": 1.5}, {"pos": 0.25}])),
            ("text_threads", json!([[4, 5], [1, 2, 3]])),
            ("variables", json!({"variables": [{"name": "v"}], "datasets": [], "bindings": {"12": ["v"]}, "active_dataset": "d"})),
            ("unknown", json!({"brushes": [{"name": "b"}, {"name": "c", "brushes": 1}], "symbolSizes": {"a/b": [1, 2]}, "x": {"brushes": []}})),
            ("unknown", json!({"brushes": null, "symbolSizes": [1], "pluginData": 3})),
            ("repeater_styles", json!({"a/b": {"x": 1}})),
            ("title", json!("a/b")),
            ("a/b~1", json!({"c": [1]})),
        ] {
            assert_eq!(joined(&entries(name, &v)).get(name), Some(&v), "{name}");
        }
    }

    #[test]
    fn what_two_people_add_at_once_stays() {
        let mut all = entries("swatches", &json!([{"name": "a"}, {"name": "mine"}]));
        all.extend(entries("swatches", &json!([{"name": "theirs"}, {"name": "a"}])));
        assert_eq!(joined(&all)["swatches"], json!([{"name": "theirs"}, {"name": "a"}, {"name": "mine"}]));
    }

    #[test]
    fn a_swatch_put_into_a_group_that_someone_deletes_keeps_the_group() {
        let mut all = entries("swatch_groups", &json!([{"name": "g", "swatches": [{"name": "x"}]}]));
        all.retain(|k, _| k.ends_with("/x"));
        assert_eq!(joined(&all)["swatch_groups"], json!([{"name": "g", "swatches": [{"name": "x"}]}]));
        let mut all = entries("swatch_groups", &json!([{"name": "g", "swatches": [{"name": "x"}]}]));
        all.retain(|k, _| k == "swatch_groups/g/swatches");
        assert_eq!(joined(&all)["swatch_groups"], json!([]), "only its order is left");
        all = [("swatch_groups/g".to_string(), "{\"name\":\"g\"}".to_string())].into();
        assert_eq!(joined(&all)["swatch_groups"], json!([{"name": "g", "swatches": []}]));
    }

    #[test]
    fn entries_no_build_wrote_take_nothing_along() {
        let deep = "swatches/".repeat(100_000);
        let odd = [("swatches", "{\"not\":1}"), ("swatches/a", "{\"name\":\"a\"}"), ("swatches/a/no/such", "1"), ("title/x", "2"), (&deep, "3")];
        let all = joined(&odd.map(|(k, v)| (k.to_string(), v.to_string())).into());
        assert_eq!(all["swatches"], json!([{"name": "a"}]));
    }
}
