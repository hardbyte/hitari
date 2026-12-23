//! Follows the control service, from a thread of its own.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::Weak;

use hitari_core::Follower;

use crate::Shared;

/// The name of the pod. Elsewhere, something random: each hasher of the standard library
/// starts from random keys.
fn instance() -> String {
    std::env::var("HOSTNAME")
        .unwrap_or_else(|_| format!("{:016x}", RandomState::new().build_hasher().finish()))
}

fn changed(shared: &Shared) {
    shared.changed();
    let overrides = shared.state.overrides();
    let overrides: Vec<_> = overrides.iter().map(|o| &o.asked.name).collect();
    tracing::info!(?overrides, "Changed the level of this service's telemetry");
}

pub fn follow(shared: &Weak<Shared>, url: &str) {
    let Some(mut follower) = shared
        .upgrade()
        .map(|shared| Follower::new(&shared.state, url, instance()))
    else {
        return;
    };
    let mut reached = true;
    while let Some(shared) = shared.upgrade() {
        // An end doesn't wait for an answer.
        if follower.expire(&shared.state) {
            changed(&shared);
        }
        match follower.ask(&shared.state) {
            Ok(is_changed) => {
                if is_changed {
                    changed(&shared);
                }
                reached = true;
                *shared.answered.lock().unwrap() = true;
                shared.answer.notify_all();
            }
            Err(error) => {
                if std::mem::take(&mut reached) {
                    tracing::warn!(%error, "Can't ask about overrides, trying again");
                }
            }
        }
        drop(shared);
        std::thread::sleep(follower.pause());
    }
}
