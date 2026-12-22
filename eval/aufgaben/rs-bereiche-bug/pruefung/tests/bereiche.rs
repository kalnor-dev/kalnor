use bereiche::parse_bereiche;

#[test]
fn inklusiv() {
    assert_eq!(parse_bereiche("1-3"), Ok(vec![1, 2, 3]));
    assert_eq!(parse_bereiche("5-5"), Ok(vec![5]));
}

#[test]
fn gemischt() {
    assert_eq!(parse_bereiche("1-3, 5,7-9"), Ok(vec![1, 2, 3, 5, 7, 8, 9]));
}

#[test]
fn fehler() {
    assert!(parse_bereiche("3-1").is_err());
    assert!(parse_bereiche("a-3").is_err());
    assert_eq!(parse_bereiche(""), Ok(vec![]));
}
