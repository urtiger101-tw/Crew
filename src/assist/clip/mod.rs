//! `crew clip`: a durable list of what the user pastes for agents (image paths, file paths,
//! copied text) that both the user and agents can list, read, paste into a pane and remove.
mod input;
mod store;

use super::{print_result, take_json, wants_help};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;
use store::{Entry, Index, Kind};

pub const HELP: &str = "crew clip - keep pasted image paths and copied text for agents
  crew clip add PATH... [--copy] [--label TEXT] [--json]
        save image or file paths; quotes, file:// URLs and one path per line are accepted
        --copy keeps a private copy, so the entry survives when the original is deleted
  crew clip add --text TEXT | --stdin [--label TEXT] [--json]
        save copied text (up to 1 MiB)
  crew clip add --clipboard-image [--label TEXT] [--json]
        save the desktop clipboard image as PNG (Windows)
  crew clip list [--kind image|file|text] [--json]
  crew clip show ID [--json]     print the text, or the path of an image or file
  crew clip path ID              print only the path; `last` = newest image or file
  crew clip paste ID [--pane pN|--current] [--json]
        paste the text, or the path (quoted when it has spaces), into a pane; never Enter.
        Multi-line text needs a program with bracketed paste (agent prompts, editors)
  crew clip rm ID... | --all [--json]
        forget entries; files kept with --copy are deleted, originals never are
ID is c<N>, N or `last`. Store: $CREW_CLIP_HOME or <data_local_dir>/crew/clips.
Agents: `crew clip path last` gives the newest image path to open.";

const MAX_TEXT: usize = 1 << 20;
const MAX_LABEL: usize = 200;
const PREVIEW: usize = 60;

/// The store folder and its entry count, for `crew doctor agents`.
pub(crate) fn store_summary() -> Result<(std::path::PathBuf, usize)> {
    let home = store::home()?;
    let count = store::load(&home)?.entries.len();
    Ok((home, count))
}

/// CLI entry point; `args` follow the `clip` word. Returns the process exit code.
pub fn run(args: &[String]) -> Result<i32> {
    if args.is_empty() || wants_help(&args[..1]) || args.iter().any(|a| a == "--help") {
        println!("{HELP}");
        return Ok(0);
    }
    let (json, args) = match take_json(args) {
        Ok(v) => v,
        Err(e) => return usage(&e),
    };
    let (sub, rest) = args.split_first().expect("non-empty");
    let home = store::home()?;
    let outcome = match sub.as_str() {
        "add" => add(&home, rest, json),
        "list" | "ls" => list(&home, rest, json),
        "show" => show(&home, rest, json, false),
        "path" => show(&home, rest, json, true),
        "paste" => paste(&home, rest, json),
        "rm" | "remove" => remove(&home, rest, json),
        other => return usage(&format!("unknown clip command: {other}")),
    };
    match outcome {
        Ok(code) => Ok(code),
        Err(Fail::Usage(message)) => usage(&message),
        Err(Fail::Runtime(error)) => {
            if json {
                let error = crate::api::ApiError::new("clip_error", format!("{error:#}"));
                eprintln!("{}", json!({ "error": error }));
            } else {
                eprintln!("crew clip: {error:#}");
            }
            Ok(1)
        }
    }
}

/// Usage errors exit 2; runtime failures (missing files, store I/O) exit 1.
#[derive(Debug)]
enum Fail {
    Usage(String),
    Runtime(anyhow::Error),
}

#[allow(non_snake_case)]
fn Usage(message: impl Into<String>) -> Fail {
    Fail::Usage(message.into())
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail::Runtime(e)
    }
}

fn usage(message: &str) -> Result<i32> {
    eprintln!("crew clip: {message}\nrun `crew clip --help` for usage");
    Ok(2)
}

type Outcome = std::result::Result<i32, Fail>;

fn label_of(rest: &[String]) -> std::result::Result<(Option<String>, Vec<String>), Fail> {
    let mut label = None;
    let mut out = Vec::new();
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        if arg == "--label" {
            let value = it.next().ok_or_else(|| Usage("--label needs a value"))?;
            if value.chars().count() > MAX_LABEL || value.chars().any(char::is_control) {
                return Err(Usage(format!(
                    "--label must be at most {MAX_LABEL} printable characters"
                )));
            }
            if label.replace(value.clone()).is_some() {
                return Err(Usage("--label given more than once"));
            }
        } else {
            out.push(arg.clone());
        }
    }
    Ok((label, out))
}

enum Source {
    Paths { values: Vec<String>, copy: bool },
    Text(String),
    ClipboardImage,
}

fn parse_add(rest: &[String]) -> std::result::Result<(Source, Option<String>), Fail> {
    let (label, rest) = label_of(rest)?;
    let source = match rest.first().map(String::as_str) {
        Some("--text") => match &rest[1..] {
            [text] => Source::Text(text.clone()),
            [] => return Err(Usage("--text needs a value")),
            [_, extra, ..] => {
                return Err(Usage(format!(
                    "--text takes one TEXT and no other source or option (got {extra})"
                )));
            }
        },
        Some("--stdin") if rest.len() == 1 => {
            let mut text = String::new();
            std::io::stdin()
                .take(MAX_TEXT as u64 + 1)
                .read_to_string(&mut text)
                .context("cannot read text from stdin")?;
            Source::Text(text)
        }
        Some("--clipboard-image") if rest.len() == 1 => Source::ClipboardImage,
        Some(_) => {
            let copy = rest.iter().any(|a| a == "--copy");
            let values: Vec<String> = rest
                .iter()
                .filter(|a| *a != "--copy")
                .flat_map(|a| input::split_pasted(a))
                .collect();
            if let Some(flag) = values.iter().find(|v| v.starts_with("--")) {
                return Err(Usage(format!(
                    "{flag} cannot follow other clip add arguments; give one source per add"
                )));
            }
            if values.is_empty() {
                return Err(Usage(
                    "clip add needs PATH, --text, --stdin or --clipboard-image",
                ));
            }
            Source::Paths { values, copy }
        }
        None => {
            return Err(Usage(
                "clip add needs PATH, --text, --stdin or --clipboard-image",
            ));
        }
    };
    if let Source::Text(text) = &source {
        if text.trim().is_empty() {
            return Err(Usage("text is empty"));
        }
        if text.len() > MAX_TEXT {
            return Err(Usage("text is larger than 1 MiB"));
        }
    }
    Ok((source, label))
}

#[cfg(windows)]
fn clipboard_image() -> Result<std::path::PathBuf> {
    crate::clipboard::read_image()?
        .context("the clipboard has no image; copy one first or pass its path")
}

#[cfg(not(windows))]
fn clipboard_image() -> Result<std::path::PathBuf> {
    anyhow::bail!("--clipboard-image is available on Windows; paste the image path instead")
}

fn add(home: &Path, rest: &[String], json: bool) -> Outcome {
    let (source, label) = parse_add(rest)?;
    // Validate every input before touching the index, so one bad path saves nothing.
    let planned: Vec<(Kind, Option<std::path::PathBuf>, Option<String>, bool)> = match source {
        Source::Text(text) => vec![(Kind::Text, None, Some(text), false)],
        Source::ClipboardImage => vec![(Kind::Image, Some(clipboard_image()?), None, false)],
        Source::Paths { values, copy } => values
            .iter()
            .map(|v| {
                let path = input::resolve(v)?;
                let kind = if input::is_image(&path) {
                    Kind::Image
                } else {
                    Kind::File
                };
                Ok((kind, Some(path), None, copy))
            })
            .collect::<Result<_>>()?,
    };
    let added = store::update(home, |index| {
        let mut added = Vec::new();
        for (kind, path, text, copy) in planned {
            let id = index.allocate_id();
            let path = match (path, copy) {
                (Some(original), true) => match copy_in(home, &id, &original) {
                    Ok(copied) => Some(copied),
                    Err(error) => {
                        // Nothing is saved on error, so drop the copies made for this add.
                        for done in &added {
                            if let Entry {
                                path: Some(p),
                                owned: true,
                                ..
                            } = done
                            {
                                let _ = std::fs::remove_file(p);
                            }
                        }
                        return Err(error);
                    }
                },
                (path, _) => path,
            };
            let entry = Entry {
                id,
                kind,
                label: label.clone(),
                created_at_unix_ms: store::now_ms(),
                path: path.map(|p| p.to_string_lossy().into_owned()),
                text,
                owned: copy,
            };
            index.entries.push(entry.clone());
            added.push(entry);
        }
        Ok(added)
    })?;
    if json {
        print_result(json!({ "added": added.iter().map(entry_json).collect::<Vec<_>>() }));
    } else {
        for entry in &added {
            println!("added {}", line(entry));
        }
    }
    Ok(0)
}

fn copy_in(home: &Path, id: &str, original: &Path) -> Result<std::path::PathBuf> {
    let dir = store::files_dir(home);
    std::fs::create_dir_all(&dir)?;
    let name = original
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let target = dir.join(format!("{id}-{name}"));
    std::fs::copy(original, &target)
        .with_context(|| format!("cannot copy {} into the clip store", original.display()))?;
    Ok(target)
}

fn entry_json(entry: &Entry) -> Value {
    let mut value = serde_json::to_value(entry).unwrap_or(Value::Null);
    if let Some(path) = &entry.path {
        value["exists"] = json!(Path::new(path).is_file());
    }
    value
}

fn preview(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut short: String = flat.chars().take(PREVIEW).collect();
    if flat.chars().count() > PREVIEW {
        short.push('…');
    }
    format!("\"{short}\"")
}

fn age(ms: u64) -> String {
    let secs = store::now_ms().saturating_sub(ms) / 1000;
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

fn line(entry: &Entry) -> String {
    let body = match (&entry.path, &entry.text) {
        (Some(path), _) if !Path::new(path).is_file() => format!("{path} (missing)"),
        (Some(path), _) => path.clone(),
        (None, Some(text)) => preview(text),
        (None, None) => String::new(),
    };
    let label = entry
        .label
        .as_ref()
        .map(|l| format!("  [{l}]"))
        .unwrap_or_default();
    format!(
        "{:<5} {:<5} {:>8}  {body}{label}",
        entry.id,
        entry.kind.as_str(),
        age(entry.created_at_unix_ms)
    )
}

fn list(home: &Path, rest: &[String], json: bool) -> Outcome {
    let kind = match rest {
        [] => None,
        [flag, value] if flag == "--kind" => {
            Some(Kind::parse(value).ok_or_else(|| Usage("--kind must be image, file or text"))?)
        }
        _ => {
            return Err(Usage(
                "usage: crew clip list [--kind image|file|text] [--json]",
            ));
        }
    };
    let index = store::load(home)?;
    let entries: Vec<&Entry> = index
        .entries
        .iter()
        .filter(|e| kind.is_none_or(|k| e.kind == k))
        .collect();
    if json {
        print_result(json!({
            "store": home.to_string_lossy(),
            "entries": entries.iter().map(|e| entry_json(e)).collect::<Vec<_>>(),
        }));
    } else if entries.is_empty() {
        println!("no clips yet; add one with `crew clip add PATH` or `crew clip add --text TEXT`");
    } else {
        for entry in entries {
            println!("{}", line(entry));
        }
    }
    Ok(0)
}

fn one_id<'a>(rest: &'a [String], usage_text: &str) -> std::result::Result<&'a str, Fail> {
    match rest {
        [id] => Ok(id),
        _ => Err(Usage(format!("usage: {usage_text}"))),
    }
}

fn find<'a>(index: &'a Index, id: &str) -> std::result::Result<&'a Entry, Fail> {
    index
        .find(id)
        .ok_or_else(|| Fail::Runtime(anyhow::anyhow!("no clip {id}; see `crew clip list`")))
}

fn show(home: &Path, rest: &[String], json: bool, path_only: bool) -> Outcome {
    let usage_text = if path_only {
        "crew clip path ID"
    } else {
        "crew clip show ID [--json]"
    };
    let id = one_id(rest, usage_text)?;
    let index = store::load(home)?;
    let entry = if path_only {
        index.find_path(id).ok_or_else(|| {
            Fail::Runtime(anyhow::anyhow!(
                "no clip with a path for {id}; see `crew clip list`"
            ))
        })?
    } else {
        find(&index, id)?
    };
    if json {
        print_result(entry_json(entry));
        return Ok(0);
    }
    match (&entry.path, &entry.text) {
        (Some(path), _) => {
            if !Path::new(path).is_file() {
                eprintln!("crew clip: warning: {path} no longer exists");
            }
            println!("{path}");
        }
        (None, Some(_)) if path_only => {
            return Err(Usage(format!(
                "{} is text and has no path; use `crew clip show`",
                entry.id
            )));
        }
        (None, Some(text)) => print!("{text}"),
        (None, None) => {}
    }
    Ok(0)
}

fn pane_target(rest: &[String]) -> std::result::Result<(usize, Vec<String>), Fail> {
    let mut pane = None;
    let mut out = Vec::new();
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let chosen = match arg.as_str() {
            "--pane" => {
                let value = it.next().ok_or_else(|| Usage("--pane needs a pane id"))?;
                crate::api::parse_pane_id(value)
                    .ok_or_else(|| Usage(format!("invalid pane id: {value}")))?
            }
            "--current" => super::current_pane()
                .ok_or_else(|| Usage("--current only works inside a Crew pane"))?,
            _ => {
                out.push(arg.clone());
                continue;
            }
        };
        if pane.replace(chosen).is_some() {
            return Err(Usage("give one of --pane or --current"));
        }
    }
    let pane = pane
        .or_else(super::current_pane)
        .ok_or_else(|| Usage("paste needs --pane pN outside a Crew pane"))?;
    Ok((pane, out))
}

fn paste(home: &Path, rest: &[String], json: bool) -> Outcome {
    let (pane, rest) = pane_target(rest)?;
    let id = one_id(&rest, "crew clip paste ID [--pane pN|--current]")?;
    let index = store::load(home)?;
    let entry = find(&index, id)?;
    let text = match (&entry.path, &entry.text) {
        (Some(path), _) => input::quote_for_pane(path),
        (None, Some(text)) => input::clean_for_paste(text),
        (None, None) => return Err(Usage(format!("{} is empty", entry.id))),
    };
    let request = crate::api::Request::PanePaste { pane, text };
    match crate::client::request(request) {
        Ok(_) => {
            let pane_id = crate::api::pane_id_str(pane);
            if json {
                print_result(json!({ "pasted": entry.id, "pane_id": pane_id }));
            } else {
                println!(
                    "pasted {} into {pane_id} (press Enter there to send it)",
                    entry.id
                );
            }
            Ok(0)
        }
        Err(error) => Ok(super::print_api_error(&error, json, "clip")),
    }
}

fn remove(home: &Path, rest: &[String], json: bool) -> Outcome {
    let all = rest.iter().any(|a| a == "--all");
    let ids: Vec<&String> = rest.iter().filter(|a| *a != "--all").collect();
    if all != ids.is_empty() {
        return Err(Usage("usage: crew clip rm ID... | --all"));
    }
    let removed = store::update(home, |index| {
        let doomed: Vec<String> = if all {
            index.entries.iter().map(|e| e.id.clone()).collect()
        } else {
            ids.iter()
                .map(|id| {
                    index
                        .find(id)
                        .map(|e| e.id.clone())
                        .with_context(|| format!("no clip {id}; nothing was removed"))
                })
                .collect::<Result<_>>()?
        };
        let (gone, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut index.entries)
            .into_iter()
            .partition(|e| doomed.contains(&e.id));
        index.entries = kept;
        Ok(gone)
    })?;
    for entry in removed.iter().filter(|e| e.owned) {
        if let Some(path) = &entry.path
            && let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("crew clip: could not delete {path}: {e}");
        }
    }
    let ids: Vec<&str> = removed.iter().map(|e| e.id.as_str()).collect();
    if json {
        print_result(json!({ "removed": ids }));
    } else if ids.is_empty() {
        println!("nothing to remove");
    } else {
        println!("removed {}", ids.join(" "));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn add_parsing_covers_sources_and_rejects_mistakes() {
        let (source, label) = parse_add(&args(&["--text", "hello", "--label", "note"])).unwrap();
        assert!(matches!(source, Source::Text(t) if t == "hello"));
        assert_eq!(label.as_deref(), Some("note"));
        let (source, _) = parse_add(&args(&["\"a b.png\"\nc.png", "--copy"])).unwrap();
        assert!(
            matches!(source, Source::Paths { values, copy: true } if values == ["a b.png", "c.png"])
        );
        assert!(parse_add(&args(&[])).is_err());
        assert!(parse_add(&args(&["--text"])).is_err());
        assert!(parse_add(&args(&["--text", "  "])).is_err());
        assert!(parse_add(&args(&["a.png", "--bogus"])).is_err());
        assert!(parse_add(&args(&["--label", "a", "--label", "b", "x"])).is_err());
        assert!(parse_add(&args(&["--label", "bad\nlabel", "x"])).is_err());
    }

    #[test]
    fn previews_are_single_line_and_bounded() {
        let text = "line one\nline two ".repeat(20);
        let shown = preview(&text);
        assert!(!shown.contains('\n'));
        assert!(shown.ends_with("…\""));
        assert_eq!(preview("hi"), "\"hi\"");
    }
}
