//! How the app looks: a skin (a theme file with a dark and a light theme), density, fonts and layout, read from the
//! `app:` section of `~/.workbench/config.yaml`. The file and `~/.workbench/themes/` are watched, so edits show up
//! while the app runs.
//!
//! ```yaml
//! app:
//!   skin: plum              # workbench, harbor, plum, graphite, or a file in ~/.workbench/themes/
//!   mode: system            # dark, light or system
//!   density: comfortable    # compact, comfortable or spacious; each skin has its own default
//!   font: { family: Inter, size: 14, mono_family: JetBrains Mono, mono_size: 12 }
//!   radius: 8
//!   colors:                 # any theme-file color, on top of the skin
//!     primary.background: "#ff5c8a"
//!   layout:
//!     sidebar_width: 260
//!     events: true          # the live events column on the right
//!     events_width: 380
//! ```

use anyhow::{Context as _, Result, anyhow, bail};
use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeSet};
use gpui_kit::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

/// The skins that ship with the app, by the name `skin:` takes.
const BUILT_IN: [(&str, &str); 4] = [
    ("workbench", include_str!("../themes/workbench.json")),
    ("harbor", include_str!("../themes/harbor.json")),
    ("plum", include_str!("../themes/plum.json")),
    ("graphite", include_str!("../themes/graphite.json")),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    Compact,
    Comfortable,
    Spacious,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: Option<String>,
    pub size: Option<f32>,
    pub mono_family: Option<String>,
    pub mono_size: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    pub sidebar_width: f32,
    pub events: bool,
    pub events_width: f32,
    /// The brief panel, for threads started from pipeline work.
    pub brief: bool,
    pub brief_width: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            sidebar_width: 260.,
            events: true,
            events_width: 380.,
            brief: true,
            brief_width: 340.,
        }
    }
}

/// The `app:` section of config.yaml.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub skin: Option<String>,
    pub mode: Mode,
    /// Exact theme names, from any skin, to use instead of the skin's own.
    pub dark_theme: Option<String>,
    pub light_theme: Option<String>,
    pub density: Option<Density>,
    pub font: Font,
    pub radius: Option<f32>,
    /// Theme-file color keys, such as `primary.background`, and their colors.
    pub colors: BTreeMap<String, String>,
    pub layout: Layout,
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    app: AppConfig,
}

/// What the view reads to lay itself out, kept as a global.
#[derive(Debug, Clone)]
pub struct Look {
    pub skin: String,
    pub dark: bool,
    pub density: Density,
    pub layout: Layout,
    /// Why the last change to the config or a theme file didn't apply, if it didn't.
    pub error: Option<String>,
}

impl Global for Look {}

impl Look {
    /// `n` pixels of padding or gap, scaled by the density.
    pub fn space(&self, n: f32) -> Pixels {
        let scale = match self.density {
            Density::Compact => 0.7,
            Density::Comfortable => 1.0,
            Density::Spacious => 1.35,
        };
        px((n * scale).round())
    }
}

/// The skins that can be picked: the built-in ones, then any in the themes folder (which win on a name clash).
pub fn skins(home: &Path) -> Result<BTreeMap<String, ThemeSet>> {
    let mut skins = BTreeMap::new();
    for (name, json) in BUILT_IN {
        skins.insert(
            name.to_string(),
            serde_json::from_str(json).expect("built-in skins parse"),
        );
    }
    let dir = home.join("themes");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let text = std::fs::read_to_string(&path)?;
            let set: ThemeSet = serde_json::from_str(&text)
                .with_context(|| format!("reading {}", path.display()))?;
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            skins.insert(stem.to_lowercase(), set);
        }
    }
    Ok(skins)
}

pub fn read_config(home: &Path) -> Result<AppConfig> {
    let path = home.join("config.yaml");
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let text = std::fs::read_to_string(&path)?;
    let file: File =
        serde_yaml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    Ok(file.app)
}

/// The fonts the app starts with, used where neither the theme nor the config names one, so that removing a font
/// from the config puts the default back.
#[derive(Clone)]
pub struct Defaults {
    family: SharedString,
    size: f32,
    mono_family: SharedString,
    mono_size: f32,
}

/// The dark and light themes the config asks for, with its fonts, radius and colors applied on top.
pub struct Resolved {
    pub look: Look,
    pub dark: ThemeConfig,
    pub light: ThemeConfig,
}

pub fn resolve(
    config: &AppConfig,
    skins: &BTreeMap<String, ThemeSet>,
    skin_override: Option<&str>,
    system_dark: bool,
    defaults: &Defaults,
) -> Result<Resolved> {
    let skin = skin_override
        .map(str::to_string)
        .or_else(|| config.skin.clone())
        .unwrap_or_else(|| "workbench".into())
        .to_lowercase();
    let set = skins.get(&skin).ok_or_else(|| {
        anyhow!(
            "no skin called {skin:?}; there are {}",
            skins.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    })?;
    let by_name = |name: &str| {
        skins
            .values()
            .flat_map(|s| &s.themes)
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or_else(|| anyhow!("no theme called {name:?}"))
    };
    let of_mode = |dark: bool| {
        set.themes
            .iter()
            .find(|t| t.mode.is_dark() == dark)
            .or(set.themes.first())
            .cloned()
            .ok_or_else(|| anyhow!("the {skin} skin has no themes"))
    };
    let dark = match &config.dark_theme {
        Some(name) if skin_override.is_none() => by_name(name)?,
        _ => of_mode(true)?,
    };
    let light = match &config.light_theme {
        Some(name) if skin_override.is_none() => by_name(name)?,
        _ => of_mode(false)?,
    };
    let density = config.density.unwrap_or(match skin.as_str() {
        "harbor" => Density::Compact,
        "plum" => Density::Spacious,
        _ => Density::Comfortable,
    });
    Ok(Resolved {
        look: Look {
            skin,
            dark: match config.mode {
                Mode::Dark => true,
                Mode::Light => false,
                Mode::System => system_dark,
            },
            density,
            layout: config.layout.clone(),
            error: None,
        },
        dark: customize(&dark, config, defaults)?,
        light: customize(&light, config, defaults)?,
    })
}

/// The theme with the config's fonts, radius and colors laid over it.
fn customize(base: &ThemeConfig, config: &AppConfig, defaults: &Defaults) -> Result<ThemeConfig> {
    let mut value = serde_json::to_value(base)?;
    let set = |value: &mut serde_json::Value, key: &str, new: serde_json::Value| {
        value[key] = new;
    };
    let font = &config.font;
    let keep = |value: &serde_json::Value, key: &str| !value[key].is_null();
    let family = font
        .family
        .clone()
        .map(Into::into)
        .or_else(|| (!keep(&value, "font.family")).then(|| defaults.family.to_string().into()));
    if let Some(family) = family {
        set(&mut value, "font.family", family);
    }
    let mono = font.mono_family.clone().map(Into::into).or_else(|| {
        (!keep(&value, "mono_font.family")).then(|| defaults.mono_family.to_string().into())
    });
    if let Some(mono) = mono {
        set(&mut value, "mono_font.family", mono);
    }
    let size = font
        .size
        .or_else(|| (!keep(&value, "font.size")).then_some(defaults.size));
    if let Some(size) = size {
        set(&mut value, "font.size", size.into());
    }
    let mono_size = font
        .mono_size
        .or_else(|| (!keep(&value, "mono_font.size")).then_some(defaults.mono_size));
    if let Some(size) = mono_size {
        set(&mut value, "mono_font.size", size.into());
    }
    if let Some(radius) = config.radius {
        set(&mut value, "radius", (radius.round() as u64).into());
        set(&mut value, "radius.lg", (radius.round() as u64 + 2).into());
    }
    for (key, color) in &config.colors {
        let Some(slot) = value["colors"].get_mut(key.as_str()) else {
            bail!("{key:?} isn't a theme color; theme files list the keys");
        };
        if gpui_kit::component::try_parse_color(color).is_err() {
            bail!("{color:?} for {key} isn't a color");
        }
        *slot = color.clone().into();
    }
    Ok(serde_json::from_value(value)?)
}

/// Keeps the look in step with the config file, the themes folder and the system's light or dark appearance.
pub struct Watcher {
    home: PathBuf,
    defaults: Defaults,
    stamp: Option<Vec<(PathBuf, SystemTime, u64)>>,
    system_dark: Option<bool>,
    /// A skin picked in the title bar for this run, over the config's.
    pub skin_override: Option<String>,
}

impl Global for Watcher {}

/// Reads the look, applies it, and checks for changes every second.
pub fn init(home: PathBuf, cx: &mut App) {
    let theme = Theme::global(cx);
    let defaults = Defaults {
        family: theme.font_family.clone(),
        size: 14.,
        mono_family: theme.mono_font_family.clone(),
        mono_size: f32::from(theme.mono_font_size),
    };
    cx.set_global(Watcher {
        home,
        defaults,
        stamp: None,
        system_dark: None,
        skin_override: None,
    });
    refresh(cx);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            cx.update(refresh);
        }
    })
    .detach();
}

/// Applies the look again if a watched file or the system appearance changed.
fn refresh(cx: &mut App) {
    let system_dark = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let watcher = cx.global::<Watcher>();
    let stamp = stamp(&watcher.home);
    if watcher.stamp.as_ref() == Some(&stamp) && watcher.system_dark == Some(system_dark) {
        return;
    }
    let watcher = cx.global_mut::<Watcher>();
    watcher.stamp = Some(stamp);
    watcher.system_dark = Some(system_dark);
    apply(cx);
}

/// Reads the config and themes and applies them. On an error the current look stays, with the error shown.
pub fn apply(cx: &mut App) {
    let watcher = cx.global::<Watcher>();
    let system_dark = watcher.system_dark.unwrap_or(true);
    let result = read_config(&watcher.home).and_then(|config| {
        let skins = skins(&watcher.home)?;
        resolve(
            &config,
            &skins,
            watcher.skin_override.as_deref(),
            system_dark,
            &watcher.defaults,
        )
    });
    match result {
        Ok(Resolved { look, dark, light }) => {
            let theme = Theme::global_mut(cx);
            theme.dark_theme = Rc::new(dark);
            theme.light_theme = Rc::new(light);
            let mode = if look.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            cx.set_global(look);
            Theme::change(mode, None, cx);
        }
        Err(error) => {
            let message = format!("{error:#}");
            if cx.has_global::<Look>() {
                cx.global_mut::<Look>().error = Some(message);
            } else {
                // Nothing good to fall back to but the built-in default.
                let watcher = cx.global::<Watcher>();
                let fallback = resolve(
                    &AppConfig::default(),
                    &skins(Path::new("/nonexistent")).unwrap_or_default(),
                    None,
                    system_dark,
                    &watcher.defaults,
                )
                .expect("the default look resolves");
                let theme = Theme::global_mut(cx);
                theme.dark_theme = Rc::new(fallback.dark);
                theme.light_theme = Rc::new(fallback.light);
                cx.set_global(Look {
                    error: Some(message),
                    ..fallback.look
                });
                Theme::change(ThemeMode::Dark, None, cx);
            }
        }
    }
    cx.refresh_windows();
}

/// Moves to the next skin for this run, without changing the config file.
pub fn next_skin(cx: &mut App) {
    let watcher = cx.global::<Watcher>();
    let names: Vec<String> = skins(&watcher.home)
        .map(|s| s.into_keys().collect())
        .unwrap_or_default();
    let current = cx.global::<Look>().skin.clone();
    let at = names.iter().position(|n| *n == current).unwrap_or(0);
    let next = names.get((at + 1) % names.len().max(1)).cloned();
    cx.global_mut::<Watcher>().skin_override = next;
    apply(cx);
}

/// The size and modified time of config.yaml and each theme file, to notice edits.
fn stamp(home: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    let mut files = vec![home.join("config.yaml")];
    if let Ok(entries) = std::fs::read_dir(home.join("themes")) {
        files.extend(entries.filter_map(|e| e.ok().map(|e| e.path())));
    }
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some((path, meta.modified().ok()?, meta.len()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in GPUI's own `test` attribute through `gpui_kit::*`.
    use super::{AppConfig, BTreeMap, Defaults, Density, File, Path, ThemeSet, resolve, skins};

    fn defaults() -> Defaults {
        Defaults {
            family: "Inter".into(),
            size: 14.,
            mono_family: "Menlo".into(),
            mono_size: 12.,
        }
    }

    fn config(yaml: &str) -> AppConfig {
        serde_yaml::from_str::<File>(yaml).unwrap().app
    }

    fn built_in() -> BTreeMap<String, ThemeSet> {
        skins(Path::new("/nonexistent")).unwrap()
    }

    #[test]
    fn every_built_in_skin_has_a_dark_and_a_light_theme() {
        let skins = built_in();
        assert_eq!(skins.len(), 4);
        for (name, set) in &skins {
            assert!(set.themes.iter().any(|t| t.mode.is_dark()), "{name}");
            assert!(set.themes.iter().any(|t| !t.mode.is_dark()), "{name}");
        }
    }

    #[test]
    fn no_app_section_gives_the_workbench_skin_in_dark() {
        let resolved =
            resolve(&config("port: 1\n"), &built_in(), None, false, &defaults()).unwrap();
        assert_eq!(resolved.look.skin, "workbench");
        assert!(resolved.look.dark);
        assert_eq!(resolved.dark.name.as_ref(), "Workbench Dark");
        assert_eq!(resolved.look.density, Density::Comfortable);
    }

    #[test]
    fn the_config_picks_the_skin_mode_fonts_and_colors() {
        let app = config(
            "app:\n  skin: Plum\n  mode: system\n  font: { family: Geist, size: 15 }\n  radius: 3\n  colors:\n    primary.background: \"#ff5c8a\"\n  layout: { events: false }\n",
        );
        let resolved = resolve(&app, &built_in(), None, false, &defaults()).unwrap();
        assert!(!resolved.look.dark, "system appearance is light");
        assert_eq!(resolved.look.density, Density::Spacious);
        assert!(!resolved.look.layout.events);
        assert_eq!(resolved.light.name.as_ref(), "Plum Light");
        assert_eq!(resolved.light.font_family.as_deref(), Some("Geist"));
        assert_eq!(resolved.light.font_size, Some(15.));
        assert_eq!(resolved.light.mono_font_family.as_deref(), Some("Menlo"));
        assert_eq!(resolved.light.radius, Some(3));
        let colors = serde_json::to_value(&resolved.light).unwrap()["colors"].clone();
        assert_eq!(colors["primary.background"], "#ff5c8a");
    }

    #[test]
    fn mistakes_in_the_config_are_explained() {
        let skins = built_in();
        let error = |yaml: &str| {
            resolve(&config(yaml), &skins, None, true, &defaults())
                .err()
                .map(|e| e.to_string())
                .unwrap()
        };
        assert!(error("app:\n  skin: neon\n").contains("graphite, harbor, plum, workbench"));
        assert!(error("app:\n  colors: { primary: \"#fff\" }\n").contains("isn't a theme color"));
        assert!(error("app:\n  colors: { border: nope }\n").contains("isn't a color"));
        assert!(serde_yaml::from_str::<File>("app:\n  skinn: plum\n").is_err());
    }

    #[test]
    fn a_theme_file_in_the_themes_folder_is_a_skin() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("themes")).unwrap();
        std::fs::write(
            home.path().join("themes/Midnight.json"),
            r##"{"name": "Midnight", "themes": [{"name": "Midnight", "mode": "dark", "colors": {"background": "#000010"}}]}"##,
        )
        .unwrap();
        let skins = skins(home.path()).unwrap();
        let resolved = resolve(
            &config("app: { skin: midnight }"),
            &skins,
            None,
            true,
            &defaults(),
        )
        .unwrap();
        assert_eq!(resolved.dark.name.as_ref(), "Midnight");
        assert_eq!(
            resolved.light.name.as_ref(),
            "Midnight",
            "a dark-only skin is used for both"
        );
        let picked = resolve(
            &config("app: { skin: midnight }"),
            &skins,
            Some("harbor"),
            true,
            &defaults(),
        )
        .unwrap();
        assert_eq!(picked.look.density, Density::Compact);
    }
}
