//! `hitari-core` for Python. What Python has to do with it is in `python/hitari/`.

use std::sync::{Arc, Mutex};

use hitari_core::{EXTRA_PER_SECOND, Follower as CoreFollower, Level, Output as CoreOutput};
use pyo3::prelude::*;

/// By the numbers of `logging`, which loguru shares.
fn level(number: i64) -> Level {
    match number {
        40.. => Level::Error,
        30.. => Level::Warn,
        20.. => Level::Info,
        10.. => Level::Debug,
        _ => Level::Trace,
    }
}

/// The lowest number that a level lets through. It is not 0, which `logging` reads as unset.
fn number(level: Level) -> i64 {
    match level {
        Level::Error => 40,
        Level::Warn => 30,
        Level::Info => 20,
        Level::Debug => 10,
        Level::Trace => 1,
    }
}

#[pyclass(frozen, module = "hitari._core")]
struct State(Arc<hitari_core::State>);

#[pymethods]
impl State {
    #[new]
    #[pyo3(signature = (service, namespace, never, carriers, extra_per_second))]
    fn new(
        service: String,
        namespace: Option<String>,
        never: Vec<String>,
        carriers: Vec<String>,
        extra_per_second: Option<u32>,
    ) -> Self {
        let mut state = hitari_core::State::new(service, &[]);
        state.namespace = namespace.unwrap_or(state.namespace);
        state.never = never;
        state.carriers = carriers;
        // The Python code always does.
        state.has_spans = true.into();
        state.extra_per_second = extra_per_second.unwrap_or(EXTRA_PER_SECOND);
        Self(Arc::new(state))
    }

    fn output(&self) -> Output {
        Output {
            state: self.0.clone(),
            output: self.0.output(),
        }
    }

    /// The lowest level that is raised for any target.
    fn lowest(&self) -> Option<i64> {
        let overrides = self.0.overrides();
        let levels = overrides.iter().filter_map(|o| o.level);
        levels.max().map(number)
    }

    /// The lowest level that is raised for this target.
    fn lowest_for(&self, target: &str) -> Option<i64> {
        let overrides = self.0.overrides();
        let about = overrides.iter().filter(|o| o.is_about(target));
        about.filter_map(|o| o.level).max().map(number)
    }

    /// The starts of targets that are asked for by name.
    fn targets(&self) -> Vec<String> {
        let overrides = self.0.overrides();
        let targets = overrides.iter().flat_map(|o| &o.asked.targets);
        targets.cloned().collect()
    }

    /// The names of what is in force.
    fn names(&self) -> Vec<String> {
        let overrides = self.0.overrides();
        overrides.iter().map(|o| o.asked.name.clone()).collect()
    }
}

#[pyclass(frozen, module = "hitari._core")]
struct Output {
    state: Arc<hitari_core::State>,
    output: CoreOutput,
}

#[pymethods]
impl Output {
    /// Whether an override lets this through. `find` gives the values that an attribute has on
    /// the record and around it, as text. It is only called when an override asks for one.
    fn add(&self, target: &str, number: i64, find: &Bound<'_, PyAny>) -> PyResult<bool> {
        let level = level(number);
        let failed = std::cell::RefCell::new(None);
        let has_value = |name: &str, wanted: &str| {
            let found = find
                .call1((name,))
                .and_then(|found| found.extract::<Vec<String>>());
            match found {
                Ok(found) => found.iter().any(|value| value == wanted),
                Err(error) => {
                    failed.replace(Some(error));
                    false
                }
            }
        };
        let is_added = self.output.add(&self.state, true, |o| {
            o.covers(target, level) && (!o.has_attributes() || o.is_met(o.met(has_value)))
        });
        match failed.into_inner() {
            Some(error) => Err(error),
            None => Ok(is_added),
        }
    }
}

#[pyclass(frozen, module = "hitari._core")]
struct Follower {
    state: Arc<hitari_core::State>,
    follower: Mutex<CoreFollower>,
}

#[pymethods]
impl Follower {
    #[new]
    fn new(state: &State, url: &str, instance: String) -> Self {
        Self {
            follower: Mutex::new(CoreFollower::new(&state.0, url, instance)),
            state: state.0.clone(),
        }
    }

    fn expire(&self) -> bool {
        self.follower.lock().unwrap().expire(&self.state)
    }

    /// Returns whether the answer changed anything. Raises `ConnectionError` without one.
    fn ask(&self, py: Python<'_>) -> PyResult<bool> {
        let answer = py.detach(|| self.follower.lock().unwrap().ask(&self.state));
        answer.map_err(|e| pyo3::exceptions::PyConnectionError::new_err(e.to_string()))
    }

    /// Seconds.
    fn pause(&self) -> f64 {
        self.follower.lock().unwrap().pause().as_secs_f64()
    }
}

#[pymodule]
mod _core {
    #[pymodule_export]
    use super::{Follower, Output, State};
}
