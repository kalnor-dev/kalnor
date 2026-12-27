#[derive(Debug, PartialEq)]
pub enum RpnError {
    Unbekannt(String),
    StackUnterlauf,
}

/// Wertet einen Ausdruck in umgekehrter polnischer Notation aus, z. B. "3 4 + 2 *".
pub fn eval(ausdruck: &str) -> Result<f64, RpnError> {
    let mut stack: Vec<f64> = Vec::new();
    for tok in ausdruck.split_whitespace() {
        match tok {
            "+" | "-" | "*" | "/" => {
                let b = stack.pop().ok_or(RpnError::StackUnterlauf)?;
                let a = stack.pop().ok_or(RpnError::StackUnterlauf)?;
                stack.push(match tok {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    _ => a / b,
                });
            }
            _ => stack.push(tok.parse().map_err(|_| RpnError::Unbekannt(tok.to_string()))?),
        }
    }
    stack.pop().ok_or(RpnError::StackUnterlauf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grundrechenarten() {
        assert_eq!(eval("3 4 + 2 *"), Ok(14.0));
    }
}
