//! Curated palettes, user accents and the shared CLI / native appearance contract.
use crate::Context;
use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const SETTINGS: &str = "err.appearance.settings";
const CATALOG: &str = "err.appearance.catalog";
const MAX_BYTES: usize = 1024 * 1024;
const BUNDLED: &[u8] = include_bytes!("../../themes/catalog.json");
const URL: &str = "https://raw.githubusercontent.com/emptyenemy/chimera/main/themes/catalog.json";
const SURFACES: [&str; 4] = ["background", "card", "popover", "sidebar"];
const NAMES: &str = "success warning info sidebar-ring sidebar-border sidebar-accent-foreground sidebar-accent \
sidebar-primary-foreground sidebar-primary sidebar-foreground sidebar chart-5 chart-4 chart-3 \
chart-2 chart-1 ring input border destructive accent-foreground accent muted-foreground muted \
secondary-foreground secondary primary-foreground primary popover-foreground popover \
card-foreground card foreground background";
const PRESETS: [(&str, u16); 12] = [
    ("red", 0),
    ("orange", 25),
    ("amber", 45),
    ("yellow", 60),
    ("lime", 85),
    ("green", 140),
    ("teal", 175),
    ("cyan", 195),
    ("blue", 215),
    ("indigo", 245),
    ("violet", 275),
    ("pink", 330),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Color([u8; 3]);

fn hls_rgb(h: f64, l: f64, s: f64) -> [f64; 3] {
    let high = if l <= 0.5 {
        l * (1. + s)
    } else {
        l + s - l * s
    };
    let low = 2. * l - high;
    [h + 1. / 3., h, h - 1. / 3.].map(|part| {
        let v = part.rem_euclid(1.);
        if v < 1. / 6. {
            low + (high - low) * v * 6.
        } else if v < 0.5 {
            high
        } else if v < 2. / 3. {
            low + (high - low) * (2. / 3. - v) * 6.
        } else {
            low
        }
    })
}

impl Color {
    fn parse(value: &str) -> Option<Self> {
        let body = value.strip_prefix('#')?;
        if body.len() != 6 || !body.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let [_, r, g, b] = u32::from_str_radix(body, 16).ok()?.to_be_bytes();
        Some(Self([r, g, b]))
    }

    fn from_value(v: &Value) -> Result<Self> {
        v.as_str()
            .and_then(Self::parse)
            .ok_or_else(|| anyhow!(CATALOG))
    }

    fn hex(self) -> String {
        let [r, g, b] = self.0;
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    fn rgb(self) -> [f64; 3] {
        self.0.map(|v| v as f64 / 255.)
    }
    fn quantize(rgb: [f64; 3]) -> Self {
        Self(rgb.map(|v| (v * 255.).round_ties_even() as u8))
    }
    fn hue(degrees: f64) -> Self {
        Self::quantize(hls_rgb(degrees / 360., 0.50, 0.60))
    }

    fn hls(self) -> (f64, f64, f64) {
        let [r, g, b] = self.rgb();
        let high = r.max(g).max(b);
        let low = r.min(g).min(b);
        let range = high - low;
        let l = (high + low) / 2.;
        if range == 0. {
            return (0., l, 0.);
        }
        let s = range
            / if l <= 0.5 {
                high + low
            } else {
                2. - high - low
            };
        let [rc, gc, bc] = [r, g, b].map(|x| (high - x) / range);
        let hue = if high == r {
            bc - gc
        } else if high == g {
            2. + rc - bc
        } else {
            4. + gc - rc
        };
        ((hue / 6.).rem_euclid(1.), l, s)
    }

    fn in_bounds(self) -> bool {
        let (_, l, s) = self.hls();
        (0.20..=0.80).contains(&l) && (0.45..=0.70).contains(&s)
    }

    // Rounding at either bound can move the stored color outside the allowed range.
    // Pick the nearest representable color in a two-step neighborhood on each axis.
    fn normalize(self) -> Result<Self> {
        if self.in_bounds() {
            return Ok(self);
        }
        let (h, l, s) = self.hls();
        let target = hls_rgb(h, l.clamp(0.20, 0.80), s.clamp(0.45, 0.70));
        let [r, g, b] = Self::quantize(target).0;
        let neighbors = |v: u8| v.saturating_sub(2)..=v.saturating_add(2);
        let mut nearest = None;
        let mut best = f64::INFINITY;
        for x in neighbors(r) {
            for y in neighbors(g) {
                for z in neighbors(b) {
                    let c = Self([x, y, z]);
                    let distance: f64 = c
                        .rgb()
                        .into_iter()
                        .zip(target)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum();
                    if distance < best && c.in_bounds() {
                        nearest = Some(c);
                        best = distance;
                    }
                }
            }
        }
        nearest.ok_or_else(|| anyhow!("err.appearance.color"))
    }

    fn luminance(self) -> f64 {
        let [r, g, b] = self.rgb().map(|c| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }

    fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    fn blend(self, bg: Self, amount: f64) -> Self {
        let (a, b) = (self.rgb(), bg.rgb());
        Self::quantize(std::array::from_fn(|i| {
            a[i] * amount + b[i] * (1. - amount)
        }))
    }
    fn foreground(self) -> Self {
        let (black, white) = (Self([0; 3]), Self([255; 3]));
        if self.contrast(black) >= self.contrast(white) {
            black
        } else {
            white
        }
    }

    fn readable(self, surfaces: &[Self]) -> bool {
        let text = self.foreground();
        self.contrast(text) >= 4.5
            && surfaces
                .iter()
                .all(|&bg| self.contrast(bg) >= 4.5 && text.contrast(self.blend(bg, 0.8)) >= 4.5)
    }
}

fn normalize_color(value: &Value) -> Result<(Color, bool)> {
    let raw = value.as_str().unwrap_or("").trim();
    let expanded;
    let input = if raw.len() == 4 && raw.starts_with('#') && raw.is_ascii() {
        expanded = format!(
            "#{}",
            raw[1..].chars().flat_map(|x| [x, x]).collect::<String>()
        );
        &expanded
    } else {
        raw
    };
    let color = Color::parse(input).ok_or_else(|| anyhow!("err.appearance.color"))?;
    let normalized = color.normalize()?;
    Ok((normalized, normalized != color))
}

fn safe_accent(normalized: Color, surfaces: [Color; 4]) -> Result<Color> {
    type Cache = HashMap<(Color, [Color; 4]), Color>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    if normalized.readable(&surfaces) {
        return Ok(normalized);
    }
    let key = (normalized, surfaces);
    if let Some(color) = CACHE.lock().unwrap().get(&key) {
        return Ok(*color);
    }
    let (h, l, s) = normalized.hls();
    let mut best = f64::INFINITY;
    let mut result = None;
    // Ascending lightness matches the original tie-break at equal quantized distance.
    for n in 200..=800 {
        let color = Color::quantize(hls_rgb(h, n as f64 / 1000., s));
        let distance = (color.hls().1 - l).abs();
        if distance < best && color.in_bounds() && color.readable(&surfaces) {
            result = Some(color);
            best = distance;
        }
    }
    let chosen = result.ok_or_else(|| anyhow!("err.appearance.contrast"))?;
    let mut cache = CACHE.lock().unwrap();
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(key, chosen);
    Ok(chosen)
}

fn valid_id(id: &str) -> bool {
    id.len() <= 48
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn surfaces(tokens: &Value) -> [Color; 4] {
    SURFACES.map(|name| {
        Color::from_value(&tokens[format!("--color-{name}")]).expect("validated palette")
    })
}

fn validate_catalog(data: &Value) -> Result<()> {
    ensure!(
        data.as_object().is_some_and(|o| o.len() == 2) && data["schema"].as_u64() == Some(1),
        CATALOG
    );
    let themes = data["themes"].as_array().ok_or_else(|| anyhow!(CATALOG))?;
    ensure!((1..=64).contains(&themes.len()), CATALOG);
    let mut seen = HashSet::new();
    for theme in themes {
        let id = theme["id"].as_str().unwrap_or_default();
        let source = theme["source"].as_str().unwrap_or_default();
        ensure!(
            theme.as_object().is_some_and(|o| o.len() == 7)
                && valid_id(id)
                && seen.insert(id)
                && (1..=80).contains(&theme["name"].as_str().unwrap_or_default().chars().count())
                && matches!(theme["mode"].as_str(), Some("light" | "dark"))
                && matches!(
                    theme["license"].as_str(),
                    Some("MIT" | "MIT/X11" | "Apache-2.0" | "BSD-3-Clause" | "CC0-1.0")
                )
                && source.starts_with("https://")
                && source.chars().count() <= 250,
            CATALOG
        );
        for mode in ["light", "dark"] {
            let variant = &theme[mode];
            let tokens = &variant["tokens"];
            ensure!(
                variant.as_object().is_some_and(|o| o.len() == 2)
                    && tokens
                        .as_object()
                        .is_some_and(|o| o.len() == NAMES.split_whitespace().count()),
                CATALOG
            );
            let accent = Color::from_value(&variant["accent"])?;
            let token = |name: &str| Color::from_value(&tokens[format!("--color-{name}")]);
            for name in NAMES.split_whitespace() {
                token(name)?;
            }
            for surface in [
                "background",
                "card",
                "popover",
                "sidebar",
                "muted",
                "secondary",
            ] {
                let text = if surface == "background" {
                    "foreground".to_owned()
                } else {
                    format!("{surface}-foreground")
                };
                ensure!(token(surface)?.contrast(token(&text)?) >= 4.5, CATALOG);
            }
            let lum = token("background")?.luminance();
            ensure!(
                if mode == "dark" {
                    lum <= 0.15
                } else {
                    lum >= 0.5
                },
                CATALOG
            );
            if id != "classic" {
                safe_accent(accent.normalize()?, surfaces(tokens))?;
            }
        }
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() <= MAX_BYTES, CATALOG);
    let data: Value = serde_json::from_slice(bytes).map_err(|_| anyhow!(CATALOG))?;
    validate_catalog(&data)?;
    Ok(data)
}

fn combine(mut base: Value, more: &Value) -> Result<Value> {
    let entries = base["themes"].as_array_mut().expect("validated catalog");
    for theme in more["themes"].as_array().expect("validated catalog") {
        if theme["id"] == "classic" {
            continue;
        }
        if let Some(item) = entries.iter_mut().find(|e| e["id"] == theme["id"]) {
            *item = theme.clone();
        } else {
            ensure!(entries.len() < 64, CATALOG);
            entries.push(theme.clone());
        }
    }
    Ok(base)
}

fn read_limit(input: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, CATALOG);
    Ok(bytes)
}

fn catalog(ctx: &Context) -> Arc<Value> {
    static BASE: LazyLock<Arc<Value>> =
        LazyLock::new(|| Arc::new(decode(BUNDLED).expect("bundled catalog")));
    // Keep repeated slider previews cheap. Key on the actual bytes so a same-size
    // update on a filesystem with low timestamp resolution still takes effect.
    type Installed = (Vec<u8>, Arc<Value>);
    static INSTALLED: Mutex<Option<Installed>> = Mutex::new(None);
    let dir = ctx.data.join("themes");
    let file = dir.join("catalog.json");
    if dir.is_symlink() || file.is_symlink() || !file.is_file() {
        return BASE.clone();
    }
    let Ok(bytes) = File::open(file)
        .map_err(anyhow::Error::from)
        .and_then(read_limit)
    else {
        return BASE.clone();
    };
    let mut previous = INSTALLED.lock().unwrap();
    if let Some((_, data)) = previous.as_ref().filter(|(raw, _)| *raw == bytes) {
        return data.clone();
    }
    let current = decode(&bytes)
        .and_then(|v| combine(BASE.as_ref().clone(), &v))
        .map(Arc::new)
        .unwrap_or_else(|_| BASE.clone());
    *previous = Some((bytes, current.clone()));
    current
}

fn install(ctx: &Context, bytes: &[u8]) -> Result<()> {
    static UPDATE: Mutex<()> = Mutex::new(());
    let incoming = decode(bytes)?;
    let _guard = UPDATE.lock().unwrap();
    let data = combine(catalog(ctx).as_ref().clone(), &incoming)?;
    let mut serialized = serde_json::to_vec_pretty(&data)?;
    serialized.push(b'\n');
    ensure!(serialized.len() <= MAX_BYTES, CATALOG);
    let dir = ctx.data.join("themes");
    ensure!(!dir.is_symlink(), CATALOG);
    crate::atomic_write(&dir.join("catalog.json"), &serialized)
}

pub fn refresh_catalog(ctx: &Context) -> Value {
    let refresh = || -> Result<()> {
        let client = reqwest::blocking::Client::builder()
            .user_agent("Chimera")
            .https_only(true)
            .timeout(Duration::from_secs(8))
            .build()?;
        let response = client.get(URL).send()?.error_for_status()?;
        install(ctx, &read_limit(response)?)
    };
    match refresh() {
        Ok(()) => json!({"updated":true,"error":null}),
        Err(_) => json!({"updated":false,"error":ctx.tr("err.appearance.catalog_network")}),
    }
}

pub fn defaults() -> Value {
    json!({"palette":"classic","accent":null,"accent_source":"palette","radius":"default","density":"comfortable","name":""})
}

fn checked_settings(value: &Value) -> Result<Value> {
    let mut result = defaults();
    for (name, field) in value.as_object().ok_or_else(|| anyhow!(SETTINGS))? {
        ensure!(result.get(name).is_some(), SETTINGS);
        result[name] = field.clone();
    }
    ensure!(
        valid_id(result["palette"].as_str().unwrap_or_default())
            && matches!(
                result["accent_source"].as_str(),
                Some("palette" | "custom" | "windows")
            )
            && matches!(
                result["radius"].as_str(),
                Some("square" | "default" | "rounded")
            )
            && matches!(result["density"].as_str(), Some("comfortable" | "compact"))
            && result["name"]
                .as_str()
                .is_some_and(|s| s.chars().count() <= 60),
        SETTINGS
    );
    if !result["accent"].is_null() {
        let color = normalize_color(&result["accent"])
            .map_err(|_| anyhow!(SETTINGS))?
            .0;
        result["accent"] = Value::String(color.hex());
    } else {
        ensure!(result["accent_source"] != "custom", SETTINGS);
    }
    Ok(result)
}

pub fn normalize_settings(value: &Value, fallback: bool) -> Result<Value> {
    match checked_settings(value) {
        Err(_) if fallback => Ok(defaults()),
        result => result,
    }
}

fn valid_theme(v: &Value) -> bool {
    matches!(v.as_str(), Some("light" | "dark" | "system"))
}

pub fn normalize_custom(value: &Value, fallback: bool) -> Result<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let check = || -> Result<Value> {
        ensure!(
            value.as_object().is_some_and(|o| o.len() == 2) && valid_theme(&value["theme"]),
            SETTINGS
        );
        let settings = checked_settings(&value["appearance"])?;
        ensure!(
            !settings["name"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
            SETTINGS
        );
        Ok(json!({"theme":value["theme"],"appearance":settings}))
    };
    match check() {
        Err(_) if fallback => Ok(Value::Null),
        result => result,
    }
}

pub fn merged(config: &Value, patch: &Value) -> Result<Value> {
    ensure!(
        config.is_object()
            && patch.as_object().is_some_and(|o| o.keys().all(|k| matches!(
                k.as_str(),
                "theme" | "appearance" | "appearance_custom" | "hue"
            ))),
        SETTINGS
    );
    let mut result = config.clone();
    if let Some(custom) = patch.get("appearance_custom") {
        result["appearance_custom"] = normalize_custom(custom, false)?;
    }
    if let Some(theme) = patch.get("theme") {
        ensure!(valid_theme(theme), SETTINGS);
        result["theme"] = theme.clone();
    }
    if let Some(settings) = patch.get("appearance") {
        let mut current = normalize_settings(&result["appearance"], true)?;
        for (k, v) in settings.as_object().ok_or_else(|| anyhow!(SETTINGS))? {
            current[k] = v.clone();
        }
        result["appearance"] = checked_settings(&current)?;
    }
    if let Some(hue) = patch.get("hue") {
        let hue = hue
            .as_f64()
            .filter(|h| (0.0..=359.).contains(h))
            .ok_or_else(|| anyhow!(SETTINGS))?;
        let mut current = normalize_settings(&result["appearance"], true)?;
        current["accent"] = Value::String(Color::hue(hue).hex());
        current["accent_source"] = json!("custom");
        result["appearance"] = checked_settings(&current)?;
    }
    Ok(result)
}

#[cfg(windows)]
fn user_dword(key: &str, name: &str) -> Option<u32> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(key)
        .ok()?
        .get_value(name)
        .ok()
}
fn system_theme() -> &'static str {
    #[cfg(windows)]
    if user_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .is_some_and(|n| n != 0)
    {
        return "light";
    }
    "dark"
}
fn windows_accent() -> (Color, bool) {
    #[cfg(windows)]
    if let Some(color) = user_dword(r"Software\Microsoft\Windows\DWM", "AccentColor") {
        let [r, g, b, _] = color.to_le_bytes();
        return (Color([r, g, b]), true);
    }
    (Color([0x52, 0x88, 0xcf]), false)
}

fn styles(tokens: &Value, settings: &Value, accent: Color, legacy: bool) -> Result<Value> {
    let mut colors = tokens.clone();
    for key in [
        "primary",
        "ring",
        "sidebar-primary",
        "sidebar-ring",
        "chart-1",
    ] {
        colors[format!("--color-{key}")] = Value::String(accent.hex());
    }
    for key in ["primary-foreground", "sidebar-primary-foreground"] {
        colors[format!("--color-{key}")] = Value::String(accent.foreground().hex());
    }
    if !legacy {
        let soft = accent.blend(Color::from_value(&colors["--color-background"])?, 0.15);
        let mut text = Color::from_value(&colors["--color-foreground"])?;
        if text.contrast(soft) < 4.5 {
            text = soft.foreground();
        }
        for key in ["accent", "sidebar-accent"] {
            colors[format!("--color-{key}")] = Value::String(soft.hex());
            colors[format!("--color-{key}-foreground")] = Value::String(text.hex());
        }
    }
    for name in NAMES.split_whitespace() {
        colors[format!("--{name}")] = colors[format!("--color-{name}")].clone();
    }
    colors["--radius"] = json!(match settings["radius"].as_str() {
        Some("square") => "0.125rem",
        Some("rounded") => "1rem",
        _ => "0.625rem",
    });
    colors["--spacing"] = json!(if settings["density"] == "compact" {
        "0.22rem"
    } else {
        "0.25rem"
    });
    Ok(colors)
}

pub fn state(ctx: &Context, config: &Value, mode: Option<&str>) -> Result<Value> {
    let settings = normalize_settings(&config["appearance"], true)?;
    let custom = normalize_custom(&config["appearance_custom"], true)?;
    let theme = config["theme"].as_str().unwrap_or("system");
    let resolved = match theme {
        "light" | "dark" => theme,
        _ => mode
            .filter(|m| matches!(*m, "light" | "dark"))
            .unwrap_or_else(|| system_theme()),
    };
    let data = catalog(ctx);
    let entries = data["themes"].as_array().expect("validated catalog");
    let entry = entries
        .iter()
        .find(|e| e["id"] == settings["palette"])
        .unwrap_or(&entries[0]);
    let variant = &entry[resolved];
    let (source, available) = match settings["accent_source"].as_str() {
        Some("windows") => windows_accent(),
        Some("custom") => (Color::from_value(&settings["accent"])?, true),
        _ => (Color::from_value(&variant["accent"])?, true),
    };
    let surfaces = surfaces(&variant["tokens"]);
    let legacy = entry["id"] == "classic" && settings["accent_source"] == "palette";
    let requested = if legacy { source } else { source.normalize()? };
    let accent = if legacy {
        source
    } else {
        safe_accent(requested, surfaces)?
    };
    let styles = styles(&variant["tokens"], &settings, accent, legacy)?;
    let round4 = |v: f64| (v * 10000.).round_ties_even() / 10000.;
    let lowest = |c: Color| {
        round4(
            surfaces
                .iter()
                .map(|&bg| c.contrast(bg))
                .fold(f64::INFINITY, f64::min),
        )
    };
    let themes: Vec<_> = entries
        .iter()
        .map(|e| json!({"id":e["id"],"name":e["name"],"mode":e["mode"]}))
        .collect();
    let presets =
        PRESETS.map(|(key, h)| json!({"id":key,"color":Color::hue(h as f64).hex(),"hue":h}));
    Ok(json!({
        "settings":{"theme":theme,"appearance":settings,"appearance_custom":custom},
        "mode":resolved, "palette":entry["id"], "styles":styles, "accent":accent.hex(),
        "hue":(accent.hls().0*360.).round_ties_even() as u16 % 360, "normalized":requested!=source,
        "contrast_adjusted":accent!=requested, "windows_available":available,
        "contrast":{"text":round4(accent.foreground().contrast(accent)),
            "background":lowest(accent),"requested":(!legacy).then(||lowest(requested))},
        "themes":themes,"presets":presets
    }))
}

pub fn preview(ctx: &Context, config: &Value, patch: &Value, mode: Option<&str>) -> Result<Value> {
    let mut result = state(ctx, &merged(config, patch)?, mode)?;
    let raw = &patch["appearance"]["accent"];
    if !raw.is_null() && normalize_color(raw)?.1 {
        result["normalized"] = Value::Bool(true);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn all_presets_are_readable_on_immutable_surfaces() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().to_owned());
        let bundled = decode(BUNDLED)?;
        let themes = bundled["themes"].as_array().unwrap();
        assert!(themes.len() >= 14);
        for entry in themes {
            for mode in ["light", "dark"] {
                let config = json!({"theme":mode,"appearance":{"palette":entry["id"]}});
                let original = state(&ctx, &config, None)?;
                assert!(original["contrast"]["background"].as_f64().unwrap() >= 4.5);
                assert!(original["contrast"]["text"].as_f64().unwrap() >= 4.5);
                for (_, hue) in PRESETS {
                    let result = preview(&ctx, &config, &json!({"hue":hue}), None)?;
                    let styles = &result["styles"];
                    let accent = Color::from_value(&result["accent"])?;
                    assert!(accent.in_bounds());
                    assert!(accent.readable(&surfaces(&entry[mode]["tokens"])));
                    assert_eq!(styles["--primary-foreground"], accent.foreground().hex());
                    for name in SURFACES {
                        assert_eq!(
                            styles[format!("--{name}")],
                            entry[mode]["tokens"][format!("--color-{name}")]
                        );
                    }
                    for key in [
                        "primary",
                        "ring",
                        "sidebar-primary",
                        "sidebar-ring",
                        "chart-1",
                    ] {
                        assert_eq!(styles[format!("--{key}")], accent.hex());
                        assert_eq!(styles[format!("--color-{key}")], accent.hex());
                    }
                    let soft = accent.blend(Color::from_value(&styles["--background"])?, 0.15);
                    assert_eq!(styles["--accent"], soft.hex());
                    assert_eq!(styles["--sidebar-accent"], soft.hex());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn accents_normalize_idempotently_and_report_clamping() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().to_owned());
        for raw in [
            "#00ff00", "#ff00ff", "#010101", "#ffffff", "#000", "#fefefe",
        ] {
            let (normalized, changed) = normalize_color(&json!(raw))?;
            assert!(changed);
            assert!(normalized.in_bounds());
            assert_eq!(
                normalize_color(&json!(normalized.hex()))?,
                (normalized, false)
            );
            let patch = json!({"appearance":{"accent":raw,"accent_source":"custom"}});
            let result = preview(&ctx, &json!({"theme":"dark"}), &patch, None)?;
            assert_eq!(result["normalized"], true);
            assert!(result["contrast"]["background"].as_f64().unwrap() >= 4.5);
        }
        for malformed in [
            "no-color",
            "#🍏",
            "#12",
            "#1234",
            "#ABCDEF00",
            "red",
            "#+12345",
        ] {
            assert!(normalize_color(&json!(malformed)).is_err());
        }
        let example = json!({"appearance":{"accent_source":"custom","accent":"#bf3334"}});
        assert!(state(&ctx, &example, None)?["hue"].as_u64().unwrap() < 360);
        Ok(())
    }

    #[test]
    fn validation_preserves_legacy_defaults_and_named_custom_theme() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().to_owned());
        let old = json!({"theme":"system"});
        let result = state(&ctx, &old, Some("dark"))?;
        assert_eq!(result["settings"]["appearance"], defaults());
        assert_eq!(result["palette"], "classic");
        assert_eq!(result["styles"]["--background"], "#0a0a0a");
        assert_eq!(result["contrast"]["requested"], Value::Null);
        let variant = json!({"theme":"system","appearance":{"palette":"catppuccin-mocha","name":"Personal","accent_source":"custom","accent":"#5288cf","density":"compact","radius":"rounded"}});
        let config = merged(
            &old,
            &json!({"appearance_custom":variant,"appearance":variant["appearance"]}),
        )?;
        let light = state(&ctx, &config, Some("light"))?;
        let dark = state(&ctx, &config, Some("dark"))?;
        assert_eq!(light["mode"], "light");
        assert_eq!(dark["mode"], "dark");
        assert_ne!(
            light["styles"]["--background"],
            dark["styles"]["--background"]
        );
        assert_eq!(dark["styles"]["--radius"], "1rem");
        assert_eq!(dark["styles"]["--spacing"], "0.22rem");
        assert_eq!(
            light["settings"]["appearance_custom"]["appearance"]["name"],
            "Personal"
        );
        assert_eq!(
            preview(&ctx, &config, &json!({"theme":"dark"}), Some("light"))?["mode"],
            "dark"
        );
        assert!(!ctx.data.exists());
        Ok(())
    }

    #[test]
    fn invalid_patches_cannot_override_surfaces() {
        for value in [
            json!({"primary":"red"}),
            json!({"--color-background":"#123"}),
            json!({"accent_source":"custom"}),
            json!({"name":3}),
            json!({"palette":"../../etc"}),
            json!({"accent":[]}),
            json!({"radius":"large"}),
        ] {
            assert!(normalize_settings(&value, false).is_err());
            assert_eq!(normalize_settings(&value, true).unwrap(), defaults());
            assert!(merged(&json!({}), &json!({"appearance":value})).is_err());
        }
        for patch in [
            json!({"theme":"auto"}),
            json!({"accent":"#456"}),
            json!({"hue":360}),
            json!({"hue":-1}),
            json!({"hue":true}),
            json!({"hue":"red"}),
            json!({"appearance_custom":{"theme":"system","appearance":{"name":"   "}}}),
        ] {
            assert!(merged(&json!({}), &patch).is_err());
        }
    }

    #[test]
    fn refresh_is_atomic_preserves_themes_and_protects_classic() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().to_owned());
        let data = decode(BUNDLED)?;
        let mut new = data["themes"][1].clone();
        new["id"] = json!("new-theme");
        let mut forged = data["themes"][0].clone();
        forged["name"] = json!("Replacement");
        let mut incoming = json!({"schema":1,"themes":[new,forged]});
        install(&ctx, &serde_json::to_vec(&incoming)?)?;
        let cached = ctx.data.join("themes/catalog.json");
        let previous = fs::read(&cached)?;
        assert_eq!(catalog(&ctx)["themes"][0]["name"], "Chimera");
        incoming["themes"][0]["dark"]["tokens"]["--color-background"] =
            json!("url(https://example.org)");
        assert!(install(&ctx, &serde_json::to_vec(&incoming)?).is_err());
        assert!(install(&ctx, &vec![0; MAX_BYTES + 1]).is_err());
        assert_eq!(fs::read(&cached)?, previous);
        install(&ctx, BUNDLED)?;
        let result = state(
            &ctx,
            &json!({"appearance":{"palette":"new-theme"}}),
            Some("dark"),
        )?;
        assert_eq!(result["palette"], "new-theme");
        fs::write(&cached, serde_json::to_vec(&incoming)?)?;
        assert_eq!(*catalog(&ctx), data);
        Ok(())
    }

    #[test]
    fn catalog_schema_licenses_and_contrast_are_checked() -> Result<()> {
        let data = decode(BUNDLED)?;
        let base = json!({"schema":1,"themes":[data["themes"][0]]});
        for (path, bad) in [
            ("/schema", json!(true)),
            ("/schema", json!(2)),
            ("/themes/0/license", json!("private")),
            ("/themes/0/mode", json!("script")),
            ("/themes/0/source", json!("file:///tmp/x")),
            ("/themes/0/dark/tokens/--color-foreground", json!("#0a0a0a")),
            ("/themes/0/dark/accent", json!("#123")),
        ] {
            let mut broken = base.clone();
            *broken.pointer_mut(path).unwrap() = bad;
            assert!(validate_catalog(&broken).is_err());
        }
        let mut extra = base.clone();
        extra["themes"][0]["light"]["tokens"]["--unexpected"] = json!("#ffffff");
        assert!(validate_catalog(&extra).is_err());
        assert!(
            validate_catalog(&json!({"schema":1,"themes":[base["themes"][0],base["themes"][0]]}))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn accent_selection_includes_every_surface_and_preserves_closest_lightness() -> Result<()> {
        let target = Color::hue(215.);
        let dark = [Color([0; 3]); 4];
        let light = [Color([255; 3]); 4];
        let dark_accent = safe_accent(target, dark)?;
        let light_accent = safe_accent(target, light)?;
        assert_ne!(dark_accent, light_accent);
        assert!(dark_accent.readable(&dark));
        assert!(light_accent.readable(&light));
        assert_eq!(safe_accent(target, dark)?, dark_accent);
        for (surfaces, accent) in [(light, light_accent), (dark, dark_accent)] {
            let (h, l, s) = target.hls();
            let nearest = (200..=800)
                .map(|n| Color::quantize(hls_rgb(h, n as f64 / 1000., s)))
                .filter(|&c| c.normalize().unwrap() == c && c.readable(&surfaces))
                .min_by(|a, b| (a.hls().1 - l).abs().total_cmp(&(b.hls().1 - l).abs()));
            assert_eq!(nearest, Some(accent));
        }
        Ok(())
    }
}
