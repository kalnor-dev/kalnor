use zeit::{dauer_formatieren, dauer_parsen};

#[test]
fn parsen() {
    assert_eq!(dauer_parsen("90s"), Ok(90));
    assert_eq!(dauer_parsen("1h30m"), Ok(5400));
    assert_eq!(dauer_parsen("2d 4h"), Ok(2 * 86_400 + 4 * 3_600));
    assert_eq!(dauer_parsen("1h 1h"), Ok(7200));
    assert_eq!(dauer_parsen("0s"), Ok(0));
}

#[test]
fn parsen_fehler() {
    for s in ["", "   ", "5", "h", "5x", "1h 30", "-5s", "1.5h"] {
        assert!(dauer_parsen(s).is_err(), "{s:?}");
    }
    assert!(dauer_parsen("99999999999999999999s").is_err());
    assert!(dauer_parsen("18446744073709551615d").is_err());
}

#[test]
fn rundreise() {
    for n in [0u64, 1, 59, 60, 3725, 86_400, 100_000] {
        assert_eq!(dauer_parsen(&dauer_formatieren(n)), Ok(n));
    }
    assert_eq!(dauer_formatieren(3725), "1h 2m 5s");
    assert_eq!(dauer_formatieren(86_400), "1d");
}
