//! `hitari-core` for Python. What Python has to do with it is in `python/hitari/`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hitari_core::{
    EXTRA_PER_SECOND, Follower as CoreFollower, Found, Level, Output as CoreOutput, Override,
    Record, Signal,
};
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
        Level::Off => 1000,
        Level::Error => 40,
        Level::Warn => 30,
        Level::Info => 20,
        Level::Debug => 10,
        Level::Trace => 1,
    }
}

fn signal(name: &str) -> PyResult<Signal> {
    match name {
        "logs" => Ok(Signal::Logs),
        "traces" => Ok(Signal::Traces),
        _ => Err(pyo3::exceptions::PyValueError::new_err("logs or traces")),
    }
}

#[pyclass(frozen, module = "hitari._core")]
struct State(Arc<hitari_core::State>);

#[pymethods]
impl State {
    #[new]
    #[pyo3(signature = (service, namespace, never, by_name, extra_per_second))]
    fn new(
        service: String,
        namespace: Option<String>,
        never: Vec<String>,
        by_name: Vec<String>,
        extra_per_second: Option<u32>,
    ) -> Self {
        let mut state = hitari_core::State::new(service, &[]);
        state.namespace = namespace.unwrap_or(state.namespace);
        state.never = never;
        state.by_name = by_name;
        // The Python code always does.
        state.has_spans = true.into();
        state.extra_per_second = extra_per_second.unwrap_or(EXTRA_PER_SECOND);
        Self(Arc::new(state))
    }

    /// What it is for is `logs` or `traces`, as in the methods below.
    fn output(&self, of: &str) -> PyResult<Output> {
        Ok(Output {
            state: self.0.clone(),
            output: self.0.output(signal(of)?),
        })
    }

    /// Tells the usual levels of some targets. The empty one is for all others.
    fn set_usual(&self, of: &str, levels: Vec<(String, i64)>) -> PyResult<()> {
        let text = |(name, lowest): &(String, i64)| {
            let level = match lowest {
                51.. => Level::Off,
                lowest => level(*lowest),
            };
            match name.as_str() {
                "" => level.to_string(),
                name => format!("{name}={level}"),
            }
        };
        let text: Vec<_> = levels.iter().map(text).collect();
        self.0.set_usual(signal(of)?, text.join(","));
        Ok(())
    }

    /// The lowest level that is asked for in any target. None when nothing is.
    fn lowest(&self, of: &str) -> PyResult<Option<i64>> {
        let signal = signal(of)?;
        let overrides = self.0.overrides();
        let levels = overrides.iter().filter_map(|o| o.levels(signal)?.most());
        Ok(levels.max().map(number))
    }

    /// The lowest level that is asked for in this target.
    fn lowest_for(&self, of: &str, target: &str) -> PyResult<Option<i64>> {
        let signal = signal(of)?;
        let overrides = self.0.overrides();
        let levels = overrides.iter().filter_map(|o| o.level_for(signal, target));
        Ok(levels.max().map(number))
    }

    /// The starts of targets that are asked for by name.
    fn targets(&self, of: &str) -> PyResult<Vec<String>> {
        let signal = signal(of)?;
        let overrides = self.0.overrides();
        let names = overrides.iter().flat_map(|o| o.names(signal));
        Ok(names.map(str::to_owned).collect())
    }

    fn end_all(&self) {
        self.0.end_all();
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
    /// Whether to write this. `find` gives the values that an attribute has on the record and
    /// around it, as text. It is only called when an override asks for one.
    fn lets(
        &self,
        target: &str,
        number: i64,
        is_usual: bool,
        is_span: bool,
        find: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let record = Record {
            target,
            level: level(number),
            is_usual,
            is_span,
            is_full: false,
        };
        let failed = std::cell::RefCell::new(None);
        let values = |name: &str| {
            let found = find
                .call1((name,))
                .and_then(|found| found.extract::<Vec<String>>());
            found.unwrap_or_else(|error| {
                failed.replace(Some(error));
                Vec::new()
            })
        };
        let find = |change: &Override| {
            // Each attribute has several tests, and asking Python takes longer than all of them.
            let mut known: Vec<(&str, Vec<String>)> = Vec::new();
            for test in change.tests() {
                if !known.iter().any(|(name, _)| *name == test.name) {
                    known.push((&test.name, values(&test.name)));
                }
            }
            let met = change.met(|test| {
                let mut found = known.iter().filter(|(name, _)| *name == test.name);
                found.any(|(_, values)| values.iter().any(|value| test.is_met_by(value)))
            });
            Found { met, open: 0 }
        };
        let is_written = self.output.lets(&self.state, record, find);
        match failed.into_inner() {
            Some(error) => Err(error),
            None => Ok(is_written),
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
        self.get().expire(&self.state)
    }

    /// Returns whether the answer changed anything. Raises `ConnectionError` without one.
    fn ask(&self, py: Python<'_>) -> PyResult<bool> {
        let answer = py.detach(|| self.get().ask(&self.state));
        answer.map_err(|e| pyo3::exceptions::PyConnectionError::new_err(e.to_string()))
    }

    /// Seconds.
    fn pause(&self) -> f64 {
        self.get().pause(&self.state).as_secs_f64()
    }
}

impl Follower {
    /// A question that panicked must not stop all those after it.
    fn get(&self) -> MutexGuard<'_, CoreFollower> {
        let follower = self.follower.lock();
        follower.unwrap_or_else(PoisonError::into_inner)
    }
}

#[pymodule]
mod _core {
    #[pymodule_export]
    use super::{Follower, Output, State};
}
