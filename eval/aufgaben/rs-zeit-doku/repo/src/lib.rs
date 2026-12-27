pub fn dauer_formatieren(sekunden: u64) -> String {
    if sekunden == 0 {
        return "0s".to_string();
    }
    let teile = [
        (sekunden / 86_400, "d"),
        (sekunden % 86_400 / 3_600, "h"),
        (sekunden % 3_600 / 60, "m"),
        (sekunden % 60, "s"),
    ];
    teile
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, e)| format!("{n}{e}"))
        .collect::<Vec<_>>()
        .join(" ")
}
