/// Liest eine Liste wie "1-3,5,7-9" und liefert alle enthaltenen Zahlen.
/// Bereiche sind inklusive beider Grenzen.
pub fn parse_bereiche(s: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for teil in s.split(',') {
        let teil = teil.trim();
        if teil.is_empty() {
            continue;
        }
        match teil.split_once('-') {
            Some((a, b)) => {
                let a: u32 = a.trim().parse().map_err(|_| format!("ungueltig: {teil}"))?;
                let b: u32 = b.trim().parse().map_err(|_| format!("ungueltig: {teil}"))?;
                if a > b {
                    return Err(format!("rueckwaerts: {teil}"));
                }
                out.extend(a..b);
            }
            None => out.push(teil.parse().map_err(|_| format!("ungueltig: {teil}"))?),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn einzelne() {
        assert_eq!(parse_bereiche("4, 2"), Ok(vec![4, 2]));
    }
}
