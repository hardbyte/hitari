//! Reads a condition in CEL, such as `customer.id == "42" && !has(cache.hit)`.
//!
//! Services don't know CEL. What they can check is little, so only that part of CEL is allowed,
//! and becomes a tree of a few kinds of tests.

use cel::common::ast::{CallExpr, Expr, LiteralValue, operators};
use cel::parser::Parser;
use hitari_core::{Attribute, Condition, Is, Target, Value};

/// A service refuses JSON that is nested much deeper than this makes it.
const DEEPEST: usize = 16;
/// The parser calls itself for each level, and must not run out of stack.
const DEEPEST_PARSED: u16 = 32;
/// The name of the module in a condition.
const TARGET: &str = "target";
/// Holds the attributes whose names CEL can't write.
const ATTRIBUTES: &str = "attributes";
const ALLOWED: &str = "a condition can use &&, ||, !, ==, !=, <, <=, >, >=, in, has, startsWith, \
                       endsWith and contains";

type Result<T> = std::result::Result<T, String>;

pub fn condition(text: &str) -> Result<Condition> {
    let parsed = Parser::default()
        .max_recursion_depth(DEEPEST_PARSED)
        .parse(text)
        .map_err(|errors| {
            let error = &errors.errors[0];
            // `=` and `and` are what people try first.
            let code = without_texts(text);
            let is_word = |word: &str| ["and", "or", "not"].contains(&word);
            let hint = if has_single_equals(&code) {
                ". Write == to compare"
            } else if code.split_whitespace().any(is_word) {
                ". Write &&, || and !"
            } else {
                ""
            };
            format!("{}{hint}", what_is_wrong(text, error.pos, &error.msg))
        })?;
    let condition = read(&parsed.expr, 0)?;
    condition.targets()?;
    Ok(condition)
}

/// The parser's own words name the tokens of its grammar, which say little to whoever wrote this.
fn what_is_wrong(text: &str, (line, column): (isize, isize), error: &str) -> String {
    if let Some((before, _)) = error.split_once("'<EOF>'") {
        let missing = before.split_once("missing ").map(|(_, token)| token);
        let missing = missing.and_then(|token| token.strip_suffix(" at "));
        return format!("{} is missing at the end", missing.unwrap_or("something"));
    }
    let (line, column) = (line.max(1) as usize, column.max(1) as usize);
    let rest = text.lines().nth(line - 1).unwrap_or_default();
    let rest: String = rest.chars().skip(column - 1).take(20).collect();
    let line = match line {
        1 => String::new(),
        line => format!(" of line {line}"),
    };
    format!("it can't be read from character {column}{line} on, which is {rest}")
}

/// The expression with a space for each text in quotes, as what is in one is no mistake.
fn without_texts(expression: &str) -> String {
    let (mut code, mut quote, mut is_escaped) = (String::new(), None, false);
    for c in expression.chars() {
        match quote {
            Some(_) if is_escaped => is_escaped = false,
            Some(_) if c == '\\' => is_escaped = true,
            Some(end) if c == end => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                code.push(' ');
            }
            None => code.push(c),
        }
    }
    code
}

/// Whether it has a `=` that is not part of `==`, `!=`, `<=` or `>=`.
fn has_single_equals(code: &str) -> bool {
    ["==", "!=", "<=", ">="]
        .iter()
        .fold(code.to_owned(), |code, sign| code.replace(sign, " "))
        .contains('=')
}

fn read(expr: &Expr, depth: usize) -> Result<Condition> {
    if depth > DEEPEST {
        return Err(format!(
            "more than {DEEPEST} conditions inside of each other"
        ));
    }
    if let Expr::Select(select) = expr
        && select.test
    {
        let name = name(&select.operand.expr).ok_or("has() needs the name of an attribute")?;
        let name = match name.as_str() {
            ATTRIBUTES => select.field.clone(),
            _ => format!("{name}.{}", select.field),
        };
        return Ok(present(name));
    }
    if name(expr).is_some() {
        return compare(expr, Is::Equal, Value::Text("true".into()));
    }
    let Expr::Call(call) = expr else {
        return Err(ALLOWED.into());
    };
    if let Some(on) = &call.target {
        let is = match call.func_name.as_str() {
            "startsWith" => Is::StartsWith,
            "endsWith" => Is::EndsWith,
            "contains" => Is::Contains,
            other => return Err(format!("there is no {other}() here, {ALLOWED}")),
        };
        return match &call.args[..] {
            [argument] => match value(&argument.expr) {
                Some(text @ Value::Text(_)) => compare(&on.expr, is, text),
                _ => Err(format!("{}() needs text in quotes", call.func_name)),
            },
            _ => Err(format!("{}() needs one text", call.func_name)),
        };
    }
    let one = |i: usize| read(&call.args[i].expr, depth + 1);
    Ok(match call.func_name.as_str() {
        operators::LOGICAL_AND => {
            let mut all = Vec::new();
            for side in [one(0)?, one(1)?] {
                match side {
                    Condition::All(more) => all.extend(more),
                    other => all.push(other),
                }
            }
            Condition::All(all)
        }
        operators::LOGICAL_OR => {
            let mut any = Vec::new();
            for side in [one(0)?, one(1)?] {
                match side {
                    Condition::Any(more) => any.extend(more),
                    other => any.push(other),
                }
            }
            Condition::Any(any)
        }
        operators::LOGICAL_NOT => not(one(0)?),
        operators::EQUALS => sides(call, Is::Equal, Is::Equal)?,
        operators::NOT_EQUALS => not(sides(call, Is::Equal, Is::Equal)?),
        operators::LESS => sides(call, Is::Less, Is::Greater)?,
        operators::LESS_EQUALS => sides(call, Is::LessOrEqual, Is::GreaterOrEqual)?,
        operators::GREATER => sides(call, Is::Greater, Is::Less)?,
        operators::GREATER_EQUALS => sides(call, Is::GreaterOrEqual, Is::LessOrEqual)?,
        operators::IN => is_in(call)?,
        _ => return Err(ALLOWED.into()),
    })
}

fn not(condition: Condition) -> Condition {
    Condition::Not(Box::new(condition))
}

fn present(name: String) -> Condition {
    Condition::Attribute(Attribute {
        name,
        is: Is::Present,
        value: None,
    })
}

/// An attribute can be on either side of a comparison.
fn sides(call: &CallExpr, is: Is, is_flipped: Is) -> Result<Condition> {
    let (left, right) = (&call.args[0].expr, &call.args[1].expr);
    match (value(left), value(right)) {
        (None, Some(value)) => compare(left, is, value),
        (Some(value), None) => compare(right, is_flipped, value),
        _ if [left, right]
            .iter()
            .any(|side| matches!(side, Expr::Literal(LiteralValue::Null))) =>
        {
            Err("write has(customer.id) to ask whether there is one".into())
        }
        _ => Err("compare an attribute with text in quotes, a number, true or false".into()),
    }
}

fn is_in(call: &CallExpr) -> Result<Condition> {
    let (left, right) = (&call.args[0].expr, &call.args[1].expr);
    if let (Some(Value::Text(name)), Expr::Ident(all)) = (value(left), right)
        && all == ATTRIBUTES
    {
        return Ok(present(name));
    }
    let Expr::List(list) = right else {
        return Err("write in with a list, such as customer.id in [\"42\", \"43\"]".into());
    };
    let one_of = list.elements.iter().map(|element| {
        let value = value(&element.expr).ok_or("a list can only have text and numbers")?;
        compare(left, Is::Equal, value)
    });
    Ok(Condition::Any(one_of.collect::<Result<_>>()?))
}

fn compare(what: &Expr, is: Is, value: Value) -> Result<Condition> {
    let is_order = matches!(
        is,
        Is::Less | Is::LessOrEqual | Is::Greater | Is::GreaterOrEqual
    );
    if is_order && matches!(value, Value::Text(_)) {
        return Err("only numbers can be more or less, write them without quotes".into());
    }
    let name = name(what).ok_or(ALLOWED)?;
    if name != TARGET || !matches!(what, Expr::Ident(_)) {
        if name == ATTRIBUTES {
            return Err("say which attribute, such as attributes[\"x-tenant\"]".into());
        }
        let value = Some(value);
        return Ok(Condition::Attribute(Attribute { name, is, value }));
    }
    match value {
        Value::Text(value) => Ok(Condition::Target(Target { is, value })),
        _ => Err("target is the name of a module, which is text".into()),
    }
}

/// `customer.id`, `attributes.region` and `attributes["x-tenant"]` are names of attributes.
fn name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident(name) => Some(name.clone()),
        Expr::Select(select) if !select.test => Some(match name(&select.operand.expr)?.as_str() {
            ATTRIBUTES => select.field.clone(),
            before => format!("{before}.{}", select.field),
        }),
        Expr::Call(call) if call.func_name == operators::INDEX => {
            match (&call.args[0].expr, value(&call.args[1].expr)?) {
                (Expr::Ident(all), Value::Text(name)) if all == ATTRIBUTES => Some(name),
                _ => None,
            }
        }
        _ => None,
    }
}

fn value(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::Literal(LiteralValue::String(text)) => Some(Value::Text(text.inner().into())),
        Expr::Literal(LiteralValue::Boolean(is)) => Some(Value::Text(is.inner().to_string())),
        Expr::Literal(LiteralValue::Int(number)) => Some(Value::Integer(*number.inner())),
        Expr::Literal(LiteralValue::UInt(number)) => {
            i64::try_from(*number.inner()).ok().map(Value::Integer)
        }
        // JSON has no other numbers.
        Expr::Literal(LiteralValue::Double(number)) if number.inner().is_finite() => {
            Some(Value::Float(*number.inner()))
        }
        Expr::Call(call) if call.func_name == operators::NEGATE => match value(&call.args[0].expr)?
        {
            Value::Integer(number) => number.checked_neg().map(Value::Integer),
            Value::Float(number) => Some(Value::Float(-number)),
            Value::Text(_) => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value as Json, json};

    fn read(text: &str) -> Json {
        let condition = condition(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        serde_json::to_value(condition).unwrap()
    }

    fn is(name: &str, is: &str, value: impl Into<Json>) -> Json {
        json!({"attribute": {"name": name, "is": is, "value": value.into()}})
    }

    fn has(name: &str) -> Json {
        json!({"attribute": {"name": name, "is": "present"}})
    }

    #[test]
    fn an_expression_becomes_a_tree_of_tests() {
        for (text, tree) in [
            (r#"customer.id == "42""#, is("customer.id", "equal", "42")),
            ("42 == customer.id", is("customer.id", "equal", 42)),
            ("500.5 < took", is("took", "greater", 500.5)),
            ("delta >= -5", is("delta", "greaterOrEqual", -5)),
            ("cache.hit", is("cache.hit", "equal", "true")),
            ("cache.hit == false", is("cache.hit", "equal", "false")),
            (
                r#"attributes["x-tenant"] == 'a'"#,
                is("x-tenant", "equal", "a"),
            ),
            (r#"attributes["target"] == "a""#, is("target", "equal", "a")),
            (
                r#"message.contains("time")"#,
                is("message", "contains", "time"),
            ),
            ("has(customer.id)", has("customer.id")),
            ("has(attributes.region)", has("region")),
            (r#""x-tenant" in attributes"#, has("x-tenant")),
            (r#"a != "b""#, json!({"not": is("a", "equal", "b")})),
            (
                r#"region in ["eu", 7]"#,
                json!({"any": [is("region", "equal", "eu"), is("region", "equal", 7)]}),
            ),
            (
                r#"a == 1 && b == 2 && c == 3 || target.startsWith("sqlx")"#,
                json!({"any": [
                    {"all": [is("a", "equal", 1), is("b", "equal", 2), is("c", "equal", 3)]},
                    {"target": {"is": "startsWith", "value": "sqlx"}},
                ]}),
            ),
        ] {
            assert_eq!(read(text), tree, "{text}");
        }
    }

    #[test]
    fn what_a_service_cannot_check_is_refused_with_a_reason() {
        for (text, why) in [
            ("", "something is missing at the end"),
            ("id ==", "something is missing at the end"),
            ("(id == 1", "')' is missing at the end"),
            ("a == 1 b", "from character 8 on, which is b"),
            ("a == 1 &&\n ~", "from character 2 of line 2 on, which is ~"),
            (
                "customer.id = 42",
                "13 on, which is = 42. Write == to compare",
            ),
            ("a == 1 and b == 2", "Write &&, || and !"),
            (r#"a.matches("x.*")"#, "no matches() here"),
            ("size(a) > 3", "can use"),
            ("a + 1 == 2", "can use"),
            ("a == b", "in quotes"),
            ("a == null", "has("),
            (r#"a > "5""#, "without quotes"),
            ("a.startsWith(5)", "text in quotes"),
            ("target == 5", "which is text"),
            ("customer.id=42", "Write == to compare"),
            (r#"a == "x=y" and b == 1"#, "Write &&"),
            (r#"a == "x\"=" + "#, "missing at the end"),
            ("a in b", "with a list"),
            ("attributes == 1", "which attribute"),
            ("true", "can use"),
            ("a ? b : c", "can use"),
            ("[1].exists(x, x == 1)", "can use"),
        ] {
            let error = condition(text).expect_err(text);
            assert!(error.contains(why), "{text}: {error}");
        }
    }

    #[test]
    fn a_condition_has_limits() {
        let many = |count| {
            let tests: Vec<_> = (0..count).map(|i| format!("a{i} == 1")).collect();
            condition(&tests.join(" || "))
        };
        // Each needs one more, for whether there is such an attribute.
        assert!(many(32).is_ok());
        assert!(many(33).unwrap_err().contains("at most 64"));
        for deep in [
            "(".repeat(999) + "a" + &")".repeat(999),
            "[".repeat(999) + &"]".repeat(999),
            "a(".repeat(600) + &")".repeat(600),
            "a?(".repeat(60) + "a" + &"):a".repeat(60),
        ] {
            assert!(condition(&deep).is_err());
        }
        let deep = (0..200).fold("a".to_owned(), |inner, _| format!("!({inner} && b)"));
        assert!(condition(&deep).is_err());
    }

    proptest! {
        /// Anyone who may use a policy can write any text here.
        #[test]
        fn no_expression_stops_the_control_service(text in r#"([a-c.!()&|=<>\[\]"',? ]|in|has|-|[0-9]|\PC){0,200}"#) {
            if let Ok(condition) = condition(&text) {
                let told = serde_json::to_string(&condition).unwrap();
                let read: Condition = serde_json::from_str(&told).unwrap();
                prop_assert_eq!(read, condition);
            }
        }
    }
}
