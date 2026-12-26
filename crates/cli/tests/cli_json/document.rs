//! The rules every `--json` document follows (`references/json.md`),
//! whatever the command.

use serde_json::{Deserializer, Map, Value};

/// What is wrong with a run's stdout, one sentence each; empty when it is
/// one valid document that agrees with the exit status.
///
/// # Arguments
///
/// * `stdout` - All of it
/// * `exit` - The run's exit status
pub fn problems(stdout: &[u8], exit: i32) -> Vec<String> {
    let text = match std::str::from_utf8(stdout) {
        Ok(text) => text,
        Err(e) => return vec![format!("stdout is not UTF-8: {e}")],
    };
    let document = match only_object(text) {
        Ok(document) => document,
        Err(problem) => return vec![problem],
    };
    let keys = top_level_keys(text);
    let mut found = Vec::new();
    if keys.len() != document.len() {
        found.push(format!(
            "the layout is not json_document's, or a key is repeated: the lines show the keys \
             {keys:?}, the document has {} key(s)",
            document.len()
        ));
    }
    if !text.ends_with("\n}\n") || text.contains('\r') {
        found.push("it must end with `}` and one newline, and hold no carriage return".into());
    }
    if keys.first() != Some(&"schema") || document.get("schema") != Some(&Value::from(1)) {
        found.push(format!(
            "it must start with `\"schema\": 1`, its keys: {keys:?}"
        ));
    }
    found.extend(notices_problem(&document, &keys));
    found.extend(error_problem(&document));
    found.extend(exit_problem(&document, exit));
    if document.iter().any(|(k, v)| has_escape(k, v)) {
        found.push("a string holds an ESC character (a color, or raw text in a sample)".into());
    }
    found
}

/// The one JSON object `text` is.
///
/// # Errors
///
/// What `text` is instead.
fn only_object(text: &str) -> Result<Map<String, Value>, String> {
    let documents: Vec<Value> = Deserializer::from_str(text)
        .into_iter()
        .collect::<Result<_, _>>()
        .map_err(|e| format!("stdout is not JSON ({e}): text printed besides the document?"))?;
    match <[Value; 1]>::try_from(documents) {
        Ok([Value::Object(document)]) => Ok(document),
        Ok([other]) => Err(format!("the document is not an object: {other}")),
        Err(all) if all.is_empty() => Err("stdout is empty: no document was printed".into()),
        Err(all) => Err(format!(
            "stdout has {} documents, not one: a command that prints its own must return \
             `Ok(Reply::Printed(…))` (`commands/json.rs`)",
            all.len()
        )),
    }
}

/// The document's own keys, in the order printed. `serde_json` sorts a
/// parsed object's keys, so they are read from the layout of
/// `json_document`: two spaces, then the key (a string never holds a raw
/// newline).
fn top_level_keys(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| line.strip_prefix("  \"")?.split_once("\":"))
        .map(|(key, _)| key)
        .collect()
}

/// Why `notices` breaks its rule: the last key, and only when there are
/// some, each a `kind` and a `message`.
fn notices_problem(document: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    let notices = document.get("notices")?;
    if keys.last() != Some(&"notices") {
        return Some(format!("`notices` must be the last key, not in {keys:?}"));
    }
    let valid = notices.as_array().is_some_and(|all| {
        !all.is_empty() && all.iter().all(|note| has_texts(note, &["kind", "message"]))
    });
    (!valid).then(|| {
        format!("`notices` must hold `{{kind, message}}` objects, or not be there: {notices}")
    })
}

/// Why a top-level `error` breaks its shape: `null` (`update`) or
/// `{code, message, problems: [{location, message}]}`.
fn error_problem(document: &Map<String, Value>) -> Option<String> {
    let error = document.get("error").filter(|error| !error.is_null())?;
    let valid = has_texts(error, &["code", "message"])
        && error["problems"].as_array().is_some_and(|all| {
            all.iter()
                .all(|problem| has_texts(problem, &["location", "message"]))
        });
    (!valid).then(|| {
        format!("`error` must be `{{code, message, problems: [{{location, message}}]}}`: {error}")
    })
}

/// Why the exit status and the document disagree: 0 means no `error` and no
/// `"ok": false`, anything else means one of them.
fn exit_problem(document: &Map<String, Value>, exit: i32) -> Option<String> {
    let ok = document.get("ok");
    if ok.is_some_and(|ok| !ok.is_boolean()) {
        return Some("`ok` must be true or false".into());
    }
    let done = document.get("error").is_none_or(Value::is_null) && ok != Some(&Value::Bool(false));
    (done != (exit == 0)).then(|| {
        format!(
            "exit status {exit}, but the document says it {} (`error`, `ok`)",
            if done { "succeeded" } else { "failed" }
        )
    })
}

/// Whether `value` is an object with a text in each of `keys`.
fn has_texts(value: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| value[key].is_string())
}

/// Whether `key`, or a string anywhere in `value`, holds an ESC character.
fn has_escape(key: &str, value: &Value) -> bool {
    key.contains('\u{1b}')
        || match value {
            Value::String(text) => text.contains('\u{1b}'),
            Value::Array(items) => items.iter().any(|item| has_escape("", item)),
            Value::Object(fields) => fields.iter().any(|(k, v)| has_escape(k, v)),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document as apvm lays it out, with `fields` after the schema.
    fn document(fields: &str) -> String {
        format!("{{\n  \"schema\": 1{fields}\n}}\n")
    }

    #[test]
    fn valid_documents_have_no_problem() {
        for (fields, exit) in [
            ("", 0),
            (",\n  \"ok\": true,\n  \"error\": null", 0),
            (",\n  \"ok\": false", 3),
            (
                ",\n  \"error\": {\"code\": \"c\", \"message\": \"m\", \"problems\": []},\n  \
                 \"notices\": [{\"kind\": \"hint\", \"message\": \"m\"}]",
                1,
            ),
        ] {
            let text = document(fields);
            assert_eq!(problems(text.as_bytes(), exit), [""; 0], "{text}");
        }
    }

    #[test]
    fn each_broken_rule_is_named() {
        let twice = document("").repeat(2);
        let unix = document("");
        let cases: [(&str, i32, &str); 19] = [
            (unix.trim_end(), 0, "one newline"),
            (&format!("{unix}\n"), 0, "one newline"),
            (&unix.replace('\n', "\r\n"), 0, "no carriage return"),
            ("", 0, "stdout is empty"),
            (&twice, 0, "has 2 documents"),
            ("Plugins:\n", 0, "is not JSON"),
            (&document("").replace("{", "note\n{"), 0, "is not JSON"),
            ("[1]\n", 0, "not an object"),
            ("{\"schema\": 1}\n", 0, "layout is not"),
            (&document(",\n  \"schema\": 1"), 0, "a key is repeated"),
            ("{\n  \"a\": 1,\n  \"schema\": 1\n}\n", 0, "must start with"),
            ("{\n  \"schema\": 2\n}\n", 0, "must start with"),
            (&document(",\n  \"notices\": []"), 0, "`notices` must hold"),
            (
                &document(",\n  \"notices\": [{\"kind\": \"k\", \"message\": \"m\"}],\n  \"a\": 1"),
                0,
                "must be the last key",
            ),
            (&document(",\n  \"error\": \"no\""), 1, "`error` must be"),
            (&document(",\n  \"ok\": false"), 0, "exit status 0, but"),
            (&document(",\n  \"ok\": true"), 1, "exit status 1, but"),
            (&document(",\n  \"ok\": 1"), 0, "`ok` must be"),
            (
                &document(",\n  \"a\": [{\"b\": \"\\u001b[31m\"}]"),
                0,
                "an ESC character",
            ),
        ];
        for (text, exit, expected) in cases {
            let found = problems(text.as_bytes(), exit);
            assert!(
                found.iter().any(|problem| problem.contains(expected)),
                "{expected}: {found:?}\n{text}"
            );
        }
        assert!(problems(b"\xff", 0)[0].contains("not UTF-8"));
    }
}
