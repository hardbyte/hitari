//! What a record must be like for an override to be about it.
//!
//! The control service makes a [`Condition`] from an expression in CEL. A service gets this
//! tree, so a library needs no parser.
//!
//! It differs from CEL in two ways. An attribute can have several values. And text and numbers
//! are compared whichever of them the service recorded, as nobody can tell from outside.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// As the control service tells it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    /// An attribute of the record, or of a span around it, is so. It can have several values
    /// there, and one is enough.
    Attribute(Attribute),
    /// The module or logger is so.
    Target(Target),
}

impl Condition {
    /// The targets that it names. Fails when it has more tests than a service can follow.
    pub fn targets(&self) -> Result<Vec<String>, String> {
        Compiled::new(self.clone()).map(|compiled| compiled.names)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    pub name: String,
    pub is: Is,
    /// There is none for [`Is::Present`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub is: Is,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Is {
    Present,
    Equal,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    StartsWith,
    EndsWith,
    Contains,
}

/// Text is compared with an attribute as text, and a number as a number, whichever of them the
/// service recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Integer(i64),
    Float(f64),
    Text(String),
}

fn compare(found: &str, wanted: &Value) -> Option<Ordering> {
    match wanted {
        Value::Text(wanted) => Some(found.cmp(wanted)),
        Value::Integer(wanted) => match found.parse::<i128>() {
            Ok(found) => Some(found.cmp(&i128::from(*wanted))),
            Err(_) => found.parse::<f64>().ok()?.partial_cmp(&(*wanted as f64)),
        },
        Value::Float(wanted) => found.parse::<f64>().ok()?.partial_cmp(wanted),
    }
}

impl Is {
    fn holds(self, found: &str, wanted: &Value) -> bool {
        let in_text = |holds: fn(&str, &str) -> bool| match wanted {
            Value::Text(wanted) => holds(found, wanted),
            _ => false,
        };
        let order = |holds: fn(Ordering) -> bool| compare(found, wanted).is_some_and(holds);
        match self {
            Self::Present => true,
            Self::Equal => order(Ordering::is_eq),
            Self::Less => order(Ordering::is_lt),
            Self::LessOrEqual => order(Ordering::is_le),
            Self::Greater => order(Ordering::is_gt),
            Self::GreaterOrEqual => order(Ordering::is_ge),
            Self::StartsWith => in_text(|found, start| found.starts_with(start)),
            Self::EndsWith => in_text(|found, end| found.ends_with(end)),
            Self::Contains => in_text(|found, part| found.contains(part)),
        }
    }
}

impl Attribute {
    /// Whether a value of this attribute, written as text, is as wanted.
    pub fn is_met_by(&self, found: &str) -> bool {
        match &self.value {
            Some(wanted) => self.is.holds(found, wanted),
            None => self.is == Is::Present,
        }
    }
}

/// What was found of an override's attributes, as a bit for each of [`Override::tests`](crate::Override::tests).
pub type Met = u64;

/// More tests than this don't fit in a [`Met`]. Each attribute that a condition names takes one,
/// and so does each comparison.
pub const MOST_TESTS: usize = Met::BITS as usize;

/// What to look for, once for each test, and how that decides. A record only costs the latter,
/// as what was found on a span is kept with it.
pub struct Compiled {
    /// Each is a bit of a [`Met`], in this order.
    pub tests: Vec<Attribute>,
    /// Targets that the condition names.
    pub names: Vec<String>,
    root: Node,
}

enum Node {
    All(Vec<Node>),
    Any(Vec<Node>),
    Not(Box<Node>),
    Present(Met),
    /// The bits for the comparison, and for whether there is something to compare.
    Compare(Met, Met),
    Target(Is, Value),
}

/// What a condition can turn out as. As in CEL, a comparison with an attribute that isn't there
/// is neither true nor false. `&&` and `||` go by the other side where that is enough.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Can {
    hold: bool,
    fail: bool,
    be_unknown: bool,
}

impl Can {
    const HOLD: Self = Self {
        hold: true,
        fail: false,
        be_unknown: false,
    };
    const FAIL: Self = Self {
        hold: false,
        fail: true,
        be_unknown: false,
    };
    const BE_UNKNOWN: Self = Self {
        hold: false,
        fail: false,
        be_unknown: true,
    };
    const BE_ANY: Self = Self {
        hold: true,
        fail: true,
        be_unknown: true,
    };

    fn not(self) -> Self {
        Self {
            hold: self.fail,
            fail: self.hold,
            ..self
        }
    }

    fn and(self, other: Self) -> Self {
        Self {
            hold: self.hold && other.hold,
            fail: self.fail || other.fail,
            be_unknown: self.be_unknown && (other.hold || other.be_unknown)
                || other.be_unknown && (self.hold || self.be_unknown),
        }
    }
}

impl Compiled {
    /// Without a condition, it always holds.
    pub fn always() -> Self {
        Self {
            tests: Vec::new(),
            names: Vec::new(),
            root: Node::All(Vec::new()),
        }
    }

    pub fn new(condition: Condition) -> Result<Self, String> {
        let mut compiled = Self::always();
        compiled.root = compiled.node(condition)?;
        Ok(compiled)
    }

    fn bit(&mut self, test: Attribute) -> Result<Met, String> {
        let known = self.tests.iter().position(|known| *known == test);
        let bit = known.unwrap_or(self.tests.len());
        if bit == MOST_TESTS {
            return Err(format!(
                "a condition has at most {MOST_TESTS} attributes and comparisons"
            ));
        }
        if known.is_none() {
            self.tests.push(test);
        }
        Ok(1 << bit)
    }

    fn node(&mut self, condition: Condition) -> Result<Node, String> {
        let mut nodes = |all: Vec<_>| -> Result<Vec<_>, String> {
            all.into_iter().map(|one| self.node(one)).collect()
        };
        Ok(match condition {
            Condition::All(all) => Node::All(nodes(all)?),
            Condition::Any(any) => Node::Any(nodes(any)?),
            Condition::Not(not) => Node::Not(Box::new(self.node(*not)?)),
            Condition::Attribute(attribute) => {
                let present = self.bit(Attribute {
                    name: attribute.name.clone(),
                    is: Is::Present,
                    value: None,
                })?;
                match attribute.is {
                    Is::Present => Node::Present(present),
                    _ => Node::Compare(self.bit(attribute)?, present),
                }
            }
            Condition::Target(Target { is, value }) => {
                if matches!(is, Is::Equal | Is::StartsWith) && !value.is_empty() {
                    self.names.push(value.clone());
                }
                Node::Target(is, Value::Text(value))
            }
        })
    }

    /// Whether it holds, whatever the tests in `open` turn out as.
    pub fn holds(&self, target: &str, met: Met, open: Met) -> bool {
        self.root.can(target, met, open) == Can::HOLD
    }

    /// Whether it can hold, when the tests in `open` are not decided yet.
    pub fn may_hold(&self, target: &str, met: Met, open: Met) -> bool {
        self.root.can(target, met, open).hold
    }
}

impl Node {
    fn can(&self, target: &str, met: Met, open: Met) -> Can {
        let of = |node: &Self| node.can(target, met, open);
        match self {
            Self::All(all) => all.iter().map(of).fold(Can::HOLD, Can::and),
            // Not all of them fail.
            Self::Any(any) => {
                let fail = any.iter().map(|node| of(node).not());
                fail.fold(Can::HOLD, Can::and).not()
            }
            Self::Not(not) => of(not).not(),
            Self::Present(bit) | Self::Compare(bit, _) if met & bit != 0 => Can::HOLD,
            Self::Present(bit) | Self::Compare(bit, _) if open & bit != 0 => Can::BE_ANY,
            Self::Present(_) => Can::FAIL,
            Self::Compare(_, present) if met & present != 0 => Can::FAIL,
            Self::Compare(..) => Can::BE_UNKNOWN,
            Self::Target(is, wanted) if is.holds(target, wanted) => Can::HOLD,
            Self::Target(..) => Can::FAIL,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn compiled(condition: serde_json::Value) -> Compiled {
        Compiled::new(serde_json::from_value(condition).unwrap()).unwrap()
    }

    #[test]
    fn a_comparison_with_what_is_not_there_is_not_false_either() {
        let customer = json!({"attribute": {"name": "customer.id", "is": "equal", "value": "42"}});
        let cached = json!({"attribute": {"name": "cached", "is": "present"}});
        let (is_there, is_42, is_cached) = (0b001, 0b010, 0b100);

        let other = compiled(json!({ "not": customer }));
        assert!(!other.holds("shop", 0, 0));
        assert!(other.holds("shop", is_there, 0));
        assert!(!other.holds("shop", is_there | is_42, 0));
        assert!(other.may_hold("shop", 0, is_there | is_42));
        assert!(!other.holds("shop", 0, is_there | is_42));

        let both = compiled(json!({"all": [customer, {"not": cached}]}));
        let found = is_there | is_42;
        assert!(both.holds("shop", found, 0));
        assert!(!both.holds("shop", found | is_cached, 0));
        assert!(!both.may_hold("shop", 0, is_cached));
        assert!(both.may_hold("shop", 0, found | is_cached));
        // That it is cached is known, so nothing can change that.
        assert!(!both.may_hold("shop", is_cached, found));

        let either = compiled(json!({"any": [customer, customer, {"not": customer},
            {"target": {"is": "startsWith", "value": "sqlx"}}]}));
        assert_eq!(
            (either.tests.len(), &*either.names),
            (2, &["sqlx".into()][..])
        );
        assert!(either.holds("sqlx::query", 0, 0));
        assert!(!either.holds("shop", 0, 0));
        assert!(either.holds("shop", is_there, 0));
    }

    #[test]
    fn values_are_compared_as_text_or_as_numbers() {
        let holds = |is: &str, value: serde_json::Value, found: &str| {
            let attribute = json!({"name": "a", "is": is, "value": value});
            let attribute: Attribute = serde_json::from_value(attribute).unwrap();
            attribute.is_met_by(found)
        };
        assert!(holds("equal", json!("42"), "42"));
        assert!(holds("equal", json!(42), "42"));
        assert!(holds("equal", json!(42), "42.0"));
        assert!(!holds("equal", json!("42"), "42.0"));
        // These two are the same as floating point numbers.
        assert!(!holds(
            "equal",
            json!(9_007_199_254_740_993_i64),
            "9007199254740992"
        ));
        assert!(holds("greater", json!(500), "1000"));
        assert!(holds("less", json!(0.5), "0.25"));
        assert!(!holds("greater", json!(500), "many"));
        assert!(!holds("greaterOrEqual", json!(1), "NaN"));
        assert!(holds("lessOrEqual", json!(i64::MAX), "9223372036854775807"));
        assert!(holds("contains", json!("time"), "a timeout"));
        assert!(holds("endsWith", json!("out"), "a timeout"));
    }
}
