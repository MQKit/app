"""Redact a PDF for real with PyMuPDF: what is under each black box (text, pictures,
drawings) is taken out of the file, not just covered.

    python -I redact.py <site-packages;…> <spec.json> <in.pdf> <out.pdf>

spec.json: {"terms": ["Ana Pop", …], "patterns": ["email", "phone", "iban", "card", "idnum"],
            "boxes": [{"page": 1, "x": .., "y": .., "w": .., "h": ..}],   # fractions of the page as shown
            "color": [0, 0, 0], "scrub": true, "password": null}
stdout: "progress <0..1>" lines, then "done <count>" or "error <code> <message>".
"""
import json
import re
import sys
import unicodedata
from urllib.parse import unquote

for p in reversed(sys.argv[1].split(";")):
    if p and p not in sys.path:
        sys.path.insert(0, p)
sys.dont_write_bytecode = True

PATTERNS = {
    # The address may break after the @ or before a dot at the end of a line.
    "email": r"[\w.+-]+@\n?[\w-]+(?:\n?\.[\w-]+)+",
    # +40 721 234 567, (021) 123-4567, 0721234567: at least 9 digits with the usual separators.
    "phone": r"(?<!\w)\+?\(?\d{1,4}\)?(?:[ .\-/]?\(?\d{2,4}\)?){2,5}(?!\w)",
    "iban": r"\b[A-Z]{2}\d{2}(?:[ \n]?[A-Z0-9]{4}){2,7}(?:[ \n]?[A-Z0-9]{1,4})?\b",
    "card": r"(?<!\d)\d(?:[ \n-]{0,2}\d){12,}",
    # National ID and tax numbers: long runs of digits (9–13).
    "idnum": r"(?<!\d)\d{9,13}(?!\d)",
}

# Every kind of dash and space a PDF may use, one character for one.
PLAIN = {**{ord(c): "-" for c in "\u00ad\u2010\u2011\u2012\u2013\u2014\u2015\u2212\ufe63\uff0d"},
         **{ord(c): " " for c in "\t\u00a0\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u202f\u205f\u3000"}}


def luhn(s):
    d = [int(c) for c in s if c.isdigit()]
    total = 0
    for i, n in enumerate(reversed(d)):
        if i % 2:
            n *= 2
            if n > 9:
                n -= 9
        total += n
    return total % 10 == 0


def iban_ok(s):
    s = "".join(s.split())
    if not 15 <= len(s) <= 34:
        return False
    s = s[4:] + s[:4]
    return int("".join(str(int(c, 36)) for c in s)) % 97 == 1


def cards(text):
    """Card numbers inside runs of digits, also when another number stands right beside."""
    for m in re.finditer(PATTERNS["card"], text):
        at = [i for i in range(m.start(), m.end()) if text[i].isdigit()]
        k = 0
        while k + 13 <= len(at):
            if k and at[k] == at[k - 1] + 1:  # not the start of a group
                k += 1
                continue
            for n in range(min(19, len(at) - k), 12, -1):
                last = at[k + n - 1]
                whole = k + n == len(at) or at[k + n] != last + 1
                if whole and luhn(text[at[k]:last + 1]):
                    yield at[k], last + 1
                    k += n
                    break
            else:
                k += 1


def matches(kind, text):
    """(start, end) of what a pattern finds in text (dashes and spaces already plain)."""
    if kind == "card":
        yield from cards(text)
        return
    for m in re.finditer(PATTERNS[kind], text):
        a, b = m.span()
        got = m.group(0)
        if kind == "phone":
            digits = sum(c.isdigit() for c in got)
            # More digits than a phone number has: several numbers in a row.
            if digits < 9 or (digits > 15 and not re.match(r"\+|\(?0", got)):
                continue
        elif kind == "iban":
            # The word after it is not part of it: the checksum tells where it ends.
            ends = [e for e in range(a + 15, b + 1) if iban_ok(text[a:e]) and not text[a:e][-1].isspace()]
            if ends:
                b = ends[-1]
            elif "\n" in got:
                b = a + got.index("\n")
                if b - a < 15:
                    continue
        yield a, b


def folded(text):
    """Lower case, without accents or ligatures, and which character each letter came from."""
    out, at = [], []
    base = ""
    for i, c in enumerate(text):
        for x in unicodedata.normalize("NFKD", c):
            if unicodedata.category(x) == "Mn" and base < "\u0590":
                continue
            base = x
            for y in x.lower():
                out.append(y)
                at.append(i)
    return "".join(out), at


def term_regex(term):
    """The words of a term, on one line or broken over two (with a hyphen or without)."""
    words = ["(?:\u00ad\\n?|[-\u2010]\\n)?".join(re.escape(c) for c in w) for w in folded(term)[0].split()]
    return re.compile(r"\s+".join(words)) if words else None


class Finder:
    def __init__(self, terms, kinds):
        self.terms = [r for r in map(term_regex, terms) if r]
        self.kinds = kinds

    def spans(self, text, kinds=None):
        found = []
        if self.terms:
            low, at = folded(text)
            for r in self.terms:
                found += [(at[m.start()], at[m.end() - 1] + 1) for m in r.finditer(low)]
        plain = text.translate(PLAIN)
        for k in self.kinds:
            if kinds is None or k in kinds:
                found += matches(k, plain)
        return found

    def cover(self, text, kinds=None):
        """The text with what was found replaced by blocks, or None if nothing was."""
        spans = self.spans(text, kinds)
        if not spans:
            return None
        chars = list(text)
        for a, b in spans:
            chars[a:b] = ["\u2588"] * (b - a)
        return "".join(chars)


def say(line):
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def text_of(page):
    """The page's text, lines one after another, with (line, box) for every character."""
    text, where = [], []
    n = 0
    for block in page.get_text("rawdict").get("blocks", []):
        for line in block.get("lines", []):
            for span in line.get("spans", []):
                for c in span.get("chars", []):
                    for x in c["c"]:
                        text.append(x)
                        where.append((n, c["bbox"]))
            text.append("\n")
            where.append(None)
            n += 1
    return "".join(text), where


# Texts of a PDF that are not on its pages, by the key they stand under: bookmarks,
# descriptions, form values, comments, document details.
TEXT_KEYS = {"Title", "Author", "Subject", "Keywords", "Creator", "Contents", "V", "DV", "RV", "RC", "TU", "Opt", "Subj",
             "Alt", "ActualText", "E", "Desc"}
# Strings that are part of how the file works, never text.
OTHER_KEYS = {"Registry", "Ordering", "CharSet", "DA", "DS", "ID", "O", "U", "OE", "UE", "Perms", "Cert", "FontFamily"}


def pdf_string(raw):
    """(text) or <hex> as written in a PDF object, decoded."""
    if raw[:1] == b"<":
        h = re.sub(rb"[^0-9A-Fa-f]", b"", raw)
        data = bytes.fromhex((h + b"0" * (len(h) % 2)).decode())
    else:
        def one(m):
            g = m.group(1)
            if g[:1].isdigit():
                return bytes([int(g, 8) & 255])
            return {b"n": b"\n", b"r": b"\r", b"t": b"\t", b"b": b"\b", b"f": b"\f", b"\n": b"", b"\r": b"", b"\r\n": b""}.get(g, g)
        data = re.sub(rb"\\([0-7]{1,3}|\r\n|.)", one, raw[1:-1], flags=re.S)
    if data[:2] == b"\xfe\xff":
        return data[2:].decode("utf-16-be", "replace")
    if data[:2] == b"\xff\xfe":
        return data[2:].decode("utf-16-le", "replace")
    if data[:3] == b"\xef\xbb\xbf":
        return data[3:].decode("utf-8", "replace")
    return data.decode("latin-1")


STRINGS = re.compile(rb"<<|>>|<[0-9A-Fa-f\s]*>|\((?:[^()\\]|\\.)*\)|/[^\s<>\[\]()/%{}]*", re.S)


def clean_object(source, find):
    """A PDF object's text with what must be hidden taken out of its strings, or None."""
    raw = source.encode("utf-8", "surrogateescape")
    # Nested unescaped parentheses: escaped first, so each string is one piece.
    fixed, depth, i = bytearray(), 0, 0
    while i < len(raw):
        c = raw[i:i + 1]
        if depth and c == b"\\":
            fixed += raw[i:i + 2]
            i += 2
            continue
        if c == b"(":
            fixed += b"\\(" if depth else c
            depth += 1
        elif c == b")" and depth:
            depth -= 1
            fixed += b"\\)" if depth else c
        else:
            fixed += c
        i += 1
    key, changed = "", False

    def one(m):
        nonlocal key, changed
        tok = m.group(0)
        if tok[:1] == b"/":
            key = tok[1:].decode("latin-1")
            return tok
        if tok in (b"<<", b">>") or key in OTHER_KEYS:
            return tok
        text = pdf_string(tok)
        if re.match(r"D:\d{4}", text):
            return tok
        new = find.cover(text, None if key in TEXT_KEYS else ())
        if new is None:
            return tok
        changed = True
        return b"<" + (b"\xfe\xff" + new.encode("utf-16-be", "replace")).hex().encode() + b">"

    out = STRINGS.sub(one, bytes(fixed))
    return out.decode("utf-8", "surrogateescape") if changed else None


def forget_field(doc, xref):
    """The value of a form field leaves the file (the box on the page goes with its widget)."""
    seen = set()
    while xref and xref not in seen:
        seen.add(xref)
        for k in ("V", "DV", "RV", "Opt", "TU", "AP", "MK", "AA", "I"):
            if doc.xref_get_key(xref, k)[0] != "null":
                doc.xref_set_key(xref, k, "null")
        kind, parent = doc.xref_get_key(xref, "Parent")
        xref = int(parent.split()[0]) if kind == "xref" else 0


def overlaps(a, b):
    r = a & b
    return not r.is_empty and r.width > 0.5 and r.height > 0.5


def main():
    import pymupdf

    spec = json.load(open(sys.argv[2], encoding="utf-8"))
    doc = pymupdf.open(sys.argv[3])
    if doc.needs_pass and not doc.authenticate(spec.get("password") or ""):
        say("error password_required")
        return
    color = tuple(c / 255 for c in spec.get("color", [0, 0, 0]))
    terms = [t for t in (spec.get("terms") or []) if t.strip()]
    find = Finder(terms, [p for p in (spec.get("patterns") or []) if p in PATTERNS])
    boxes = spec.get("boxes") or []
    scrub = spec.get("scrub", True)
    count = 0
    n = len(doc)
    for i, page in enumerate(doc):
        say(f"progress {i / max(n, 1):.3f}")
        # Boxes drawn in the app: fractions of the page as shown → the page's own space.
        shown = page.rect
        drawn = []
        for b in boxes:
            if int(b.get("page", 0)) != i + 1:
                continue
            r = pymupdf.Rect(b["x"] * shown.width, b["y"] * shown.height,
                             (b["x"] + b["w"]) * shown.width, (b["y"] + b["h"]) * shown.height)
            drawn.append(r * page.derotation_matrix)

        # Form fields, notes and links hold their text outside the page: they go whole.
        whole = []
        for w in list(page.widgets() or []):
            value = w.field_value if isinstance(w.field_value, str) else ""
            if (value and find.spans(value)) or any(overlaps(w.rect, r) for r in drawn):
                whole.append(pymupdf.Rect(w.rect))
                forget_field(doc, w.xref)
                page.delete_widget(w)
        for a in list(page.annots() or []):
            info = a.info
            text = "\n".join(info.get(k) or "" for k in ("content", "title", "subject"))
            free = a.type[0] == pymupdf.PDF_ANNOT_FREE_TEXT
            hit = bool(find.spans(text)) or any(overlaps(a.rect, r) for r in drawn)
            if hit:
                if free:
                    whole.append(pymupdf.Rect(a.rect))
                count += not free
                page.delete_annot(a)
            elif scrub and a.type[0] in (pymupdf.PDF_ANNOT_TEXT, pymupdf.PDF_ANNOT_POPUP, pymupdf.PDF_ANNOT_FILE_ATTACHMENT):
                page.delete_annot(a)
            elif scrub and any(info.get(k) for k in ("title", "subject") + (() if free else ("content",))):
                for k in ("T", "Subj") + (() if free else ("Contents", "RC")):
                    doc.xref_set_key(a.xref, k, "null")
        for link in page.get_links():
            uri = unquote(link.get("uri") or link.get("file") or "")
            if not uri:
                continue
            direct = re.match(r"(?i)(mailto|tel|sms|callto|whatsapp):", uri)
            # Long numbers in an ordinary address are page numbers, not people's.
            if find.spans(uri, None if direct else ("email", "iban")) or any(overlaps(link["from"], r) for r in drawn):
                page.delete_link(link)

        rects = []
        text, where = text_of(page)
        for a, b in find.spans(text):
            lines = {}
            for spot in where[a:b]:
                if spot:
                    lines[spot[0]] = lines.get(spot[0], pymupdf.EMPTY_RECT()) | pymupdf.Rect(spot[1])
            rects += [r for r in lines.values() if not r.is_empty]
        # What only MuPDF's own search recognises.
        for t in terms:
            for r in page.search_for(t.strip()):
                if not any(r in x + (-1, -1, 1, 1) for x in rects):
                    rects.append(r)
        rects += whole + drawn
        for r in rects:
            page.add_redact_annot(r, fill=color)
        if rects:
            # Text and drawings under a box go; pictures lose only the covered pixels.
            page.apply_redactions(images=pymupdf.PDF_REDACT_IMAGE_PIXELS,
                                  graphics=pymupdf.PDF_REDACT_LINE_ART_REMOVE_IF_COVERED)
            count += len(rects)
    if scrub:
        # Metadata, attached files, hidden text, scripts: what a PDF can carry unseen.
        doc.scrub(attached_files=True, clean_pages=True, embedded_files=True, hidden_text=True,
                  javascript=True, metadata=True, redactions=False, redact_images=0, remove_links=False,
                  reset_fields=False, reset_responses=True, thumbnails=True, xml_metadata=True)
    # The same words outside the pages: bookmarks, descriptions, lists of choices, details.
    if find.terms or find.kinds:
        for xref in range(1, doc.xref_length()):
            if doc.xref_is_stream(xref):
                if doc.xref_get_key(xref, "Type")[1] == "/Metadata" and find.spans(doc.xref_stream(xref).decode("utf-8", "replace"), ("email", "iban")):
                    doc.del_xml_metadata()
                    doc.update_stream(xref, b" ")
                continue
            source = doc.xref_object(xref, compressed=True, ascii=True)
            if "(" not in source and "<" not in source.replace("<<", ""):
                continue
            if "/ByteRange" in source:  # a signature: bytes, not text
                continue
            new = clean_object(source, find)
            if new is not None:
                doc.update_object(xref, new)
                count += 1
    # A protected file stays protected, with the same passwords.
    doc.save(sys.argv[4], garbage=4, deflate=True, encryption=pymupdf.PDF_ENCRYPT_KEEP)
    say(f"done {count}")


if __name__ == "__main__":
    try:
        main()
    except Exception as e:  # reported to the app as one line
        say(f"error failed {type(e).__name__}: {e}")
