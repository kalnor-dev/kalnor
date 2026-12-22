use formen::{beschreibe, gesamtflaeche, Dreieck, Form, Kreis, Rechteck};

#[test]
fn beschreibungen() {
    assert_eq!(beschreibe(&Kreis { r: 1.0 }), "Kreis: Flaeche 3.14, Umfang 6.28");
    assert_eq!(beschreibe(&Rechteck { b: 3.0, h: 4.0 }), "Rechteck: Flaeche 12.00, Umfang 14.00");
    assert_eq!(beschreibe(&Dreieck { a: 3.0, b: 4.0, c: 5.0 }), "Dreieck: Flaeche 6.00, Umfang 12.00");
}

#[test]
fn trait_methoden() {
    let d = Dreieck { a: 3.0, b: 4.0, c: 5.0 };
    assert!((d.flaeche() - 6.0).abs() < 1e-9);
    assert_eq!(d.name(), "Dreieck");
    let k = Kreis { r: 2.0 };
    assert!((k.umfang() - 4.0 * std::f64::consts::PI).abs() < 1e-9);
}

#[test]
fn gesamt() {
    let v: Vec<Box<dyn Form>> = vec![
        Box::new(Rechteck { b: 2.0, h: 3.0 }),
        Box::new(Dreieck { a: 3.0, b: 4.0, c: 5.0 }),
        Box::new(Kreis { r: 1.0 }),
    ];
    assert!((gesamtflaeche(&v) - (6.0 + 6.0 + std::f64::consts::PI)).abs() < 1e-9);
    assert_eq!(gesamtflaeche(&[]), 0.0);
}
