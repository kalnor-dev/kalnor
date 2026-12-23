//! Unit tests for `web::anhaenge`.

use super::*;

#[test]
fn trennen_ist_umkehrung_von_block() {
    let voll =
        format!("Frage\n\n{KOPF_MARKE}[\"a.txt\",\"b \\\"x\\\".md\"] ---\nText\n{ENDE_MARKE}");
    let (text, namen) = trennen(&voll);
    assert_eq!(text, "Frage");
    assert_eq!(namen, vec!["a.txt".to_owned(), "b \"x\".md".to_owned()]);
    assert_eq!(trennen("nur Text").0, "nur Text");
}

#[test]
fn kaputte_und_eingebettete_anhangsmarken_legen_keinen_inhalt_offen() {
    for rest in [
        "[] ---\nprivat".to_owned(),
        format!("kaputt ---\nprivat\n{ENDE_MARKE}"),
        format!("[] ---\nprivat\n\n{KOPF_MARKE}[] ---\nText\n{ENDE_MARKE}"),
    ] {
        assert_eq!(
            trennen(&format!("Frage\n\n{KOPF_MARKE}{rest}")),
            ("Frage", vec![])
        );
    }
}

#[test]
fn namen_werden_bereinigt() {
    assert_eq!(name_bereinigen("../../etc/pass\nwd.txt"), "passwd.txt");
    assert_eq!(name_bereinigen("  "), "Anhang");
    assert_eq!(prozent_dekodieren("a%20b%C3%A4"), Some("a bä".to_owned()));
    assert_eq!(prozent_dekodieren("%zz"), None);
}

#[test]
fn arten_werden_erkannt() {
    assert!(matches!(art_bestimmen("a.txt", b"hi"), Ok(Art::Text)));
    assert!(matches!(art_bestimmen("a.bin", b"%PDF-1.4"), Ok(Art::Pdf)));
    assert!(matches!(
        art_bestimmen("a.txt", b"\x89PNG\r\n"),
        Ok(Art::Bild)
    ));
    assert!(art_bestimmen("a.exe", b"MZ").is_err());
    assert!(art_bestimmen("a.pdf", b"kein pdf").is_err());
}

#[test]
fn vorbereiten_trennt_bilder_vom_textblock_und_prueft_vision() {
    let dir = tempfile::tempdir().unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&(13u32).to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0, 0, 0, 0]);
    png.extend_from_slice(&(0u32).to_be_bytes());
    png.extend_from_slice(b"IEND");
    png.extend_from_slice(&[0, 0, 0, 0]);

    let bild_res = speichern(dir.path(), "bild.png", &png).unwrap();
    let text_res = speichern(dir.path(), "notiz.txt", b"Hallo Text").unwrap();
    let bild_id = bild_res["id"].as_str().unwrap().to_owned();
    let text_id = text_res["id"].as_str().unwrap().to_owned();

    // Rueckwaertskompatible Meta ohne `kind` wird wie Text gelesen.
    let alt_id = "0123456789abcdef0123456789abcdef";
    fs::write(
        ordner(dir.path()).join(format!("{alt_id}.json")),
        r#"{"name":"alt.txt","size":3,"chars":3,"text":"alt","created_ms":1}"#,
    )
    .unwrap();
    let alt_vorb = vorbereiten(
        dir.path(),
        "Frage",
        &[alt_id.to_owned()],
        Backend::Claude,
        "subscription",
        false,
        false,
    )
    .unwrap();
    assert!(alt_vorb.bilder.is_empty());
    assert!(
        alt_vorb
            .prompt
            .contains("[Anhang 1: alt.txt]\nalt\n[Ende Anhang 1]")
    );

    // Ohne Vision-Unterstuetzung wird ein Bildanhang abgelehnt.
    let err = vorbereiten(
        dir.path(),
        "Frage",
        std::slice::from_ref(&bild_id),
        Backend::Claude,
        "subscription",
        false,
        false,
    )
    .err()
    .unwrap();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert_eq!(err.1, MELDUNG_MODELL_OHNE_VISION);

    // Mit Vision + Text: Bild wird nicht als [Anhang ...]-Text geklebt, Name bleibt in Metadaten.
    let vorb = vorbereiten(
        dir.path(),
        "Frage",
        &[text_id, bild_id.clone()],
        Backend::Claude,
        "subscription",
        false,
        true,
    )
    .unwrap();
    assert_eq!(vorb.bilder.len(), 1);
    assert_eq!(vorb.bilder[0].id, bild_id);
    assert!(!vorb.prompt.contains("[Anhang 2:"));
    assert!(
        vorb.prompt
            .contains("[Anhang 1: notiz.txt]\nHallo Text\n[Ende Anhang 1]")
    );
    let (aufgabe, namen) = trennen(&vorb.prompt);
    assert_eq!(aufgabe, "Frage");
    assert_eq!(namen, vec!["notiz.txt".to_owned(), "bild.png".to_owned()]);
}

struct TestZipEintrag<'a> {
    name: &'a str,
    daten: &'a [u8],
    methode: u16,
    flags: u16,
    entpackt_override: Option<u32>,
    komprimiert_override: Option<u32>,
    crc_override: Option<u32>,
    unix_mode: u32,
}

impl<'a> TestZipEintrag<'a> {
    fn stored(name: &'a str, daten: &'a [u8]) -> Self {
        Self {
            name,
            daten,
            methode: 0,
            flags: 0x0800,
            entpackt_override: None,
            komprimiert_override: None,
            crc_override: None,
            unix_mode: 0o100_644,
        }
    }
}

fn test_zip_bauen(eintraege: &[TestZipEintrag<'_>]) -> Vec<u8> {
    let mut aus = Vec::new();
    let mut zentral = Vec::new();
    for e in eintraege {
        let offset = aus.len() as u32;
        let crc = e.crc_override.unwrap_or_else(|| crc32_ieee(e.daten));
        let komp = e.komprimiert_override.unwrap_or(e.daten.len() as u32);
        let entp = e.entpackt_override.unwrap_or(e.daten.len() as u32);
        let name_b = e.name.as_bytes();
        let name_len = name_b.len() as u16;

        aus.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        aus.extend_from_slice(&20_u16.to_le_bytes());
        aus.extend_from_slice(&e.flags.to_le_bytes());
        aus.extend_from_slice(&e.methode.to_le_bytes());
        aus.extend_from_slice(&0_u16.to_le_bytes());
        aus.extend_from_slice(&0x0021_u16.to_le_bytes());
        aus.extend_from_slice(&crc.to_le_bytes());
        aus.extend_from_slice(&komp.to_le_bytes());
        aus.extend_from_slice(&entp.to_le_bytes());
        aus.extend_from_slice(&name_len.to_le_bytes());
        aus.extend_from_slice(&0_u16.to_le_bytes());
        aus.extend_from_slice(name_b);
        aus.extend_from_slice(e.daten);

        zentral.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
        zentral.extend_from_slice(&0x031E_u16.to_le_bytes());
        zentral.extend_from_slice(&20_u16.to_le_bytes());
        zentral.extend_from_slice(&e.flags.to_le_bytes());
        zentral.extend_from_slice(&e.methode.to_le_bytes());
        zentral.extend_from_slice(&0_u16.to_le_bytes());
        zentral.extend_from_slice(&0x0021_u16.to_le_bytes());
        zentral.extend_from_slice(&crc.to_le_bytes());
        zentral.extend_from_slice(&komp.to_le_bytes());
        zentral.extend_from_slice(&entp.to_le_bytes());
        zentral.extend_from_slice(&name_len.to_le_bytes());
        zentral.extend_from_slice(&0_u16.to_le_bytes());
        zentral.extend_from_slice(&0_u16.to_le_bytes());
        zentral.extend_from_slice(&0_u16.to_le_bytes());
        zentral.extend_from_slice(&0_u16.to_le_bytes());
        zentral.extend_from_slice(&(e.unix_mode << 16).to_le_bytes());
        zentral.extend_from_slice(&offset.to_le_bytes());
        zentral.extend_from_slice(name_b);
    }
    let cd_offset = aus.len() as u32;
    let cd_size = zentral.len() as u32;
    let anzahl = eintraege.len() as u16;
    aus.extend_from_slice(&zentral);
    aus.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
    aus.extend_from_slice(&0_u16.to_le_bytes());
    aus.extend_from_slice(&0_u16.to_le_bytes());
    aus.extend_from_slice(&anzahl.to_le_bytes());
    aus.extend_from_slice(&anzahl.to_le_bytes());
    aus.extend_from_slice(&cd_size.to_le_bytes());
    aus.extend_from_slice(&cd_offset.to_le_bytes());
    aus.extend_from_slice(&0_u16.to_le_bytes());
    aus
}

fn minimal_pdf_seiten(seiten: &[&str]) -> Vec<u8> {
    let mut objekte: Vec<String> = Vec::new();
    let mut kids = Vec::new();
    // 1: Catalog, 2: Pages, 3: Font
    objekte.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objekte.push(String::new());
    objekte.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
    for text in seiten {
        let page_id = objekte.len() + 1;
        let content_id = page_id + 1;
        kids.push(format!("{page_id} 0 R"));
        objekte.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 120] /Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"
            ));
        let stream = if text.is_empty() {
            "0.2 0.4 0.8 rg 20 20 100 60 re f".to_owned()
        } else {
            format!("BT /F1 14 Tf 20 60 Td ({text}) Tj ET")
        };
        objekte.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    objekte[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        seiten.len()
    );
    let mut pdf = String::from("%PDF-1.4\n");
    let mut stellen = Vec::new();
    for (i, objekt) in objekte.iter().enumerate() {
        stellen.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{objekt}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objekte.len() + 1
    ));
    for stelle in &stellen {
        pdf.push_str(&format!("{stelle:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objekte.len() + 1
    ));
    pdf.into_bytes()
}

#[test]
fn xlsx_begrenzt_shared_strings_vor_dem_kopieren_ueber_alle_blaetter() {
    let zelle = r#"<c t="s"><v>0</v></c>"#;
    for n in [
        MAX_GESAMT_ZEICHEN - 1,
        MAX_GESAMT_ZEICHEN,
        MAX_GESAMT_ZEICHEN + 1,
    ] {
        let mut rest = MAX_GESAMT_ZEICHEN;
        let text = xlsx_sheet_text(&format!("<row>{zelle}</row>"), &["ä".repeat(n)], &mut rest);
        assert_eq!(text.is_ok(), n <= MAX_GESAMT_ZEICHEN);
        if let Ok(text) = text {
            assert_eq!(text.chars().count(), n);
        }
    }
    let mut rest = 6;
    assert_eq!(
        xlsx_sheet_text(
            "<row><c/><c><v>12</v></c></row><row><c><v>34</v></c></row>",
            &[],
            &mut rest
        )
        .unwrap(),
        "\t12\n34"
    );
    assert_eq!(rest, 0);
    let dir = tempfile::tempdir().unwrap();
    let ss = format!("<sst><si><t>{}</t></si></sst>", "x".repeat(32_000));
    for (anzahl, zweites_blatt) in [(7, 0), (4, 3)] {
        let blatt = |n| format!("<row>{}</row>", zelle.repeat(n));
        let xlsx = test_zip_bauen(&[
            TestZipEintrag::stored("xl/sharedStrings.xml", ss.as_bytes()),
            TestZipEintrag::stored("xl/worksheets/sheet1.xml", blatt(anzahl).as_bytes()),
            TestZipEintrag::stored("xl/worksheets/sheet2.xml", blatt(zweites_blatt).as_bytes()),
        ]);
        assert!(
            speichern(dir.path(), "gross.xlsx", &xlsx)
                .unwrap_err()
                .1
                .contains("XLSX-Text")
        );
    }
}

#[test]
fn office_formate_docx_xlsx_pptx_ods_werden_sicher_extrahiert() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Minimal-DOCX
    let docx_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Vertrag &amp; Anlage</w:t></w:r></w:p>
    <w:p><w:r><w:t>Änderung</w:t><w:tab/><w:t>2026</w:t></w:r></w:p>
  </w:body>
</w:document>"#
        .as_bytes();
    let docx = test_zip_bauen(&[TestZipEintrag::stored("word/document.xml", docx_xml)]);
    let res = speichern(dir.path(), "angebot.docx", &docx).unwrap();
    assert_eq!(res["kind"], "text");
    assert!(
        res["preview"]
            .as_str()
            .unwrap()
            .contains("Vertrag & Anlage")
    );
    assert!(res["preview"].as_str().unwrap().contains("Änderung\t2026"));

    // 2. Minimal-XLSX (SharedStrings + InlineStr + Zahlen)
    let ss_xml = br#"<sst><si><t>Artikel</t></si><si><t>Preis</t></si></sst>"#;
    let sheet1_xml = br#"<worksheet><sheetData>
            <row><c t="s"><v>0</v></c><c t="s"><v>1</v></c></row>
            <row><c t="inlineStr"><is><t>Server</t></is></c><c><v>1299</v></c></row>
        </sheetData></worksheet>"#;
    let xlsx = test_zip_bauen(&[
        TestZipEintrag::stored("xl/sharedStrings.xml", ss_xml),
        TestZipEintrag::stored("xl/worksheets/sheet1.xml", sheet1_xml),
    ]);
    let res = speichern(dir.path(), "kalkulation.xlsx", &xlsx).unwrap();
    assert_eq!(res["kind"], "text");
    let v = res["preview"].as_str().unwrap();
    assert!(v.contains("Artikel\tPreis"), "{v}");
    assert!(v.contains("Server\t1299"), "{v}");

    // 3. Minimal-PPTX
    let slide1 = r#"<p:sld><p:cSld><p:spTree><p:sp><p:txBody>
            <a:p><a:r><a:t>Architektur-Überblick</a:t></a:r></a:p>
        </p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        .as_bytes();
    let pptx = test_zip_bauen(&[TestZipEintrag::stored("ppt/slides/slide1.xml", slide1)]);
    let res = speichern(dir.path(), "slides.pptx", &pptx).unwrap();
    assert_eq!(res["kind"], "text");
    let v = res["preview"].as_str().unwrap();
    assert!(v.contains("[Folie 1]"), "{v}");
    assert!(v.contains("Architektur-Überblick"), "{v}");

    // 4. Minimal-ODS (inkl. extremem text:c Space-Bomb-Schutz)
    let ods_xml = br#"<office:document-content>
          <office:body><office:spreadsheet>
            <table:table table:name="Budget">
              <table:table-row>
                <table:table-cell><text:p>Monat<text:s text:c="9999999"/>Mai</text:p></table:table-cell>
                <table:table-cell><text:p>420 EUR</text:p></table:table-cell>
              </table:table-row>
            </table:table>
          </office:spreadsheet></office:body>
        </office:document-content>"#;
    let ods = test_zip_bauen(&[TestZipEintrag::stored("content.xml", ods_xml)]);
    let res = speichern(dir.path(), "budget.ods", &ods).unwrap();
    assert_eq!(res["kind"], "text");
    let v = res["preview"].as_str().unwrap();
    assert!(v.contains("[Tabelle: Budget]"), "{v}");
    assert!(v.contains("420 EUR"), "{v}");
    assert!(res["chars"].as_u64().unwrap() < 200);
}

#[test]
fn office_deflate_entpacken_ueber_unzip_falls_vorhanden() {
    if programm_suchen("unzip").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let xml =
        b"<w:document><w:body><w:p><w:r><w:t>Deflate OK</w:t></w:r></w:p></w:body></w:document>";
    // RFC 1951 gueltiger Raw-Deflate-Block (BFINAL=1, BTYPE=00 stored block) fuer Methode 8.
    let len = xml.len() as u16;
    let nlen = !len;
    let mut deflate_stream = Vec::with_capacity(5 + xml.len());
    deflate_stream.push(0x01);
    deflate_stream.extend_from_slice(&len.to_le_bytes());
    deflate_stream.extend_from_slice(&nlen.to_le_bytes());
    deflate_stream.extend_from_slice(xml);

    let eintrag = TestZipEintrag {
        name: "word/document.xml",
        daten: &deflate_stream,
        methode: 8,
        flags: 0x0800,
        entpackt_override: Some(xml.len() as u32),
        komprimiert_override: Some(deflate_stream.len() as u32),
        crc_override: Some(crc32_ieee(xml)),
        unix_mode: 0o100_644,
    };
    let docx = test_zip_bauen(&[eintrag]);
    let res = speichern(dir.path(), "komprimiert.docx", &docx).unwrap();
    assert!(res["preview"].as_str().unwrap().contains("Deflate OK"));
}

#[test]
fn office_lehnt_zip_bombe_traversal_symlink_und_kaputtes_zip_ab() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Keine ZIP-Signatur -> 415
    let err = speichern(dir.path(), "kaputt.docx", b"kein zip").unwrap_err();
    assert_eq!(err.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 2. Abgeschnittenes ZIP mit PK-Signatur -> 400
    let err = speichern(dir.path(), "abgeschnitten.docx", b"PK\x03\x04kaputt").unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);

    // 3. Zip-Bomb: deklarierte entpackte Groesse > 8 MiB
    let bomb_entry = TestZipEintrag {
        name: "word/document.xml",
        daten: b"x",
        methode: 8,
        flags: 0x0800,
        entpackt_override: Some(9 * 1024 * 1024),
        komprimiert_override: Some(1),
        crc_override: Some(0),
        unix_mode: 0o100_644,
    };
    let bomb = test_zip_bauen(&[bomb_entry]);
    let err = speichern(dir.path(), "bombe.docx", &bomb).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(
        err.1.contains("ZIP-Bombe") || err.1.contains("Limit"),
        "{}",
        err.1
    );

    // 4. Zip-Bomb: unzulaessiges Kompressionsverhaeltnis (> 100x bei > 64 KiB)
    let ratio_entry = TestZipEintrag {
        name: "word/document.xml",
        daten: &[b'A'; 100],
        methode: 8,
        flags: 0x0800,
        entpackt_override: Some(200_000),
        komprimiert_override: Some(100),
        crc_override: Some(0),
        unix_mode: 0o100_644,
    };
    let ratio_bomb = test_zip_bauen(&[ratio_entry]);
    let err = speichern(dir.path(), "ratio.docx", &ratio_bomb).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("compression ratio"), "{}", err.1);

    // 5. Zu viele Eintraege (> 512)
    let namen: Vec<String> = (0..513).map(|i| format!("f{i}.xml")).collect();
    let viele: Vec<TestZipEintrag<'_>> = namen
        .iter()
        .map(|n| TestZipEintrag::stored(n, b"a"))
        .collect();
    let zu_viele = test_zip_bauen(&viele);
    let err = speichern(dir.path(), "viele.docx", &zu_viele).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("zu viele Einträge"), "{}", err.1);

    // 6. Path-Traversal im ZIP-Eintrag
    let trav = test_zip_bauen(&[TestZipEintrag::stored("../etc/passwd", b"x")]);
    let err = speichern(dir.path(), "trav.docx", &trav).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("Disallowed path"), "{}", err.1);

    // 7. Symlink im ZIP-Eintrag
    let sym = TestZipEintrag {
        unix_mode: 0o120_777,
        ..TestZipEintrag::stored("word/document.xml", b"/etc/passwd")
    };
    let sym_zip = test_zip_bauen(&[sym]);
    let err = speichern(dir.path(), "sym.docx", &sym_zip).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("symlinks"), "{}", err.1);

    // 8. Verschluesseltes ZIP
    let enc = TestZipEintrag {
        flags: 0x0001,
        ..TestZipEintrag::stored("word/document.xml", b"x")
    };
    let enc_zip = test_zip_bauen(&[enc]);
    let err = speichern(dir.path(), "enc.docx", &enc_zip).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("Encrypted"), "{}", err.1);
}

#[test]
fn office_xml_blockiert_xxe_und_billion_laughs_als_harmlosen_text() {
    let dir = tempfile::tempdir().unwrap();
    let xxe_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE foo [
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
  <!ENTITY lol "LOLOLOLOLOLOLOLOLOLOL">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
]>
<w:document>
  <w:body>
    <w:p><w:r><w:t>Sicher &xxe; &lol2; &amp; &lt;ok&gt;</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let docx = test_zip_bauen(&[TestZipEintrag::stored("word/document.xml", xxe_xml)]);
    let res = speichern(dir.path(), "xxe.docx", &docx).unwrap();
    let preview = res["preview"].as_str().unwrap();
    assert!(preview.contains("Sicher &xxe; &lol2; & <ok>"), "{preview}");
    assert!(!preview.contains("root:"), "{preview}");
    assert!(!preview.contains("LOLOLOL"), "{preview}");
}

#[test]
fn pdf_vision_fail_open_ohne_pdftoppm_und_rendert_bis_max_3_seiten() {
    let dir = tempfile::tempdir().unwrap();
    let scan_pdf = minimal_pdf_seiten(&[""]);
    let pdf_pfad = dir.path().join("scan.pdf");
    fs::write(&pdf_pfad, &scan_pdf).unwrap();

    // Fail-open wenn pdftoppm fehlt: kein Fehler, leere Liste.
    let ohne = pdf_seiten_rendern_mit(None, &pdf_pfad, 3).unwrap();
    assert!(ohne.is_empty());

    if programm_suchen("pdftotext").is_none() || programm_suchen("pdftoppm").is_none() {
        return;
    }

    // Scan-PDF ohne extrahierbaren Text wird automatisch ueber pdftoppm als Vision-Bild vorbereitet.
    let res = speichern(dir.path(), "scan.pdf", &scan_pdf).unwrap();
    assert_eq!(res["kind"], "pdf_vision");
    let seiten = res["rendered_pages"].as_array().unwrap();
    assert_eq!(seiten.len(), 1);
    let seite_id = seiten[0]["id"].as_str().unwrap().to_owned();
    let pdf_id = res["id"].as_str().unwrap().to_owned();

    // Gerenderte Seite ist ein gueltiges bereinigtes PNG.
    let (mime, png_bytes) = bild_datei_lesen(dir.path(), &seite_id).unwrap();
    assert_eq!(mime, "image/png");
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Ohne Vision-Modell wird reines Scan-PDF abgelehnt, mit Vision-Modell als Bild durchgereicht.
    let err = vorbereiten(
        dir.path(),
        "Was steht im Scan?",
        std::slice::from_ref(&pdf_id),
        Backend::Claude,
        "subscription",
        false,
        false,
    )
    .err()
    .unwrap();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert_eq!(err.1, MELDUNG_MODELL_OHNE_VISION);

    let vorb = vorbereiten(
        dir.path(),
        "",
        std::slice::from_ref(&pdf_id),
        Backend::Claude,
        "subscription",
        false,
        true,
    )
    .unwrap();
    assert_eq!(vorb.bilder.len(), 1);
    assert_eq!(vorb.bilder[0].id, seite_id);
    assert!(vorb.prompt.contains("Beschreibe die angehängten Inhalte."));
    assert_eq!(trennen(&vorb.prompt).0, "");

    // Verbrauchen raeumt PDF UND gerenderte Seiten-PNGs vollstaendig auf.
    verbrauchen(dir.path(), std::slice::from_ref(&pdf_id));
    assert!(!ordner(dir.path()).join(format!("{pdf_id}.orig")).exists());
    assert!(!ordner(dir.path()).join(format!("{seite_id}.orig")).exists());
    assert!(!ordner(dir.path()).join(format!("{seite_id}.json")).exists());

    // Mehrseitiges PDF (5 Seiten) mit optionaler Vision-Anforderung: maximal 3 Seiten gerendert!
    let fuenf_seiten = minimal_pdf_seiten(&[
        "Seite eins langer Text fuer normalen PDF Test",
        "Seite zwei",
        "Seite drei",
        "Seite vier",
        "Seite fuenf",
    ]);
    let res5 = speichern_mit_optionen(dir.path(), "bericht.pdf", &fuenf_seiten, true).unwrap();
    assert_eq!(res5["kind"], "text");
    assert_eq!(res5["rendered_pages"].as_array().unwrap().len(), 3);
}
