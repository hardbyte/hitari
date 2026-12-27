//! Follows the control service, from a thread of its own.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Weak;

use hitari_core::Follower;
use tracing::dispatcher::{Dispatch, with_default};

use crate::Shared;

/// The name of the pod. Elsewhere, something random: each hasher of the standard library
/// starts from random keys.
fn instance() -> String {
    std::env::var("HOSTNAME")
        .unwrap_or_else(|_| format!("{:016x}", RandomState::new().build_hasher().finish()))
}

fn tell(shared: &Shared) {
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
        // What this logs goes through the service's own layers. If one of them panics, the panic
        // hook tells about it, and overrides still have to start and end.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            round(&shared, &mut follower, &mut reached);
        }));
        let pause = follower.pause(&shared.state);
        drop(shared);
        std::thread::sleep(pause);
    }
}

fn round(shared: &Shared, follower: &mut Follower, reached: &mut bool) {
    // An end doesn't wait for an answer.
    if follower.expire(&shared.state) {
        shared.changed();
        tell(shared);
    }
    // What the HTTP client logs about each question is no use to the service. `Dispatch::none` isn't
    // registered, so it changes no level elsewhere.
    let answer = with_default(&Dispatch::none(), || follower.ask(&shared.state));
    match answer {
        Ok(is_changed) => {
            *reached = true;
            if is_changed {
                shared.changed();
            }
            // Whoever waits for this expects the new levels.
            *shared.answered.lock().unwrap() = true;
            shared.answer.notify_all();
            if is_changed {
                tell(shared);
            }
        }
        Err(error) => {
            if std::mem::take(reached) {
                tracing::warn!(%error, "Can't ask about overrides, trying again");
            }
        }
    }
}
