//! OCR with the engine built into Windows: scanned PDFs and photos become searchable
//! PDFs (an invisible text layer over the unchanged page) or text files.

use super::{file_size, write_file, Analysis, Ctx, Plugin};
use crate::common::{pdf, tesseract, winrt};
use std::path::PathBuf;
use contract::{codes, opt, pages, t, FileError, FileRef, Request};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Map, Value};

pub struct Ocr;

const IMAGES: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff", "bmp", "webp", "heic", "heif"];
const DPI: f64 = 300.0;

impl Plugin for Ocr {
    fn id(&self) -> &'static str {
        "ocr"
    }

    fn manifest(&self) -> Value {
        let inputs: Vec<&str> = ["pdf"].iter().chain(IMAGES).copied().collect();
        json!({
            "name": t("OCR", "OCR"),
            "summary": t("Text din scanări", "Text from scans"),
            "keywords": { "ro": ["ocr", "scanare", "pdf căutabil", "recunoaștere text", "text din poză"], "en": ["ocr", "scan", "searchable pdf", "text recognition", "text from image"] },
            "category": "pdf",
            "icon": "text-scan-2",
            "input": { "extensions": inputs, "multiple": true, "folders": true, "mode": "perFile" },
            "output": { "kind": "perInput", "extensions": ["pdf", "txt"], "replaceOriginalAllowed": false },
            "analysis": { "fast": ["pageCount", "needsPassword"] },
            "ui": { "preview": "none", "estimate": false },
            "resources": { "class": "heavy", "diskFactor": 1.5 },
            "requires": [ { "engine": "tesseract" } ],
            "presets": [
                { "id": "searchable", "label": t("PDF în care se poate căuta", "Searchable PDF"), "default": true, "values": { "output": "pdf" } },
                { "id": "text", "label": t("Doar textul", "Just the text"), "values": { "output": "txt" } }
            ],
            "groups": [ { "id": "more", "label": t("Detalii", "Details"), "order": 1 } ],
            "fields": [
                { "key": "output", "type": "select", "label": t("Rezultat", "Result"), "default": "pdf", "display": "chips",
                  "options": [ opt("pdf", "PDF cu text (arată la fel)", "PDF with text (looks the same)"), opt("txt", "Fișier text", "Text file") ] },
                { "key": "language", "type": "select", "label": t("Limba textului", "Language of the text"), "default": "",
                  "optionsFrom": { "env": "windows.ocrLanguages" },
                  "help": t("Limbile vin din Windows: adaugă o limbă cu „Recunoaștere optică a caracterelor”.", "Languages come from Windows: add a language with “Optical character recognition”."),
                  "helpLink": { "label": t("Adaugă limbi în Setări", "Add languages in Settings"), "url": "ms-settings:regionlanguage" } },
                { "key": "pages", "type": "pages", "syntax": "set", "label": t("Pagini", "Pages"), "default": "all",
                  "placeholder": t("toate", "all"), "showIf": { "file": "pageCount", "gt": 1, "quant": "any" } },
                { "key": "redo", "type": "toggle", "advanced": true, "group": "more", "default": false,
                  "label": t("Și paginile care au deja text", "Pages that already have text too") }
            ],
            "rules": [
                { "id": "no_own_language", "severity": "info", "when": { "env": "windows.ocrOwnLanguage", "eq": false },
                  "message": t("Windows nu poate recunoaște încă limba ta; literele specifice ei pot ieși greșit. O poți adăuga din Setări › Oră și limbă › Limbă.",
                               "Windows can't recognize your language yet; its own letters may come out wrong. You can add it in Settings › Time & language › Language.") }
            ],
            "outputBlock": { "defaults": { "nameTemplate": t("{name}_ocr", "{name}_ocr") } },
            "errors": {
                "no_ocr_language": t("Windows nu are instalată limba pentru recunoașterea textului. Alege altă limbă sau adaug-o din Setări › Oră și limbă › Limbă.", "Windows doesn't have the language for text recognition installed. Choose another language, or add it in Settings › Time & language › Language."),
                "language_not_installed": t("Documentul pare scris în {language}, dar Windows nu poate citi încă limba aceasta, așa că literele ei specifice pot ieși greșit. Adaug-o din Setări › Oră și limbă › Limbă, cu „Recunoaștere optică a caracterelor”, apoi convertește din nou.",
                                            "The document seems to be in {language}, but Windows can't read that language yet, so its own letters may come out wrong. Add it in Settings › Time & language › Language, with “Optical character recognition”, then convert again.")
            }
        })
    }

    fn analyze(&self, f: &FileRef, req: &Request) -> Analysis {
        let mut p = Map::new();
        let ext = ext_of(f);
        if ext == "pdf" {
            let (status, props, code) = pdf::analyze(f, req);
            for k in ["pageCount", "needsPassword"] {
                if let Some(v) = props.get(k) {
                    p.insert(k.into(), v.clone());
                }
            }
            if status != "ok" {
                return Analysis { status, props: p, warnings: vec![], code };
            }
        } else {
            // A multi-page TIFF (a scanned document) has a page per frame.
            let frames = winrt::image_info(f.input_path()).map(|i| i.2.max(1)).unwrap_or(1);
            p.insert("pageCount".into(), json!(frames));
        }
        Analysis::ok(p)
    }

    fn run_file(&self, ctx: &Ctx, f: &FileRef) -> Result<Value, FileError> {
        let req = ctx.req;
        let path = f.input_path();
        let in_bytes = file_size(path);
        ctx.progress(&f.id, 0.0, "read", 1, 2);
        let tess = tesseract::dir(req);
        let windows_langs = winrt::ocr_languages().unwrap_or_default();
        if windows_langs.is_empty() && tess.is_none() {
            return Err(FileError::new("no_ocr_language"));
        }
        // The language asked for (a Windows tag, "ro-RO"), or none: then it is guessed.
        let asked = req.str_or("language", "").to_string();
        let iso_of = |tag: &str| tag.split('-').next().unwrap_or("").to_ascii_lowercase();
        let tess_reader = |iso: &str| tess.as_ref().and_then(|d| tesseract::model(d, iso).map(|m| Reader::Tesseract(d.clone(), m)));
        let mut reader = if !asked.is_empty() {
            tess_reader(&iso_of(&asked)).unwrap_or_else(|| Reader::Windows(Some(asked.clone())))
        } else {
            // The first page is read for the guess; Tesseract reads more words right.
            tess_reader("en").unwrap_or(Reader::Windows(None))
        };
        let want_pdf = req.str_or("output", "pdf") == "pdf";
        // Not a field: set by tools that work on a PDF's text after it is read (PDF to Word,
        // for a PDF with no real text). The pages are written again with the text read, as
        // real text in a real font and nothing else: what comes next takes that text as it
        // is (Word reads a picture again with its own, less exact, recognition).
        let retype = want_pdf && req.bool_or("retype", false) && ext_of(f) == "pdf";
        let max_dim = winrt::ocr_max_dimension() as f64;

        // The pages to read, and what renders them for the OCR engine.
        let (mut doc, page_ids, renderer) = if ext_of(f) == "pdf" {
            let doc = pdf::open_file(f, req)?;
            let ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
            (doc, ids, crate::common::pdf::windows_reader(ctx, f)?)
        } else {
            image_document(ctx, f)?
        };
        let total = page_ids.len() as u32;
        let chosen = pages::parse_set(req.str_or("pages", "all"), total)
            .map_err(|bad| FileError::with(codes::RANGE_OUT_OF_BOUNDS, json!({ "part": bad, "pageCount": total })))?;
        let mut retyped = retype.then(Retyped::default);
        let font = (want_pdf && !retype).then(|| add_font(&mut doc));
        // A page read: its picture, the lines found, which way up it was read.
        let threads = req.limits.threads;
        let read_page = |doc: &Document, p: u32, page_id: ObjectId, reader: &Reader, usual: u32| -> Result<(Vec<u8>, Vec<Vec<winrt::OcrWord>>, u32), FileError> {
            let (w_pt, h_pt) = pdf::displayed_size(doc, page_id);
            // Pixels for the OCR engine: 300 dpi, within the engine's limit.
            let dpi = req.f64_or("dpi", DPI).clamp(150.0, 600.0).min(max_dim * 72.0 / w_pt.max(h_pt));
            let png = renderer.render_png(p - 1, dpi, false)?;
            let read = |img: &[u8]| reader.read(img, dpi, threads);
            let (mut lines, turn) = read_any_way_up(&png, usual, &read)?;
            lines.iter_mut().for_each(join_number_pieces);
            lines.iter_mut().for_each(|l| fix_month_names(l));
            Ok((png, lines, turn))
        };
        // No language asked for: the first page is read, and the words found say which
        // language the document is in. Then the best reader for it: Tesseract's model for
        // it, else Windows' reader in it. When neither has it, its own letters (ă, ß, ł…)
        // may come out wrong, and the user is told.
        // The way up the last page was read: the next one is tried that way first.
        let mut usual = 0;
        let mut first: Option<(u32, (Vec<u8>, Vec<Vec<winrt::OcrWord>>, u32))> = None;
        if asked.is_empty() {
            if let Some(&p0) = chosen.first() {
                let page = read_page(&doc, p0, page_ids[(p0 - 1) as usize], &reader, usual)?;
                usual = page.2;
                let own = winrt::ocr_default_language().unwrap_or_default();
                let mut better = None;
                if let Some(iso) = guess_language(&page.1) {
                    better = tess_reader(iso).or_else(|| {
                        if same_language(&own, iso) {
                            return None;
                        }
                        windows_langs.iter().find(|(tag, _)| same_language(tag, iso)).map(|(tag, _)| Reader::Windows(Some(tag.clone())))
                    });
                    let readable = better.is_some() || (same_language(&own, iso) && reader == Reader::Windows(None));
                    if !readable {
                        ctx.out.warning(Some(&f.id), "language_not_installed", Some(json!({ "language": winrt::language_name(iso) })));
                    }
                }
                match better {
                    Some(r) if r != reader => reader = r,
                    _ => first = Some((p0, page)),
                }
            }
        }
        let mut text_out = String::new();
        let mut read = 0;
        let n = chosen.len().max(1);
        for (i, p) in chosen.iter().enumerate() {
            ctx.check_cancel()?;
            ctx.progress(&f.id, 0.05 + 0.85 * i as f64 / n as f64, "recognize", 2, 2);
            let page_id = page_ids[(*p - 1) as usize];
            if !retype && !req.bool_or("redo", false) && has_text(&doc, page_id) && want_pdf {
                continue;
            }
            let (w_pt, h_pt) = pdf::displayed_size(&doc, page_id);
            let (png, lines, turn) = match first.take() {
                Some((p0, page)) if p0 == *p => page,
                _ => read_page(&doc, *p, page_id, &reader, usual)?,
            };
            usual = turn;
            let (px_w, px_h) = png_size(&png);
            let k = w_pt / px_w.max(1) as f64; // points per pixel
            if want_pdf {
                let place = Placement { k, turn, w: px_w as f64, h: px_h as f64 };
                // A page with almost no text (a photo, a drawing) stays a picture: retyped,
                // it would come out empty.
                let found = lines.iter().flatten().map(|w| w.text.chars().filter(|c| c.is_alphanumeric()).count()).sum::<usize>();
                match retyped.as_mut() {
                    Some(r) if found < 30 => r.add_picture(w_pt, h_pt, &png),
                    Some(r) => r.add_page(w_pt, h_pt, &lines, &place),
                    None => add_text_layer(&mut doc, page_id, &lines, &place, font.unwrap())?,
                }
            }
            if total > 1 && !want_pdf {
                text_out.push_str(&format!("\r\n—— {} ——\r\n\r\n", crate::common::words::of(req.locale.as_deref()).page(p)));
            }
            for line in &lines {
                text_out.push_str(&line.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "));
                text_out.push_str("\r\n");
            }
            read += 1;
        }
        ctx.progress(&f.id, 0.92, "write", 2, 2);
        let dir = ctx.file_dir(&f.id)?;
        let out = if want_pdf {
            let out = dir.join("result.pdf");
            match retyped {
                Some(r) => pdf::save(&mut r.finish()?, &out, false)?,
                None => pdf::save(&mut doc, &out, false)?,
            }
            out
        } else {
            let out = dir.join("result.txt");
            let mut data = vec![0xEF, 0xBB, 0xBF];
            data.extend_from_slice(text_out.as_bytes());
            write_file(&out, &data)?;
            out
        };
        ctx.progress(&f.id, 1.0, "write", 2, 2);
        ctx.emit_output(&f.id, &out, if want_pdf { "pdf" } else { "txt" }, json!({}), in_bytes);
        Ok(json!({ "pagesRead": read }))
    }
}

/// Letters that go below the baseline (and signs that do).
const DESCENDERS: &str = "gjpqyQ,;()[]{}|@$şţșțçŞŢȘȚÇ";

/// The pages written again with the text read (for `retype`): each line of words as one
/// run of real text, where it was, in a font that has all its letters. Nothing else of
/// the page is kept, so what reads the PDF next finds exactly this text.
#[derive(Default)]
struct Retyped {
    /// Each page: its size (points), and its lines, or its picture (a page with no text).
    pages: Vec<(f64, f64, Vec<TypedLine>, Option<Vec<u8>>)>,
}

struct TypedLine {
    text: String,
    /// Which way the line runs and up is (a b c d), and where its baseline starts.
    m: [f64; 6],
    /// The line's width on the page, and the size its height asks for (points).
    width: f64,
    size: f64,
}

impl Retyped {
    fn add_page(&mut self, w_pt: f64, h_pt: f64, lines: &[Vec<winrt::OcrWord>], place: &Placement) {
        let k = place.k;
        let mut out = Vec::new();
        for line in lines {
            let (Some(first), Some(last)) = (line.first(), line.last()) else { continue };
            let text = line.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            if text.trim().is_empty() {
                continue;
            }
            let top = line.iter().map(|w| w.y).fold(f64::MAX, f64::min);
            let bottom = line.iter().map(|w| w.y + w.h).fold(0.0, f64::max);
            let h = (bottom - top).max(1.0);
            // The size from the words' usual height: one odd word (a stray sign read tall)
            // mustn't make the whole line big.
            let mut heights: Vec<f64> = line.iter().map(|w| w.h).collect();
            heights.sort_by(f64::total_cmp);
            let usual = heights[heights.len() / 2].max(1.0);
            // The baseline: where words with no letter going below it end ("2026", "Mai");
            // a line of only such letters ("gjp") ends a fifth below its baseline.
            let flat = line.iter().filter(|w| !w.text.chars().any(|c| DESCENDERS.contains(c))).map(|w| w.y + w.h).fold(f64::MIN, f64::max);
            let base_y = if flat > f64::MIN { flat } else { bottom - 0.2 * h };
            let (x, y) = place.to_page(first.x, base_y, h_pt);
            let (ax, ay) = place.to_page(first.x + 1.0, base_y, h_pt);
            let (ux, uy) = place.to_page(first.x, base_y - 1.0, h_pt);
            out.push(TypedLine {
                text,
                m: [(ax - x) / k, (ay - y) / k, (ux - x) / k, (uy - y) / k, x, y],
                width: (last.x + last.w - first.x) * k,
                // A word's box (capitals to descenders) is about 0.8 of the font size.
                size: usual * k / 0.8,
            });
        }
        // Lines side by side (a table's cells in a row) on one baseline: what reads the page
        // next (Word) then keeps them as one row instead of mixing rows.
        if place.turn == 0 {
            let mut order: Vec<usize> = (0..out.len()).collect();
            order.sort_by(|&a, &b| out[b].m[5].total_cmp(&out[a].m[5]));
            let mut i = 0;
            while i < order.len() {
                let mut j = i + 1;
                let tol = 0.3 * out[order[i]].size;
                while j < order.len() && (out[order[i]].m[5] - out[order[j]].m[5]).abs() < tol {
                    j += 1;
                }
                let y = order[i..j].iter().map(|&n| out[n].m[5]).sum::<f64>() / (j - i) as f64;
                for &n in &order[i..j] {
                    out[n].m[5] = y;
                }
                i = j;
            }
        }
        self.pages.push((w_pt, h_pt, out, None));
    }

    fn add_picture(&mut self, w_pt: f64, h_pt: f64, png: &[u8]) {
        self.pages.push((w_pt, h_pt, Vec::new(), Some(png.to_vec())));
    }

    fn finish(self) -> Result<Document, FileError> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut texts: Vec<&str> = self.pages.iter().flat_map(|p| p.2.iter().map(|l| l.text.as_str())).collect();
        if texts.is_empty() {
            texts.push(" ");
        }
        let mut font = crate::common::font::PdfFont::for_texts(&texts)?;
        let font_id = crate::common::font::reserve(&mut doc);
        let mut fonts = lopdf::Dictionary::new();
        for (name, id) in font.resources("FR", font_id) {
            fonts.set(name, id);
        }
        let mut kids = Vec::new();
        for (w, h, lines, picture) in &self.pages {
            let mut s = String::new();
            let mut resources = dictionary! { "Font" => fonts.clone() };
            if let Some(png) = picture {
                let im = image::load_from_memory(png).map_err(crate::common::img::img_err)?.to_rgb8();
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88).encode_image(&im).map_err(crate::common::img::img_err)?;
                let pic = doc.add_object(Stream::new(
                    dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => im.width() as i64, "Height" => im.height() as i64,
                                  "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8, "Filter" => "DCTDecode" },
                    jpeg,
                ));
                resources.set("XObject", dictionary! { "Im0" => pic });
                s.push_str(&format!("q {w:.3} 0 0 {h:.3} 0 0 cm /Im0 Do Q\n"));
            }
            for l in lines {
                let run = font.shape(&l.text);
                // Never much wider than the line was: neighbouring columns must not run
                // together. A short text ("1", "IV") goes by its height: its box is its ink.
                let size = if l.text.chars().count() <= 3 { l.size } else { l.size.min(l.width * 1.1 / run.width.max(0.01)) }.max(1.0);
                let [a, b, c, d, x, y] = l.m;
                s.push_str(&format!("BT /FR {size:.2} Tf {a:.0} {b:.0} {c:.0} {d:.0} {x:.2} {y:.2} Tm {} ET\n", run.op("FR", size)));
            }
            let content = doc.add_object(Stream::new(dictionary! {}, s.into_bytes()));
            kids.push(Object::Reference(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), Object::Real(*w as f32), Object::Real(*h as f32)],
                "Resources" => resources, "Contents" => content,
            })));
        }
        font.embed(&mut doc, font_id)?;
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        Ok(doc)
    }
}

fn ext_of(f: &FileRef) -> String {
    f.input_path().extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn png_size(png: &[u8]) -> (u32, u32) {
    if png.len() > 24 && png.starts_with(b"\x89PNG") {
        (u32::from_be_bytes([png[16], png[17], png[18], png[19]]), u32::from_be_bytes([png[20], png[21], png[22], png[23]]))
    } else {
        image::load_from_memory(png).map(|i| (i.width(), i.height())).unwrap_or((1, 1))
    }
}

/// A picture becomes a PDF, a page per picture (every page of a TIFF), the picture in as it
/// is (a JPEG unchanged, black and white in 1 bit), the page the size of the scanned paper
/// (the scan's own resolution, else 300 dpi). Its pages are rendered for the OCR engine
/// like a PDF's, so they are read the way they are shown.
fn image_document(ctx: &Ctx, f: &FileRef) -> Result<(Document, Vec<ObjectId>, winrt::Pdf), FileError> {
    let pictures = super::images_to_pdf::embed(ctx, f)?;
    let dpi = winrt::image_dpi(f.input_path()).filter(|d| (100.0..=1200.0).contains(d)).unwrap_or(DPI);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut profiles = std::collections::HashMap::new();
    let mut ids = Vec::new();
    for pic in pictures {
        let (w, h) = pic.shown();
        let (wp, hp) = (w as f64 * 72.0 / dpi, h as f64 * 72.0 / dpi);
        let [a, b, c, d, e, g] = super::images_to_pdf::placement(pic.orientation, 0.0, 0.0, wp, hp);
        let img_id = super::images_to_pdf::add_picture(&mut doc, pic, &mut profiles);
        let content = doc.add_object(Stream::new(dictionary! {}, format!("q {a:.3} {b:.3} {c:.3} {d:.3} {e:.3} {g:.3} cm /Im0 Do Q").into_bytes()));
        ids.push(doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), Object::Real(wp as f32), Object::Real(hp as f32)],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } }, "Contents" => content,
        }));
    }
    let kids: Vec<Object> = ids.iter().map(|id| Object::Reference(*id)).collect();
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    std::fs::create_dir_all(&ctx.work_dir).map_err(super::io_err)?;
    let scan = ctx.work_dir.join(format!("ocr-{}.pdf", f.id));
    pdf::save(&mut doc, &scan, false)?;
    let renderer = winrt::Pdf::open(&scan, None)?;
    Ok((doc, ids, renderer))
}

/// A word running up or down the picture: its box is taller than wide. (Chinese and
/// Japanese may be written that way.)
fn sideways(w: &winrt::OcrWord) -> bool {
    w.h > w.w * 1.2 && w.text.chars().filter(|c| c.is_alphanumeric()).count() >= 3 && w.text.chars().all(|c| (c as u32) < 0x2E80)
}

/// How much real text a reading found: (letters in words, letters in clean words). Text
/// read the wrong way up comes out as scraps mixing letters, digits and signs ("110K",
/// "')xo)"), so few of its words are clean. A reader that says how sure it is of a word
/// is believed instead: upside down, it is sure of nothing. Tesseract also reads lines
/// that run up or down the picture; those say the page is on its side.
fn letters(lines: &[Vec<winrt::OcrWord>]) -> (usize, usize) {
    let (mut all, mut clean) = (0, 0);
    let mut sure = 0.0;
    for w in lines.iter().flatten() {
        let n = w.text.chars().filter(|c| c.is_alphanumeric()).count();
        if let Some(conf) = w.conf {
            if n >= 2 {
                all += n;
                sure += if sideways(w) { 0.0 } else { n as f64 * conf };
            }
            continue;
        }
        // Numbers (a table of amounts, dates) say nothing either way: read upside down,
        // the letters come out as signs and digits mixed with them, not as clean numbers.
        let number = w.text.chars().all(|c| c.is_ascii_digit() || ".,/:-%()".contains(c));
        if n < 2 || number {
            continue;
        }
        all += n;
        let core = w.text.trim_matches(|c: char| "([{\"'\u{201E}\u{201C}\u{2018}\u{00AB}.,;:!?)]}\u{201D}\u{2019}\u{00BB}".contains(c));
        let digits = w.text.chars().any(|c| c.is_ascii_digit());
        if !core.is_empty() && !digits && core.chars().all(|c| c.is_alphabetic() || c == '-' || c == '\'' || c == '\u{2019}') {
            clean += n;
        }
    }
    (all, clean + sure as usize)
}

/// Enough clean text that the page was surely read the right way up. A reader that says
/// how sure it is needs less: upside down, it is hardly ever a quarter sure.
fn reads_well(lines: &[Vec<winrt::OcrWord>], (all, clean): (usize, usize)) -> bool {
    let (enough, share) = if lines.iter().flatten().any(|w| w.conf.is_some()) { (60, 60) } else { (200, 85) };
    clean >= enough && clean * 100 >= all * share
}

/// Reads the page, turned `usual` (clockwise degrees: 0, or the way up of the page before);
/// when little real text comes out, also turned a quarter, half and three quarters more,
/// for pages scanned sideways or upside down. The turn that read the most clean text wins.
fn read_any_way_up(png: &[u8], usual: u32, read: &dyn Fn(&[u8]) -> Result<Vec<Vec<winrt::OcrWord>>, FileError>) -> Result<(Vec<Vec<winrt::OcrWord>>, u32), FileError> {
    let turned = |im: &image::DynamicImage, turn: u32| {
        let turned = match turn {
            0 => im.clone(),
            90 => im.rotate90(),
            180 => im.rotate180(),
            _ => im.rotate270(),
        };
        let mut data = std::io::Cursor::new(Vec::new());
        turned.write_to(&mut data, image::ImageFormat::Bmp).ok().map(|()| data.into_inner())
    };
    let mut im = None;
    let mut usual = usual;
    let first = if usual == 0 {
        read(png)?
    } else {
        im = image::load_from_memory(png).ok();
        match im.as_ref().and_then(|im| turned(im, usual)) {
            Some(data) => read(&data)?,
            None => {
                usual = 0;
                read(png)?
            }
        }
    };
    let found = letters(&first);
    // Read well, or hardly anything to read (a photo): no need to turn it.
    if reads_well(&first, found) || found.0 < 20 {
        return Ok((first, usual));
    }
    let Some(im) = im.or_else(|| image::load_from_memory(png).ok()) else { return Ok((first, usual)) };
    // Much text but little of it clean: most likely upside down, unless its lines run up
    // or down the picture.
    let aside = first.iter().flatten().filter(|w| sideways(w)).count() * 2 > first.iter().flatten().count();
    let order = if found.0 >= 200 && !aside { [180u32, 90, 270] } else { [90, 270, 180] };
    let mut best = (first, usual, found.1);
    for turn in order.map(|t| (usual + t) % 360) {
        let Some(data) = turned(&im, turn) else { continue };
        let lines = read(&data)?;
        let n = letters(&lines);
        // Clearly more text than the other ways: not just a few scraps more.
        if n.1 > best.2 * 3 / 2 + 10 {
            let done = reads_well(&lines, n);
            best = (lines, turn, n.1);
            if done {
                break;
            }
        }
    }
    Ok((best.0, best.1))
}

/// Windows' OCR cuts some numbers after a "1" (narrow, with room to its right), so a
/// national ID, a date or a register number comes out in pieces: "1 710313380888",
/// "16.1 1.2026", "227/201 5". A piece of number ending in 1 is joined to the next piece
/// when the gap is no wider than a space; numbers in separate columns stay apart.
fn join_number_pieces(line: &mut Vec<winrt::OcrWord>) {
    let numeric = |s: &str| {
        let core = s.trim_matches(|c: char| "()[],;".contains(c));
        core.chars().any(|c| c.is_ascii_digit()) && core.chars().all(|c| c.is_ascii_digit() || ".,/:-".contains(c))
    };
    let mut i = 0;
    while i + 1 < line.len() {
        let (a, b) = (&line[i], &line[i + 1]);
        let h = a.h.max(b.h).max(1.0);
        let gap = b.x - (a.x + a.w);
        if a.text.trim_start_matches(|c: char| "([".contains(c)).ends_with('1') && numeric(&a.text) && numeric(&b.text) && gap < 0.6 * h && gap > -0.5 * h {
            let b = line.remove(i + 1);
            let a = &mut line[i];
            let (top, bottom) = (a.y.min(b.y), (a.y + a.h).max(b.y + b.h));
            a.text.push_str(&b.text);
            a.w = b.x + b.w - a.x;
            a.y = top;
            a.h = bottom - top;
        } else {
            i += 1;
        }
    }
}

/// What reads the words on a page picture: Tesseract with a language's model, else the
/// reader built into Windows (in a language, or the user's).
#[derive(Clone, PartialEq)]
enum Reader {
    Windows(Option<String>),
    Tesseract(PathBuf, &'static str),
}

impl Reader {
    fn read(&self, img: &[u8], dpi: f64, threads: u32) -> Result<Vec<Vec<winrt::OcrWord>>, FileError> {
        match self {
            Reader::Windows(lang) => winrt::ocr_image(img, lang.as_deref()),
            Reader::Tesseract(dir, model) => tesseract::read(dir, img, model, dpi, threads),
        }
    }
}

/// Months whose name starts with a capital I, which some fonts draw like a small l: read
/// as "lulie", they are put right. Only whole month names: "luna" (the month) stays.
const I_MONTHS: &[&str] = &["Ianuarie", "Iunie", "Iulie"];

fn fix_month_names(line: &mut [winrt::OcrWord]) {
    // "la", "le" read with a capital I, in the middle of a sentence (after a word ending in
    // a small letter or a comma), where a capital can't be.
    for i in 1..line.len() {
        let mid = line[i - 1].text.chars().last().is_some_and(|c| c.is_lowercase() || c == ',');
        let core_len = line[i].text.trim_end_matches(|c: char| !c.is_alphabetic()).len();
        if mid && matches!(&line[i].text[..core_len], "Ia" | "Ie") {
            line[i].text.replace_range(0..1, "l");
        }
    }
    // A lone O between numbers (a table's column of amounts) is a zero.
    let numeric = |s: &str| s.chars().any(|c| c.is_ascii_digit()) && s.chars().all(|c| c.is_ascii_digit() || ".,/:-".contains(c));
    for i in 0..line.len() {
        if matches!(line[i].text.as_str(), "O" | "o") {
            let before = i > 0 && numeric(&line[i - 1].text);
            let after = i + 1 < line.len() && numeric(&line[i + 1].text);
            if before || after {
                line[i].text = "0".into();
            }
        }
    }
    for w in line.iter_mut() {
        let core_len = w.text.trim_end_matches(|c: char| !c.is_alphabetic()).len();
        let (core, rest) = w.text.split_at(core_len);
        if let Some(tail) = core.strip_prefix('l') {
            let fixed = format!("I{tail}");
            if I_MONTHS.contains(&fixed.as_str()) {
                w.text = format!("{fixed}{rest}");
            }
        }
    }
}

/// Words that mark a language (common, short, unlike the others'), for guessing which
/// language a page is in. Latin-script languages only: a page in another script read in
/// a Latin language comes out as noise, and the guess is left alone.
const MARKERS: &[(&str, &[&str])] = &[
    ("ro", &["si", "și", "pentru", "care", "din", "cu", "sau", "pe", "fost", "este", "prin", "privind", "conform", "sunt", "ale", "lui", "unei", "acest", "aceasta", "între", "intre", "nu", "fi", "mai", "către", "catre"]),
    ("en", &["the", "and", "of", "to", "for", "is", "with", "that", "by", "this", "are", "from", "be", "which", "have"]),
    ("fr", &["le", "les", "des", "et", "du", "pour", "dans", "est", "une", "sur", "par", "avec", "au", "aux", "qui"]),
    ("de", &["der", "die", "das", "und", "ist", "mit", "für", "von", "den", "nicht", "zu", "auf", "im", "ein", "eine", "dem"]),
    ("es", &["el", "los", "las", "y", "del", "para", "que", "con", "por", "una", "es", "su", "como", "al"]),
    ("it", &["il", "di", "che", "e", "per", "con", "della", "del", "una", "sono", "non", "gli", "nel", "alla"]),
    ("pt", &["o", "os", "do", "da", "para", "que", "com", "não", "uma", "em", "por", "no", "na", "dos"]),
    ("pl", &["i", "w", "z", "na", "się", "do", "nie", "że", "jest", "dla", "od", "przez", "oraz", "jak"]),
    ("tr", &["ve", "bir", "bu", "için", "ile", "olarak", "çok", "daha", "olan", "gibi"]),
];

/// Words found on short documents (IDs, receipts, invoices), which have few or none of the
/// words above. Without accents: the first reading, in English, loses them.
const DOCUMENT_WORDS: &[(&str, &[&str])] = &[
    ("ro", &["nume", "prenume", "cetatenie", "nastere", "nasterii", "domiciliu", "adresa", "emisa", "eliberat", "valabilitate", "identitate", "permis", "conducere", "romania", "romana", "jud", "judet", "judetul", "mun", "strada", "bon", "lei", "factura", "chitanta", "cantitate", "pret", "suma", "multumim"]),
    ("en", &["name", "names", "surname", "nationality", "birth", "address", "issued", "expiry", "validity", "identity", "licence", "license", "signature", "receipt", "invoice", "quantity", "price", "amount", "thank", "you"]),
    ("fr", &["nom", "prenom", "prenoms", "nationalite", "naissance", "adresse", "delivree", "validite", "identite", "permis", "conduire", "facture", "recu", "quantite", "prix", "montant", "merci"]),
    ("de", &["vorname", "geburtsort", "geburtsdatum", "geburtstag", "staatsangehorigkeit", "anschrift", "behorde", "gultig", "personalausweis", "fuhrerschein", "rechnung", "strasse", "menge", "preis", "betrag", "summe", "mwst", "danke"]),
    ("es", &["nombre", "apellidos", "nacionalidad", "nacimiento", "domicilio", "validez", "identidad", "permiso", "factura", "recibo", "cantidad", "precio", "importe", "gracias"]),
    ("it", &["nome", "cognome", "cittadinanza", "nascita", "indirizzo", "residenza", "scadenza", "identita", "patente", "fattura", "ricevuta", "quantita", "prezzo", "importo", "grazie"]),
    ("pt", &["nome", "apelido", "nacionalidade", "nascimento", "morada", "validade", "identidade", "cidadao", "fatura", "recibo", "quantidade", "preco", "valor", "obrigado"]),
    ("pl", &["imie", "imiona", "nazwisko", "obywatelstwo", "urodzenia", "miejsce", "wazny", "dowod", "osobisty", "prawo", "jazdy", "faktura", "paragon", "fiskalny", "ilosc", "cena", "kwota", "dziekujemy"]),
    ("tr", &["adi", "soyadi", "uyrugu", "dogum", "yeri", "gecerlilik", "kimlik", "surucu", "fatura", "fis", "miktar", "fiyat", "tutar", "toplam", "tarih", "tesekkurler"]),
];

/// Lowercase, without accents.
fn plain(word: &str) -> String {
    word.to_lowercase()
        .chars()
        .filter_map(|c| {
            Some(match c {
                'ă' | 'â' | 'à' | 'á' | 'ã' | 'ä' | 'ą' => 'a',
                'é' | 'è' | 'ê' | 'ë' | 'ę' => 'e',
                'î' | 'í' | 'ì' | 'ï' | 'ı' => 'i',
                'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
                'ú' | 'ù' | 'û' | 'ü' => 'u',
                'ș' | 'ş' | 'ś' => 's',
                'ț' | 'ţ' => 't',
                'ç' | 'ć' => 'c',
                'ğ' => 'g',
                'ł' => 'l',
                'ń' | 'ñ' => 'n',
                'ź' | 'ż' => 'z',
                // The dot of a Turkish İ, left by the lowercase.
                '\u{307}' => return None,
                c => c,
            })
        })
        .collect()
}

/// The language of a page with little text, from the words such documents have. On an ID,
/// "Nume/Nom/Last name" says the same in several languages, the document's own first: only
/// that one counts.
fn guess_short(lines: &[Vec<winrt::OcrWord>]) -> Option<&'static str> {
    let mut words = Vec::new();
    for line in lines {
        let text = line.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        let own = text.split('/').next().unwrap_or("");
        words.extend(own.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 1).map(plain));
    }
    if words.len() > 150 {
        return None;
    }
    let mut scores: Vec<(&str, usize)> = DOCUMENT_WORDS.iter().map(|(iso, list)| (*iso, words.iter().filter(|w| list.contains(&w.as_str())).count())).collect();
    scores.sort_by_key(|s| std::cmp::Reverse(s.1));
    (scores[0].1 >= 2 && scores[0].1 >= scores[1].1 * 2).then_some(scores[0].0)
}

/// The language most of a page's words belong to, when it is clear.
fn guess_language(lines: &[Vec<winrt::OcrWord>]) -> Option<&'static str> {
    if let Some(iso) = guess_short(lines) {
        return Some(iso);
    }
    let words: Vec<String> = lines.iter().flatten().map(|w| w.text.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).collect();
    let mut scores: Vec<(&str, usize)> = MARKERS.iter().map(|(iso, list)| (*iso, words.iter().filter(|w| list.contains(&w.as_str())).count())).collect();
    scores.sort_by_key(|s| std::cmp::Reverse(s.1));
    let (best, n) = scores[0];
    (n >= 3 && n * 2 >= scores[1].1 * 3 && n > scores[1].1).then_some(best)
}

/// Does a language tag ("ro-RO") stand for a language ("ro")?
fn same_language(tag: &str, iso: &str) -> bool {
    tag.split('-').next().is_some_and(|l| l.eq_ignore_ascii_case(iso))
}

/// Where the words read go on the page.
struct Placement {
    /// Points per pixel.
    k: f64,
    /// Clockwise turn of the image that was read.
    turn: u32,
    /// The page image, unturned (pixels).
    w: f64,
    h: f64,
}

impl Placement {
    /// A point of the turned image (pixels, y down) on the page as shown (points, y up).
    fn to_page(&self, x: f64, y: f64, dh: f64) -> (f64, f64) {
        let (ox, oy) = match self.turn {
            90 => (y, self.h - x),
            180 => (self.w - x, self.h - y),
            270 => (self.w - y, x),
            _ => (x, y),
        };
        (ox * self.k, dh - oy * self.k)
    }
}

/// Does the page already have its text? What counts is how much text it draws, its form
/// XObjects included: a few words over a picture (a scanner's "Scanned with…" stamp, a page
/// number) don't, and the picture is still read.
pub(crate) fn has_text(doc: &Document, page: ObjectId) -> bool {
    let mut seen = TextSeen::default();
    let resources = doc.get_page_resources(page).ok().map(|(own, inherited)| {
        own.cloned().or_else(|| inherited.first().and_then(|id| doc.get_dictionary(*id).ok()).cloned()).unwrap_or_default()
    });
    seen.scan(doc, &doc.get_page_content(page), resources.as_ref(), 0);
    seen.chars >= 40 || (seen.chars > 0 && !seen.pictures)
}

#[derive(Default)]
struct TextSeen {
    chars: usize,
    pictures: bool,
}

impl TextSeen {
    fn scan(&mut self, doc: &Document, content: &[u8], resources: Option<&lopdf::Dictionary>, depth: u32) {
        let Ok(ops) = lopdf::content::Content::decode(content) else {
            // Can't be read: the old way, any text operator.
            if content.windows(2).any(|w| w == b"Tj" || w == b"TJ") {
                self.chars += 40;
            }
            return;
        };
        let xobjects = resources
            .and_then(|r| r.get(b"XObject").ok())
            .and_then(|x| doc.dereference(x).ok())
            .and_then(|(_, x)| x.as_dict().ok());
        for op in &ops.operations {
            match op.operator.as_str() {
                "Tj" | "'" | "\"" => self.chars += op.operands.last().and_then(|o| o.as_str().ok()).map_or(0, <[u8]>::len),
                "TJ" => {
                    if let Some(Ok(a)) = op.operands.first().map(Object::as_array) {
                        self.chars += a.iter().filter_map(|o| o.as_str().ok()).map(<[u8]>::len).sum::<usize>();
                    }
                }
                "BI" | "EI" => self.pictures = true,
                "Do" if depth < 8 => {
                    let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) else { continue };
                    let Some(stream) = xobjects.and_then(|x| x.get(name).ok()).and_then(|o| doc.dereference(o).ok()).and_then(|(_, o)| o.as_stream().ok())
                    else {
                        continue;
                    };
                    match stream.dict.get(b"Subtype").and_then(Object::as_name).ok() {
                        Some(b"Image") => self.pictures = true,
                        Some(b"Form") => {
                            let own = stream.dict.get(b"Resources").ok().and_then(|r| doc.dereference(r).ok()).and_then(|(_, r)| r.as_dict().ok());
                            let data = stream.decompressed_content().unwrap_or_else(|_| stream.content.clone());
                            self.scan(doc, &data, own.or(resources), depth + 1);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            if self.chars >= 40 && self.pictures {
                return;
            }
        }
    }
}

/// A Type0 font with Unicode code points as CIDs and no glyphs: the text is invisible,
/// but it can be searched and copied (the ToUnicode map says what each code means).
fn add_font(doc: &mut Document) -> ObjectId {
    let mut cmap = String::from("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
    let ranges: Vec<String> = (0u32..256).map(|hi| format!("<{hi:02X}00> <{hi:02X}FF> <{hi:02X}00>")).collect();
    for block in ranges.chunks(100) {
        cmap.push_str(&format!("{} beginbfrange\n{}\nendbfrange\n", block.len(), block.join("\n")));
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let to_unicode = doc.add_object(Stream::new(dictionary! {}, cmap.into_bytes()));
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor", "FontName" => "GlyphLessFont", "Flags" => 5,
        "FontBBox" => vec![0.into(), 0.into(), 500.into(), 1000.into()], "ItalicAngle" => 0, "Ascent" => 1000, "Descent" => 0,
        "CapHeight" => 1000, "StemV" => 80,
    });
    let cid = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "GlyphLessFont",
        "CIDSystemInfo" => dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 },
        "FontDescriptor" => descriptor, "DW" => 500, "CIDToGIDMap" => "Identity",
    });
    doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "GlyphLessFont", "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid.into()], "ToUnicode" => to_unicode,
    })
}

/// Invisible words over the page, each stretched to the width the engine measured.
fn add_text_layer(doc: &mut Document, page: ObjectId, lines: &[Vec<winrt::OcrWord>], place: &Placement, font: ObjectId) -> Result<(), FileError> {
    let k = place.k;
    if lines.iter().all(|l| l.is_empty()) {
        return Ok(());
    }
    let (_, dh) = pdf::displayed_size(doc, page);
    // Drawn in the coordinates of the page as shown, whatever its /Rotate.
    let mut s = format!("q {} BT 3 Tr
", pdf::display_cm(doc, page));
    for line in lines {
        for word in line {
            let units: Vec<u16> = word.text.encode_utf16().collect();
            if units.is_empty() {
                continue;
            }
            let size = (word.h * k).max(1.0);
            let natural = 0.5 * size * units.len() as f64;
            let scale = (word.w * k / natural * 100.0).clamp(1.0, 1000.0);
            // The baseline's start, and which way the line runs and up is, on the page.
            let base_y = word.y + word.h - 0.15 * word.h;
            let (x, y) = place.to_page(word.x, base_y, dh);
            let (ax, ay) = place.to_page(word.x + 1.0, base_y, dh);
            let (ux, uy) = place.to_page(word.x, base_y - 1.0, dh);
            let (a, b, c, d) = ((ax - x) / k, (ay - y) / k, (ux - x) / k, (uy - y) / k);
            let hex: String = units.iter().map(|u| format!("{u:04X}")).collect();
            s.push_str(&format!("/FOCR {size:.2} Tf {scale:.1} Tz {a:.0} {b:.0} {c:.0} {d:.0} {x:.2} {y:.2} Tm <{hex}> Tj\n"));
        }
    }
    s.push_str("ET Q\n");
    pdf::append_content(doc, page, s.into_bytes(), &[("Font", "FOCR", font.into())])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, x: f64, w: f64) -> winrt::OcrWord {
        winrt::OcrWord { text: text.into(), x, y: 0.0, w, h: 20.0, conf: None }
    }

    fn joined(words: Vec<winrt::OcrWord>) -> Vec<String> {
        let mut line = words;
        join_number_pieces(&mut line);
        line.into_iter().map(|w| w.text).collect()
    }

    #[test]
    fn numbers_cut_after_a_one_are_joined() {
        // CNP 1710313380888 read as "1" + "710313380888,", a space-sized gap apart.
        assert_eq!(joined(vec![w("CNP", 0.0, 50.0), w("1", 56.0, 8.0), w("710313380888,", 69.0, 150.0)]), ["CNP", "1710313380888,"]);
        assert_eq!(joined(vec![w("16.1", 0.0, 40.0), w("1.2026", 47.0, 60.0)]), ["16.11.2026"]);
        assert_eq!(joined(vec![w("227/201", 0.0, 70.0), w("5", 77.0, 10.0)]), ["227/2015"]);
        assert_eq!(joined(vec![w("nr.", 0.0, 20.0), w("1", 26.0, 8.0), w("74/2002)", 39.0, 70.0)]), ["nr.", "174/2002)"]);
    }

    #[test]
    fn language_is_guessed_from_common_words() {
        let line = |t: &str| t.split(' ').map(|x| w(x, 0.0, 10.0)).collect::<Vec<_>>();
        let ro = vec![line("se completeaza descrescator pentru maximum 12 luni in care s-a realizat stagiul de cotizare si pentru care angajatorul"),
                      line("are obligatia de a vira in contul bugetului de stat sumele prin care sau din cu pe")];
        assert_eq!(guess_language(&ro), Some("ro"));
        let en = vec![line("the text on the pages is read first and then the Word document is made from that text for you")];
        assert_eq!(guess_language(&en), Some("en"));
        assert_eq!(guess_language(&[line("4336 4335 1329283524/10.12.2026")]), None);
        assert!(same_language("ro-RO", "ro") && !same_language("en-US", "ro"));
    }

    #[test]
    fn language_of_a_short_document() {
        let line = |t: &str| t.split(' ').map(|x| w(x, 0.0, 10.0)).collect::<Vec<_>>();
        // An ID in three languages, read in English: its own language comes first.
        let id = vec![line("Nume/Nom/Last name"), line("POPESCU"), line("Cetatenie/Nationalite/Nationality"), line("Loc nastere/Lieu de naissance/Place of birth"), line("Domiciliu/Adresse/Address")];
        assert_eq!(guess_language(&id), Some("ro"));
        assert_eq!(guess_language(&[line("Surname"), line("Given names"), line("Place of birth")]), Some("en"));
        assert_eq!(guess_language(&[line("Vorname"), line("Gültig bis"), line("Geburtsort")]), Some("de"));
        assert_eq!(guess_language(&[line("TOTAL 33.60"), line("ABC 12")]), None);
    }

    #[test]
    fn the_way_up_goes_by_how_sure_the_reader_is() {
        let word = |text: &str, wide: f64, high: f64, conf: f64| winrt::OcrWord { text: text.into(), x: 0.0, y: 0.0, w: wide, h: high, conf: Some(conf) };
        // Upright, two rows of an ID's codes, not clean words but sure; upside down, scraps
        // that look like words, sure of nothing.
        let upright = letters(&[vec![word("IDROUPOPESCU<<MARIA<<<<", 600.0, 30.0, 0.6), word("696718", 100.0, 30.0, 0.95)]]);
        let turned = letters(&[vec![word("VIYVW", 100.0, 30.0, 0.1), word("esiwa", 100.0, 30.0, 0.2), word("NDISAdOdNOUCI", 300.0, 30.0, 0.05)]]);
        assert!(upright.1 > turned.1 * 3 / 2 + 10);
        // Lines that run down the picture: the page is on its side.
        assert_eq!(letters(&[vec![word("Contract", 30.0, 200.0, 0.95)]]), (8, 0));
    }

    #[test]
    fn months_drawn_like_l_are_put_right() {
        let mut line = vec![w("lulie", 0.0, 40.0), w("2026", 50.0, 40.0), w("luna", 100.0, 40.0), w("lanuarie,", 150.0, 60.0)];
        fix_month_names(&mut line);
        assert_eq!(line.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Iulie", "2026", "luna", "Ianuarie,"]);
        let mut line = vec![w("inregistrare", 0.0, 90.0), w("Ia", 95.0, 12.0), w("angajator", 112.0, 70.0), w("Ia", 190.0, 12.0)];
        fix_month_names(&mut line);
        assert_eq!(line.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["inregistrare", "la", "angajator", "la"]);
        let mut line = vec![w("2026", 0.0, 40.0), w("O", 60.0, 12.0), w("1059114152/16.02.2026", 80.0, 200.0)];
        fix_month_names(&mut line);
        assert_eq!(line[1].text, "0");
        let mut line = vec![w("Ia", 0.0, 12.0), w("data", 20.0, 30.0)];
        fix_month_names(&mut line);
        assert_eq!(line[0].text, "Ia");
    }

    #[test]
    fn real_gaps_and_words_stay() {
        // Columns of a table: a wide gap.
        assert_eq!(joined(vec![w("3751", 0.0, 40.0), w("1039162441", 52.0, 100.0)]), ["3751", "1039162441"]);
        // A phone number written in groups: the first group doesn't end in 1.
        assert_eq!(joined(vec![w("0742", 0.0, 40.0), w("776", 47.0, 30.0), w("629", 84.0, 30.0)]), ["0742", "776", "629"]);
        // Words, not numbers.
        assert_eq!(joined(vec![w("art.", 0.0, 30.0), w("1", 37.0, 8.0), w("alin.", 52.0, 40.0)]), ["art.", "1", "alin."]);
    }
}
