use formen::{beschreibe, gesamtflaeche, Form};

#[test]
fn kreis() {
    assert_eq!(beschreibe(&Form::Kreis { r: 1.0 }), "Kreis: Flaeche 3.14, Umfang 6.28");
}

#[test]
fn summe() {
    let v = vec![Form::Rechteck { b: 2.0, h: 3.0 }, Form::Rechteck { b: 1.0, h: 1.0 }];
    assert_eq!(gesamtflaeche(&v), 7.0);
}
