//! Checks `rollout` by going through every order of events, up to a number of faults.
//!
//! The model runs the real code. Around it are engines that crash, start again, hang and
//! lose replies, and a control plane that crashes between any two steps and goes on from
//! what it saved. One of the sets crashes every engine that runs it.

use std::collections::BTreeMap;
use std::time::Duration;

use hitari_gateway::engine::Version;
use hitari_gateway::rollout::{Entry, Options, Order, Outcome, Report, Rollouts, Saved};
use stateright::{Checker, Model, Property};

/// The model's unit of time.
const TICK: Duration = Duration::from_secs(5);
const TRIAL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Set {
    First,
    Good,
    /// Crashes an engine that runs it, but only after it answered once.
    Bad,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Seen {
    started: u8,
    version: u64,
    on_trial: bool,
}

impl Report for Seen {
    fn started(&self) -> u64 {
        self.started.into()
    }
    fn version(&self) -> u64 {
        self.version
    }
    fn on_trial(&self) -> bool {
        self.on_trial
    }
    fn trouble(&self, _: &Self, _: &[(&Self, &Self)], _: bool) -> Option<String> {
        None
    }
}

type Control = Rollouts<u8, Seen, Set>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Engine {
    /// `None` while it is down.
    runs: Option<Version<Set>>,
    /// Bumped at each start, and only compared for being equal.
    started: u8,
    hangs: bool,
    /// It runs a bad set and has answered since.
    doomed: bool,
    /// What it goes back to when nobody ends its trial.
    before: Option<Version<Set>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    control: Control,
    /// What was saved: the stable version, and the last number given out.
    disk: (Version<Set>, u64),
    /// Orders that were sent.
    orders: Vec<Order<u8, Set>>,
    engines: Vec<Engine>,
    todo: Vec<Set>,
    faults: u8,
    faulted: u8,
    /// Which set each number was given to.
    numbers: BTreeMap<u64, Set>,
    collision: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Action {
    Tick,
    /// The first order arrives, and so does its reply, or not.
    Deliver {
        reply: bool,
    },
    Change,
    Crash(u8),
    Hang(u8),
    Wake(u8),
    Start(u8),
    ControlCrash,
    /// The control plane doesn't come back in time, and engines end their trials.
    TrialsEnd,
}

struct Rollout {
    engines: u8,
    todo: Vec<Set>,
    faults: u8,
}

fn control(disk: &(Version<Set>, u64)) -> Control {
    let entry = Entry {
        version: disk.0.clone(),
        at: 0,
        change: String::new(),
        outcome: Outcome::Applied,
        reason: None,
        recovered: None,
    };
    let saved = Saved {
        stable: disk.0.version,
        entries: vec![entry],
    };
    Rollouts::new(TRIAL, disk.1, saved)
}

impl State {
    fn save(&mut self) {
        let stable = self.control.saved.stable_entry().version.clone();
        self.disk = (stable, self.control.last());
    }

    fn seen(&self, index: u8) -> Option<Seen> {
        let engine = &self.engines[usize::from(index)];
        let runs = engine.runs.as_ref().filter(|_| !engine.hangs)?;
        Some(Seen {
            started: engine.started,
            version: runs.version,
            on_trial: engine.before.is_some(),
        })
    }

    fn tick(&mut self) {
        let engines = 0..self.engines.len() as u8;
        let reports = engines.filter_map(|index| Some((index, self.seen(index)?)));
        let (orders, _) = self.control.observe(reports.collect(), TICK);
        self.orders = orders;
        self.save();
    }

    fn deliver(&mut self, reply: bool) {
        let order = self.orders.remove(0);
        let engine = &mut self.engines[usize::from(order.engine)];
        // One that hangs may still take it in later. That is as if it came before the hang.
        if let Some(runs) = engine.runs.replace(order.version.clone()) {
            let before = engine.before.take().unwrap_or(runs);
            engine.before = order.on_trial.then_some(before);
        } else {
            engine.runs = None;
        }
        let report = self.seen(order.engine).filter(|_| reply);
        self.control
            .ordered(order.engine, order.version.version, report);
    }

    fn change(&mut self) {
        let set = self.todo.remove(0);
        let version = self
            .control
            .start(String::new(), set, Options::default(), 0);
        self.save();
        let other = self.numbers.insert(version, set);
        self.collision |= other.is_some_and(|other| other != set);
    }

    /// An engine starts with what the control plane saved as stable.
    fn start(&mut self, index: usize) {
        let engine = &mut self.engines[index];
        engine.runs = Some(self.disk.0.clone());
        engine.started += 1;
        engine.hangs = false;
        engine.before = None;
    }

    fn crash_bad_ones(&mut self) {
        for engine in &mut self.engines {
            let is_bad = (engine.runs.as_ref()).is_some_and(|runs| runs.set == Set::Bad);
            if is_bad && engine.doomed {
                engine.runs = None;
                engine.hangs = false;
            }
            engine.doomed = is_bad && !engine.doomed;
        }
    }

    /// Whether all is well some time after the faults stop.
    fn recovers(&self) -> bool {
        let mut state = self.clone();
        for _ in 0..16 {
            state.crash_bad_ones();
            for index in 0..state.engines.len() {
                state.engines[index].hangs = false;
                if state.engines[index].runs.is_none() {
                    state.start(index);
                }
            }
            state.tick();
            while !state.orders.is_empty() {
                state.deliver(true);
            }
        }
        let stable = state.control.saved.stable_entry();
        let mut running = state.engines.iter();
        state.control.on_trial().is_none()
            && running.all(|engine| {
                engine.runs.as_ref() == Some(&stable.version) && engine.before.is_none()
            })
    }

    fn on_trial(&self) -> usize {
        let trial = self.control.on_trial();
        let runs = self
            .engines
            .iter()
            .filter_map(|engine| engine.runs.as_ref());
        runs.filter(|runs| Some(runs.version) == trial).count()
    }
}

impl Model for Rollout {
    type State = State;
    type Action = Action;

    fn init_states(&self) -> Vec<State> {
        let first = Version {
            version: 1,
            set: Set::First,
        };
        let disk = (first.clone(), 1);
        let engine = Engine {
            runs: Some(first),
            started: 0,
            hangs: false,
            doomed: false,
            before: None,
        };
        vec![State {
            control: control(&disk),
            disk,
            orders: Vec::new(),
            engines: vec![engine; self.engines.into()],
            todo: self.todo.clone(),
            faults: self.faults,
            faulted: 0,
            numbers: BTreeMap::from([(1, Set::First)]),
            collision: false,
        }]
    }

    fn actions(&self, state: &State, actions: &mut Vec<Action>) {
        match state.orders.is_empty() {
            true => {
                actions.push(Action::Tick);
                // It lasts longer than a trial, so only a trial that nobody watches ends so.
                let watched = state.control.on_trial().is_some();
                if !watched && state.engines.iter().any(|engine| engine.before.is_some()) {
                    actions.push(Action::TrialsEnd);
                }
            }
            false => actions.push(Action::Deliver { reply: true }),
        }
        if !state.todo.is_empty() && state.control.on_trial().is_none() && state.orders.is_empty() {
            actions.push(Action::Change);
        }
        for (index, engine) in (0..).zip(&state.engines) {
            if engine.runs.is_none() {
                actions.push(Action::Start(index));
            } else if engine.hangs {
                actions.push(Action::Wake(index));
            }
        }
        if state.faults == 0 {
            return;
        }
        if !state.orders.is_empty() {
            actions.push(Action::Deliver { reply: false });
        }
        for (index, engine) in (0..).zip(&state.engines) {
            if engine.runs.is_some() {
                actions.push(Action::Crash(index));
                if !engine.hangs {
                    actions.push(Action::Hang(index));
                }
            }
        }
        actions.push(Action::ControlCrash);
    }

    fn next_state(&self, last: &State, action: Action) -> Option<State> {
        let mut state = last.clone();
        let is_fault = matches!(
            action,
            Action::Crash(_)
                | Action::Hang(_)
                | Action::ControlCrash
                | Action::Deliver { reply: false }
        );
        if is_fault {
            state.faults -= 1;
            state.faulted += 1;
        }
        match action {
            Action::Tick => {
                state.crash_bad_ones();
                state.tick();
            }
            Action::Deliver { reply } => state.deliver(reply),
            Action::Change => state.change(),
            Action::Crash(index) => state.engines[usize::from(index)].runs = None,
            Action::Hang(index) => state.engines[usize::from(index)].hangs = true,
            Action::Wake(index) => state.engines[usize::from(index)].hangs = false,
            Action::Start(index) => state.start(index.into()),
            Action::ControlCrash => {
                state.control = control(&state.disk);
                state.orders.clear();
            }
            Action::TrialsEnd => {
                for engine in &mut state.engines {
                    if let Some(before) = engine.before.take()
                        && engine.runs.is_some()
                    {
                        engine.runs = Some(before);
                    }
                }
            }
        }
        Some(state)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "a set that crashes engines is never applied",
                |_, state: &State| state.disk.0.set != Set::Bad,
            ),
            Property::always("no number means two sets", |_, state: &State| {
                !state.collision
            }),
            Property::always(
                "each fault leaves a trial on one more engine at most",
                |_, state: &State| state.on_trial() <= 1 + usize::from(state.faulted),
            ),
            Property::always("all is well once the faults stop", |_, state: &State| {
                state.recovers()
            }),
            Property::sometimes("a good set is applied", |_, state: &State| {
                state.disk.0.set == Set::Good
            }),
            Property::sometimes(
                "a good set is applied despite a fault",
                |_, state: &State| state.disk.0.set == Set::Good && state.faulted > 0,
            ),
        ]
    }
}

fn check(engines: u8, todo: &[Set], faults: u8) {
    let model = Rollout {
        engines,
        todo: todo.to_vec(),
        faults,
    };
    let checked = model.checker().threads(4).spawn_bfs().join();
    println!(
        "{engines} engines, {todo:?}, {faults} faults: {} states",
        checked.unique_state_count()
    );
    checked.assert_properties();
}

#[test]
fn three_engines_and_two_faults() {
    check(3, &[Set::Bad, Set::Good], 2);
}

#[test]
fn two_engines_and_three_faults() {
    check(2, &[Set::Good, Set::Bad, Set::Good], 3);
}

#[test]
fn one_engine_and_three_faults() {
    check(1, &[Set::Bad, Set::Good], 3);
}
