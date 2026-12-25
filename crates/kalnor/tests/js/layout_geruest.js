// Ausfuehrbarer Test des Fenstergeruests (app.js, Abschnitt „P1c: Fenstergerüst“ bis
// „Fenstergerüst: DOM“): Standard nach Fensterbreite, Verdraengung bei Platzmangel (mit Arbeitsbereich:
// erst weicht die Liste, dann wird der Arbeitsbereich schmaler bis 360 px, dann klappen die Details
// zur Leiste, erst dann ist der Arbeitsbereich Ueberlagerung), der Verlauf faellt nie unter 520 px,
// Tastatur am Griff, Lesen und Zuruecksetzen des gespeicherten Zustands.
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

// ---------- Standard nach Fensterbreite ----------
{
  const s1440 = layoutStandard(1440);
  assert.strictEqual(s1440.breiten.liste, 340);
  assert.strictEqual(s1440.breiten.details, 320);
  assert.strictEqual(s1440.breiten.arbeit, 560);
  assert.strictEqual(s1440.zonen.arbeit, false, "bis 1500 px ist der Arbeitsbereich zu");
  assert.strictEqual(layoutStandard(1920).zonen.arbeit, true, "ab 1500 px offen");
  assert.strictEqual(s1440.zonen.details, true);
  assert.strictEqual(s1440.bereiche.laeufe.offen, true);
}

const verlaufBreite = (e, platz) =>
  platz -
  (e.liste.modus === "offen" ? e.liste.breite : 0) - // "weicht" und "ueber" zaehlen 0
  (e.details.modus === "offen" || e.details.modus === "leiste" ? e.details.breite : 0) -
  (e.arbeit.modus === "inline" ? e.arbeit.breite : 0);

// ---------- Aufteilung bei 1440 und 1920 px ----------
{
  const z = layoutStandard(1440);
  const e = layoutVerteilen(z, 1440 - RAIL_BREITE, 1440, true);
  assert.deepStrictEqual([e.liste.modus, e.details.modus, e.arbeit.modus], ["offen", "offen", "zu"]);
  assert.strictEqual(verlaufBreite(e, 1384), 724, "1440: rund 720 px Verlauf (Konzept)");

  const z1920 = layoutStandard(1920);
  const e1920 = layoutVerteilen(z1920, 1920 - RAIL_BREITE, 1920, true);
  assert.deepStrictEqual([e1920.liste.modus, e1920.details.modus, e1920.arbeit.modus], ["offen", "offen", "inline"]);
  assert.strictEqual(verlaufBreite(e1920, 1864), 644);

  // Ohne geöffneten Lauf gibt es keinen Arbeitsbereich.
  assert.strictEqual(layoutVerteilen(z1920, 1864, 1920, false).arbeit.modus, "zu");
}

// ---------- Verdrängung ohne Arbeitsbereich: Details zur Leiste, Liste bis 260, dann Überlagerung ----------
{
  const z = layoutStandard(1440);
  const e = layoutVerteilen(z, 1384, 1440, false);
  assert.deepStrictEqual([e.liste.modus, e.liste.breite, e.details.modus, e.details.breite], ["offen", 340, "offen", 320]);
  assert.strictEqual(verlaufBreite(e, 1384), 724);
  assert.strictEqual(e.details.vorn, false);

  const e1100 = layoutVerteilen(layoutStandard(1100), 1044, 1100, false);
  assert.strictEqual(e1100.details.modus, "leiste", "unter 1280 px sind die Details eingeklappt (Standard)");

  // Ausdrücklich geöffnete Details klappen ohne Arbeitsbereich nicht wegen der 1280-Schwelle.
  const zd = layoutStandard(1200);
  zd.autoDetails = false;
  assert.strictEqual(layoutVerteilen(zd, 1144, 1200, false).details.modus, "offen");
}

// ---------- Verdrängung mit Arbeitsbereich: Liste weicht, Arbeit bis 360, Details zur Leiste, Überlagerung ----------
{
  const arbeitZ = (fenster, auto) => {
    const z = layoutStandard(fenster);
    z.zonen.arbeit = true;
    z.autoDetails = auto !== false;
    return z;
  };
  const probe = (fenster, auto) => {
    const platz = fenster - RAIL_BREITE;
    const e = layoutVerteilen(arbeitZ(fenster, auto), platz, fenster, true);
    return { e, platz, v: verlaufBreite(e, platz) };
  };
  let p = probe(1920);
  assert.deepStrictEqual([p.e.liste.modus, p.e.liste.breite, p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.e.details.breite, p.v],
    ["offen", 340, "inline", 560, "offen", 320, 644], "1920: alles nebeneinander");
  p = probe(1720);
  assert.deepStrictEqual([p.e.liste.modus, p.e.liste.breite, p.e.arbeit.breite, p.e.details.breite], ["offen", 264, 560, 320], "1720: Liste verschmälert");
  p = probe(1440);
  assert.deepStrictEqual([p.e.liste.modus, p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.e.details.breite, p.v],
    ["weicht", "inline", 544, "offen", 320, 520], "1440: Liste weicht");
  p = probe(1280);
  assert.deepStrictEqual([p.e.liste.modus, p.e.arbeit.breite, p.e.details.modus, p.e.details.breite, p.v], ["weicht", 384, "offen", 320, 520]);
  p = probe(1200);
  assert.deepStrictEqual([p.e.liste.modus, p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.e.details.breite, p.v],
    ["weicht", "inline", 560, "leiste", 40, 544], "1200 (autoDetails): Details-Leiste");
  p = probe(1200, false);
  assert.deepStrictEqual([p.e.liste.modus, p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.e.details.breite],
    ["weicht", "inline", 560, "leiste", 40], "ausdrücklich geöffnete Details: Leiste vor Überlagerung");
  p = probe(1100);
  assert.deepStrictEqual([p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.v], ["inline", 484, "leiste", 520]);
  p = probe(976);
  assert.deepStrictEqual([p.e.arbeit.modus, p.e.arbeit.breite, p.e.details.modus, p.v], ["inline", 360, "leiste", 520]);
  for (const fenster of [975, 900, 800, 720]) {
    p = probe(fenster);
    assert.strictEqual(p.e.arbeit.modus, "ueber", `${fenster}: Arbeitsbereich Überlagerung`);
    assert.strictEqual(p.e.liste.modus, "weicht");
    assert.ok(p.e.arbeit.breite >= 360 && p.e.arbeit.breite <= p.platz);
    assert.ok(p.v >= VERLAUF_MIN, `Verlauf ${p.v} bei ${fenster}`);
  }
  p = probe(975, false);
  assert.strictEqual(p.e.arbeit.modus, "ueber");
  assert.strictEqual(p.e.details.modus, "offen", "bei Überlagerung stehen die Details wie ohne Arbeitsbereich");
  assert.strictEqual(p.e.details.breite, 320);
  // Ohne Liste (Zone aus) bleibt sie "zu", nicht "weicht".
  const zo = arbeitZ(1440);
  zo.zonen.liste = false;
  assert.strictEqual(layoutVerteilen(zo, 1384, 1440, true).liste.modus, "zu");
}

// ---------- Vorgeholt: Liste über dem Verlauf, Details vorn ----------
{
  const z = layoutStandard(1440);
  z.zonen.arbeit = true;
  const vor = { liste: true, details: false };
  const e = layoutVerteilen(z, 1384, 1440, true, vor);
  assert.deepStrictEqual([e.liste.modus, e.liste.breite], ["ueber", 340], "weichende Liste wird Überlagerung");
  const ohne = layoutVerteilen(z, 1384, 1440, true);
  assert.strictEqual(ohne.liste.modus, "weicht");
  assert.deepStrictEqual([e.arbeit.modus, e.arbeit.breite, e.details.breite], [ohne.arbeit.modus, ohne.arbeit.breite, ohne.details.breite], "Zeilenrechnung unverändert");
  assert.strictEqual(verlaufBreite(e, 1384), 520);
  // Passt die Liste, ändert vorgeholt.liste nichts.
  const z1920 = layoutStandard(1920);
  assert.strictEqual(layoutVerteilen(z1920, 1864, 1920, true, vor).liste.modus, "offen");
  // Ohne Arbeitsbereich ebenfalls.
  assert.strictEqual(layoutVerteilen(layoutStandard(1440), 1384, 1440, false, vor).liste.modus, "offen");
  // Schmale Desktop-Fenster ohne Arbeitsbereich: Liste weicht, damit sie das Eingabefeld nie verdeckt.
  const zs = layoutStandard(760);
  zs.zonen.arbeit = false;
  assert.strictEqual(layoutVerteilen(zs, 760 - RAIL_BREITE, 760, false).liste.modus, "weicht");
  assert.strictEqual(layoutVerteilen(zs, 760 - RAIL_BREITE, 760, false, vor).liste.modus, "ueber");
  // Breite begrenzt auf den Platz.
  const zb = layoutStandard(720);
  zb.zonen.arbeit = true;
  assert.ok(layoutVerteilen(zb, 664, 720, true, vor).liste.breite <= 664);

  // details.vorn nur bei Arbeitsbereich "ueber" und sichtbaren Details.
  const zu = layoutStandard(900);
  zu.zonen.arbeit = true;
  const vd = { liste: false, details: true };
  const eu = layoutVerteilen(zu, 844, 900, true, vd);
  assert.strictEqual(eu.arbeit.modus, "ueber");
  assert.strictEqual(eu.details.vorn, true);
  assert.strictEqual(layoutVerteilen(zu, 844, 900, true).details.vorn, false, "ohne vorgeholt nie vorn");
  assert.strictEqual(layoutVerteilen(z, 1384, 1440, true, vd).details.vorn, false, "Arbeitsbereich inline: nie vorn");
  assert.strictEqual(layoutVerteilen(layoutStandard(900), 844, 900, false, vd).details.vorn, false, "ohne Arbeitsbereich nie vorn");
  const zx = layoutStandard(900);
  zx.zonen.arbeit = true;
  zx.zonen.details = false;
  const ex = layoutVerteilen(zx, 844, 900, true, vd);
  assert.deepStrictEqual([ex.details.modus, ex.details.vorn], ["zu", false], "unsichtbare Details nie vorn");
}

// ---------- Harte Grenze: der Verlauf behält immer mindestens 520 px ----------
for (let fenster = 720; fenster <= 2560; fenster += 40) {
  for (const arbeit of [false, true]) {
    for (const autoDetails of [false, true]) {
      for (const breiten of [[260, 260, 360], [340, 320, 560], [640, 640, 1400]]) {
        for (const vor of [undefined, { liste: true, details: false }, { liste: false, details: true }, { liste: true, details: true }]) {
          const z = layoutStandard(fenster);
          z.zonen.arbeit = arbeit;
          z.autoDetails = autoDetails;
          z.breiten = { liste: breiten[0], details: breiten[1], arbeit: breiten[2] };
          const platz = fenster - RAIL_BREITE;
          const e = layoutVerteilen(z, platz, fenster, true, vor);
          const v = verlaufBreite(e, platz);
          const info = JSON.stringify([fenster, arbeit, autoDetails, breiten, vor]);
          assert.ok(v >= VERLAUF_MIN, `Verlauf ${v} px bei ${info}`);
          if (e.arbeit.modus === "inline") {
            assert.ok(e.arbeit.breite >= ZONEN.arbeit.min, `inline-Arbeitsbereich ${e.arbeit.breite} bei ${info}`);
          }
          if (e.details.vorn) {
            assert.strictEqual(e.arbeit.modus, "ueber");
          }
          if (e.liste.modus === "ueber") {
            assert.ok(vor && vor.liste, `Liste ueber nur vorgeholt: ${info}`);
          }
          for (const zone of ["liste", "details", "arbeit"]) {
            const max = layoutGriffMax(zone, e, platz, fenster);
            assert.ok(max >= ZONEN[zone].min, `Griff-Maximum ${zone}`);
          }
        }
      }
    }
  }
}

// ---------- Breite am Griff: Maximum lässt 520 px Verlauf ----------
{
  const e = layoutVerteilen(layoutStandard(1440), 1384, 1440, false);
  assert.strictEqual(layoutGriffMax("liste", e, 1384, 1440), 544, "1384 - 320 - 520");
  assert.strictEqual(layoutGriffMax("details", e, 1384, 1440), 524, "1384 - 340 - 520");
  const e1920Ohne = layoutVerteilen(layoutStandard(1920), 1864, 1920, false);
  assert.strictEqual(layoutGriffMax("details", e1920Ohne, 1864, 1920), 640, "Details bis 640 wie Liste");
  const eng = layoutVerteilen(layoutStandard(1100), 1044, 1100, true);
  assert.ok(layoutGriffMax("liste", eng, 1044, 1100) <= 1044 - 40 - 520);
  // "weicht" zählt als 0 Breite: der Arbeitsbereich darf bei 1440 bis 544 wachsen (1384 - 320 - 520).
  const za = layoutStandard(1440);
  za.zonen.arbeit = true;
  const ea = layoutVerteilen(za, 1384, 1440, true);
  assert.strictEqual(ea.liste.modus, "weicht");
  assert.strictEqual(layoutGriffMax("arbeit", ea, 1384, 1440), 544);
  assert.strictEqual(layoutGriffMax("details", ea, 1384, 1440), 320, "1384 - 544 - 520");
  // Vorgeholte Liste: wie "ueber", begrenzt auf den Platz.
  const ev = layoutVerteilen(za, 1384, 1440, true, { liste: true, details: false });
  assert.strictEqual(layoutGriffMax("liste", ev, 1384, 1440), 640);
}

// ---------- Tastatur am Griff ----------
{
  assert.strictEqual(layoutGriffTaste("ArrowRight", false, 340, "liste", 544), 356);
  assert.strictEqual(layoutGriffTaste("ArrowLeft", false, 340, "liste", 544), 324);
  assert.strictEqual(layoutGriffTaste("ArrowRight", true, 340, "liste", 544), 404, "Umschalt: 64 px");
  assert.strictEqual(layoutGriffTaste("Home", false, 400, "liste", 544), 260, "Pos1 = Minimum");
  assert.strictEqual(layoutGriffTaste("End", false, 400, "liste", 544), 544, "Ende = Maximum");
  assert.strictEqual(layoutGriffTaste("Enter", false, 400, "liste", 544), 340, "Enter = Standard");
  assert.strictEqual(layoutGriffTaste("ArrowRight", true, 520, "liste", 544), 544, "nie über das Maximum");
  assert.strictEqual(layoutGriffTaste("ArrowLeft", true, 270, "liste", 544), 260, "nie unter das Minimum");
  // Zonen rechts vom Griff wachsen mit Pfeil links.
  assert.strictEqual(layoutGriffTaste("ArrowLeft", false, 320, "details", 640), 336);
  assert.strictEqual(layoutGriffTaste("ArrowRight", false, 320, "details", 640), 304);
  assert.strictEqual(layoutGriffTaste("End", false, 320, "details", 640), 640);
  assert.strictEqual(layoutGriffTaste("ArrowLeft", true, 560, "arbeit", 900), 624);
  assert.strictEqual(layoutGriffTaste("a", false, 340, "liste", 544), null);
  assert.strictEqual(layoutGriffTaste("ArrowUp", false, 340, "liste", 544), null);

  // Eingabebereich-Höhe: Maximum und Tastatursteuerung
  assert.strictEqual(layoutEingabeMax(1000), 650);
  assert.strictEqual(layoutEingabeMax(2000), EINGABE_HOEHE_MAX);
  assert.strictEqual(layoutEingabeTaste("ArrowUp", false, 100, 650), 116);
  assert.strictEqual(layoutEingabeTaste("ArrowUp", true, 100, 650), 164);
  assert.strictEqual(layoutEingabeTaste("ArrowDown", false, 100, 650), 84);
  assert.strictEqual(layoutEingabeTaste("ArrowDown", false, 52, 650), 0, "Minimum führt zu Standard (0)");
  assert.strictEqual(layoutEingabeTaste("Home", false, 200, 650), 0);
  assert.strictEqual(layoutEingabeTaste("Enter", false, 200, 650), 0);
  assert.strictEqual(layoutEingabeTaste("End", false, 200, 650), 650);
  assert.strictEqual(layoutEingabeTaste("ArrowLeft", false, 200, 650), null);
}

// ---------- Gespeicherter Zustand: Version, Geräteklasse, unbekannte Bereiche, Reset ----------
{
  const std = layoutStandard(1440);
  assert.deepStrictEqual(layoutLesen(null, "desktop", 1440), std, "ohne Speicher gilt der Standard");
  assert.deepStrictEqual(layoutLesen("{kaputt", "desktop", 1440), std);
  assert.deepStrictEqual(layoutLesen(JSON.stringify({ version: 99, desktop: { fokus: true } }), "desktop", 1440), std, "fremde Version");

  const z = layoutStandard(1440);
  z.breiten.liste = 420;
  z.zonen.details = false;
  z.dichte = "kompakt";
  z.bereiche.kosten.offen = false;
  const text = layoutText(null, "desktop", z);
  assert.deepStrictEqual(layoutLesen(text, "desktop", 1440), z, "Layout nach Neuladen gleich");
  assert.deepStrictEqual(layoutLesen(text, "mobil", 1440), std, "das Handy ignoriert das Desktop-Layout");

  const mitMobil = layoutText(text, "mobil", layoutStandard(400));
  assert.deepStrictEqual(layoutLesen(mitMobil, "desktop", 1440), z, "die andere Geräteklasse bleibt");

  const roh = JSON.parse(text);
  roh.desktop.bereiche.unbekannt = { offen: false };
  roh.desktop.breiten.liste = 9999;
  roh.desktop.breiten.details = 10;
  roh.desktop.eingabeHoehe = 9999;
  delete roh.desktop.bereiche.kontext;
  const gelesen = layoutLesen(JSON.stringify(roh), "desktop", 1440);
  assert.strictEqual(gelesen.bereiche.unbekannt, undefined, "unbekannte Bereiche werden ignoriert");
  assert.strictEqual(gelesen.bereiche.kontext.offen, true, "neue Bereiche erscheinen mit ihrem Standard");
  assert.strictEqual(gelesen.breiten.liste, 640, "auf das Maximum begrenzt");
  assert.strictEqual(gelesen.breiten.details, 260, "auf das Minimum begrenzt");
  assert.strictEqual(gelesen.eingabeHoehe, EINGABE_HOEHE_MAX, "Eingabehöhe auf das Maximum begrenzt");

  roh.desktop.breiten.details = 9999;
  roh.desktop.eingabeHoehe = -50;
  const gelesenMax = layoutLesen(JSON.stringify(roh), "desktop", 1440);
  assert.strictEqual(gelesenMax.breiten.details, 640, "Details auf 640 begrenzt");
  assert.strictEqual(gelesenMax.eingabeHoehe, 0, "negative Eingabehöhe fällt auf Standard zurück");

  // Zurücksetzen entfernt die Geräteklasse; danach gilt wieder der Standard.
  const reset = JSON.parse(mitMobil);
  delete reset.desktop;
  assert.deepStrictEqual(layoutLesen(JSON.stringify(reset), "desktop", 1440), std);
}

// ---------- Registry: jede Definition ist vollständig ----------
{
  const ids = new Set();
  for (const b of BEREICHE) {
    assert.ok(b.id && b.titel && b.zone && typeof b.position === "number" && typeof b.offen === "boolean");
    assert.ok(typeof b.zusammenfassung === "function" && b.ikone);
    assert.ok(["liste", "details"].includes(b.zone));
    assert.ok(!ids.has(b.id));
    ids.add(b.id);
  }
}

console.log("Fenstergerüst: alle Szenarien bestanden");
