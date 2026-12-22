pub enum Form {
    Kreis { r: f64 },
    Rechteck { b: f64, h: f64 },
    Dreieck { a: f64, b: f64, c: f64 },
}

impl Form {
    pub fn flaeche(&self) -> f64 {
        match self {
            Form::Kreis { r } => std::f64::consts::PI * r * r,
            Form::Rechteck { b, h } => b * h,
            Form::Dreieck { a, b, c } => {
                let s = (a + b + c) / 2.0;
                (s * (s - a) * (s - b) * (s - c)).sqrt()
            }
        }
    }

    pub fn umfang(&self) -> f64 {
        match self {
            Form::Kreis { r } => 2.0 * std::f64::consts::PI * r,
            Form::Rechteck { b, h } => 2.0 * (b + h),
            Form::Dreieck { a, b, c } => a + b + c,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Form::Kreis { .. } => "Kreis",
            Form::Rechteck { .. } => "Rechteck",
            Form::Dreieck { .. } => "Dreieck",
        }
    }
}

pub fn beschreibe(f: &Form) -> String {
    format!("{}: Flaeche {:.2}, Umfang {:.2}", f.name(), f.flaeche(), f.umfang())
}

pub fn gesamtflaeche(formen: &[Form]) -> f64 {
    formen.iter().map(|f| f.flaeche()).sum()
}
