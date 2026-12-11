//! "Export logs": what a user sends when something went wrong. One ZIP, saved where they choose,
//! with the details (version, Windows, Office, components), the last jobs (which tool,
//! how many files, what failed) and the logs. Nothing in it names a file or a person:
//! the user's folder is `%USERPROFILE%` and every file path is `<file>.ext`. Nothing is
//! sent anywhere; the user decides whether to attach the file to a message.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The tool logs are cut to their last part: what led up to a problem.
const TOOL_LOG_TAIL: usize = 256 * 1024;

/// Every file or folder path in `text` replaced: a file by `<file>` and its extension
/// (`<file>.pdf`), a folder by `<folder>`. A path starts at a drive (`C:\`), a share
/// (`\\server`) or `%USERPROFILE%`; names may have spaces, so a file's path ends at the
/// first extension followed by something that isn't more path.
pub fn scrub_paths(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut copied = 0;
    while i < b.len() {
        let starts = if b[i].is_ascii_alphabetic() && b.get(i + 1) == Some(&b':') && matches!(b.get(i + 2), Some(b'\\') | Some(b'/')) {
            i == 0 || !b[i - 1].is_ascii_alphanumeric()
        } else {
            b[i..].starts_with(b"\\\\") && b.get(i + 2).is_some_and(|c| c.is_ascii_alphanumeric()) || b[i..].starts_with(b"%USERPROFILE%")
        };
        if !starts {
            i += 1;
            continue;
        }
        let (end, ext) = path_end(text, i);
        out.push_str(&text[copied..i]);
        match ext {
            Some(e) => {
                out.push_str("<file>.");
                out.push_str(e);
            }
            None => out.push_str("<folder>"),
        }
        i = end;
        copied = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Where the path starting at `start` ends, and its file's extension if it has one.
fn path_end(text: &str, start: usize) -> (usize, Option<&str>) {
    let b = text.as_bytes();
    let stop = |c: u8| matches!(c, b'"' | b'\'' | b'<' | b'>' | b'|' | b'\r' | b'\n' | b'\t');
    let mut j = start;
    while j < b.len() && !stop(b[j]) {
        if b[j] == b'.' {
            let e0 = j + 1;
            let mut k = e0;
            while k < b.len() && b[k].is_ascii_alphanumeric() && k - e0 < 6 {
                k += 1;
            }
            let after = b.get(k).copied();
            let ends = after.is_none_or(|c| !(c == b'\\' || c == b'/' || c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'_'));
            if k > e0 && k - e0 <= 5 && ends {
                return (k, Some(&text[e0..k]));
            }
        }
        j += 1;
    }
    // A folder: its last part ends at a space, comma or semicolon (a folder's own name
    // with spaces can't be told from the words after it).
    let last_sep = (start..j).rev().find(|&k| b[k] == b'\\' || b[k] == b'/').unwrap_or(start);
    let end = (last_sep..j).find(|&k| matches!(b[k], b' ' | b',' | b';')).unwrap_or(j);
    let mut end = end;
    while end > start && b[end - 1] == b':' {
        end -= 1;
    }
    (end, None)
}

/// What a log may show: the user's folder hidden, then every path but the app's own
/// (its data folder, as `%MQKIT%`: engines and versions say what was installed).
fn clean(text: &str) -> String {
    let data = crate::applog::redact(&crate::paths::data_dir().to_string_lossy());
    scrub_paths(&replace_ignore_case(&crate::applog::redact(text), &data, "%MQKIT%"))
}

fn replace_ignore_case(text: &str, what: &str, with: &str) -> String {
    if what.len() < 4 {
        return text.to_string();
    }
    let (lower, needle) = (text.to_lowercase(), what.to_lowercase());
    if lower.len() != text.len() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (i, _) in lower.match_indices(&needle) {
        out.push_str(&text[last..i]);
        out.push_str(with);
        last = i + needle.len();
    }
    out.push_str(&text[last..]);
    out
}

/// The last jobs, without names: when, which tool, how many files, how it ended.
fn recent_jobs() -> String {
    let h = crate::state::get_internal("history");
    let mut out = String::new();
    for e in h.as_array().map(|a| a.iter().take(30).collect::<Vec<_>>()).unwrap_or_default() {
        let s = &e["summary"];
        out.push_str(&format!(
            "{} {} files {} ok {} failed {} skipped {}\n",
            e["at"].as_str().unwrap_or(""),
            e["tool"].as_str().unwrap_or(""),
            e["files"],
            s["ok"],
            s["failed"],
            s["skipped"]
        ));
    }
    out
}

fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = text.len() - max;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    // From the start of a line.
    match text[at..].find('\n') {
        Some(n) => &text[at + n + 1..],
        None => &text[at..],
    }
}

/// Where the Save dialog starts: the Desktop, with a name that says what and when.
pub fn suggested_path() -> PathBuf {
    let (date, time) = crate::state::local_date_time();
    crate::winutil::desktop_dir().join(format!("MQKit-logs-{date}-{}.zip", time.replace('-', "")))
}

/// Writes the ZIP where the user chose (with `.zip` added when the name has none).
pub fn export_logs(details: &str, chosen: &Path) -> Result<PathBuf, String> {
    let mut path = chosen.to_path_buf();
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        path.as_mut_os_string().push(".zip");
    }
    write_zip(&path, details).map_err(|e| e.to_string())?;
    crate::applog!("logs exported");
    Ok(path)
}

fn write_zip(path: &Path, details: &str) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut add = |name: &str, text: &str| -> std::io::Result<()> {
        zip.start_file(name, opts).map_err(std::io::Error::other)?;
        zip.write_all(text.as_bytes())
    };
    add("details.txt", &format!("{}\n\nLast jobs (newest first):\n{}", clean(details), recent_jobs()))?;
    let logs = crate::paths::logs_dir();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&logs).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    entries.sort();
    for p in entries {
        let Some(file_name) = p.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        if !file_name.ends_with(".log") || !p.is_file() {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        if text.trim().is_empty() {
            continue;
        }
        let inside = if file_name.starts_with("app") { file_name.clone() } else { format!("tools/{file_name}") };
        add(&inside, &clean(tail(&text, TOOL_LOG_TAIL)))?;
    }
    zip.finish().map_err(std::io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::scrub_paths;

    #[test]
    fn paths_lose_their_names() {
        assert_eq!(scrub_paths(r"open C:\Users\ana\Desktop\contract 2026.pdf: failed"), "open <file>.pdf: failed");
        assert_eq!(scrub_paths(r#"input "D:\Acte\contract.docx" not found"#), r#"input "<file>.docx" not found"#);
        assert_eq!(scrub_paths(r"%USERPROFILE%\AppData\Local\com.mqkit.app\engines\ffmpeg\9.0.2\ffmpeg.exe ok"), "<file>.exe ok");
        assert_eq!(scrub_paths(r"work in C:\Temp\mqkit, done"), "work in <folder>, done");
        assert_eq!(scrub_paths(r"saved in D:\Acte\Firma: ok"), "saved in <folder>: ok");
        assert_eq!(scrub_paths(r"\\server\share\Plan 2027.xlsx copied"), "<file>.xlsx copied");
        // The app's own folder stays.
        assert_eq!(scrub_paths(r"installed in %MQKIT%\engines\ffmpeg\9.0.2"), r"installed in %MQKIT%\engines\ffmpeg\9.0.2");
        // Not paths.
        assert_eq!(scrub_paths("ratio 3:4, version 1.2.0, ID:12"), "ratio 3:4, version 1.2.0, ID:12");
    }
}
