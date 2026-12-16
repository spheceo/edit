//! What's written in a file the person dropped in (uploads.ts `words`, `read_upload`): a PDF, a Doc, a text file kept
//! as one of the project's files (uploads.rs). `read_upload` with no name lists them; with one (exact, else the first
//! whose name holds it, newest first) it reads its words, at most 60,000 characters.
//!
//! Plain text is read as it is. On a Mac, documents go through `textutil` and a PDF's text is Spotlight's own reading
//! (`mdls kMDItemTextContent`). Elsewhere a PDF goes through poppler's `pdftotext`, Word and OpenDocument files are read
//! from the XML inside them (`unzip -p`), and HTML and RTF have their markup taken out here. Each program is ended
//! after two minutes.

use std::path::Path;
use std::time::Duration;

use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::common::blocking;
use crate::uploads::{self, DOCUMENTS, PLAIN};

/// The most of a file's words given at once.
const MOST: usize = 60_000;
/// The longest a reading program may take.
const READ_TIME: Duration = Duration::from_secs(120);

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A program's output, or why not (its last line of complaint).
fn run(argv: &[&str]) -> Result<String, String> {
    let argv: Vec<String> = argv.iter().map(|one| (*one).to_owned()).collect();
    match crate::process::run(&argv, READ_TIME) {
        Ok(done) if done.status.success() => Ok(done.stdout_text()),
        Ok(done) => Err(crate::process::last_line(&done.stderr_text(), "it failed")),
        Err(error) => Err(error.to_string()),
    }
}

/// A kept file's words, for the agent (blocking: it may run a program).
pub fn words(path: &Path) -> Result<String, String> {
    let ext = crate::media::extension(path);
    let name = file_name(path);
    let shown = path.to_string_lossy().into_owned();
    if PLAIN.contains(&ext.as_str()) {
        let bytes =
            std::fs::read(path).map_err(|error| format!("{name} couldn't be read: {error}"))?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let document = DOCUMENTS.contains(&ext.as_str());
    if cfg!(target_os = "macos") {
        if document {
            return run(&["/usr/bin/textutil", "-convert", "txt", "-stdout", &shown])
                .map_err(|why| format!("{name} couldn't be read: {why}"));
        }
        if ext == "pdf" {
            // Spotlight's own reading of the PDF, when it has one.
            let said = run(&[
                "/usr/bin/mdls",
                "-raw",
                "-name",
                "kMDItemTextContent",
                &shown,
            ])
            .unwrap_or_default();
            if !said.trim().is_empty() && said.trim() != "(null)" {
                return Ok(said);
            }
            return Err(format!("{name}'s text isn't readable here (a scanned PDF, or not indexed yet): ask the user what's in it"));
        }
    } else if document || ext == "pdf" {
        return elsewhere(path, &ext, &name);
    }
    Err(format!(
        "{name} is a {} file: its words can't be read",
        if ext.is_empty() { "binary" } else { &ext }
    ))
}

/// A document's words off a Mac.
fn elsewhere(path: &Path, ext: &str, name: &str) -> Result<String, String> {
    let shown = path.to_string_lossy().into_owned();
    let unreadable = |why: String| format!("{name} couldn't be read: {why}");
    if ext == "pdf" {
        if crate::process::which("pdftotext").is_none() {
            return Err(unreadable(
                "pdftotext isn't installed (sudo apt install poppler-utils)".to_owned(),
            ));
        }
        let said =
            run(&["pdftotext", "-layout", "-enc", "UTF-8", &shown, "-"]).map_err(unreadable)?;
        if said.trim().is_empty() {
            return Err(format!(
                "{name}'s text isn't readable here (a scanned PDF): ask the user what's in it"
            ));
        }
        return Ok(said);
    }
    let inside = match ext {
        "docx" => Some("word/document.xml"),
        "odt" => Some("content.xml"),
        _ => None,
    };
    if let Some(inside) = inside {
        if crate::process::which("unzip").is_none() {
            return Err(unreadable("unzip isn't installed".to_owned()));
        }
        return run(&["unzip", "-p", &shown, inside])
            .map(|xml| text_of(&xml))
            .map_err(unreadable);
    }
    if ext == "html" || ext == "htm" {
        let bytes = std::fs::read(path).map_err(|error| unreadable(error.to_string()))?;
        return Ok(text_of(&String::from_utf8_lossy(&bytes)));
    }
    if ext == "rtf" {
        let bytes = std::fs::read(path).map_err(|error| unreadable(error.to_string()))?;
        // Latin-1: each byte its own character.
        let latin: String = bytes.iter().map(|byte| char::from(*byte)).collect();
        return Ok(rtf_text(&latin));
    }
    Err(unreadable(format!(
        "a .{ext} file needs a Mac to read: ask the user to send it as .docx or .pdf"
    )))
}

fn replaced(text: &str, pattern: &str, with: &str) -> String {
    regex::Regex::new(pattern).map_or_else(
        |_| text.to_owned(),
        |re| re.replace_all(text, with).into_owned(),
    )
}

/// XML or HTML's text: a line for each paragraph, break and cell, the tags gone, the entities read.
pub fn text_of(markup: &str) -> String {
    let text = replaced(
        markup,
        r"(?is)<script\b.*?</script>|<style\b.*?</style>",
        "",
    );
    let text = replaced(
        &text,
        r"(?i)</(w:p|text:p|text:h|p|div|li|tr|h[1-6])>|<(w:br|w:tab|text:line-break|br)\b[^>]*>",
        "\n",
    );
    let text = replaced(&text, r"<[^>]+>", "");
    let entities = regex::Regex::new(r"(?i)&(#x?[0-9a-f]+|[a-z]+);");
    let text = match entities {
        Ok(re) => re
            .replace_all(&text, |found: &regex::Captures| {
                let whole = found.get(0).map_or("", |m| m.as_str()).to_owned();
                let name = found.get(1).map_or("", |m| m.as_str());
                if let Some(code) = name.strip_prefix('#') {
                    let number = match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => code.parse::<u32>().ok(),
                    };
                    return number.and_then(char::from_u32).map_or(whole, String::from);
                }
                match name.to_lowercase().as_str() {
                    "amp" => "&".to_owned(),
                    "lt" => "<".to_owned(),
                    "gt" => ">".to_owned(),
                    "quot" => "\"".to_owned(),
                    "apos" => "'".to_owned(),
                    "nbsp" => " ".to_owned(),
                    _ => whole,
                }
            })
            .into_owned(),
        Err(_) => text,
    };
    tidy(&text)
}

fn tidy(text: &str) -> String {
    let text = replaced(text, r"[ \t]+\n", "\n");
    replaced(&text, r"\n{3,}", "\n\n").trim().to_owned()
}

/// Groups whose words aren't the document's: tables of fonts and colours, styles, pictures, its metadata.
const RTF_SKIPPED: [&str; 17] = [
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "header",
    "footer",
    "listtable",
    "listoverridetable",
    "generator",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "xmlnstbl",
    "rsidtbl",
    "object",
];

/// An RTF file's words: group by group, the control words read for breaks, tabs and characters, the skipped groups
/// dropped.
pub fn rtf_text(rtf: &str) -> String {
    let chars: Vec<char> = rtf.chars().collect();
    let mut out = String::new();
    let mut groups: Vec<bool> = Vec::new();
    let mut skipping = false;
    let mut at = 0;
    while let Some(&char) = chars.get(at) {
        if char == '{' {
            groups.push(skipping);
            at += 1;
        } else if char == '}' {
            skipping = groups.pop().unwrap_or(false);
            at += 1;
        } else if char == '\\' {
            let next = chars.get(at + 1).copied().unwrap_or(' ');
            if next == '\'' {
                let hex: String = chars.iter().skip(at + 2).take(2).collect();
                if !skipping {
                    if let Ok(code) = u8::from_str_radix(&hex, 16) {
                        out.push(char::from(code));
                    }
                }
                at += 4;
            } else if next == '*' {
                skipping = true;
                at += 2;
            } else if matches!(next, '\\' | '{' | '}') {
                if !skipping {
                    out.push(next);
                }
                at += 2;
            } else {
                let mut end = at + 1;
                while chars.get(end).is_some_and(char::is_ascii_alphabetic) {
                    end += 1;
                }
                if end == at + 1 {
                    at += 2;
                    continue;
                }
                let name: String = chars.iter().skip(at + 1).take(end - at - 1).collect();
                let mut number = String::new();
                if chars.get(end) == Some(&'-') {
                    number.push('-');
                    end += 1;
                }
                while let Some(digit) = chars.get(end).filter(|one| one.is_ascii_digit()) {
                    number.push(*digit);
                    end += 1;
                }
                if chars.get(end) == Some(&' ') {
                    end += 1;
                }
                at = end;
                if RTF_SKIPPED.contains(&name.as_str()) {
                    skipping = true;
                } else if skipping {
                    continue;
                } else if name == "par" || name == "line" {
                    out.push('\n');
                } else if name == "tab" {
                    out.push('\t');
                } else if name == "u" {
                    if let Ok(code) = number.parse::<i32>() {
                        let code = if code < 0 { code + 65_536 } else { code };
                        if let Some(one) = u32::try_from(code).ok().and_then(char::from_u32) {
                            out.push(one);
                        }
                        // The character shown by readers that don't know \u.
                        if !matches!(chars.get(at), Some('\\' | '{')) {
                            at += 1;
                        }
                    }
                }
            }
        } else {
            if !skipping && char != '\r' && char != '\n' {
                out.push(char);
            }
            at += 1;
        }
    }
    tidy(&out)
}

pub async fn read_upload(call: ToolCall) -> Answer {
    let name = call
        .string("name")
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let dir = call.app.store.uploads_dir(&call.project);
    let said = blocking(move || {
        let files: Vec<uploads::Uploaded> = uploads::list(&dir)
            .into_iter()
            .filter(|entry| {
                entry
                    .file
                    .as_deref()
                    .is_some_and(|file| Path::new(file).is_file())
            })
            .collect();
        if name.is_empty() {
            if files.is_empty() {
                return Ok(
                    "the user hasn't uploaded any files other than media to this project"
                        .to_owned(),
                );
            }
            return Ok(files
                .iter()
                .map(|entry| {
                    let size = entry
                        .file
                        .as_deref()
                        .and_then(|file| std::fs::metadata(file).ok())
                        .map_or(0, |meta| meta.len());
                    format!("\"{}\" ({} KB)", entry.name, (size as f64 / 1024.0).round())
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let lowered = name.to_lowercase();
        let found = files
            .iter()
            .rev()
            .find(|entry| entry.name == name)
            .or_else(|| {
                files
                    .iter()
                    .rev()
                    .find(|entry| entry.name.to_lowercase().contains(&lowered))
            })
            .ok_or_else(|| {
                format!("no uploaded file \"{name}\" (read_upload with no name lists them)")
            })?;
        let said = words(Path::new(found.file.as_deref().unwrap_or_default()))?;
        let count = said.chars().count();
        Ok(if count > MOST {
            format!(
                "{}\n… (cut at 60,000 characters of {count})",
                said.chars().take(MOST).collect::<String>()
            )
        } else {
            said
        })
    })
    .await?;
    Ok(text(said))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_read_as_its_words() {
        let xml = "<w:p><w:r><w:t>Case 1 &amp; 2</w:t></w:r></w:p><w:p><w:t>Officer&#39;s report&#x21;</w:t></w:p>";
        assert_eq!(text_of(xml), "Case 1 & 2\nOfficer's report!");
        let html =
            "<html><style>p{}</style><p>One</p><br><div>Two &nbsp;</div><script>x()</script>";
        assert_eq!(text_of(html), "One\n\nTwo");
    }

    #[test]
    fn rtf_is_read_as_its_words() {
        let rtf = r"{\rtf1\ansi{\fonttbl{\f0 Helvetica;}}{\colortbl;\red0;}\f0 Hello\par World\tab caf\'e9 \u8212? end\{x\}}";
        assert_eq!(rtf_text(rtf), "Hello\nWorld\tcafé — end{x}");
    }

    #[test]
    fn plain_text_is_read_as_it_is() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else { return };
        let path = dir.path().join("notes.txt");
        assert!(std::fs::write(&path, "the brief").is_ok());
        assert_eq!(words(&path).ok().as_deref(), Some("the brief"));
        let other = dir.path().join("blob.bin");
        assert!(std::fs::write(&other, [0_u8, 1]).is_ok());
        assert!(words(&other).is_err_and(|why| why.contains("bin file")));
    }
}
