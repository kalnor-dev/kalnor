use rpn::{eval, RpnError};

#[test]
fn bisher() {
    assert_eq!(eval("3 4 + 2 *"), Ok(14.0));
    assert_eq!(eval("10 4 -"), Ok(6.0));
    assert_eq!(eval("7 2 /"), Ok(3.5));
    assert_eq!(eval(""), Err(RpnError::StackUnterlauf));
    assert_eq!(eval("1 +"), Err(RpnError::StackUnterlauf));
    assert_eq!(eval("1 x +"), Err(RpnError::Unbekannt("x".to_string())));
}

#[test]
fn neue_operatoren() {
    assert_eq!(eval("2 10 ^"), Ok(1024.0));
    assert_eq!(eval("7 3 %"), Ok(1.0));
    assert_eq!(eval("5 neg"), Ok(-5.0));
    assert_eq!(eval("16 sqrt"), Ok(4.0));
    assert_eq!(eval("9 sqrt neg 2 *"), Ok(-6.0));
}

#[test]
fn fehler() {
    assert_eq!(eval("1 0 /"), Err(RpnError::DivisionDurchNull));
    assert_eq!(eval("1 0 %"), Err(RpnError::DivisionDurchNull));
    assert_eq!(eval("-1 sqrt"), Err(RpnError::Definitionsbereich));
    assert_eq!(eval("1 2"), Err(RpnError::UnbenutzteWerte(2)));
    assert_eq!(eval("1 2 3 +"), Err(RpnError::UnbenutzteWerte(2)));
    assert_eq!(eval("neg"), Err(RpnError::StackUnterlauf));
    assert_eq!(eval("sqrt"), Err(RpnError::StackUnterlauf));
}
