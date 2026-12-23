//! How much detail to write, for which targets.

use std::fmt::{Display, Formatter};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// From the least to the most detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    /// Nothing at all. No record has this level.
    Off,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    const ALL: [(Self, &str); 6] = [
        (Self::Off, "off"),
        (Self::Error, "error"),
        (Self::Warn, "warn"),
        (Self::Info, "info"),
        (Self::Debug, "debug"),
        (Self::Trace, "trace"),
    ];
}

impl FromStr for Level {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        let known = Self::ALL.iter().find(|(_, n)| n.eq_ignore_ascii_case(name));
        known.map(|(level, _)| *level).ok_or_else(|| {
            format!("there is no level {name}, only off, error, warn, info, debug and trace")
        })
    }
}

impl Display for Level {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(Self::ALL[*self as usize].1)
    }
}

/// Levels for some targets, such as `debug,sqlx=warn` in the syntax of `RUST_LOG`. The longest
/// name that a target starts with decides.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Vec<LevelOf>")]
pub struct Levels(
    /// The longest first.
    Vec<LevelOf>,
);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LevelOf {
    /// The start of a target. It is empty for all of them.
    target: String,
    level: Level,
}

impl From<Vec<LevelOf>> for Levels {
    fn from(all: Vec<LevelOf>) -> Self {
        let mut levels: Vec<LevelOf> = Vec::new();
        for one in all {
            // The last one counts, as in `RUST_LOG`.
            levels.retain(|before| before.target != one.target);
            levels.push(one);
        }
        levels.sort_by_key(|one| std::cmp::Reverse(one.target.len()));
        Self(levels)
    }
}

impl FromStr for Levels {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if text.contains(['[', '{']) {
            return Err("a level has no conditions on spans, put them in when".into());
        }
        let mut levels = Vec::new();
        for part in text
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            let (name, level) = match part.split_once('=') {
                Some((name, level)) => (name.trim(), level.trim().parse()?),
                None => {
                    let hint = |error| format!("{error}. For a module, write {part}=debug");
                    ("", part.parse().map_err(hint)?)
                }
            };
            if part.starts_with('=') || name.contains(|c: char| c == '*' || c.is_whitespace()) {
                return Err(format!(
                    "{part}: it looks like shop::prices=debug, for all that starts so"
                ));
            }
            let target = name.to_owned();
            levels.push(LevelOf { target, level });
        }
        if levels.is_empty() {
            return Err("there is no level".into());
        }
        Ok(levels.into())
    }
}

impl Levels {
    /// The name that fits a target, and its level.
    pub fn of(&self, target: &str) -> Option<(&str, Level)> {
        let fits = self.0.iter().find(|one| target.starts_with(&one.target));
        fits.map(|one| (one.target.as_str(), one.level))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Level)> {
        self.0.iter().map(|one| (one.target.as_str(), one.level))
    }

    /// The one with the most detail.
    pub fn most(&self) -> Option<Level> {
        self.iter().map(|(_, level)| level).max()
    }

    /// The names that aren't empty.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let names = self.iter().map(|(name, _)| name);
        names.filter(|name| !name.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_name_that_fits_decides() {
        let levels: Levels = "info, shop=debug,shop::noisy=OFF,shop=trace"
            .parse()
            .unwrap();
        let of = |target| levels.of(target).unwrap().1;
        assert_eq!(of("shop::noisy::loop"), Level::Off);
        assert_eq!(of("shop::prices"), Level::Trace);
        assert_eq!(of("sqlx"), Level::Info);
        assert_eq!(levels.most(), Some(Level::Trace));
        assert_eq!(levels.names().collect::<Vec<_>>(), ["shop::noisy", "shop"]);
        let one: Levels = "sqlx=warn".parse().unwrap();
        assert_eq!(one.of("shop"), None);
    }

    #[test]
    fn a_bad_level_says_why() {
        for (text, why) in [
            ("", "no level"),
            (",", "no level"),
            ("sqlx", "write sqlx=debug"),
            ("sqlx=loud", "no level loud"),
            ("=debug", "looks like"),
            ("a b=debug", "looks like"),
            ("shop::*=debug", "looks like"),
            ("shop[{customer.id=42}]=debug", "put them in when"),
        ] {
            let error = text.parse::<Levels>().unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }
}
