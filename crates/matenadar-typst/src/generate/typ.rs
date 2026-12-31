//! Writing Typst values: strings, lengths, colours, strokes, fills.

use matenadar_model::Length;
use matenadar_model::style::{Border, Fill, Gradient, Insets, Radius, SpotColor, Stroke};
use matenadar_model::units::{Color, num};

/// A Typst string literal.
pub fn str_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_str_lit(&mut out, s);
    out
}

/// Writes `s` to `out` as [`str_lit`] does.
pub fn push_str_lit(out: &mut String, s: &str) {
    out.push('"');
    let mut from = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let written = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "",
            b'\t' => "\\t",
            _ => continue,
        };
        out.push_str(&s[from..i]);
        out.push_str(written);
        from = i + 1;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

/// A length, scaled by the Typst variable `k` when `scaled`.
pub fn len(l: &Length, scaled: bool) -> String {
    match l {
        Length::Pt(v) if scaled && *v != 0.0 => format!("({}pt * k)", num(*v)),
        other => other.typst(),
    }
}

pub fn pt(v: f64) -> String {
    format!("{}pt", num(v))
}

/// Colours resolve against the design's process colours and spot colorants.
pub struct Palette<'a> {
    pub names: &'a indexmap::IndexMap<String, Color>,
    pub spots: &'a indexmap::IndexMap<String, SpotColor>,
}

impl Palette<'_> {
    fn lookup<'b>(&'b self, c: &'b Color) -> &'b str {
        let s = c.0.trim();
        match self.names.get(s) {
            Some(v) => v.0.trim(),
            None => s,
        }
    }

    fn process_typst(&self, raw: &str) -> String {
        let s = raw.trim();
        if s == "none" {
            "none".into()
        } else if s.starts_with('#') {
            format!("rgb({})", str_lit(s))
        } else {
            s.to_string()
        }
    }

    fn spot_typst(&self, name: Option<&str>, fallback: &str, tint_pct: f64) -> String {
        let name_lit = match name {
            Some(n) => str_lit(n),
            None => "none".into(),
        };
        let fb = self.process_typst(fallback);
        format!("color.spot({name_lit}, {fb}).tint({}%)", num(tint_pct.clamp(0.0, 100.0)))
    }

    pub fn color(&self, c: &Color) -> String {
        let raw = c.0.trim();
        if let Some(sp) = self.spots.get(raw) {
            return self.spot_typst(sp.name.as_deref(), &sp.fallback.0, sp.tint.unwrap_or(100.0));
        }
        let (base, tint) = Color::split_tint(raw);
        if let Some(pct) = tint {
            if let Some(sp) = self.spots.get(base) {
                return self.spot_typst(sp.name.as_deref(), &sp.fallback.0, pct);
            }
            if let Some(named) = self.names.get(base) {
                let expr = self.process_typst(&named.0);
                let transp = (100.0 - pct.clamp(0.0, 100.0)).clamp(0.0, 100.0);
                return if transp == 0.0 { expr } else { format!("({expr}).transparentize({}%)", num(transp)) };
            }
        }
        if let Some(Ok((name, fallback, pct))) = Color::parse_spot(raw) {
            return self.spot_typst(name.as_deref(), &fallback, pct);
        }
        let s = self.lookup(c);
        self.process_typst(s)
    }

    /// Resolves any Matenadar colour (named, spot fallback, hex, rgb, cmyk, luma, oklch)
    /// to straight 8-bit sRGB `[r, g, b, a]` for raster effects (soft shadows, image masks).
    pub fn rgba(&self, c: &Color) -> [u8; 4] {
        let raw = c.0.trim();
        if let Some(sp) = self.spots.get(raw) {
            return tint_rgb_toward_white(parse_process_rgba(&sp.fallback.0), sp.tint.unwrap_or(100.0));
        }
        let (base, tint) = Color::split_tint(raw);
        if let Some(pct) = tint {
            if let Some(sp) = self.spots.get(base) {
                return tint_rgb_toward_white(parse_process_rgba(&sp.fallback.0), pct);
            }
            if let Some(named) = self.names.get(base) {
                let mut px = parse_process_rgba(&named.0);
                px[3] = ((px[3] as f64) * (pct.clamp(0.0, 100.0) / 100.0)).round().clamp(0.0, 255.0) as u8;
                return px;
            }
        }
        if let Some(Ok((_, fallback, pct))) = Color::parse_spot(raw) {
            return tint_rgb_toward_white(parse_process_rgba(&fallback), pct);
        }
        parse_process_rgba(self.lookup(c))
    }

    /// The colour for SVG, which knows only RGB (uses the fallback colour for spot inks).
    pub fn svg(&self, c: &Color) -> String {
        let raw = c.0.trim();
        if raw == "none" {
            return "none".into();
        }
        let resolved = self.lookup(c);
        if resolved == "none" {
            return "none".into();
        }
        if let Some(hex) = resolved.strip_prefix('#')
            && matches!(hex.len(), 3 | 6)
            && !self.spots.contains_key(raw)
        {
            return resolved.to_string();
        }
        let [r, g, b, a] = self.rgba(c);
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("rgba({r},{g},{b},{})", num(a as f64 / 255.0))
        }
    }

    pub fn stroke(&self, s: &Stroke, scaled: bool) -> String {
        match s {
            Stroke::Color(c) => {
                let c = self.color(c);
                if c == "none" { "none".into() } else { format!("(paint: {c}, thickness: 1pt)") }
            }
            Stroke::Full(spec) => {
                let mut parts = Vec::new();
                if let Some(c) = &spec.color {
                    let c = self.color(c);
                    if c == "none" {
                        return "none".into();
                    }
                    parts.push(format!("paint: {c}"));
                }
                parts.push(format!("thickness: {}", spec.width.as_ref().map_or("1pt".to_string(), |w| len(w, scaled))));
                if let Some(d) = &spec.dash {
                    match d {
                        serde_json::Value::String(w) => parts.push(format!("dash: {}", str_lit(w))),
                        serde_json::Value::Array(items) => {
                            let lens: Vec<String> = items
                                .iter()
                                .filter_map(|i| serde_json::from_value::<Length>(i.clone()).ok())
                                .map(|l| l.typst())
                                .collect();
                            if !lens.is_empty() {
                                match &spec.dash_offset {
                                    Some(o) => parts.push(format!("dash: (array: ({},), phase: {})", lens.join(", "), o.typst())),
                                    None => parts.push(format!("dash: ({},)", lens.join(", "))),
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(cap) = &spec.cap {
                    parts.push(format!("cap: {}", str_lit(cap)));
                }
                if let Some(join) = &spec.join {
                    parts.push(format!("join: {}", str_lit(join)));
                }
                format!("({})", parts.join(", "))
            }
        }
    }

    pub fn border(&self, b: &Border, scaled: bool) -> String {
        match b {
            Border::All(s) => self.stroke(s, scaled),
            Border::Sides(sides) => {
                let mut parts = Vec::new();
                for (name, s) in [("top", &sides.top), ("right", &sides.right), ("bottom", &sides.bottom), ("left", &sides.left)] {
                    if let Some(s) = s {
                        parts.push(format!("{name}: {}", self.stroke(s, scaled)));
                    }
                }
                if parts.is_empty() { "none".into() } else { format!("({})", parts.join(", ")) }
            }
        }
    }

    pub fn fill(&self, f: &Fill) -> String {
        match f {
            Fill::Color(c) => self.color(c),
            Fill::Gradient(g) => {
                let stops = |stops: &[(Color, f64)]| {
                    stops.iter().map(|(c, at)| format!("({}, {}%)", self.color(c), num(at * 100.0))).collect::<Vec<_>>().join(", ")
                };
                match g {
                    Gradient::Linear { angle, stops: s } => format!("gradient.linear({}, angle: {}deg)", stops(s), num(*angle)),
                    Gradient::Radial { stops: s, center, radius } => {
                        let (cx, cy) = center.unwrap_or((0.5, 0.5));
                        format!(
                            "gradient.radial({}, center: ({}%, {}%), radius: {}%)",
                            stops(s),
                            num(cx * 100.0),
                            num(cy * 100.0),
                            num(radius.unwrap_or(0.5) * 100.0)
                        )
                    }
                }
            }
        }
    }
}

/// The `outset` that moves a box's stroke inside (or outside) its edge, as
/// a Typst value, for `stroke_align`. None when the stroke stays centred.
pub fn stroke_outset(b: &Border, align: Option<&str>, scaled: bool) -> Option<String> {
    let sign = match align {
        Some("inside") => "-",
        Some("outside") => "",
        _ => return None,
    };
    let half = |s: &Stroke| -> String {
        let w = match s {
            Stroke::Color(_) => Length::Pt(1.0),
            Stroke::Full(spec) => spec.width.unwrap_or(Length::Pt(1.0)),
        };
        format!("{sign}({} / 2)", len(&w, scaled))
    };
    Some(match b {
        Border::All(s) => half(s),
        Border::Sides(sides) => {
            let mut parts = Vec::new();
            for (name, s) in [("top", &sides.top), ("right", &sides.right), ("bottom", &sides.bottom), ("left", &sides.left)] {
                if let Some(s) = s {
                    parts.push(format!("{name}: {}", half(s)));
                }
            }
            if parts.is_empty() {
                return None;
            }
            format!("({})", parts.join(", "))
        }
    })
}

pub fn insets(i: &Insets, scaled: bool) -> String {
    match i {
        Insets::All(l) => len(l, scaled),
        Insets::Sides(s) => {
            let mut parts = Vec::new();
            for (name, v) in [("x", &s.x), ("y", &s.y), ("top", &s.top), ("right", &s.right), ("bottom", &s.bottom), ("left", &s.left)] {
                if let Some(v) = v {
                    parts.push(format!("{name}: {}", len(v, scaled)));
                }
            }
            if parts.is_empty() { "0pt".into() } else { format!("({})", parts.join(", ")) }
        }
    }
}

/// Insets as (top, right, bottom, left) points, for computing inner sizes.
pub fn insets_pt(i: Option<&Insets>, size: f64) -> (f64, f64, f64, f64) {
    match i {
        None => (0.0, 0.0, 0.0, 0.0),
        Some(Insets::All(l)) => {
            let v = l.resolve(size, 0.0);
            (v, v, v, v)
        }
        Some(Insets::Sides(s)) => {
            let g = |side: &Option<Length>, axis: &Option<Length>| side.or(*axis).map_or(0.0, |l| l.resolve(size, 0.0));
            (g(&s.top, &s.y), g(&s.right, &s.x), g(&s.bottom, &s.y), g(&s.left, &s.x))
        }
    }
}

pub fn radius(r: &Radius, scaled: bool) -> String {
    match r {
        Radius::All(l) => len(l, scaled),
        Radius::Corners(c) => {
            let mut parts = Vec::new();
            for (name, v) in [("top-left", &c.top_left), ("top-right", &c.top_right), ("bottom-right", &c.bottom_right), ("bottom-left", &c.bottom_left)] {
                if let Some(v) = v {
                    parts.push(format!("{name}: {}", len(v, scaled)));
                }
            }
            if parts.is_empty() { "0pt".into() } else { format!("({})", parts.join(", ")) }
        }
    }
}

/// Fractions of a box for an anchor word: (0, 0) is the top-left corner.
pub fn anchor(word: Option<&str>) -> (f64, f64) {
    match word.unwrap_or("top-left") {
        "top" => (0.5, 0.0),
        "top-right" => (1.0, 0.0),
        "left" => (0.0, 0.5),
        "center" => (0.5, 0.5),
        "right" => (1.0, 0.5),
        "bottom-left" => (0.0, 1.0),
        "bottom" => (0.5, 1.0),
        "bottom-right" => (1.0, 1.0),
        "baseline" => (0.5, 0.0),
        "baseline-right" => (1.0, 0.0),
        _ => (0.0, 0.0),
    }
}

/// A `when` condition as a Typst expression.
pub fn when(cond: &str) -> String {
    let parts: Vec<String> = cond
        .split_whitespace()
        .map(|w| {
            let (neg, w) = match w.strip_prefix("not-") {
                Some(rest) => (true, rest),
                None => (false, w),
            };
            let e = match w {
                "recto" => "mt-is-recto()",
                "verso" => "not mt-is-recto()",
                "first" => "mt-is-first()",
                "blank" => "mt-is-blank()",
                _ => "true",
            };
            if neg { format!("not ({e})") } else { format!("({e})") }
        })
        .collect();
    if parts.is_empty() { "true".into() } else { parts.join(" and ") }
}

/// Mixes a process fallback toward paper white according to spot ink tint (0..=100%).
fn tint_rgb_toward_white([r, g, b, a]: [u8; 4], tint_pct: f64) -> [u8; 4] {
    let t = (tint_pct / 100.0).clamp(0.0, 1.0);
    let mix = |c: u8| (255.0 * (1.0 - t) + c as f64 * t).round().clamp(0.0, 255.0) as u8;
    [mix(r), mix(g), mix(b), a]
}

/// Parses a raw process colour string (`#hex`, `rgb()`, `cmyk()`, `luma()`, `oklch()`, `none`)
/// into straight `[r, g, b, a]`.
pub fn parse_process_rgba(s: &str) -> [u8; 4] {
    let s = s.trim();
    if s == "none" {
        return [0, 0, 0, 0];
    }
    if let Some(hex) = s.strip_prefix('#') {
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
        let nib = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).unwrap_or(0) * 17;
        return match hex.len() {
            3 => [nib(0), nib(1), nib(2), 255],
            4 => [nib(0), nib(1), nib(2), nib(3)],
            6 => [byte(0), byte(2), byte(4), 255],
            8 => [byte(0), byte(2), byte(4), byte(6)],
            _ => [0, 0, 0, 255],
        };
    }
    let inner = s.split_once('(').and_then(|(_, rest)| rest.strip_suffix(')')).unwrap_or("");
    let parse_unit = |a: &str| -> f64 {
        let a = a.trim();
        if let Some(p) = a.strip_suffix('%') {
            p.trim().parse::<f64>().unwrap_or(0.0) / 100.0
        } else {
            let v = a.parse::<f64>().unwrap_or(0.0);
            if v > 1.0 { v / 255.0 } else { v }
        }
    };
    let u8_of = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if s.starts_with("cmyk(") {
        let args: Vec<f64> = inner.split(',').map(parse_unit).collect();
        if args.len() == 4 {
            let k = 1.0 - args[3];
            return [u8_of((1.0 - args[0]) * k), u8_of((1.0 - args[1]) * k), u8_of((1.0 - args[2]) * k), 255];
        }
    } else if s.starts_with("luma(") {
        let args: Vec<f64> = inner.split(',').map(parse_unit).collect();
        if !args.is_empty() {
            let v = u8_of(args[0]);
            let a = args.get(1).copied().map(u8_of).unwrap_or(255);
            return [v, v, v, a];
        }
    } else if s.starts_with("rgb(") {
        let args: Vec<f64> = inner.split(',').map(parse_unit).collect();
        if args.len() >= 3 {
            let a = args.get(3).copied().map(u8_of).unwrap_or(255);
            return [u8_of(args[0]), u8_of(args[1]), u8_of(args[2]), a];
        }
    } else if s.starts_with("oklch(") {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let l = parse_unit(parts[0]);
            let c = parts[1].strip_suffix('%').and_then(|v| v.trim().parse::<f64>().ok()).map(|v| v * 0.004).or_else(|| parts[1].parse::<f64>().ok()).unwrap_or(0.0);
            let h_deg = parts[2].strip_suffix("deg").unwrap_or(parts[2]).trim().parse::<f64>().unwrap_or(0.0);
            let h = h_deg.to_radians();
            let a_ok = c * h.cos();
            let b_ok = c * h.sin();
            let l_ = l + 0.3963377774 * a_ok + 0.2158037573 * b_ok;
            let m_ = l - 0.1055613458 * a_ok - 0.0638541728 * b_ok;
            let s_ = l - 0.0894841775 * a_ok - 1.2914855480 * b_ok;
            let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
            let lr = 4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3;
            let lg = -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3;
            let lb = -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3;
            let gamma = |x: f64| {
                let x = x.clamp(0.0, 1.0);
                if x <= 0.0031308 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
            };
            let a = parts.get(3).copied().map(parse_unit).map(u8_of).unwrap_or(255);
            return [u8_of(gamma(lr)), u8_of(gamma(lg)), u8_of(gamma(lb)), a];
        }
    }
    [0, 0, 0, 255]
}

#[cfg(test)]
mod tests {
    use super::*;
    use matenadar_model::style::StrokeSpec;

    #[test]
    fn writes_strings_and_strokes() {
        assert_eq!(str_lit("a \"b\" \\ c\n"), r#""a \"b\" \\ c\n""#);
        assert_eq!(str_lit("\r\n\té – ü\r"), r#""\n\té – ü""#);
        let names = indexmap::IndexMap::from([("ink".to_string(), Color("#112233".into()))]);
        let spots = indexmap::IndexMap::from([(
            "foil".to_string(),
            SpotColor { name: Some("FOIL_GOLD".into()), fallback: Color("#c9a24b".into()), tint: None },
        )]);
        let p = Palette { names: &names, spots: &spots };
        assert_eq!(p.color(&Color("ink".into())), "rgb(\"#112233\")");
        assert_eq!(p.color(&Color("foil".into())), "color.spot(\"FOIL_GOLD\", rgb(\"#c9a24b\")).tint(100%)");
        assert_eq!(p.color(&Color("foil@60%".into())), "color.spot(\"FOIL_GOLD\", rgb(\"#c9a24b\")).tint(60%)");
        assert_eq!(p.svg(&Color("foil".into())), "#c9a24b");
        let s = Stroke::Full(StrokeSpec {
            width: Some(Length::Pt(0.5)),
            color: Some(Color("ink".into())),
            dash: Some(serde_json::json!("dashed")),
            cap: Some("round".into()),
            join: None,
            dash_offset: None,
        });
        assert_eq!(p.stroke(&s, false), "(paint: rgb(\"#112233\"), thickness: 0.5pt, dash: \"dashed\", cap: \"round\")");
        assert_eq!(p.svg(&Color("cmyk(0%, 0%, 0%, 100%)".into())), "#000000");
        assert_eq!(when("recto not-first"), "(mt-is-recto()) and not (mt-is-first())");
    }
}
