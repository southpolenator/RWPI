//! Compile the UI catalogs to Rust. The compiler checks the format strings in
//! every language, and ordinary labels need no allocation or runtime parsing.
#[path = "../windows-resources/build.rs"]
mod resources;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Rust checks that every argument is used, but also accepts a translation
// that repeats an argument or drops a precision specifier.
fn arguments(message: &str) -> Result<Vec<&str>> {
    let mut args = Vec::new();
    for part in message.split('{').skip(1) {
        let (arg, _) = part.split_once('}').ok_or("unclosed format argument")?;
        args.push(arg);
    }
    args.sort_unstable();
    Ok(args)
}

fn catalog(tag: &str) -> Result<BTreeMap<String, String>> {
    let mut messages = BTreeMap::new();
    let file = fs::read_to_string(format!("locales/{tag}.txt"))?;
    for (i, line) in file.lines().enumerate() {
        let (key, value) = line
            .split_once(" = ")
            .ok_or_else(|| format!("{tag} line {}: expected key = message", i + 1))?;
        if !key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            || key.is_empty()
            || value.trim().is_empty()
        {
            return Err(format!("{tag} line {}: invalid key or empty message", i + 1).into());
        }
        // Only interpret \s at the boundaries. Paths can contain \settings.txt.
        let mut value = value.replace("\\n", "\n");
        if value.starts_with("\\s") {
            value.replace_range(..2, " ");
        }
        if value.ends_with("\\s") {
            value.replace_range(value.len() - 2.., " ");
        }
        if messages.insert(key.to_owned(), value).is_some() {
            return Err(format!("{tag}: duplicate message {key}").into());
        }
    }
    Ok(messages)
}

fn main() -> Result<()> {
    resources::main()?;
    println!("cargo:rerun-if-changed=locales");
    let list = fs::read_to_string("locales/languages.txt")?;
    let mut languages = Vec::new();
    let mut english_names = Vec::new();
    let mut catalogs = Vec::new();
    for line in list.lines() {
        let (tag, name) = line
            .split_once(' ')
            .ok_or("expected language tag and native name")?;
        if languages.iter().any(|&(other, _)| other == tag) {
            return Err(format!("duplicate language {tag}").into());
        }
        let (native, english) = name
            .split_once(" | ")
            .ok_or("expected native | English name")?;
        languages.push((tag, native));
        english_names.push(english);
        catalogs.push(catalog(tag)?);
    }
    let english = catalogs.first().ok_or("missing default language")?;
    for ((tag, _), messages) in languages.iter().zip(&catalogs).skip(1) {
        for key in english.keys().chain(messages.keys()) {
            if english.contains_key(key) != messages.contains_key(key) {
                return Err(
                    format!("{tag}: message {key} differs in availability from English").into(),
                );
            }
        }
    }

    let path = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let mut out = BufWriter::new(fs::File::create(path.join("messages.rs"))?);
    writeln!(out, "const LANGUAGES: &[(&str, &str)] = &{languages:?};")?;
    writeln!(out, "const ENGLISH_NAMES: &[&str] = &{english_names:?};")?;
    for (key, source) in english {
        let values: Vec<_> = catalogs.iter().map(|c| &c[key]).collect();
        let expected = arguments(source)?;
        for ((tag, _), value) in languages.iter().zip(&values).skip(1) {
            if arguments(value)? != expected {
                return Err(
                    format!("{tag}: format arguments for {key} differ from English").into(),
                );
            }
        }
        let count = expected.len();
        if count == 0 {
            writeln!(
                out,
                "pub fn {key}() -> &'static str {{ {values:?}[current()] }}"
            )?;
            continue;
        }
        // A few detailed summaries take a tuple of counters.
        let args = (0..count).map(|i| format!("p{i}")).collect::<Vec<_>>();
        let types = vec!["impl std::fmt::Display"; count];
        let params = if count > 7 {
            format!("({}): ({})", args.join(","), types.join(","))
        } else {
            args.iter()
                .zip(types)
                .map(|(a, t)| format!("{a}: {t}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        writeln!(
            out,
            "pub fn {key}({params}) -> String {{ match current() {{"
        )?;
        for (index, value) in values.iter().enumerate().rev() {
            let arm = if index == 0 {
                "_".to_owned()
            } else {
                index.to_string()
            };
            writeln!(out, "{arm} => format!({value:?}, {}),", args.join(","))?;
        }
        writeln!(out, "}} }}")?;
    }
    out.flush()?;
    Ok(())
}
