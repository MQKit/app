//! Tool 3: merge PDFs, in the user's order, with optional page ranges per file.

use super::{file_size, Analysis, Ctx, Plugin};
use crate::common::pdf;
use contract::{codes, opt, pages, t, FileError, FileRef, Request};
use lopdf::{dictionary, Document, Object, ObjectId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct PdfMerge;

impl Plugin for PdfMerge {
    fn id(&self) -> &'static str {
        "pdf-merge"
    }

    fn manifest(&self) -> Value {
        json!({
            "name": t("Unire PDF", "Merge PDF"),
            "summary": t("Mai multe în unul", "Many into one"),
            "keywords": { "ro": ["combină", "lipește", "uneste", "împreună", "concatenează"], "en": ["combine", "join", "together", "concatenate"] },
            "category": "pdf",
            "icon": "files",
            "input": { "extensions": ["pdf"], "multiple": true, "folders": true, "mode": "combined", "ordered": true, "minFiles": 2,
                       "itemFields": [
                           { "key": "pages", "type": "pages", "syntax": "ordered", "default": "all",
                             "label": t("Pagini", "Pages"), "placeholder": t("toate", "all"),
                             "help": t("De exemplu 1-3, 5, z (ultima)", "For example 1-3, 5, z (last)") }
                       ] },
            "output": { "kind": "single", "extensions": ["pdf"], "replaceOriginalAllowed": false },
            "analysis": { "fast": ["needsPassword", "pageCount", "hasForms", "isSigned"] },
            "ui": { "preview": "none", "estimate": false, "inputList": "standard" },
            "resources": { "class": "light", "diskFactor": 1.2 },
            "presets": [],
            "groups": [ { "id": "more", "label": t("Detalii", "Details"), "order": 1 } ],
            "fields": [
                { "key": "bookmarks", "type": "select", "label": t("Semne de carte", "Bookmarks"), "default": "perFile",
                  "options": [ opt("perFile", "Unul pentru fiecare fișier", "One for each file"), opt("none", "Fără", "None") ] },
                { "key": "keepBookmarks", "type": "toggle", "advanced": true, "group": "more", "default": true,
                  "label": t("Păstrează semnele de carte ale fiecărui fișier", "Keep each file's own bookmarks"),
                  "showIf": { "field": "bookmarks", "eq": "perFile" } },
                { "key": "removeMetadata", "type": "toggle", "advanced": true, "group": "more", "default": false,
                  "label": t("Fără titlu și autor în fișierul nou", "No title and author in the new file") }
            ],
            "rules": [
                { "id": "signature_lost", "when": { "file": "isSigned", "eq": true }, "severity": "confirm",
                  "message": t("Semnăturile digitale nu vor fi valide în fișierul unit.", "Digital signatures won't be valid in the merged file.") }
            ],
            "outputBlock": { "defaults": { "nameTemplate": t("{name}_unit", "{name}_merged") } },
            "errors": {}
        })
    }

    fn analyze(&self, f: &FileRef, req: &Request) -> Analysis {
        let (status, props, code) = pdf::analyze(f, req);
        Analysis { status, props, warnings: vec![], code }
    }

    fn run(&self, ctx: &Ctx) -> Result<(), FileError> {
        let files = &ctx.req.files;
        ctx.run_one("*", || merge(ctx, files));
        Ok(())
    }
}

/// (First, Last, Count) of a document's outline, if it has one.
fn own_outline(doc: &Document) -> Option<(ObjectId, ObjectId, i64)> {
    let o = doc.catalog().ok()?.get(b"Outlines").ok()?;
    let d = doc.dereference(o).ok()?.1.as_dict().ok()?;
    let first = d.get(b"First").and_then(Object::as_reference).ok()?;
    let last = d.get(b"Last").and_then(Object::as_reference).ok()?;
    let count = d.get(b"Count").and_then(Object::as_i64).unwrap_or(1);
    Some((first, last, count))
}

fn file_title(f: &FileRef) -> String {
    f.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn merge(ctx: &Ctx, files: &[FileRef]) -> Result<Value, FileError> {
    let mut out = Document::with_version("1.7");
    let mut next_id = 1u32;
    // (first page id of each file, title, the file's own outline: first, last, count)
    let mut marks: Vec<(ObjectId, String, Option<(ObjectId, ObjectId, i64)>)> = Vec::new();
    let keep_own = ctx.req.bool_or("keepBookmarks", true);
    let mut all_pages: Vec<ObjectId> = Vec::new();
    let mut objects: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut in_bytes = 0u64;
    let mut form = Form::default();
    let mut layers = Layers::default();

    for (i, f) in files.iter().enumerate() {
        ctx.check_cancel()?;
        ctx.progress("*", i as f64 / files.len() as f64 * 0.8, "merge", 1, 2);
        in_bytes += file_size(f.input_path());
        let mut doc = pdf::open_file(f, ctx.req).map_err(|mut e| {
            e.details = Some(json!({ "file": f.id }));
            e
        })?;
        pdf::resolve_named_dests(&mut doc);
        doc.renumber_objects_with(next_id);
        next_id = doc.max_id + 1;
        let page_map = doc.get_pages();
        let count = page_map.len() as u32;
        let spec = f.item.get("pages").and_then(Value::as_str).unwrap_or("all");
        let wanted = pages::parse_ordered(spec, count)
            .map_err(|bad| FileError::with(codes::RANGE_OUT_OF_BOUNDS, json!({ "file": f.id, "part": bad, "pageCount": count })))?;
        let ids: Vec<ObjectId> = page_map.values().copied().collect();
        for p in &ids {
            pdf::materialize_inherited(&mut doc, *p);
        }
        let mut used = std::collections::HashSet::new();
        let mut first = None;
        for n in wanted {
            let src = ids[(n - 1) as usize];
            // A page used twice needs its own page object.
            let pid = if used.insert(src) {
                src
            } else {
                let dict = doc.get_dictionary(src).map_err(FileError::engine)?.clone();
                let new = (next_id, 0);
                next_id += 1;
                objects.insert(new, Object::Dictionary(dict));
                new
            };
            first.get_or_insert(pid);
            all_pages.push(pid);
        }
        // The file's own bookmarks, nested under its entry.
        let own = if keep_own { own_outline(&doc) } else { None };
        if let Some(fp) = first {
            marks.push((fp, file_title(f), own));
        }
        let kept: Vec<ObjectId> = used.into_iter().collect();
        form.add(&mut doc, &kept, i);
        layers.add(&doc);
        // Keep everything except the source catalog and page tree nodes.
        let catalog = doc.trailer.get(b"Root").and_then(Object::as_reference).ok();
        for (id, obj) in doc.objects.into_iter() {
            if Some(id) == catalog {
                continue;
            }
            if let Object::Dictionary(d) = &obj {
                if d.get(b"Type").and_then(Object::as_name).ok() == Some(b"Pages".as_slice()) {
                    continue;
                }
            }
            objects.insert(id, obj);
        }
    }

    // The same logo, font or picture in several files is kept once.
    dedup(&mut objects);

    let pages_id: ObjectId = (next_id, 0);
    next_id += 1;
    for p in &all_pages {
        if let Some(Object::Dictionary(d)) = objects.get_mut(p) {
            d.set("Parent", pages_id);
            d.remove(b"StructParents");
        }
    }
    objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => all_pages.len() as i64,
            "Kids" => all_pages.iter().map(|p| Object::Reference(*p)).collect::<Vec<_>>(),
        }),
    );
    let catalog_id: ObjectId = (next_id, 0);
    next_id += 1;
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages_id };
    if let Some(f) = form.finish() {
        catalog.set("AcroForm", f);
    }
    if let Some(l) = layers.finish() {
        catalog.set("OCProperties", l);
    }

    if ctx.req.str_or("bookmarks", "perFile") == "perFile" && !marks.is_empty() {
        let outlines_id: ObjectId = (next_id, 0);
        next_id += 1;
        let item_ids: Vec<ObjectId> = (0..marks.len()).map(|i| (next_id + i as u32, 0)).collect();
        next_id += marks.len() as u32;
        for (i, (page, title, own)) in marks.iter().enumerate() {
            let mut d = dictionary! {
                "Title" => pdf::text_string(title),
                "Parent" => outlines_id,
                "Dest" => vec![Object::Reference(*page), Object::Name(b"Fit".to_vec())],
            };
            if let Some((first, last, count)) = own {
                d.set("First", *first);
                d.set("Last", *last);
                // negative: closed, so long outlines don't flood the panel
                d.set("Count", -count.abs().max(1));
                // their top level now hangs under this entry
                let mut cur = Some(*first);
                let mut guard = 0;
                while let Some(id) = cur {
                    guard += 1;
                    if guard > 100_000 {
                        break;
                    }
                    let next = match objects.get_mut(&id) {
                        Some(Object::Dictionary(od)) => {
                            od.set("Parent", item_ids[i]);
                            od.get(b"Next").and_then(Object::as_reference).ok()
                        }
                        _ => None,
                    };
                    cur = next;
                }
            }
            if i > 0 {
                d.set("Prev", item_ids[i - 1]);
            }
            if i + 1 < item_ids.len() {
                d.set("Next", item_ids[i + 1]);
            }
            objects.insert(item_ids[i], Object::Dictionary(d));
        }
        objects.insert(
            outlines_id,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines",
                "First" => item_ids[0],
                "Last" => *item_ids.last().unwrap(),
                "Count" => item_ids.len() as i64,
            }),
        );
        catalog.set("Outlines", outlines_id);
        catalog.set("PageMode", Object::Name(b"UseOutlines".to_vec()));
    }
    objects.insert(catalog_id, Object::Dictionary(catalog));

    out.objects = objects;
    out.max_id = next_id;
    out.trailer.set("Root", catalog_id);
    if !ctx.req.bool_or("removeMetadata", false) {
        let info = out.add_object(dictionary! { "Producer" => Object::string_literal("MQKit") });
        out.trailer.set("Info", info);
    }
    ctx.progress("*", 0.85, "restructure", 2, 2);
    out.prune_objects();
    out.compress();
    let dir = ctx.file_dir("merged")?;
    let path = dir.join("result.pdf");
    pdf::save(&mut out, &path, false)?;
    ctx.progress("*", 1.0, "restructure", 2, 2);
    ctx.emit_output("*", &path, "pdf", json!({ "pages": all_pages.len(), "files": files.len() }), in_bytes);
    Ok(Value::Null)
}

/// The fillable forms of all the files as one.
#[derive(Default)]
struct Form {
    fields: Vec<Object>,
    names: std::collections::HashSet<Vec<u8>>,
    resources: lopdf::Dictionary,
    look: Option<Object>,
    order: Vec<Object>,
    needs_look: bool,
}

impl Form {
    /// The fields with a box on the pages kept. Two files made from the same form have
    /// fields of the same name, which a reader would fill together: the later ones get
    /// a name of their own.
    fn add(&mut self, doc: &mut Document, pages: &[ObjectId], file: usize) {
        let Some(form) = doc.catalog().ok().and_then(|c| c.get(b"AcroForm").ok()).and_then(|o| doc.dereference(o).ok()).and_then(|(_, o)| o.as_dict().ok()).cloned() else { return };
        let list = |doc: &Document, o: Option<&Object>| -> Vec<Object> {
            o.and_then(|o| doc.dereference(o).ok()).and_then(|(_, o)| o.as_array().ok()).cloned().unwrap_or_default()
        };
        let boxes: std::collections::HashSet<ObjectId> = pages
            .iter()
            .filter_map(|p| doc.get_dictionary(*p).ok())
            .flat_map(|d| list(doc, d.get(b"Annots").ok()))
            .filter_map(|a| a.as_reference().ok())
            .collect();
        let look = form.get(b"DA").ok().and_then(|o| doc.dereference(o).ok()).map(|(_, o)| o.clone());
        let before = self.fields.len();
        for f in list(doc, form.get(b"Fields").ok()) {
            let Ok(id) = f.as_reference() else { continue };
            if !keep_field(doc, id, &boxes, 0) {
                continue;
            }
            let Ok(d) = doc.get_dictionary_mut(id) else { continue };
            // A signature signs its own file only: its picture stays, not the claim.
            if d.get(b"FT").and_then(Object::as_name).ok() == Some(b"Sig".as_slice()) && d.has(b"V") {
                continue;
            }
            if let (Some(l), false) = (&look, d.has(b"DA")) {
                d.set("DA", l.clone());
            }
            if let Ok(Object::String(name, format)) = d.get(b"T").cloned() {
                let mut new = name.clone();
                let mut n = file + 1;
                while self.names.contains(&new) {
                    let suffix = format!("_{n}");
                    new = name.clone();
                    if name.starts_with(&[0xFE, 0xFF]) {
                        new.extend(suffix.encode_utf16().flat_map(u16::to_be_bytes));
                    } else {
                        new.extend_from_slice(suffix.as_bytes());
                    }
                    n += 1;
                }
                if new != name {
                    d.set("T", Object::String(new.clone(), format));
                }
                self.names.insert(new);
            }
            self.fields.push(f);
        }
        if self.fields.len() == before {
            return;
        }
        self.needs_look |= form.get(b"NeedAppearances").and_then(Object::as_bool).unwrap_or(false);
        self.order.extend(list(doc, form.get(b"CO").ok()));
        if self.look.is_none() {
            self.look = look;
        }
        // Fonts and the like, by kind and name.
        let Some(dr) = form.get(b"DR").ok().and_then(|o| doc.dereference(o).ok()).and_then(|(_, o)| o.as_dict().ok()) else { return };
        for (kind, v) in dr.iter() {
            let Some(theirs) = doc.dereference(v).ok().and_then(|(_, o)| o.as_dict().ok()) else { continue };
            let mut ours = self.resources.get(kind).and_then(Object::as_dict).cloned().unwrap_or_default();
            for (name, r) in theirs.iter() {
                if !ours.has(name) {
                    ours.set(name.clone(), r.clone());
                }
            }
            self.resources.set(kind.clone(), ours);
        }
    }

    fn finish(self) -> Option<lopdf::Dictionary> {
        if self.fields.is_empty() {
            return None;
        }
        let mut d = dictionary! { "Fields" => self.fields, "DR" => self.resources };
        if let Some(l) = self.look {
            d.set("DA", l);
        }
        if self.needs_look {
            d.set("NeedAppearances", true);
        }
        if !self.order.is_empty() {
            d.set("CO", self.order);
        }
        Some(d)
    }
}

/// Whether a field has a box among `boxes`; its boxes on other pages are taken off.
fn keep_field(doc: &mut Document, id: ObjectId, boxes: &std::collections::HashSet<ObjectId>, depth: u32) -> bool {
    if boxes.contains(&id) {
        return true;
    }
    let kids = doc
        .get_dictionary(id)
        .ok()
        .and_then(|d| d.get(b"Kids").ok())
        .and_then(|o| doc.dereference(o).ok())
        .and_then(|(_, o)| o.as_array().ok())
        .cloned()
        .unwrap_or_default();
    if depth > 32 {
        return false;
    }
    let kept: Vec<Object> = kids.into_iter().filter(|k| k.as_reference().is_ok_and(|k| keep_field(doc, k, boxes, depth + 1))).collect();
    if kept.is_empty() {
        return false;
    }
    if let Ok(d) = doc.get_dictionary_mut(id) {
        d.set("Kids", kept);
    }
    true
}

/// The layers of all the files, each shown or hidden as it was.
#[derive(Default)]
struct Layers {
    all: Vec<Object>,
    off: Vec<Object>,
    lists: lopdf::Dictionary,
}

impl Layers {
    fn add(&mut self, doc: &Document) {
        let get = |d: &lopdf::Dictionary, k: &[u8]| d.get(k).ok().and_then(|o| doc.dereference(o).ok()).map(|(_, o)| o.clone());
        let list = |d: &lopdf::Dictionary, k: &[u8]| get(d, k).and_then(|o| o.as_array().ok().cloned()).unwrap_or_default();
        let Some(Object::Dictionary(props)) = doc.catalog().ok().and_then(|c| get(c, b"OCProperties")) else { return };
        let groups = list(&props, b"OCGs");
        let Some(Object::Dictionary(shown)) = get(&props, b"D") else {
            self.all.extend(groups);
            return;
        };
        let on = list(&shown, b"ON");
        if shown.get(b"BaseState").and_then(Object::as_name).ok() == Some(b"OFF".as_slice()) {
            self.off.extend(groups.iter().filter(|g| !on.contains(g)).cloned());
        }
        self.off.extend(list(&shown, b"OFF"));
        for key in [b"Order".as_slice(), b"RBGroups", b"Locked", b"AS"] {
            let more = list(&shown, key);
            if !more.is_empty() {
                let mut ours = self.lists.get(key).and_then(Object::as_array).cloned().unwrap_or_default();
                ours.extend(more);
                self.lists.set(key.to_vec(), ours);
            }
        }
        self.all.extend(groups);
    }

    fn finish(self) -> Option<lopdf::Dictionary> {
        if self.all.is_empty() {
            return None;
        }
        let mut shown = self.lists;
        shown.set("OFF", self.off);
        Some(dictionary! { "OCGs" => self.all, "D" => shown })
    }
}

/// Objects that are byte-for-byte the same (streams: images, fonts, contents; and font,
/// font descriptor and graphics state dictionaries) become one, references rewritten. A few
/// rounds, since a font is only the same once its font file has been merged. Pages,
/// annotations and bookmarks are never merged: each must stay its own object.
fn dedup(objects: &mut BTreeMap<ObjectId, Object>) {
    use std::collections::hash_map::DefaultHasher;
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    for _ in 0..4 {
        let mut seen: HashMap<u64, Vec<ObjectId>> = HashMap::new();
        let mut remap: HashMap<ObjectId, ObjectId> = HashMap::new();
        for (id, obj) in objects.iter() {
            let key = match obj {
                Object::Stream(st) if st.content.len() >= 64 => {
                    let mut h = DefaultHasher::new();
                    format!("{:?}", st.dict).hash(&mut h);
                    st.content.hash(&mut h);
                    h.finish()
                }
                Object::Dictionary(d) => {
                    let ty = d.get(b"Type").and_then(Object::as_name).unwrap_or(b"");
                    if !matches!(ty, b"Font" | b"FontDescriptor" | b"ExtGState") {
                        continue;
                    }
                    let mut h = DefaultHasher::new();
                    format!("{:?}", d).hash(&mut h);
                    h.finish()
                }
                _ => continue,
            };
            let same = seen.entry(key).or_default();
            // A hash match is checked for real equality before merging.
            if let Some(first) = same.iter().find(|f| same_object(&objects[f], obj)) {
                remap.insert(*id, *first);
            } else {
                same.push(*id);
            }
        }
        if remap.is_empty() {
            return;
        }
        for id in remap.keys() {
            objects.remove(id);
        }
        for obj in objects.values_mut() {
            rewrite_refs(obj, &remap);
        }
    }
}

fn same_object(a: &Object, b: &Object) -> bool {
    match (a, b) {
        (Object::Stream(x), Object::Stream(y)) => x.content == y.content && format!("{:?}", x.dict) == format!("{:?}", y.dict),
        (Object::Dictionary(x), Object::Dictionary(y)) => format!("{:?}", x) == format!("{:?}", y),
        _ => false,
    }
}

fn rewrite_refs(o: &mut Object, remap: &std::collections::HashMap<ObjectId, ObjectId>) {
    match o {
        Object::Reference(id) => {
            if let Some(n) = remap.get(id) {
                *id = *n;
            }
        }
        Object::Array(a) => a.iter_mut().for_each(|x| rewrite_refs(x, remap)),
        Object::Dictionary(d) => d.iter_mut().for_each(|(_, v)| rewrite_refs(v, remap)),
        Object::Stream(s) => s.dict.iter_mut().for_each(|(_, v)| rewrite_refs(v, remap)),
        _ => {}
    }
}
