use crate::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Expr {
    Atom(String),
    Call(String, Vec<Expr>),
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atom(s) => f.write_str(s),
            Self::Call(op, args) => {
                write!(f, "({op}")?;
                for a in args {
                    write!(f, " {a}")?;
                }
                f.write_str(")")
            }
        }
    }
}

impl Expr {
    pub fn atom(name: impl Into<String>) -> Self {
        Self::Atom(name.into())
    }
    pub fn call(op: impl Into<String>, args: impl IntoIterator<Item = Self>) -> Self {
        Self::Call(op.into(), args.into_iter().collect())
    }
    pub fn parse(source: &str) -> Result<Self> {
        let words = source.replace('(', " ( ").replace(')', " ) ");
        let mut tokens = words.split_whitespace();
        fn read_slice(tokens: &[&str], pos: &mut usize, depth: usize) -> Result<Expr> {
            if depth > 128 {
                return Err("expression nesting limit".into());
            }
            let token = *tokens.get(*pos).ok_or("unexpected end of expression")?;
            *pos += 1;
            match token {
                "(" => {
                    let op = *tokens
                        .get(*pos)
                        .filter(|s| **s != "(" && **s != ")")
                        .ok_or("expected operator")?;
                    *pos += 1;
                    let mut args = Vec::new();
                    while tokens.get(*pos) != Some(&")") {
                        args.push(read_slice(tokens, pos, depth + 1)?);
                    }
                    *pos += 1;
                    Ok(Expr::call(op, args))
                }
                ")" => Err("unexpected ')'".into()),
                _ => Ok(Expr::atom(token)),
            }
        }
        let tokens: Vec<_> = tokens.by_ref().collect();
        let mut pos = 0;
        let expr = read_slice(&tokens, &mut pos, 0)?;
        if pos != tokens.len() {
            return Err("trailing expression tokens".into());
        }
        Ok(expr)
    }
    pub fn negate(self) -> Self {
        match self {
            Self::Atom(s) if s == "true" => Self::atom("false"),
            Self::Atom(s) if s == "false" => Self::atom("true"),
            Self::Call(op, mut args) if op == "not" && args.len() == 1 => args.remove(0),
            expr => Self::call("not", [expr]),
        }
    }
    pub fn all(args: impl IntoIterator<Item = Self>) -> Self {
        let mut args: Vec<_> = args.into_iter().collect();
        match args.len() {
            0 => Self::atom("true"),
            1 => args.remove(0),
            _ => Self::call("and", args),
        }
    }
    pub fn substitute(&self, variables: &BTreeMap<String, Expr>) -> Self {
        match self {
            Self::Atom(a) => variables.get(a).cloned().unwrap_or_else(|| self.clone()),
            Self::Call(op, args) => {
                let op = match variables.get(op) {
                    Some(Self::Atom(name)) => name,
                    _ => op,
                };
                Self::call(op, args.iter().map(|a| a.substitute(variables)))
            }
        }
    }
    pub fn native_yices(&self) -> String {
        match self {
            Self::Atom(a) => a.clone(),
            Self::Call(op, args) => {
                if let ("store", [array, index, value]) = (op.as_str(), args.as_slice()) {
                    return format!(
                        "(update {} ({}) {})",
                        array.native_yices(),
                        index.native_yices(),
                        value.native_yices()
                    );
                }
                let op = match op.as_str() {
                    "ite" => "if",
                    "=>" => "implies",
                    "select" => "",
                    _ => op,
                };
                let rendered = args
                    .iter()
                    .map(Self::native_yices)
                    .collect::<Vec<_>>()
                    .join(" ");
                if op.is_empty() {
                    format!("({rendered})")
                } else {
                    format!("({op} {rendered})")
                }
            }
        }
    }
    pub fn pvs(&self) -> Result<String> {
        match self {
            Self::Atom(s) if s == "true" || s == "false" => Ok(s.to_uppercase()),
            Self::Atom(s) if identifier(s) || number(s) => Ok(s.clone()),
            Self::Atom(s)
                if s.strip_prefix("0b").is_some_and(|b| {
                    !b.is_empty() && b.bytes().all(|c| c == b'0' || c == b'1')
                }) =>
            {
                Ok(u128::from_str_radix(&s[2..], 2)?.to_string())
            }
            Self::Atom(s) => Err(format!("unsupported PVS atom {s}").into()),
            Self::Call(op, args) => {
                let a = args.iter().map(Self::pvs).collect::<Result<Vec<_>>>()?;
                let infix = match op.as_str() {
                    "and" => "AND",
                    "or" => "OR",
                    "=>" => "IMPLIES",
                    "=" => "=",
                    "/=" => "/=",
                    "<" => "<",
                    "<=" => "<=",
                    ">" => ">",
                    ">=" => ">=",
                    "+" => "+",
                    "-" => "-",
                    "*" => "*",
                    "/" => "/",
                    _ => "",
                };
                if !infix.is_empty() && a.len() >= 2 {
                    return Ok(format!("({})", a.join(&format!(" {infix} "))));
                }
                match (op.as_str(), a.as_slice()) {
                    ("not", [x]) => Ok(format!("(NOT {x})")),
                    ("-", [x]) => Ok(format!("(-{x})")),
                    ("ite", [b, x, y]) => Ok(format!("(IF {b} THEN {x} ELSE {y} ENDIF)")),
                    ("select", [array, index]) => Ok(format!("{array}({index})")),
                    ("store", [array, index, value]) => {
                        Ok(format!("({array} WITH [({index}) := {value}])"))
                    }
                    (name, _) if identifier(name) => Ok(format!("{name}({})", a.join(", "))),
                    _ => Err(format!("unsupported PVS expression {self}").into()),
                }
            }
        }
    }
    pub fn symbols(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Atom(a) if identifier(a) && a != "true" && a != "false" => {
                out.insert(a.clone());
            }
            Self::Atom(_) => {}
            Self::Call(_, a) => {
                for e in a {
                    e.symbols(out);
                }
            }
        }
    }
}

pub fn identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let mut parts = s.split(['.', '/']);
    parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        && parts
            .next()
            .is_none_or(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        && parts.next().is_none()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    Bool,
    Int,
    Real,
    BitVector(u32),
    Function(Vec<Sort>, Box<Sort>),
    Abstract(String),
}
impl Sort {
    pub fn yices(&self) -> String {
        match self {
            Self::Bool => "bool".into(),
            Self::Int => "int".into(),
            Self::Real => "real".into(),
            Self::BitVector(w) => format!("(bitvector {w})"),
            Self::Function(args, out) => format!(
                "(-> {} {})",
                args.iter().map(Self::yices).collect::<Vec<_>>().join(" "),
                out.yices()
            ),
            Self::Abstract(name) => name.clone(),
        }
    }
    pub fn pvs(&self) -> Result<String> {
        match self {
            Self::Bool => Ok("bool".into()),
            Self::Int => Ok("int".into()),
            Self::Real => Ok("real".into()),
            Self::Abstract(name) if identifier(name) => Ok(name.clone()),
            Self::BitVector(width) if (1..=128).contains(width) => {
                Ok(format!("below(exp2({width}))"))
            }
            Self::Function(args, out) if !args.is_empty() => Ok(format!(
                "[{} -> {}]",
                args.iter()
                    .map(Self::pvs)
                    .collect::<Result<Vec<_>>>()?
                    .join(", "),
                out.pvs()?
            )),
            _ => Err("sort requires a PVS lowering profile".into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    pub sort: Sort,
}

#[derive(Clone, Debug, Serialize)]
pub struct TransitionSystem {
    pub name: String,
    pub state: Vec<Variable>,
    pub inputs: Vec<Variable>,
    pub constants: Vec<Variable>,
    pub initial: String,
    pub transition: String,
    pub property: String,
    pub predicates: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Model {
    pub file: TransitionSystem,
    pub initial: Expr,
    pub transition: Expr,
    pub property: Expr,
    pub predicates: Vec<Expr>,
}

impl Model {
    pub fn new(file: TransitionSystem) -> Result<Self> {
        let mut names = BTreeSet::new();
        if !identifier(&file.name) || file.state.is_empty() {
            return Err("model needs an identifier and a nonempty state".into());
        }
        for v in file.state.iter().chain(&file.inputs).chain(&file.constants) {
            if !identifier(&v.name)
                || v.name.starts_with("etb_")
                || ["true", "false"].contains(&v.name.as_str())
                || !names.insert(v.name.clone())
            {
                return Err(format!("invalid, duplicate or reserved variable {}", v.name).into());
            }
        }
        let initial = Expr::parse(&file.initial)?;
        let transition = Expr::parse(&file.transition)?;
        let property = Expr::parse(&file.property)?;
        let predicates = file
            .predicates
            .iter()
            .map(|p| Expr::parse(p))
            .collect::<Result<Vec<_>>>()?;
        let state_names: BTreeSet<_> = file
            .state
            .iter()
            .chain(&file.constants)
            .map(|v| v.name.clone())
            .collect();
        let transition_names: BTreeSet<_> = names
            .iter()
            .cloned()
            .chain(file.state.iter().map(|v| format!("etb_next_{}", v.name)))
            .collect();
        fn check_scope(e: &Expr, allowed: &BTreeSet<String>) -> Result<()> {
            let mut symbols = BTreeSet::new();
            e.symbols(&mut symbols);
            if let Some(v) = symbols.difference(allowed).next() {
                return Err(format!("undeclared or out-of-scope model symbol {v} in {e}").into());
            }
            Ok(())
        }
        check_scope(&initial, &state_names)?;
        check_scope(&property, &state_names)?;
        check_scope(&transition, &transition_names)?;
        for p in &predicates {
            check_scope(p, &state_names)?;
        }
        Ok(Self {
            file,
            initial,
            transition,
            property,
            predicates,
        })
    }
    pub fn check_state_formula(&self, e: &Expr) -> Result<()> {
        let allowed: BTreeSet<_> = self
            .file
            .state
            .iter()
            .chain(&self.file.constants)
            .map(|v| v.name.clone())
            .collect();
        let mut symbols = BTreeSet::new();
        e.symbols(&mut symbols);
        if let Some(v) = symbols.difference(&allowed).next() {
            return Err(format!("invariant uses undeclared or out-of-scope symbol {v}").into());
        }
        Ok(())
    }
    pub fn declarations(&self, last: usize) -> Vec<Variable> {
        let mut v = self.file.constants.clone();
        for i in 0..=last {
            v.extend(
                self.file
                    .state
                    .iter()
                    .chain(&self.file.inputs)
                    .map(|x| Variable {
                        name: timed(&x.name, i),
                        sort: x.sort.clone(),
                    }),
            );
        }
        v
    }
    pub fn at(&self, e: &Expr, time: usize) -> Expr {
        let mut vars = BTreeMap::new();
        for v in self.file.state.iter().chain(&self.file.inputs) {
            vars.insert(v.name.clone(), Expr::atom(timed(&v.name, time)));
        }
        for v in &self.file.state {
            vars.insert(
                format!("etb_next_{}", v.name),
                Expr::atom(timed(&v.name, time + 1)),
            );
        }
        e.substitute(&vars)
    }
    pub fn path(&self, transitions: usize) -> Vec<Expr> {
        (0..transitions)
            .map(|i| self.at(&self.transition, i))
            .collect()
    }
    pub fn certificate(&self, clauses: &[(String, Expr)], last: usize) -> Result<String> {
        let mut pvs = String::from("etb_certificate: THEORY\nBEGIN\n");
        let mut abstract_sorts = BTreeSet::new();
        fn sorts(s: &Sort, found: &mut BTreeSet<String>) {
            match s {
                Sort::Abstract(n) => {
                    found.insert(n.clone());
                }
                Sort::Function(a, b) => {
                    for s in a {
                        sorts(s, found);
                    }
                    sorts(b, found);
                }
                _ => {}
            }
        }
        for v in self.declarations(last) {
            sorts(&v.sort, &mut abstract_sorts);
        }
        for sort in abstract_sorts {
            if !identifier(&sort) {
                return Err("invalid abstract sort".into());
            }
            pvs.push_str(&format!("  {sort}: TYPE+\n"));
        }
        for v in self.declarations(last) {
            pvs.push_str(&format!("  {}: VAR {}\n", v.name, v.sort.pvs()?));
        }
        for (name, violation) in clauses {
            if !identifier(name) {
                return Err("invalid obligation name".into());
            }
            pvs.push_str(&format!(
                "  {name}: THEOREM {}\n",
                violation.clone().negate().pvs()?
            ));
        }
        pvs.push_str("END etb_certificate\n");
        Ok(pvs)
    }
}

pub fn timed(name: &str, time: usize) -> String {
    format!("etb_t{time}_{name}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Concrete {
    Bool(bool),
    Integer(i128),
}

fn eval(e: &Expr, vars: &BTreeMap<String, String>) -> Result<Concrete> {
    use Concrete::{Bool, Integer};
    match e {
        Expr::Atom(x) => {
            let x = vars.get(x).unwrap_or(x);
            match x.as_str() {
                "true" => Ok(Bool(true)),
                "false" => Ok(Bool(false)),
                _ => {
                    Ok(Integer(x.parse().map_err(|_| {
                        format!("no concrete evaluator for value {x}")
                    })?))
                }
            }
        }
        Expr::Call(op, args) => {
            if op == "ite" && args.len() == 3 {
                return match eval(&args[0], vars)? {
                    Bool(b) => eval(&args[if b { 1 } else { 2 }], vars),
                    _ => Err("non-Boolean conditional".into()),
                };
            }
            let a = args
                .iter()
                .map(|x| eval(x, vars))
                .collect::<Result<Vec<_>>>()?;
            match (op.as_str(), a.as_slice()) {
                ("not", [Bool(b)]) => Ok(Bool(!b)),
                ("and", l) if l.iter().all(|v| matches!(v, Bool(_))) => {
                    Ok(Bool(l.iter().all(|v| *v == Bool(true))))
                }
                ("or", l) if l.iter().all(|v| matches!(v, Bool(_))) => {
                    Ok(Bool(l.contains(&Bool(true))))
                }
                ("=>", [Bool(x), Bool(y)]) => Ok(Bool(!x || *y)),
                ("=", [x, y]) => Ok(Bool(x == y)),
                ("/=", [x, y]) => Ok(Bool(x != y)),
                ("<", [Integer(x), Integer(y)]) => Ok(Bool(x < y)),
                ("<=", [Integer(x), Integer(y)]) => Ok(Bool(x <= y)),
                (">", [Integer(x), Integer(y)]) => Ok(Bool(x > y)),
                (">=", [Integer(x), Integer(y)]) => Ok(Bool(x >= y)),
                ("-", [Integer(x)]) => Ok(Integer(
                    x.checked_neg().ok_or("integer evaluation overflow")?,
                )),
                (op, [Integer(x), Integer(y)]) if matches!(op, "+" | "-" | "*") => {
                    let z = match op {
                        "+" => x.checked_add(*y),
                        "-" => x.checked_sub(*y),
                        _ => x.checked_mul(*y),
                    };
                    Ok(Integer(z.ok_or("integer evaluation overflow")?))
                }
                _ => Err(format!("no concrete evaluator for {e}").into()),
            }
        }
    }
}

pub fn validate_trace(
    model: &Model,
    depth: usize,
    values: &BTreeMap<String, String>,
) -> Result<()> {
    let mut conditions = vec![
        model.at(&model.initial, 0),
        model.at(&model.property, depth).negate(),
    ];
    conditions.extend(model.path(depth));
    for e in conditions {
        if eval(&e, values)? != Concrete::Bool(true) {
            return Err(format!("trace violates {e}").into());
        }
    }
    Ok(())
}
