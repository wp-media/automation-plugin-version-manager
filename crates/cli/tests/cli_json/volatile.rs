//! The values of a document that change from run to run or machine to
//! machine, replaced by a name. A value of another type is left as it is, so
//! that the sample file shows the change.

/// Fields whose number is not the document's business here, and its name.
/// Prefer a scene with a known value to a line here.
const NUMBERS: [(&str, &str); 5] = [
    ("elapsed_ms", "<MS>"),
    ("tmp_free_kib", "<KIB>"),
    ("content_free_kib", "<KIB>"),
    // The size of apvm's own files: the cache's database, the skill's.
    ("database_bytes", "<BYTES>"),
    ("bytes", "<BYTES>"),
];

/// What the name of a zip with a license contains. Its size depends on the
/// crate that compresses the license's file, so it gets a name.
const LICENSED: &str = "-licensed-";

/// A time up to the seconds, as RFC 3339 writes it: `0` is any digit.
const TIME: &[u8] = b"0000-00-00T00:00:00";

/// The offset that must follow a [`TIME`], unless it is `Z`: `+` is a sign.
const OFFSET: &[u8] = b"+00:00";

/// The time in a run log's name, `Z` included.
const LOG_TIME: &[u8] = b"0000-00-00T00-00-00Z";

/// How a staging directory's name starts; `mktemp` ends it.
const STAGING: &str = "/apvm.";

/// How a site lock's name starts; a hash of the site's path ends it.
const LOCK: &str = "/apvm-lock-";

/// How the name of a damaged database's copy starts; the time in
/// milliseconds ends it.
const DAMAGED_COPY: &str = "/apvm.db.corrupt-";

/// The account running the tests, which owns the sites of the fake server.
pub struct Account {
    /// The user.
    pub user: Person,
    /// Its group.
    pub group: Person,
    /// The numbers of all its groups, as `id -G` prints them.
    pub groups: String,
}

/// A user or a group.
pub struct Person {
    /// Its number.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// `text`, a document as `json_document` lays it out, without what changes.
///
/// # Arguments
///
/// * `text` - The document
/// * `account` - Who runs the tests
pub fn named(text: &str, account: &Account) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut named = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        let value = match field(line) {
            Some(("groups", "[")) => {
                named.push(line.to_string());
                let items = numbers(&lines[at + 1..]);
                at += 1;
                if !items.is_empty() && items.join(" ") == account.groups {
                    let indent = " ".repeat(line.len() - line.trim_start().len() + 2);
                    named.push(format!("{indent}\"<GIDS>\""));
                    at += items.len();
                }
                continue;
            }
            Some((key, value)) => value_name(key, value, &lines[..at], account),
            None => None,
        };
        named.push(match value {
            Some(name) => with_value(line, name),
            None => {
                let line = random_named(&copies_named(&times_named(line)));
                uid_named(&locks_named(&line), account)
            }
        });
        at += 1;
    }
    named.join("\n")
}

/// The key and the value of a `"key": value,` line.
fn field(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.trim_start().strip_prefix('"')?.split_once("\": ")?;
    Some((key, value.strip_suffix(',').unwrap_or(value)))
}

/// `line`, a [`field`], with `name` as its value.
fn with_value(line: &str, name: &str) -> String {
    let end = if line.ends_with(',') { "," } else { "" };
    let key = line.split_once("\": ").map_or(line, |(key, _)| key);
    format!("{key}\": \"{name}\"{end}")
}

/// The numbers `lines` start with, one item of a list each.
fn numbers<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let items = lines.iter().map(|line| line.trim_start());
    items
        .map(|item| item.strip_suffix(',').unwrap_or(item))
        .take_while(|item| is_number(item))
        .collect()
}

/// Whether `text` is a whole number.
fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// The name of the `value` of `key`, when it is one of [`NUMBERS`], the size
/// of a [`LICENSED`] zip, right after its path, or the
/// `account`'s own: `uid`, `gid`, or the `{id, name}` of a user or group.
/// Another number there is no change of machine: it stays, and the sample
/// fails.
///
/// # Arguments
///
/// * `key`, `value` - The field, as [`field`] gives it
/// * `before` - The lines before it
/// * `account` - Who runs the tests
fn value_name(key: &str, value: &str, before: &[&str], account: &Account) -> Option<&'static str> {
    let (user, group) = (&account.user, &account.group);
    let quoted = |name: &str| value == format!("\"{name}\"");
    match key {
        "uid" => (value == user.id).then_some("<UID>"),
        "gid" => (value == group.id).then_some("<GID>"),
        "id" => match opened(before)? {
            "user" | "owner" => (value == user.id).then_some("<UID>"),
            "group" => (value == group.id).then_some("<GID>"),
            _ => None,
        },
        // Its path may be `null`: the name comes before it.
        "size" => {
            let (path, before) = before.split_last()?;
            let ("path", _) = field(path)? else {
                return None;
            };
            let is_licensed = [Some(path), before.last()]
                .into_iter()
                .flatten()
                .any(|line| line.contains(LICENSED));
            (is_licensed && is_number(value)).then_some("<BYTES>")
        }
        // Only right after the `id` of the same object.
        "name" => {
            let (id, before) = before.split_last()?;
            let ("id", _) = field(id)? else { return None };
            match opened(before)? {
                "user" | "owner" => quoted(&user.name).then_some("<USER>"),
                "group" => quoted(&group.name).then_some("<GROUP>"),
                _ => None,
            }
        }
        _ => {
            let (_, name) = NUMBERS.iter().find(|(number, _)| *number == key)?;
            is_number(value).then_some(name)
        }
    }
}

/// The key of the object that the last of `lines` opens.
fn opened<'a>(lines: &[&'a str]) -> Option<&'a str> {
    match field(lines.last()?)? {
        (key, "{") => Some(key),
        _ => None,
    }
}

/// `line` with each RFC 3339 time as `<TIME>`, and that of a run log's name
/// as `<LOG-TIME>`. A time without an offset stays.
fn times_named(line: &str) -> String {
    let mut named = String::new();
    let mut at = 0;
    while let Some(next) = line[at..].chars().next() {
        let rest = &line[at..];
        let (name, len) = if let Some(len) = time_len(rest) {
            ("<TIME>", len)
        } else if starts_like(rest, LOG_TIME) {
            ("<LOG-TIME>", LOG_TIME.len())
        } else {
            (&rest[..next.len_utf8()], next.len_utf8())
        };
        named.push_str(name);
        at += len;
    }
    named
}

/// Why the named `text` may not be a sample, if so: a time without an offset
/// is left in it. Told apart from a difference, as the second a sample is
/// written in may be the one it is compared in.
pub fn time_problem(text: &str) -> Option<String> {
    let at =
        (0..text.len()).find(|&at| text.is_char_boundary(at) && starts_like(&text[at..], TIME))?;
    Some(format!(
        "its document holds a time without an offset, {}: RFC 3339 needs `Z` or `+00:00`",
        &text[at..at + TIME.len()]
    ))
}

/// The length of the RFC 3339 time `text` starts with, if any: a [`TIME`],
/// maybe a fraction, and an offset.
fn time_len(text: &str) -> Option<usize> {
    if !starts_like(text, TIME) {
        return None;
    }
    let tail = &text[TIME.len()..];
    let offset = match tail.strip_prefix('.') {
        Some(fraction) => fraction.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => tail,
    };
    let len = match offset.starts_with('Z') {
        true => 1,
        false if starts_like(offset, OFFSET) => OFFSET.len(),
        false => return None,
    };
    Some(text.len() - offset.len() + len)
}

/// Whether `text` starts like `shape`, whose `0`s are digits and whose `+`
/// is a sign.
fn starts_like(text: &str, shape: &[u8]) -> bool {
    let text = text.as_bytes();
    text.len() >= shape.len()
        && shape
            .iter()
            .zip(text)
            .all(|(expected, byte)| match expected {
                b'0' => byte.is_ascii_digit(),
                b'+' => matches!(byte, b'+' | b'-'),
                _ => byte == expected,
            })
}

/// `line` with the time in a [`DAMAGED_COPY`]'s name as `<MS>`.
fn copies_named(line: &str) -> String {
    let mut parts = line.split(DAMAGED_COPY);
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |named, part| {
        let rest = part.trim_start_matches(|c: char| c.is_ascii_digit());
        let time = if rest.len() < part.len() { "<MS>" } else { "" };
        format!("{named}{DAMAGED_COPY}{time}{rest}")
    })
}

/// `line` with the random part of a [`STAGING`] directory's name as
/// `<RANDOM>`. `/apvm.db` is the cache's database, not one.
fn random_named(line: &str) -> String {
    let mut parts = line.split(STAGING);
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |named, part| {
        let rest = part.trim_start_matches(|c: char| c.is_ascii_alphanumeric());
        let name = match part.strip_suffix(rest) {
            Some("db") => "db",
            _ => "<RANDOM>",
        };
        format!("{named}{STAGING}{name}{rest}")
    })
}

/// `line` with the hash in a site [`LOCK`]'s name as `<HASH>`.
fn locks_named(line: &str) -> String {
    let mut parts = line.split(LOCK);
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |named, part| {
        let rest = part.trim_start_matches(|c: char| c.is_ascii_hexdigit());
        format!("{named}{LOCK}<HASH>{rest}")
    })
}

/// `line` with the account's own number as `<UID>` in the description of a
/// lock (`held by 'a@b' (uid 501, …)`).
fn uid_named(line: &str, account: &Account) -> String {
    [",", ")"].iter().fold(line.to_string(), |line, end| {
        let uid = format!("uid {}{end}", account.user.id);
        line.replace(&uid, &format!("uid <UID>{end}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` named for user 501 `me`, group 20 `staff`, groups 20 and 4.
    fn seen(text: &str) -> String {
        let person = |id: &str, name: &str| Person {
            id: id.into(),
            name: name.into(),
        };
        let account = Account {
            user: person("501", "me"),
            group: person("20", "staff"),
            groups: "20 4".into(),
        };
        named(text, &account)
    }

    #[test]
    fn what_changes_gets_a_name() {
        for (text, expected) in [
            ("  \"elapsed_ms\": 12,", "  \"elapsed_ms\": \"<MS>\","),
            ("  \"uid\": 501,", "  \"uid\": \"<UID>\","),
            ("  \"gid\": 20", "  \"gid\": \"<GID>\""),
            (
                "\"owner\": {\n  \"id\": 501,\n  \"name\": \"me\"\n}",
                "\"owner\": {\n  \"id\": \"<UID>\",\n  \"name\": \"<USER>\"\n}",
            ),
            (
                "\"group\": {\n  \"id\": 20,\n  \"name\": \"staff\"\n}",
                "\"group\": {\n  \"id\": \"<GID>\",\n  \"name\": \"<GROUP>\"\n}",
            ),
            (
                "  \"groups\": [\n    20,\n    4\n  ],\n  \"n\": 1",
                "  \"groups\": [\n    \"<GIDS>\"\n  ],\n  \"n\": 1",
            ),
            (
                "  \"path\": \"/x/a-licensed-b.zip\",\n  \"size\": 605,",
                "  \"path\": \"/x/a-licensed-b.zip\",\n  \"size\": \"<BYTES>\",",
            ),
            (
                "\"filename\": \"a-licensed-b.zip\",\n\"path\": null,\n\"size\": 605,",
                "\"filename\": \"a-licensed-b.zip\",\n\"path\": null,\n\"size\": \"<BYTES>\",",
            ),
            (
                "  \"log\": \"/x/2026-12-26T04-51-37Z-status.log\"",
                "  \"log\": \"/x/<LOG-TIME>-status.log\"",
            ),
            (
                "\u{e9} 2026-12-26T04:51:37.123+00:00, 2026-12-26T04:51:37-05:30, \
                 2026-12-26T04:51:37Z.",
                "\u{e9} <TIME>, <TIME>, <TIME>.",
            ),
            (
                "lock '/tmp/apvm-lock-3b45ea6d50e5c651' is held",
                "lock '/tmp/apvm-lock-<HASH>' is held",
            ),
            (
                "wp x /tmp/apvm.aB3/package-1.zip /tmp/apvm.Zz9",
                "wp x /tmp/apvm.<RANDOM>/package-1.zip /tmp/apvm.<RANDOM>",
            ),
            (
                "/tmp/apvm.dbX9z/package-1.zip",
                "/tmp/apvm.<RANDOM>/package-1.zip",
            ),
            (
                "\"/c/apvm.db.corrupt-1766700000000\"",
                "\"/c/apvm.db.corrupt-<MS>\"",
            ),
            (
                "held by 'a@b' (uid 501, pid 501), a file (owned by uid 501)",
                "held by 'a@b' (uid <UID>, pid 501), a file (owned by uid <UID>)",
            ),
        ] {
            assert_eq!(seen(text), expected);
        }
    }

    #[test]
    fn everything_else_stays_as_it_is() {
        for text in [
            // Another type.
            "  \"elapsed_ms\": null,",
            "  \"elapsed_ms\": \"12\",",
            "  \"uid\": \"501\"",
            "  \"path\": \"/x/a-licensed-b.zip\",\n  \"size\": null,",
            // Not the size of a zip with a license.
            "  \"path\": \"/x/a.zip\",\n  \"size\": 605,",
            "  \"path\": \"/x/a-licensed-b.zip\"\n}\n  \"size\": 605,",
            // Another account: root, or the user and the group swapped.
            "  \"uid\": 0,",
            "  \"uid\": 20,\n  \"gid\": 501",
            "\"user\": {\n  \"id\": 20,\n  \"name\": \"staff\"\n}",
            "\"group\": {\n  \"id\": 501,\n  \"name\": \"me\"\n}",
            "  \"groups\": [\n    4,\n    20\n  ]",
            // Not an account's.
            "\"wp_user\": {\n  \"id\": 501,\n  \"name\": \"me\"\n}",
            "\"user\": {\n  \"name\": \"me\"\n}",
            "  \"name\": \"me\",",
            "  \"groups\": []",
            "  \"groups\": [\n    \"all\"\n  ]",
            "held by ? (uid 0), held by ? (uid 5011), (gid 501)",
            // No offset, or the wrong separators.
            "2026-12-26T04:51:37",
            "2026-12-26T04:51:37.123 +00:00",
            "2026-12-26T04-51-37",
            "2026-12-26T04:51-37Z",
            // The cache's database, and no copy of it.
            "/c/apvm.db: bad, /c/apvm.db.corrupt-x",
            // The end of the text.
            "}\n\n",
            "}\r\n",
        ] {
            assert_eq!(seen(text), text);
        }
    }

    #[test]
    fn a_time_without_an_offset_is_told() {
        let found = time_problem(&seen("\u{e9} \"2026-12-26T04:51:37\"")).expect("told");
        assert!(
            found.contains("without an offset, 2026-12-26T04:51:37:"),
            "{found}"
        );
        let fine = "\"2026-12-26T04:51:37Z\", x-2026-12-26T04-51-37Z.log, 2026-12-26 04:51";
        assert_eq!(time_problem(&seen(fine)), None);
    }
}
