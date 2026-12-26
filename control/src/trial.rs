//! Trying levels for a short time, to see how much they add.

use std::time::Duration;

use hitari_core::{Level, Levels};

pub const TRIAL: &str = "30s";
/// The instances only tell their counts every 5 seconds, so less says little.
const SHORTEST: Duration = Duration::from_secs(10);
/// An instance that is not heard of for longer than this has counts that are missing. Just before
/// the end, each has ended the trial already and says nothing about it.
pub const GAP: Duration = Duration::from_secs(5);
/// The control service has written down the end long before.
pub const GIVES_UP: Duration = Duration::from_secs(45);

/// Whether some module would write less than usual. A trial would lose those records for good.
pub fn is_lower(asked: &Levels, usual: &Levels) -> bool {
    // In between these names, no level changes.
    let names = asked.iter().chain(usual.iter()).map(|(name, _)| name);
    names.chain([""]).any(|name| {
        let usual = usual.of(name).map_or(Level::Off, |(_, level)| level);
        asked.of(name).is_some_and(|(_, level)| level < usual)
    })
}

/// Such as `about 12 per second`, or `None` if the time is too short to say.
pub fn rate(count: u64, over: Duration) -> Option<String> {
    if over < SHORTEST {
        return None;
    }
    let second = count as f64 / over.as_secs_f64();
    Some(match count {
        0 => "none".into(),
        _ if second < 1.0 => format!("about {:.0} per minute", 60.0 * second),
        _ => format!("about {second:.0} per second"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_that_is_lower_for_some_module_is_found() {
        let lower = |asked: &str| {
            let usual = "reqwest=error,shop::cards=debug,info".parse().unwrap();
            is_lower(&asked.parse().unwrap(), &usual)
        };
        for higher in [
            "debug",
            "info,shop::cards=trace",
            "shop=debug",
            "reqwest=error",
        ] {
            assert!(!lower(higher), "{higher}");
        }
        for asked in [
            "warn",
            "info",
            "shop=info",
            "debug,shop::prices=off",
            "reqwest=OFF",
        ] {
            assert!(lower(asked), "{asked}");
        }
        assert!(!is_lower(&"error".parse().unwrap(), &Levels::default()));
    }

    #[test]
    fn a_rate_is_for_a_time_that_fits() {
        let rate = |count, seconds| rate(count, Duration::from_secs(seconds));
        assert_eq!(rate(45, 6), None);
        assert_eq!(rate(0, 20).unwrap(), "none");
        assert_eq!(rate(10, 20).unwrap(), "about 30 per minute");
        assert_eq!(rate(450, 20).unwrap(), "about 22 per second");
    }
}
