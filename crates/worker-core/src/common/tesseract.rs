//! Tesseract (the `tesseract` engine: the program and a text model per language of the
//! app), for reading text on page pictures. More exact than the reader built into Windows,
//! and it knows each language's letters (ă, ß, ł, é…) without a language installed in
//! Windows. Its words come back in the same form as Windows' (`winrt::OcrWord`).

use super::winrt::OcrWord;
use contract::{FileError, Request};
use image::GrayImage;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// The engine's folder, when it is installed.
pub fn dir(req: &Request) -> Option<PathBuf> {
    req.engines.get("tesseract").map(|e| e.path.clone()).filter(|p| p.join("tesseract.exe").is_file())
}

/// The model for a language (ISO 639-1, "ro"), when the engine has it.
pub fn model(dir: &Path, iso: &str) -> Option<&'static str> {
    let code = match iso.to_ascii_lowercase().as_str() {
        "en" => "eng",
        "ro" => "ron",
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "pl" => "pol",
        "tr" => "tur",
        "ru" => "rus",
        "zh" => "chi_sim",
        "ja" => "jpn",
        _ => return None,
    };
    dir.join("tessdata").join(format!("{code}.traineddata")).is_file().then_some(code)
}

/// Lines of words found in an encoded image, read with `model` at `dpi`. A word read as
/// signs only (a lone "1" or "0" in a table's cell comes out as "]" or "$)") is read again
/// on its own, as one word; it is taken when that reading has a letter or a digit.
pub fn read(dir: &Path, image: &[u8], model: &str, dpi: f64, threads: u32) -> Result<Vec<Vec<OcrWord>>, FileError> {
    let mut gray = image::load_from_memory(image).map_err(super::img::img_err)?.to_luma8();
    remove_rules(&mut gray, dpi);
    let mut lines = parse_tsv(&run(dir, &gray, model, "3", dpi, threads, &[])?);
    // One black-and-white threshold for the whole page loses the text on a coloured or
    // shaded part (an ID card on a white page, a shadow across a photo): there the page is
    // read with a threshold for each place too. Not always: that one loses white text on a
    // dark band (a table's header). The reading with clearly more sure text is kept.
    let (all, sure) = sure_letters(&lines);
    if uneven_background(&gray, dpi) || (all > 0.0 && sure < all * 0.75) {
        let mut local = parse_tsv(&run(dir, &gray, model, "3", dpi, threads, &["-c", "thresholding_method=2"])?);
        let (l_all, l_sure) = sure_letters(&local);
        // Mostly guesses: marks of a photo or a pattern, not text.
        if l_sure > sure * 1.05 + 3.0 && l_sure >= l_all * 0.5 {
            // The pattern leaves scraps of signs between the words.
            for l in &mut local {
                l.retain(|w| w.word.text.chars().any(char::is_alphanumeric) || w.word.conf.unwrap_or(1.0) >= 0.5);
            }
            local.retain(|l| !l.is_empty());
            lines = local;
        }
    }
    let has = |t: &str| t.chars().any(char::is_alphanumeric);
    let number = |t: &str| t.chars().any(|c| c.is_ascii_digit()) && t.chars().all(|c| c.is_ascii_digit() || ".,/:-".contains(c));
    // Signs where a figure must be: between numbers ("2026 $) 0"), or a single sign that
    // starts a line of a table ("] Noiembrie 2026 4336…", a row's number).
    let figures: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .flat_map(|(i, l)| {
            (0..l.len())
                .filter(move |&j| {
                    let t = &l[j].word.text;
                    if has(t) || t.chars().count() > 2 {
                        return false;
                    }
                    let near = |k: Option<usize>| k.and_then(|k| l.get(k)).is_some_and(|w| number(&w.word.text));
                    let between = near(j.checked_sub(1)) || near(Some(j + 1));
                    let row_start = j == 0 && t.chars().count() == 1 && l.iter().skip(1).any(|w| number(&w.word.text));
                    between || row_start
                })
                .map(move |j| (i, j))
        })
        .take(MAX_SECOND_READS)
        .collect();
    for (i, j) in figures {
        let crop = cut(&gray, &lines[i][j].word);
        let again = parse_tsv(&run(dir, &crop, model, "7", dpi, threads, &["-c", "tessedit_char_whitelist=0123456789"])?);
        let text: String = again.iter().flatten().map(|w| w.word.text.as_str()).collect();
        if number(&text) && text.chars().count() <= 3 {
            lines[i][j].word.text = text;
        }
    }
    // Romanian is written with ș and ț (comma below); the model gives the old ş and ţ.
    if model == "ron" {
        for w in lines.iter_mut().flatten() {
            w.word.text = w.word.text.replace('ş', "ș").replace('ţ', "ț").replace('Ş', "Ș").replace('Ţ', "Ț");
        }
    }
    Ok(lines.into_iter().map(|l| l.into_iter().map(|w| w.word).collect()).collect())
}

/// Words read a second time on a page, at most (each is one more run).
const MAX_SECOND_READS: usize = 12;

/// A word cut out with a margin: wide at the sides, narrow above and below, so the rows
/// of a table above and under it stay out.
fn cut(gray: &GrayImage, w: &OcrWord) -> GrayImage {
    let (gw, gh) = gray.dimensions();
    let (side, top) = ((w.h * 0.5).max(6.0), (w.h * 0.15).max(3.0));
    let x0 = (w.x - side).max(0.0) as u32;
    let y0 = (w.y - top).max(0.0) as u32;
    let x1 = ((w.x + w.w + side) as u32).clamp(x0 + 1, gw);
    let y1 = ((w.y + w.h + top) as u32).clamp(y0 + 1, gh);
    // On a wider white page, as Tesseract reads best.
    let pad = (w.h as u32).max(10);
    let mut out = GrayImage::from_pixel(x1 - x0 + 2 * pad, y1 - y0 + 2 * pad, image::Luma([255]));
    for y in y0..y1 {
        for x in x0..x1 {
            out.put_pixel(pad + x - x0, pad + y - y0, *gray.get_pixel(x, y));
        }
    }
    out
}

/// The letters and digits read: how many, and how many weighed by how sure each word is.
/// The filler of an ID's machine-readable rows ("<<<<") makes good words look unsure, so
/// they are left out.
fn sure_letters(lines: &[Vec<TWord>]) -> (f64, f64) {
    let (mut all, mut sure) = (0.0, 0.0);
    for w in lines.iter().flatten().map(|w| &w.word).filter(|w| !w.text.contains('<')) {
        let n = w.text.chars().filter(|c| c.is_alphanumeric()).count() as f64;
        all += n;
        sure += n * w.conf.unwrap_or(0.0);
    }
    (all, sure)
}

/// Is a good part of the page on a darker background than the rest? Each square (a sixth
/// of an inch) counts by its lighter pixels, the paper between the letters.
fn uneven_background(g: &GrayImage, dpi: f64) -> bool {
    let (w, h) = g.dimensions();
    let side = ((dpi / 6.0) as u32).max(8);
    let mut paper = Vec::new();
    for by in 0..h / side {
        for bx in 0..w / side {
            let mut px: Vec<u8> = Vec::with_capacity(((side / 2 + 1) * (side / 2 + 1)) as usize);
            for y in (by * side..(by + 1) * side).step_by(2) {
                for x in (bx * side..(bx + 1) * side).step_by(2) {
                    px.push(g.get_pixel(x, y)[0]);
                }
            }
            let at = px.len() * 3 / 4;
            paper.push(*px.select_nth_unstable(at).1);
        }
    }
    if paper.is_empty() {
        return false;
    }
    let at = paper.len() * 9 / 10;
    let light = *paper.select_nth_unstable(at).1;
    let darker = paper.iter().filter(|&&p| p.saturating_add(20) < light).count();
    darker * 50 >= paper.len()
}

/// One Tesseract run on a picture: its TSV. The picture goes in through a pipe and the
/// models by a relative path: Tesseract can't open paths with letters outside Windows'
/// legacy code page (a user folder named "Ștefan").
fn run(dir: &Path, gray: &GrayImage, model: &str, psm: &str, dpi: f64, threads: u32, extra: &[&str]) -> Result<String, FileError> {
    let mut png = std::io::Cursor::new(Vec::new());
    gray.write_to(&mut png, image::ImageFormat::Png).map_err(super::img::img_err)?;
    let png = png.into_inner();
    // For development: the pictures Tesseract was given, kept to look at.
    if let Some(keep) = std::env::var_os("MQKIT_KEEP_OCR_INPUT") {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let _ = std::fs::write(Path::new(&keep).join(format!("tess-{stamp}.png")), &png);
    }
    let mut cmd = Command::new(dir.join("tesseract.exe"));
    cmd.current_dir(dir)
        .args(["stdin", "stdout"])
        .args(["-l", model, "--psm", psm, "--dpi"])
        .arg(format!("{}", dpi.round() as u32))
        .args(["--tessdata-dir", "tessdata"])
        // TSV (words with their boxes) and nothing else, without the config files.
        .args(["-c", "tessedit_create_tsv=1", "-c", "tessedit_create_txt=0"])
        .args(extra)
        .env("OMP_THREAD_LIMIT", threads.max(1).to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // no console window
    let failed = |e: std::io::Error| FileError::engine(format!("tesseract: {e}"));
    let mut child = cmd.spawn().map_err(failed)?;
    // Written from a thread, so a full output pipe can't block both sides. A write that
    // fails means Tesseract stopped: its exit code and message say why.
    let pipe = child.stdin.take();
    let writer = std::thread::spawn(move || {
        if let Some(mut pipe) = pipe {
            let _ = pipe.write_all(&png);
        }
    });
    let out = child.wait_with_output().map_err(failed)?;
    let _ = writer.join();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(FileError::engine(format!("tesseract stopped ({}): {}", out.status, err.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A word as Tesseract read it.
struct TWord {
    word: OcrWord,
}

/// Tesseract's TSV: a row per word (level 5) with its block, paragraph and line, its box
/// and text. Words of the same line become one line, in reading order.
fn parse_tsv(tsv: &str) -> Vec<Vec<TWord>> {
    let mut lines: Vec<Vec<TWord>> = Vec::new();
    let mut current: Option<(u32, u32, u32)> = None;
    for row in tsv.lines().skip(1) {
        let c: Vec<&str> = row.splitn(12, '\t').collect();
        if c.len() < 12 || c[0] != "5" {
            continue;
        }
        let text = c[11].trim();
        if text.is_empty() {
            continue;
        }
        let n = |i: usize| c[i].trim().parse::<f64>().unwrap_or(0.0);
        let key = (n(2) as u32, n(3) as u32, n(4) as u32);
        if current != Some(key) {
            lines.push(Vec::new());
            current = Some(key);
        }
        lines.last_mut().unwrap().push(TWord { word: OcrWord { text: text.to_string(), x: n(6), y: n(7), w: n(8), h: n(9), conf: Some((n(10) / 100.0).clamp(0.0, 1.0)) } });
    }
    lines
}

/// Table borders and other ruling lines whitened, so they aren't read as "|", "[" or "_".
/// A ruling line is a long run of dark pixels that is thin across: a letter's stroke is
/// short, a heading's is thick.
pub fn remove_rules(g: &mut GrayImage, dpi: f64) {
    let (w, h) = g.dimensions();
    if w < 50 || h < 50 {
        return;
    }
    let dark = |g: &GrayImage, x: u32, y: u32| g.get_pixel(x, y)[0] < 150;
    // A line up to about half a millimetre thick (0.02 in), whatever the resolution.
    let thin = ((dpi * 0.02).round() as u32).max(4) + 2;
    let (min_h, min_v) = ((w / 15).max(60), (h / 25).max(60));
    let mut erase_h: Vec<(u32, u32, u32)> = Vec::new();
    let mut erase_v: Vec<(u32, u32, u32)> = Vec::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !dark(g, x, y) {
                x += 1;
                continue;
            }
            let s = x;
            while x < w && dark(g, x, y) {
                x += 1;
            }
            if x - s >= min_h {
                let m = (s + x) / 2;
                let (mut t, mut up, mut down) = (1, y, y);
                while up > 0 && dark(g, m, up - 1) && t <= thin {
                    up -= 1;
                    t += 1;
                }
                while down + 1 < h && dark(g, m, down + 1) && t <= thin {
                    down += 1;
                    t += 1;
                }
                if t <= thin {
                    erase_h.push((s, x, y));
                }
            }
        }
    }
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if !dark(g, x, y) {
                y += 1;
                continue;
            }
            let s = y;
            while y < h && dark(g, x, y) {
                y += 1;
            }
            if y - s >= min_v {
                let m = (s + y) / 2;
                let (mut t, mut left, mut right) = (1, x, x);
                while left > 0 && dark(g, left - 1, m) && t <= thin {
                    left -= 1;
                    t += 1;
                }
                while right + 1 < w && dark(g, right + 1, m) && t <= thin {
                    right += 1;
                    t += 1;
                }
                if t <= thin {
                    erase_v.push((s, y, x));
                }
            }
        }
    }
    for (s, e, y) in erase_h {
        for x in s..e {
            g.put_pixel(x, y, image::Luma([255]));
        }
    }
    for (s, e, x) in erase_v {
        for y in s..e {
            g.put_pixel(x, y, image::Luma([255]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsv_rows_become_lines() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   4\t1\t1\t1\t1\t0\t10\t10\t200\t20\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t10\t10\t40\t20\t96\tCNP\n\
                   5\t1\t1\t1\t1\t2\t60\t10\t150\t20\t95\t1710313380888,\n\
                   5\t1\t1\t1\t2\t1\t10\t40\t60\t20\t91\tIulie\n";
        let lines = parse_tsv(tsv);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].iter().map(|w| w.word.text.as_str()).collect::<Vec<_>>(), ["CNP", "1710313380888,"]);
        assert_eq!((lines[1][0].word.x, lines[1][0].word.w), (10.0, 60.0));
    }

    #[test]
    fn a_card_on_a_white_page_is_an_uneven_background() {
        let mut g = GrayImage::from_pixel(1200, 1600, image::Luma([252]));
        // Text on white paper: dark strokes, the paper between them.
        for y in (100..1500).filter(|y| y % 50 < 20) {
            for x in (100..1100).filter(|x| x % 12 < 4) {
                g.put_pixel(x, y, image::Luma([10]));
            }
        }
        assert!(!uneven_background(&g, 300.0));
        for y in 200..700 {
            for x in 300..900 {
                g.put_pixel(x, y, image::Luma([215]));
            }
        }
        assert!(uneven_background(&g, 300.0));
    }

    #[test]
    fn rules_go_letters_stay() {
        let mut g = GrayImage::from_pixel(400, 400, image::Luma([255]));
        // A table border (thin, long) and a letter-like block (short).
        for x in 10..390 {
            g.put_pixel(x, 100, image::Luma([0]));
            g.put_pixel(x, 101, image::Luma([0]));
        }
        for x in 200..220 {
            for y in 200..240 {
                g.put_pixel(x, y, image::Luma([0]));
            }
        }
        remove_rules(&mut g, 300.0);
        assert_eq!(g.get_pixel(200, 100)[0], 255);
        assert_eq!(g.get_pixel(210, 220)[0], 0);
    }
}
