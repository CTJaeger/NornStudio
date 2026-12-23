//! What a model reads of an attached file that is not a picture.
//!
//! The composer accepts every file. A model, though, reads text (and, on
//! some providers, pictures and PDFs natively), so each file becomes the
//! best text it has: text and code as they are, spreadsheets as one
//! tab-separated table per sheet, Word, PowerPoint and OpenDocument files as
//! their text, and anything else as a short note naming the file — the model
//! can still put it into the project with `save_attachment` and work on it
//! with commands. One grammar for every provider: a header naming the file,
//! the content fenced.

use std::io::Read;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use sha2::{Digest, Sha256};

use super::Attachment;

/// Characters of one file the model reads at most; the rest is cut with a
/// note. The size of the largest text file the composer took before.
const TEXT_CAP: usize = 256 * 1024;
/// Uncompressed bytes read from one part of an Office/OpenDocument file: a
/// tiny archive may unpack to gigabytes.
const PART_CAP: u64 = 32 << 20;
/// Bytes looked at to tell text from binary.
const SNIFF: usize = 8 * 1024;
/// Rendered files kept: every tool round renders the history again.
const CACHE: usize = 8;

type Cached = ([u8; 32], Arc<String>);
static RENDERED: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

/// The text block for one attached file, from a small cache keyed by the
/// payload's hash.
pub(crate) fn attachment_text(a: &Attachment) -> Arc<String> {
    let data = a.data.as_deref().unwrap_or_default();
    let key: [u8; 32] = Sha256::new()
        .chain_update(a.name.as_bytes())
        .chain_update([0])
        .chain_update(data.as_bytes())
        .finalize()
        .into();
    if let Ok(cache) = RENDERED.lock()
        && let Some((_, text)) = cache.iter().find(|(k, _)| *k == key)
    {
        return text.clone();
    }
    let text = Arc::new(render(&a.name, &a.mime, data));
    if let Ok(mut cache) = RENDERED.lock() {
        if cache.len() >= CACHE {
            cache.remove(0);
        }
        cache.push((key, text.clone()));
    }
    text
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn size_label(bytes: usize) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / f64::from(1 << 20))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn render(name: &str, mime: &str, data: &str) -> String {
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return format!("Attached file {name} ({mime}): payload could not be decoded.");
    };
    let ext = extension(name);
    let extracted = match ext.as_str() {
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => spreadsheet(&bytes),
        "docx" | "docm" => office_text(&bytes, |p| p == "word/document.xml"),
        "pptx" | "pptm" => office_text(&bytes, |p| {
            p.starts_with("ppt/slides/slide") && p.ends_with(".xml")
        }),
        "odt" | "odp" => office_text(&bytes, |p| p == "content.xml"),
        _ if mime.starts_with("text/") || mime == "application/json" || looks_like_text(&bytes) => {
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => None,
    };
    match extracted {
        Some(text) => fenced(name, mime, &text),
        None => format!(
            "Attached file {name} ({mime}, {}): its content cannot be shown as text \
             here. To work on it, save it into the project with save_attachment and \
             use commands on the saved file.",
            size_label(bytes.len())
        ),
    }
}

fn fenced(name: &str, mime: &str, text: &str) -> String {
    let total = text.chars().count();
    if total <= TEXT_CAP {
        return format!("Attached file {name} ({mime}):\n```\n{text}\n```");
    }
    let cut: String = text.chars().take(TEXT_CAP).collect();
    format!(
        "Attached file {name} ({mime}), first {TEXT_CAP} of {total} characters — \
         save it into the project with save_attachment to read the rest:\n```\n{cut}\n```"
    )
}

/// UTF-8 without NUL bytes in its first part reads as text, whatever the
/// extension says (`.vb`, `.ini`, `.cs`, a file without extension, …).
fn looks_like_text(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SNIFF)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // A multi-byte character cut at the sniff boundary is still text.
        Err(e) => e.error_len().is_none() && bytes.len() > SNIFF,
    }
}

/// Every sheet as rows of tab-separated cells, under its name.
fn spreadsheet(bytes: &[u8]) -> Option<String> {
    use calamine::{Data, Reader, open_workbook_auto_from_rs};
    let mut book = open_workbook_auto_from_rs(std::io::Cursor::new(bytes)).ok()?;
    let mut out = String::new();
    for name in book.sheet_names() {
        let Ok(range) = book.worksheet_range(&name) else {
            continue;
        };
        out.push_str(&format!("## Sheet: {name}\n"));
        for row in range.rows() {
            let cells: Vec<String> = row
                .iter()
                .map(|c| match c {
                    Data::Empty => String::new(),
                    other => other.to_string().replace(['\t', '\n', '\r'], " "),
                })
                .collect();
            let line = cells.join("\t");
            out.push_str(line.trim_end_matches('\t'));
            out.push('\n');
            if out.len() > TEXT_CAP * 4 {
                return Some(out);
            }
        }
        out.push('\n');
    }
    Some(out)
}

/// The text runs of the matching XML parts of an Office/OpenDocument
/// archive, one line per paragraph, parts in their natural order
/// (slide2 before slide10).
fn office_text(bytes: &[u8], wanted: impl Fn(&str) -> bool) -> Option<String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let mut parts: Vec<String> = archive
        .file_names()
        .filter_map(Result::ok)
        .filter(|n| wanted(n))
        .map(|n| n.into_owned())
        .collect();
    parts.sort_by_key(|n| {
        let digits: String = n.chars().filter(char::is_ascii_digit).collect();
        (digits.parse::<u64>().unwrap_or(0), n.clone())
    });
    if parts.is_empty() {
        return None;
    }
    let mut out = String::new();
    for part in parts {
        let mut xml = Vec::new();
        archive
            .by_name(&part)
            .ok()?
            .take(PART_CAP)
            .read_to_end(&mut xml)
            .ok()?;
        xml_text(&xml, &mut out);
        out.push('\n');
    }
    Some(out)
}

/// Text content of an XML document; a paragraph, line break or table cell
/// ends a line or a cell.
fn xml_text(xml: &[u8], out: &mut String) {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(t)) => out.push_str(&t),
            Ok(Event::GeneralRef(r)) => match r.resolve_char_ref() {
                Ok(Some(c)) => out.push(c),
                _ => match r.as_ref() {
                    "amp" => out.push('&'),
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "quot" => out.push('"'),
                    "apos" => out.push('\''),
                    _ => {}
                },
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "p" => out.push('\n'),
                "tc" | "table-cell" => out.push('\t'),
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "br" | "line-break" => out.push('\n'),
                "tab" => out.push('\t'),
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
        if out.len() > TEXT_CAP * 4 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn att(name: &str, mime: &str, bytes: &[u8]) -> Attachment {
        Attachment {
            kind: "file".into(),
            name: name.into(),
            mime: mime.into(),
            data: Some(b64(bytes)),
        }
    }

    fn zipped(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut z = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
            for (name, body) in parts {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(body.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        out
    }

    #[test]
    fn text_of_any_extension_is_shown() {
        let t = attachment_text(&att("Module1.vb", "application/octet-stream", b"Dim x = 1"));
        assert!(t.contains("```\nDim x = 1\n```"), "{t}");
    }

    #[test]
    fn binary_files_get_a_note() {
        let t = attachment_text(&att(
            "pic.bmp",
            "application/octet-stream",
            &[0, 1, 2, 3, 0],
        ));
        assert!(t.contains("save_attachment"), "{t}");
        assert!(!t.contains("```"));
    }

    #[test]
    fn word_text_comes_out_by_paragraph() {
        let doc = zipped(&[(
            "word/document.xml",
            r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Hallo &amp; Welt</w:t></w:r></w:p><w:p><w:r><w:t>Zeile 2</w:t></w:r></w:p></w:body></w:document>"#,
        )]);
        let t = attachment_text(&att("brief.docx", "application/octet-stream", &doc));
        assert!(t.contains("Hallo & Welt\nZeile 2"), "{t}");
    }

    #[test]
    fn a_spreadsheet_comes_out_as_a_table_per_sheet() {
        let ods = zipped(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#,
            ),
            (
                "content.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="Umsatz"><table:table-row><table:table-cell office:value-type="string"><text:p>Monat</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>Betrag</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string"><text:p>Jan</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="12.5"><text:p>12,5</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
            ),
        ]);
        let t = attachment_text(&att("umsatz.ods", "application/octet-stream", &ods));
        assert!(
            t.contains("## Sheet: Umsatz\nMonat\tBetrag\nJan\t12.5"),
            "{t}"
        );
    }

    #[test]
    fn slides_come_in_their_order() {
        let p = zipped(&[
            (
                "ppt/slides/slide10.xml",
                r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>zehn</a:t></a:r></a:p></p:sld>"#,
            ),
            (
                "ppt/slides/slide2.xml",
                r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>zwei</a:t></a:r></a:p></p:sld>"#,
            ),
        ]);
        let t = attachment_text(&att("deck.pptx", "application/octet-stream", &p));
        let (two, ten) = (t.find("zwei").unwrap(), t.find("zehn").unwrap());
        assert!(two < ten, "{t}");
    }

    #[test]
    fn a_broken_office_file_is_a_note_not_a_crash() {
        let t = attachment_text(&att(
            "kaputt.xlsx",
            "application/octet-stream",
            b"PK\x03\x04nope",
        ));
        assert!(t.contains("cannot be shown"), "{t}");
        let t = attachment_text(&att("kaputt.docx", "application/octet-stream", b"nope"));
        assert!(t.contains("cannot be shown"), "{t}");
    }

    #[test]
    fn long_text_is_cut_with_a_note() {
        let long = "a".repeat(TEXT_CAP + 10);
        let t = attachment_text(&att("big.txt", "text/plain", long.as_bytes()));
        assert!(t.contains(&format!("first {TEXT_CAP} of {}", TEXT_CAP + 10)));
    }

    #[test]
    fn text_sniffing() {
        assert!(looks_like_text("grüße".as_bytes()));
        assert!(!looks_like_text(&[0x50, 0x4b, 0x03, 0x04, 0x00]));
        assert!(!looks_like_text(&[0xff, 0xfe, 0x41]));
    }
}
