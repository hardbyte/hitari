//! Judges stored logs and spans by a condition, as a service would. The plugin runs this in the
//! browser as WebAssembly. So it reads conditions with the parser of the control service, and
//! decides with the code of the libraries.

use std::collections::BTreeMap;

use hitari_core::{Attribute, Compiled, Level, Levels, Met};
use serde::{Deserialize, Serialize};

// The control service is no library for a browser, but its parser needs nothing else of it.
#[path = "../../../control/src/expression.rs"]
mod expression;

#[derive(Deserialize)]
struct Question {
    /// Empty for no condition.
    when: String,
    /// As in `RUST_LOG`.
    levels: String,
    records: Vec<Stored>,
}

/// A log record or a span. Its attributes can have several values.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    target: Option<String>,
    level: Option<String>,
    /// What a service knows when it decides. That is what a record and the spans around it have.
    attributes: Attributes,
    /// What a span itself has. A service decides on it before it knows these values.
    #[serde(default)]
    own: Attributes,
    /// Whether all the spans around it are known.
    is_complete: bool,
}

type Attributes = BTreeMap<String, Vec<String>>;

#[derive(Serialize)]
struct Answer {
    /// The attributes of the condition that nothing stored has. Some have another name, such as
    /// `customer.id` for what Loki calls `customer_id`.
    missing: BTreeMap<String, Option<String>>,
    verdicts: Vec<Verdict>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum Verdict {
    /// The levels are not about its module.
    Other,
    Fails,
    Holds,
    /// It holds, and the service would stop to write this one.
    HeldBack,
    /// It holds for what is inside this span, and not for the span.
    Inside,
    /// What is stored doesn't say.
    Unknown,
}

/// Loki writes all but letters and digits as underscores.
fn plain(name: &str) -> String {
    let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    name.chars().map(plain).collect()
}

fn values<'a>(all: &'a Attributes, name: &str) -> impl Iterator<Item = &'a String> {
    let plain = plain(name);
    let exact = all.get(name).into_iter();
    let of_loki = all.get(&plain).filter(|_| plain != name).into_iter();
    exact.chain(of_loki).flatten()
}

impl Stored {
    fn judge(
        &self,
        when: &Compiled,
        levels: &Levels,
        missing: &BTreeMap<String, Option<String>>,
    ) -> Verdict {
        // Levels for all modules fit too when this one is not known.
        let target = self.target.as_deref().unwrap_or_default();
        let Some((_, most)) = levels.of(target) else {
            return match self.target {
                Some(_) => Verdict::Other,
                None => Verdict::Unknown,
            };
        };
        let bits = |is_so: &dyn Fn(&Attribute) -> bool| -> Met {
            let tests = when.tests.iter().enumerate();
            let so = tests.filter(|(_, test)| !missing.contains_key(&test.name) && is_so(test));
            so.fold(0, |bits, (bit, _)| bits | 1 << bit)
        };
        let met = |all| bits(&|test| values(all, &test.name).any(|value| test.is_met_by(value)));
        let is_in = |all, test: &Attribute| values(all, &test.name).next().is_some();
        let around = met(&self.attributes);
        let own = bits(&|test| is_in(&self.own, test));
        let mut hidden = !bits(&|_| true);
        if !self.is_complete {
            hidden |= !bits(&|test| is_in(&self.attributes, test));
        }
        if when.holds(target, around, own | hidden) {
            let level = self
                .level
                .as_deref()
                .and_then(|level| level.parse::<Level>().ok());
            // Nothing has the level `off`, so no level needs to be known for it.
            return match most == Level::Off || level.is_some_and(|level| level > most) {
                true => Verdict::HeldBack,
                false => Verdict::Holds,
            };
        }
        let inside = around | met(&self.own);
        if when.holds(target, inside, hidden & !own) {
            Verdict::Inside
        } else if when.may_hold(target, around, hidden) && !when.holds(target, around, hidden) {
            Verdict::Unknown
        } else {
            Verdict::Fails
        }
    }
}

fn answer(question: &str) -> Result<Answer, String> {
    let Question {
        when,
        levels,
        records,
    } = serde_json::from_str(question).map_err(|e| e.to_string())?;
    let when = match when.trim() {
        "" => Compiled::always(),
        text => Compiled::new(expression::condition(text)?)?,
    };
    let levels: Levels = levels.parse()?;
    let all = || {
        records
            .iter()
            .flat_map(|stored| [&stored.attributes, &stored.own])
    };
    let missing = when.tests.iter().filter_map(|test| {
        let name = &test.name;
        let is = all().any(|all| values(all, name).next().is_some());
        // A service only knows the name that it wrote itself, which traces keep.
        let mut names = all().flat_map(BTreeMap::keys);
        let other = names.find(|other| *other != name && plain(other) == *name);
        (!is || other.is_some()).then(|| (name.clone(), other.cloned()))
    });
    let missing = missing.collect();
    let verdicts = records
        .iter()
        .map(|stored| stored.judge(&when, &levels, &missing))
        .collect();
    Ok(Answer { missing, verdicts })
}

/// Room for a question of this length, which [`judge`] frees.
#[unsafe(no_mangle)]
pub extern "C" fn room(length: usize) -> *mut u8 {
    Box::leak(vec![0; length].into_boxed_slice()).as_mut_ptr()
}

/// Returns where the answer is. Its length is in the first four bytes, and the text after them.
///
/// # Safety
///
/// `question` must come from [`room`], with the same length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn judge(question: *mut u8, length: usize) -> *const u8 {
    let question = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(question, length)) };
    let answer = std::str::from_utf8(&question)
        .map_err(|e| e.to_string())
        .and_then(answer);
    let text = serde_json::to_vec(&answer).expect("an answer is only text and names");
    let length = (text.len() as u32).to_le_bytes();
    Box::leak([&length[..], &text].concat().into_boxed_slice()).as_ptr()
}
