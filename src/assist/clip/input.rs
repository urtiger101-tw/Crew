//! Turns what a user pastes into clean paths: quotes from "Copy as path", `file://` URLs,
//! several paths on separate lines and a leading `~`.
use anyhow::{Result, bail};
use std::path::PathBuf;

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"];

/// Splits one pasted argument into its non-empty lines, each cleaned of quotes.
pub fn split_pasted(arg: &str) -> Vec<String> {
    arg.lines()
        .map(|line| strip_quotes(line.trim()).to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

fn strip_quotes(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner.trim();
        }
    }
    value
}

/// Decodes `%XX`; `None` when the bytes are not UTF-8 (a path we could not name faithfully).
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// `file:///C:/a%20b.png` -> `C:/a b.png`; `file:///home/a.png` -> `/home/a.png`;
/// `file://server/share/a.png` -> `\\server\share\a.png` (Windows only).
/// `Ok(None)` when `value` is not a file URL.
fn from_file_url(value: &str) -> Result<Option<String>> {
    let Some(rest) = value
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file://"))
        .map(|_| &value[7..])
    else {
        return Ok(None);
    };
    let Some(decoded) = percent_decode(rest) else {
        bail!("the file URL does not decode to UTF-8: {value}");
    };
    let path = match decoded.strip_prefix("localhost/") {
        Some(local) => format!("/{local}"),
        None => decoded,
    };
    let bytes = path.as_bytes();
    // `/C:/...` is a Windows drive path.
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        return Ok(Some(path[1..].to_string()));
    }
    if path.starts_with('/') {
        return Ok(Some(path));
    }
    // Anything else names a host: a network share.
    if cfg!(windows) {
        return Ok(Some(format!(r"\\{}", path.replace('/', r"\"))));
    }
    bail!("file URLs with a host name are not supported here: {value}")
}

/// Text for a pane: CRLF and CR become LF, trailing newlines are dropped (a copied line
/// usually ends with one) and other control characters (ESC, ^C, ...) are removed.
pub fn clean_for_paste(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    unified
        .trim_end_matches('\n')
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Resolves one cleaned path to an existing, absolute file path.
pub fn resolve(value: &str) -> Result<PathBuf> {
    let text = from_file_url(value)?.unwrap_or_else(|| value.to_string());
    let path = match text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        Some(rest) => match dirs::home_dir() {
            Some(home) => home.join(rest),
            None => PathBuf::from(&text),
        },
        None => PathBuf::from(&text),
    };
    let path = std::path::absolute(&path)?;
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(path),
        Ok(_) => bail!("not a file: {}", path.display()),
        Err(_) => bail!("file not found: {}", path.display()),
    }
}

pub fn is_image(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// A path typed into a pane: quoted when it contains whitespace so agents read one token.
pub fn quote_for_pane(path: &str) -> String {
    if path.chars().any(char::is_whitespace) {
        format!("\"{path}\"")
    } else {
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_lines_lose_quotes_and_blanks() {
        assert_eq!(
            split_pasted("\"C:\\a b\\x.png\"\r\n\r\n 'y.jpg' \n"),
            vec!["C:\\a b\\x.png".to_string(), "y.jpg".to_string()]
        );
        assert!(split_pasted("  \n").is_empty());
    }

    #[test]
    fn file_urls_decode_and_drop_the_drive_slash() {
        let url = |v: &str| from_file_url(v).unwrap();
        assert_eq!(
            url("file:///C:/My%20Pics/a.png").as_deref(),
            Some("C:/My Pics/a.png")
        );
        assert_eq!(
            url("FILE:///home/u/a.png").as_deref(),
            Some("/home/u/a.png")
        );
        assert_eq!(
            url("file://localhost/home/a.png").as_deref(),
            Some("/home/a.png")
        );
        assert_eq!(url("/plain/path"), None);
        assert!(from_file_url("file:///%FF.png").is_err());
        if cfg!(windows) {
            assert_eq!(
                url("file://server/share/x.png").as_deref(),
                Some(r"\\server\share\x.png")
            );
            assert_eq!(
                url("file://localhostfoo/x.png").as_deref(),
                Some(r"\\localhostfoo\x.png")
            );
        } else {
            assert!(from_file_url("file://server/share/x.png").is_err());
        }
        assert_eq!(percent_decode("100%").as_deref(), Some("100%"));
        assert_eq!(percent_decode("%e4%b8%ad").as_deref(), Some("中"));
    }

    #[test]
    fn paste_text_keeps_lines_and_drops_controls() {
        assert_eq!(clean_for_paste("echo hi\r\n"), "echo hi");
        assert_eq!(clean_for_paste("a\rb\n\tc\x1b[2J\x03"), "a\nb\n\tc[2J");
    }

    #[test]
    fn resolve_requires_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("crew-clip-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("shot.PNG");
        std::fs::write(&file, b"x").unwrap();
        let resolved = resolve(&file.to_string_lossy()).unwrap();
        assert!(is_image(&resolved));
        assert!(resolve(&dir.to_string_lossy()).is_err());
        assert!(resolve(&dir.join("missing.png").to_string_lossy()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pane_quoting_only_when_needed() {
        assert_eq!(quote_for_pane("/a/b.png"), "/a/b.png");
        assert_eq!(quote_for_pane("C:\\a b\\c.png"), "\"C:\\a b\\c.png\"");
    }
}
