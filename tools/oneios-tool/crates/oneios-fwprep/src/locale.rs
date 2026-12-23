// SPDX-License-Identifier: GPL-3.0-or-later

//! Android locale, appearance (including Automatic), and accessibility sync (`locale.go`).

use std::path::Path;

use plist::{Dictionary, Value};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::flags::FlagSet;
use crate::plistx::{b, int, marshal_binary, s, unmarshal};
use crate::util::{errorf, mkdir_all, quote, read_file, write_file_atomic, Error, Result};

pub const LOCALE_STAMP: &str = "private/var/idroid/locale.json";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocaleSettings {
    pub locale: String,
    pub languages: Vec<String>,
    /// `"yes"`, `"no"`, `""` (not said).
    pub hour24: String,
    /// `"yes"`, `"no"`, `"auto"` (by the time of day), `""` (not said).
    pub dark: String,
    /// A `UIContentSizeCategory` name, or `""` (not said).
    pub text_size: String,
    pub reduce_motion: String,
    pub bold_text: String,
    pub reduce_transparency: String,
    pub keyboards: Vec<String>,
    /// Only a transition made by fwprep can be rolled back by a later locale.
    pub uk_phone: bool,
}

const TEXT_SIZES: &[&str] = &[
    "UICTContentSizeCategoryXS",
    "UICTContentSizeCategoryS",
    "UICTContentSizeCategoryM",
    "UICTContentSizeCategoryL",
    "UICTContentSizeCategoryXL",
    "UICTContentSizeCategoryXXL",
    "UICTContentSizeCategoryXXXL",
    "UICTContentSizeCategoryAccessibilityM",
    "UICTContentSizeCategoryAccessibilityL",
    "UICTContentSizeCategoryAccessibilityXL",
    "UICTContentSizeCategoryAccessibilityXXL",
    "UICTContentSizeCategoryAccessibilityXXXL",
];

fn valid_kb_name(val: &str) -> bool {
    let Some((lang, region)) = val.split_once('_') else {
        return false;
    };
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|c| c.is_ascii_lowercase())
        && region.len() == 2
        && region.bytes().all(|c| c.is_ascii_uppercase())
}

fn valid_lang_name(val: &str) -> bool {
    let mut parts = val.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&first.len()) || !first.bytes().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn valid_loc_name(val: &str) -> bool {
    let (base, suffix) = match val.split_once('@') {
        Some((b, s)) => (b, Some(s)),
        None => (val, None),
    };
    if let Some(suf) = suffix {
        if suf.is_empty() || !suf.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'=' | b';' | b'-')) {
            return false;
        }
    }
    let mut parts = base.split(['_', '-']);
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&first.len()) || !first.bytes().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_alphanumeric()))
}

impl LocaleSettings {
    pub fn valid(&self) -> Result<()> {
        if !self.locale.is_empty() && !valid_loc_name(&self.locale) {
            return Err(errorf!("locale {}", quote(&self.locale)));
        }
        for l in &self.languages {
            if !valid_lang_name(l) {
                return Err(errorf!("language {}", quote(l)));
            }
        }
        for k in &self.keyboards {
            if !valid_kb_name(k) {
                return Err(errorf!("keyboard {}", quote(k)));
            }
        }
        if !self.text_size.is_empty() && !TEXT_SIZES.contains(&self.text_size.as_str()) {
            return Err(errorf!("text size {}", quote(&self.text_size)));
        }
        let dark_check = if self.dark == "auto" { "" } else { self.dark.as_str() };
        for v in [
            self.hour24.as_str(),
            dark_check,
            self.reduce_motion.as_str(),
            self.bold_text.as_str(),
            self.reduce_transparency.as_str(),
        ] {
            if !v.is_empty() && v != "yes" && v != "no" {
                return Err(errorf!("{} is not yes or no", quote(v)));
            }
        }
        Ok(())
    }

    fn from_json(raw: &[u8]) -> Option<Self> {
        let JsonValue::Object(obj) = serde_json::from_slice(raw).ok()? else {
            return None;
        };
        let get_str = |k: &str| obj.get(k).and_then(JsonValue::as_str).unwrap_or("").to_string();
        let get_strs = |k: &str| -> Vec<String> {
            obj.get(k)
                .and_then(JsonValue::as_array)
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        Some(Self {
            locale: get_str("locale"),
            languages: get_strs("languages"),
            hour24: get_str("hour24"),
            dark: get_str("dark"),
            text_size: get_str("textsize"),
            reduce_motion: get_str("reducemotion"),
            bold_text: get_str("boldtext"),
            reduce_transparency: get_str("reducetransparency"),
            keyboards: get_strs("keyboards"),
            uk_phone: obj.get("ukPhone").and_then(JsonValue::as_bool).unwrap_or(false),
        })
    }

    fn to_json(&self) -> Vec<u8> {
        let mut obj = JsonMap::new();
        if self.uk_phone {
            obj.insert("ukPhone".into(), JsonValue::Bool(true));
        }
        for (k, v) in [
            ("locale", self.locale.as_str()),
            ("hour24", self.hour24.as_str()),
            ("dark", self.dark.as_str()),
            ("textsize", self.text_size.as_str()),
            ("reducemotion", self.reduce_motion.as_str()),
            ("boldtext", self.bold_text.as_str()),
            ("reducetransparency", self.reduce_transparency.as_str()),
        ] {
            if !v.is_empty() {
                obj.insert(k.to_string(), JsonValue::String(v.to_string()));
            }
        }
        for (k, v) in [("languages", self.languages.as_slice()), ("keyboards", self.keyboards.as_slice())] {
            if !v.is_empty() {
                obj.insert(k.to_string(), JsonValue::Array(v.iter().cloned().map(JsonValue::String).collect()));
            }
        }
        serde_json::to_vec(&JsonValue::Object(obj)).unwrap_or_else(|_| b"{}".to_vec())
    }
}

/// Applies what differs between `want` and the stamp's `last`, then writes the updated stamp.
pub fn apply_locale(root: &Path, want: &LocaleSettings) -> Result<()> {
    want.valid()?;
    let stamp = root.join(LOCALE_STAMP);
    let last = read_file(&stamp).ok().and_then(|raw| LocaleSettings::from_json(&raw)).unwrap_or_default();
    let v = root.join("private/var");
    let mut global = Dictionary::new();
    let mut changed = false;
    if !want.locale.is_empty() && want.locale != last.locale {
        global.insert("AppleLocale".into(), s(&want.locale));
        changed = true;
    }
    if !want.languages.is_empty() && want.languages != last.languages {
        global.insert("AppleLanguages".into(), Value::Array(want.languages.iter().map(|l| s(l)).collect()));
        changed = true;
    }
    if !want.hour24.is_empty() && want.hour24 != last.hour24 {
        global.insert("AppleICUForce24HourTime".into(), b(want.hour24 == "yes"));
        global.insert("AppleICUForce12HourTime".into(), b(want.hour24 == "no"));
        changed = true;
    }
    let prefs = v.join("mobile/Library/Preferences");
    let global_path = prefs.join(".GlobalPreferences.plist");
    if !want.keyboards.is_empty() && want.keyboards != last.keyboards {
        let mut have: Vec<Value> = read_file(&global_path)
            .ok()
            .and_then(|raw| unmarshal(&raw).ok())
            .and_then(Value::into_dictionary)
            .and_then(|mut doc| doc.remove("AppleKeyboards"))
            .and_then(Value::into_array)
            .unwrap_or_default();
        let seeded = have.is_empty();
        if seeded {
            have = vec![s("en_US"), s("emoji@sw=Emoji")];
        }
        let mut kbs = have.clone();
        for k in &want.keyboards {
            let prefix = format!("{k}@");
            let found = kbs.iter().any(|h| h.as_string().is_some_and(|hs| hs == k || hs.starts_with(&prefix)));
            if !found {
                kbs.push(s(k));
            }
        }
        if seeded || kbs.len() != have.len() {
            global.insert("AppleKeyboards".into(), Value::Array(kbs));
            global.insert("AppleKeyboardsExpanded".into(), int(1));
            changed = true;
        }
    }
    if changed {
        merge_plist(&global_path, &global)?;
    }
    if !want.dark.is_empty() && want.dark != last.dark {
        // UIKit's appearance setting (Settings > Display & Brightness): 1 light, 2 dark,
        // Automatic from 100 (the one last chosen kept as MostRecentAutomaticMode).
        let style_path = prefs.join("com.apple.uikitservices.userInterfaceStyleMode.plist");
        let mode: Option<i64> = match want.dark.as_str() {
            "no" => Some(1),
            "yes" => Some(2),
            _ => {
                // auto: an Automatic already there stays, with whatever schedule it has.
                let style = read_file(&style_path)
                    .ok()
                    .and_then(|raw| unmarshal(&raw).ok())
                    .and_then(Value::into_dictionary)
                    .unwrap_or_default();
                let current = style.get("UserInterfaceStyleMode").and_then(Value::as_unsigned_integer);
                if matches!(current, None | Some(1) | Some(2)) {
                    let recent = style.get("MostRecentAutomaticMode").and_then(Value::as_unsigned_integer);
                    Some(recent.unwrap_or(100) as i64)
                } else {
                    None
                }
            }
        };
        if let Some(m) = mode {
            let mut entries = Dictionary::new();
            entries.insert("UserInterfaceStyleMode".into(), int(m));
            merge_plist(&style_path, &entries)?;
        }
    }
    if !want.text_size.is_empty() && want.text_size != last.text_size {
        let mut entries = Dictionary::new();
        entries.insert("UIPreferredContentSizeCategoryName".into(), s(&want.text_size));
        merge_plist(&prefs.join("com.apple.UIKit.plist"), &entries)?;
    }
    let mut ax = Dictionary::new();
    if !want.reduce_motion.is_empty() && want.reduce_motion != last.reduce_motion {
        ax.insert("ReduceMotionEnabled".into(), b(want.reduce_motion == "yes"));
    }
    if !want.bold_text.is_empty() && want.bold_text != last.bold_text {
        ax.insert("EnhancedTextLegibilityEnabled".into(), b(want.bold_text == "yes"));
    }
    if !want.reduce_transparency.is_empty()
        && want.reduce_transparency != last.reduce_transparency
        && (want.reduce_transparency == "yes" || last.reduce_transparency == "yes")
    {
        ax.insert("EnhancedBackgroundContrastEnabled".into(), b(want.reduce_transparency == "yes"));
    }
    if !ax.is_empty() {
        merge_plist(&prefs.join("com.apple.Accessibility.plist"), &ax)?;
    }
    if let Some(parent) = stamp.parent() {
        mkdir_all(parent, 0o755)?;
    }
    let mut next = stamp_after(&last, want);
    if !want.locale.is_empty() {
        let uk = uk_locale(&want.locale);
        if uk || last.uk_phone {
            next.uk_phone = sync_sales_region(root, uk, &next)?;
        }
    }
    write_file_atomic(&stamp, &next.to_json())
}

fn uk_locale(locale: &str) -> bool {
    let base = locale.split('@').next().unwrap_or_default();
    let mut parts = base.split(['-', '_']).skip(1);
    let mut country = parts.next();
    if country.is_some_and(|s| s.len() == 4) {
        country = parts.next();
    }
    country.is_some_and(|s| s.eq_ignore_ascii_case("GB"))
}

/// Settings and the keyboard consult the sales region. Only change the
/// legacy iPhone 14 stock pair, and only undo a change we previously owned.
fn sync_sales_region(root: &Path, uk: bool, next: &LocaleSettings) -> Result<bool> {
    use crate::registry::{default_fill, serialize_registry, v_str, Value as Reg, REGISTRY_DIR, REGISTRY_FILE};
    let Some(dir) = crate::identity::real_dir(root, REGISTRY_DIR) else { return Ok(next.uk_phone) };
    let path = dir.join(REGISTRY_FILE);
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Ok(next.uk_phone),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(next.uk_phone),
        Err(e) => return Err(crate::util::path_err("stat", &path)(e)),
    }
    let mut registry = crate::registry_migrate::read_registry(&path)?;
    let Reg::Dict(tree) = &mut registry else { return Ok(false) };
    let Some(Reg::Array(nodes)) = tree.get_mut("children") else { return Ok(false) };
    for node in nodes {
        let Reg::Dict(node) = node else { continue };
        if node.get("name") != Some(&v_str("device-tree")) {
            continue;
        }
        let Some(Reg::Dict(props)) = node.get_mut("props") else { return Ok(false) };
        let stock = |key| Reg::Data(default_fill(key).expect("stock iPhone property"));
        if props.get("model") != Some(&Reg::Data(format!("{}\0", crate::identity::PHONE_MODEL).into_bytes()))
            || props.get("model-number") != Some(&stock("model-number"))
        {
            return Ok(false);
        }
        let original = (stock("region-info"), stock("regulatory-model-number"));
        let british = (Reg::Data(b"B/A\0".to_vec()), Reg::Data(b"A2882\0".to_vec()));
        let (from, to) = if uk { (original, british) } else { (british, original) };
        let pair = (props.get("region-info"), props.get("regulatory-model-number"));
        let at_target = pair == (Some(&to.0), Some(&to.1));
        if uk && at_target {
            return Ok(next.uk_phone);
        }
        if !at_target && pair != (Some(&from.0), Some(&from.1)) {
            return Ok(false);
        }

        // Commit the preference change and ownership first. If clearing the
        // cache fails, the next locale update can complete or undo the switch.
        let mut pending = next.clone();
        pending.uk_phone = true;
        write_file_atomic(root.join(LOCALE_STAMP), &pending.to_json())?;
        crate::identity::invalidate_mobilegestalt_cache(root)?;
        if !at_target {
            props.set("region-info", to.0);
            props.set("regulatory-model-number", to.1);
            write_file_atomic(path, &serialize_registry(&registry))?;
        }
        return Ok(uk);
    }
    Ok(false)
}

/// Sets `keys` in the dictionary plist at `path`, keeping its other keys.
/// A file that cannot be read as a dictionary is left untouched and reported.
pub(crate) fn merge_plist(path: &Path, keys: &Dictionary) -> Result<()> {
    let mut doc = match read_file(path) {
        Ok(raw) => {
            let val = unmarshal(&raw).map_err(|err| errorf!("{}: {err}", path.display()))?;
            val.into_dictionary().ok_or_else(|| errorf!("{}: not a dictionary", path.display()))?
        }
        Err(err) if err.is_not_exist() => Dictionary::new(),
        Err(err) => return Err(err),
    };
    for (k, val) in keys {
        doc.insert(k.clone(), val.clone());
    }
    if let Some(parent) = path.parent() {
        mkdir_all(parent, 0o755)?;
    }
    let data = marshal_binary(&Value::Dictionary(doc))?;
    write_file_atomic(path, &data)
}

fn stamp_after(last: &LocaleSettings, want: &LocaleSettings) -> LocaleSettings {
    let mut next = last.clone();
    if !want.locale.is_empty() {
        next.locale = want.locale.clone();
    }
    if !want.languages.is_empty() {
        next.languages = want.languages.clone();
    }
    if !want.hour24.is_empty() {
        next.hour24 = want.hour24.clone();
    }
    if !want.dark.is_empty() {
        next.dark = want.dark.clone();
    }
    if !want.text_size.is_empty() {
        next.text_size = want.text_size.clone();
    }
    if !want.reduce_motion.is_empty() {
        next.reduce_motion = want.reduce_motion.clone();
    }
    if !want.bold_text.is_empty() {
        next.bold_text = want.bold_text.clone();
    }
    if !want.reduce_transparency.is_empty() {
        next.reduce_transparency = want.reduce_transparency.clone();
    }
    if !want.keyboards.is_empty() {
        next.keyboards = want.keyboards.clone();
    }
    next
}

pub fn locale_cmd(args: &[String]) -> Result<()> {
    let mut fl = FlagSet::new("locale");
    fl.string("root", "", "the root");
    fl.string("locale", "", "ICU locale, e.g. en_US");
    fl.string("languages", "", "BCP 47 languages, most wanted first, comma-separated");
    fl.string("hour24", "", "yes or no: the clock's format; empty: leave it");
    fl.string("dark", "", "yes, no or auto: dark appearance, or iOS's Automatic; empty: leave it");
    fl.string("textsize", "", "UIContentSizeCategory name, e.g. UICTContentSizeCategoryXL; empty: leave it");
    fl.string("reducemotion", "", "yes or no: Reduce Motion; empty: leave it");
    fl.string("boldtext", "", "yes or no: Bold Text; empty: leave it");
    fl.string("reducetransparency", "", "yes or no: Reduce Transparency; empty: leave it");
    fl.string("keyboards", "", "input modes to add to iOS's keyboards, e.g. en_US,de_DE");
    fl.parse(args)?;
    let root = fl.get_str("root");
    if root.is_empty() || fl.narg() != 0 {
        return Err(Error::Usage);
    }
    let split_csv = |raw: String| -> Vec<String> {
        if raw.is_empty() {
            Vec::new()
        } else {
            raw.split(',').map(str::to_string).collect()
        }
    };
    let settings = LocaleSettings {
        locale: fl.get_str("locale"),
        languages: split_csv(fl.get_str("languages")),
        hour24: fl.get_str("hour24"),
        dark: fl.get_str("dark"),
        text_size: fl.get_str("textsize"),
        reduce_motion: fl.get_str("reducemotion"),
        bold_text: fl.get_str("boldtext"),
        reduce_transparency: fl.get_str("reducetransparency"),
        keyboards: split_csv(fl.get_str("keyboards")),
        uk_phone: false,
    };
    apply_locale(Path::new(&root), &settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plistx::{dict, write_plist};
    use crate::util::testutil::TempDir;
    use std::fs;

    fn read_dict(path: &Path) -> Dictionary {
        unmarshal(&fs::read(path).unwrap()).unwrap().into_dictionary().unwrap()
    }

    #[test]
    fn gb_region_checks_the_first_country_only() {
        for name in ["en_GB", "cy-GB", "gd_Latn_GB", "en_gb@calendar=gregorian"] {
            assert!(uk_locale(name));
        }
        for name in ["en", "GB", "en_US", "en_IE", "en_GBR", "en_US@rg=GB", "en-US-u-rg-gbzzzz"] {
            assert!(!uk_locale(name));
        }
    }

    #[test]
    fn gb_region_belongs_only_to_the_stock_iphone_14_and_survives_a_registry_rebuild() {
        use crate::registry::{kv, serialize_registry, v_str, VDict, Value as Reg, REGISTRY_DIR, REGISTRY_FILE};
        let root = TempDir::new();
        let path = root.join(REGISTRY_DIR).join(REGISTRY_FILE);
        let cache = root.join(crate::identity::MOBILEGESTALT_CACHE_REL);
        let stamp = root.join(LOCALE_STAMP);
        let apply =
            |name: &str| apply_locale(root.path(), &LocaleSettings { locale: name.into(), ..Default::default() });
        let registry = |model, code, region, number| {
            let data = |s: &str| Reg::Data(format!("{s}\0").into_bytes());
            let props = Reg::Dict(VDict(vec![
                kv("model", data(model)),
                kv("model-number", data(code)),
                kv("region-info", data(region)),
                kv("regulatory-model-number", data(number)),
                kv("other", Reg::U32(123)),
            ]));
            let tree = Reg::Dict(VDict(vec![kv("name", v_str("device-tree")), kv("props", props)]));
            serialize_registry(&Reg::Dict(VDict(vec![kv("children", Reg::Array(vec![tree]))])))
        };
        let stock = registry("iPhone14,7", "MPUX3", "CH/A", "A2649");
        let uk = registry("iPhone14,7", "MPUX3", "B/A", "A2882");
        apply("en_GB").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        for _ in 0..2 {
            fs::write(&path, &stock).unwrap();
            fs::write(&cache, b"old").unwrap();
            apply("en_GB").unwrap();
            assert_eq!(fs::read(&path).unwrap(), uk);
            assert!(!cache.exists());
            fs::write(&cache, b"rebuilt").unwrap();
            apply("en_GB").unwrap();
            apply("").unwrap();
            assert_eq!(fs::read(&cache).unwrap(), b"rebuilt");
        }
        apply("en_US").unwrap();
        assert_eq!(fs::read(&path).unwrap(), stock);
        assert!(!cache.exists());
        apply("en_GB").unwrap();
        fs::write(&path, &stock).unwrap();
        fs::write(&cache, b"GB").unwrap();
        apply("en_US").unwrap();
        assert!(!cache.exists());

        fs::create_dir_all(cache.join("block")).unwrap();
        assert!(apply("en_GB").is_err());
        assert_eq!(fs::read(&path).unwrap(), stock);
        let pending = fs::read(&stamp).unwrap();
        assert!(LocaleSettings::from_json(&pending).unwrap().uk_phone);
        fs::remove_dir_all(&cache).unwrap();
        apply("en_US").unwrap();
        let prefs = root.join("private/var/mobile/Library/Preferences/.GlobalPreferences.plist");
        assert_eq!(read_dict(&prefs)["AppleLocale"], s("en_US"));
        fs::write(&stamp, pending).unwrap();
        fs::write(&path, &uk).unwrap();
        apply("en_GB").unwrap();
        apply("en_US").unwrap();
        assert_eq!(fs::read(&path).unwrap(), stock);
        for other in [
            uk,
            registry("iPhone18,2", "MPUX3", "CH/A", "A2649"),
            registry("iPad14,1", "MPUX3", "CH/A", "A2649"),
            registry("iPhone14,7", "OTHER", "CH/A", "A2649"),
            registry("iPhone14,7", "MPUX3", "LL/A", "A2649"),
            registry("iPhone14,7", "MPUX3", "CH/A", "A2884"),
        ] {
            fs::write(&path, &other).unwrap();
            fs::write(&cache, b"keep").unwrap();
            apply("cy_GB").unwrap();
            apply("zh_CN").unwrap();
            assert_eq!(fs::read(&path).unwrap(), other);
            assert_eq!(fs::read(&cache).unwrap(), b"keep");
        }
    }

    #[test]
    fn test_apply_locale_rejects() {
        let bad_cases = [
            LocaleSettings { locale: "en US".into(), ..Default::default() },
            LocaleSettings { languages: vec!["en-US".into(), "x;y".into()], ..Default::default() },
            LocaleSettings { hour24: "maybe".into(), ..Default::default() },
            LocaleSettings { dark: "sometimes".into(), ..Default::default() },
            LocaleSettings { hour24: "auto".into(), ..Default::default() },
            LocaleSettings { text_size: "huge".into(), ..Default::default() },
            LocaleSettings { bold_text: "1".into(), ..Default::default() },
            LocaleSettings { keyboards: vec!["de-DE".into()], ..Default::default() },
        ];
        for s in bad_cases {
            let root = TempDir::new();
            assert!(apply_locale(root.path(), &s).is_err(), "{s:?} accepted");
        }
    }

    #[test]
    fn test_apply_locale_dark_auto() {
        let mode = |style: &Path| -> u64 {
            read_dict(style).get("UserInterfaceStyleMode").and_then(Value::as_unsigned_integer).unwrap_or(0)
        };

        // No existing preference: auto writes 100.
        let root = TempDir::new();
        let style =
            root.join("private/var/mobile/Library/Preferences/com.apple.uikitservices.userInterfaceStyleMode.plist");
        apply_locale(root.path(), &LocaleSettings { dark: "auto".into(), ..Default::default() }).unwrap();
        assert_eq!(mode(&style), 100);

        // Fixed dark from an earlier Android, Automatic chosen before it: restores MostRecentAutomaticMode (102).
        let root = TempDir::new();
        let style =
            root.join("private/var/mobile/Library/Preferences/com.apple.uikitservices.userInterfaceStyleMode.plist");
        apply_locale(root.path(), &LocaleSettings { dark: "yes".into(), ..Default::default() }).unwrap();
        write_plist(&style, &dict([("UserInterfaceStyleMode", int(2)), ("MostRecentAutomaticMode", int(102))]))
            .unwrap();
        apply_locale(root.path(), &LocaleSettings { dark: "auto".into(), ..Default::default() }).unwrap();
        assert_eq!(mode(&style), 102);

        // Written once: light chosen in iOS afterwards stays while Android stays on its schedule.
        write_plist(&style, &dict([("UserInterfaceStyleMode", int(1)), ("MostRecentAutomaticMode", int(102))]))
            .unwrap();
        apply_locale(root.path(), &LocaleSettings { dark: "auto".into(), ..Default::default() }).unwrap();
        assert_eq!(mode(&style), 1);

        // An Automatic already in iOS (101) is left as it is.
        let root = TempDir::new();
        let style =
            root.join("private/var/mobile/Library/Preferences/com.apple.uikitservices.userInterfaceStyleMode.plist");
        apply_locale(root.path(), &LocaleSettings { dark: "no".into(), ..Default::default() }).unwrap();
        write_plist(&style, &dict([("UserInterfaceStyleMode", int(101)), ("MostRecentAutomaticMode", int(100))]))
            .unwrap();
        apply_locale(root.path(), &LocaleSettings { dark: "auto".into(), ..Default::default() }).unwrap();
        assert_eq!(mode(&style), 101);
    }

    #[test]
    fn test_apply_locale_undecodable_kept() {
        let root = TempDir::new();
        let global = root.join("private/var/mobile/Library/Preferences/.GlobalPreferences.plist");
        fs::create_dir_all(global.parent().unwrap()).unwrap();
        fs::write(&global, b"not a plist").unwrap();
        assert!(apply_locale(root.path(), &LocaleSettings { locale: "en_US".into(), ..Default::default() }).is_err());
        assert_eq!(fs::read(&global).unwrap(), b"not a plist");
    }

    #[test]
    fn test_apply_locale_partial_keeps_stamp() {
        let root = TempDir::new();
        apply_locale(root.path(), &LocaleSettings { dark: "yes".into(), ..Default::default() }).unwrap();
        apply_locale(root.path(), &LocaleSettings { locale: "de_DE".into(), ..Default::default() }).unwrap();
        let stamp = LocaleSettings::from_json(&fs::read(root.join(LOCALE_STAMP)).unwrap()).unwrap();
        assert_eq!(stamp.dark, "yes");
        assert_eq!(stamp.locale, "de_DE");
    }
}
