//! Merges JSON by its keys. Line by line, two packages added to one `package.json` at the same
//! place would leave a comma missing, and nothing could read the file.

use serde::Serialize;
use serde_json::{Map, Value};

pub fn is_json(path: &str) -> bool {
    path.ends_with(".json") && !crate::kinds::is_lock(path)
}

/// The change from `base` to `new`, made to `now`. `None` if both changed the same value, or if
/// the file would have to be formatted anew.
pub fn merge(base: &[u8], new: &[u8], now: &[u8]) -> Option<Vec<u8>> {
    let read = |t: &[u8]| serde_json::from_slice::<Value>(t).ok();
    let (b, a, n) = (read(base)?, read(new)?, read(now)?);
    let merged = combine(Some(&b), Some(&a), Some(&n))?.filter(Value::is_object)?;
    let (indent, like) = match (format_of(now, &n), format_of(new, &a)) {
        (Some(f), _) => (f, now),
        (None, Some(f)) => (f, new),
        _ => return None,
    };
    let mut out = write(&merged, indent.as_deref())?;
    if like.ends_with(b"\n") {
        out.push(b'\n');
    }
    Some(out)
}

/// How many values differ.
pub fn distance(a: &[u8], b: &[u8]) -> Option<usize> {
    fn go(a: Option<&Value>, b: Option<&Value>) -> usize {
        let none = Map::new();
        let object = |v: Option<&Value>| match v {
            Some(Value::Object(m)) => Some(m.clone()),
            None => Some(none.clone()),
            _ => None,
        };
        if a == b {
            return 0;
        }
        match (object(a), object(b)) {
            (Some(x), Some(y)) if a.is_some() || b.is_some() => {
                let more = y.keys().filter(|k| !x.contains_key(*k));
                let all = x.keys().chain(more);
                all.map(|k| go(x.get(k), y.get(k))).sum::<usize>().max(1)
            }
            _ => 1,
        }
    }
    let read = |t: &[u8]| serde_json::from_slice::<Value>(t).ok();
    Some(go(Some(&read(a)?), Some(&read(b)?)))
}

/// `Some(None)` means the value is gone, `None` that both sides changed it.
fn combine(base: Option<&Value>, a: Option<&Value>, b: Option<&Value>) -> Option<Option<Value>> {
    if a == b || b == base {
        return Some(a.cloned());
    }
    if a == base {
        return Some(b.cloned());
    }
    match (a?, b?) {
        (Value::Object(a), Value::Object(b)) => {
            let none = Map::new();
            let base = base.and_then(Value::as_object).unwrap_or(&none);
            let mut out = Map::new();
            for key in b.keys().chain(a.keys().filter(|k| !b.contains_key(*k))) {
                if let Some(v) = combine(base.get(key), a.get(key), b.get(key))? {
                    out.insert(key.clone(), v);
                }
            }
            // Package managers sort dependencies.
            if sorted(a) && sorted(b) && a.len() + b.len() > 2 {
                out.sort_keys();
            }
            Some(Some(Value::Object(out)))
        }
        // Lists of words, such as `include`, are sets in all but name.
        (Value::Array(a), Value::Array(b)) => {
            let base = base.and_then(Value::as_array).map_or(&[][..], |l| l);
            let words = |l: &[Value]| l.iter().all(Value::is_string);
            if !words(a) || !words(b) || !words(base) {
                return None;
            }
            let stays = |v: &&Value| a.contains(v) || !base.contains(v);
            let more = a.iter().filter(|v| !base.contains(v) && !b.contains(v));
            Some(Some(Value::Array(b.iter().filter(stays).chain(more).cloned().collect())))
        }
        _ => None,
    }
}

fn sorted(m: &Map<String, Value>) -> bool {
    m.keys().is_sorted()
}

/// How a file is indented, if it is written the way programs write JSON: `None` for all on one
/// line.
fn format_of(text: &[u8], value: &Value) -> Option<Option<String>> {
    let text = text.trim_ascii_end();
    let second = text.split(|&b| b == b'\n').nth(1);
    let indent = second.map(|l| {
        let space = l.iter().take_while(|b| b.is_ascii_whitespace()).count();
        String::from_utf8_lossy(&l[..space]).into_owned()
    });
    (write(value, indent.as_deref())? == text).then_some(indent)
}

fn write(value: &Value, indent: Option<&str>) -> Option<Vec<u8>> {
    let Some(indent) = indent else { return serde_json::to_vec(value).ok() };
    let mut out = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    value.serialize(&mut serde_json::Serializer::with_formatter(&mut out, format)).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(base: &str, new: &str, now: &str) -> Option<String> {
        let out = merge(base.as_bytes(), new.as_bytes(), now.as_bytes())?;
        Some(String::from_utf8(out).unwrap())
    }

    #[test]
    fn packages_added_at_once() {
        let base =
            "{\n  \"name\": \"desk\",\n  \"dependencies\": {\n    \"react\": \"19\"\n  }\n}\n";
        let zod = base.replace("\"react\": \"19\"", "\"react\": \"19\",\n    \"zod\": \"4\"");
        let jose = base.replace("    \"react\"", "    \"jose\": \"6\",\n    \"react\"");
        let both = zod.replace("    \"react\"", "    \"jose\": \"6\",\n    \"react\"");
        assert_eq!(m(base, &zod, &jose).unwrap(), both);
        assert_eq!(m(base, &jose, &zod).unwrap(), both);
        // On one line, and in a section neither had.
        let base = "{\"b\":1,\"a\":{\"x\":1}}";
        let got = m(
            base,
            "{\"b\":1,\"a\":{\"x\":1},\"dev\":{\"ts\":7}}",
            "{\"b\":1,\"a\":{\"x\":1},\"dev\":{\"p\":3}}",
        );
        assert_eq!(got.unwrap(), "{\"b\":1,\"a\":{\"x\":1},\"dev\":{\"p\":3,\"ts\":7}}");
    }

    #[test]
    fn other_changes() {
        // Removing, and a value that only one changed.
        assert_eq!(m("{\"a\":1,\"b\":2}", "{\"b\":2}", "{\"a\":1,\"b\":3}").unwrap(), "{\"b\":3}");
        assert_eq!(m("{\"a\":1}", "{\"a\":2}", "{\"a\":3}"), None);
        assert_eq!(m("{\"a\":1}", "{}", "{\"a\":3}"), None);
        let list =
            m("{\"l\":[\"a\",\"b\"]}", "{\"l\":[\"b\",\"c\"]}", "{\"l\":[\"a\",\"b\",\"d\"]}");
        assert_eq!(list.unwrap(), "{\"l\":[\"b\",\"d\",\"c\"]}");
        // Formatted by hand, or no plain JSON: left to the lines.
        assert_eq!(m("{ \"a\": 1 }", "{ \"a\": 1, \"b\": 2 }", "{ \"a\": 1, \"c\": 3 }"), None);
        assert_eq!(m("{\"a\":1}", "{\"a\":1,}", "{\"a\":1}"), None);
        assert_eq!(
            distance(b"{\"a\":1,\"b\":{\"c\":1}}", b"{\"a\":1,\"b\":{\"d\":1,\"e\":2}}"),
            Some(3)
        );
    }
}
