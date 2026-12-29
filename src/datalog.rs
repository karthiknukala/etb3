use crate::{
    Result,
    evidence::{hex, id},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod probability;

pub type Row = Vec<String>;
type Bindings = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Aggregate {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Arg {
    Var(String),
    Value(String),
    Aggregate(Aggregate, Box<Arg>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Atom {
    pub predicate: String,
    pub args: Vec<Arg>,
    pub negated: bool,
}
impl Atom {
    fn relation(&self) -> &str {
        self.predicate
            .strip_prefix("recorded_")
            .unwrap_or(&self.predicate)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Clause {
    pub head: Atom,
    pub body: Vec<Atom>,
}
impl Clause {
    fn aggregate(&self) -> bool {
        self.head
            .args
            .iter()
            .any(|a| matches!(a, Arg::Aggregate(..)))
    }
    fn closed(&self) -> bool {
        self.aggregate() || self.body.iter().any(|a| a.negated)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub clauses: Vec<Clause>,
    pub choices: Vec<probability::Choice>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Fact {
    pub predicate: String,
    pub row: Row,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AggregateEvidence {
    pub column: usize,
    pub operation: String,
    pub values: Vec<String>,
    pub result: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Source {
    Input,
    Rule {
        index: usize,
        premises: Vec<Fact>,
    },
    Provider {
        inputs: Row,
    },
    Comparison,
    EvaluatedRule {
        index: usize,
        premises: Vec<Fact>,
        absent: Vec<Fact>,
        closures: BTreeMap<String, String>,
        aggregates: Vec<AggregateEvidence>,
    },
}
impl Source {
    pub fn premises(&self) -> &[Fact] {
        match self {
            Self::Rule { premises, .. } | Self::EvaluatedRule { premises, .. } => premises,
            _ => &[],
        }
    }
    #[cfg(feature = "federation")]
    pub(crate) fn remap(&mut self, indices: &[usize]) {
        match self {
            Self::Rule { index, .. } | Self::EvaluatedRule { index, .. } => {
                *index = indices[*index]
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Database {
    pub relations: BTreeMap<String, BTreeMap<Row, Source>>,
}
impl Database {
    pub fn input(&mut self, name: &str, row: Row) {
        // Explicit input replaces a previous derivation for the same tuple.
        self.relations
            .entry(name.into())
            .or_default()
            .insert(row, Source::Input);
    }
    fn insert(&mut self, fact: Fact, source: Source) -> bool {
        use std::collections::btree_map::Entry;
        match self
            .relations
            .entry(fact.predicate)
            .or_default()
            .entry(fact.row)
        {
            Entry::Vacant(entry) => {
                entry.insert(source);
                true
            }
            Entry::Occupied(_) => false,
        }
    }
    pub fn rows(&self, name: &str) -> impl Iterator<Item = &Row> {
        self.relations.get(name).into_iter().flat_map(|r| r.keys())
    }
}

/// A successful call returns the complete output rows for its bound inputs.
/// An incomplete or failed call must return an error.
pub trait Provider {
    fn inputs(&self, predicate: &str) -> Option<usize>;
    fn invoke(&mut self, predicate: &str, inputs: &[String]) -> Result<Vec<Row>>;
    /// Iterative table providers override this until their fixed point completes.
    fn complete(&self) -> bool {
        true
    }
}
impl Provider for () {
    fn inputs(&self, _: &str) -> Option<usize> {
        None
    }
    fn invoke(&mut self, _: &str, _: &[String]) -> Result<Vec<Row>> {
        Err("unknown provider".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Completion {
    Complete,
    Budget,
}

fn bind(args: &[Arg], row: &[String], mut env: Bindings) -> Option<Bindings> {
    if args.len() != row.len() {
        return None;
    }
    for (arg, value) in args.iter().zip(row) {
        match arg {
            Arg::Value(c) if c != value => return None,
            Arg::Var(v) => match env.get(v) {
                Some(c) if c != value => return None,
                None => {
                    env.insert(v.clone(), value.clone());
                }
                _ => {}
            },
            Arg::Aggregate(..) => return None,
            _ => {}
        }
    }
    Some(env)
}
fn value(arg: &Arg, env: &Bindings) -> Result<String> {
    match arg {
        Arg::Value(v) => Ok(v.clone()),
        Arg::Var(v) => env
            .get(v)
            .cloned()
            .ok_or_else(|| format!("unbound variable ?{v}").into()),
        Arg::Aggregate(..) => Err("aggregate requires a completed group".into()),
    }
}
fn substitute(args: &[Arg], env: &Bindings) -> Result<Row> {
    args.iter().map(|a| value(a, env)).collect()
}
fn numeric(text: &str) -> Result<f64> {
    let n: f64 = text
        .parse()
        .map_err(|_| format!("expected a finite number, received {text:?}"))?;
    if !n.is_finite() {
        return Err("non-finite numeric value".into());
    }
    Ok(n)
}
fn number(n: f64) -> Result<String> {
    if !n.is_finite() {
        return Err("numeric result is non-finite".into());
    }
    Ok(if n == 0.0 { "0".into() } else { n.to_string() })
}
fn builtin(predicate: &str) -> bool {
    matches!(predicate, "lt" | "le" | "gt" | "ge" | "eq" | "ne")
}
fn compare(atom: &Atom, env: &Bindings) -> Result<bool> {
    let row = substitute(&atom.args, env)?;
    let [left, right] = row.as_slice() else {
        return Err("comparison requires two arguments".into());
    };
    Ok(match atom.predicate.as_str() {
        "eq" => left == right,
        "ne" => left != right,
        "lt" => numeric(left)? < numeric(right)?,
        "le" => numeric(left)? <= numeric(right)?,
        "gt" => numeric(left)? > numeric(right)?,
        "ge" => numeric(left)? >= numeric(right)?,
        _ => return Err("unknown comparison".into()),
    })
}
fn bound(arg: &Arg, vars: &BTreeSet<String>) -> bool {
    match arg {
        Arg::Value(_) => true,
        Arg::Var(v) => vars.contains(v),
        Arg::Aggregate(_, a) => bound(a, vars),
    }
}

impl Program {
    pub fn parse(source: &str) -> Result<Self> {
        let mut parser = Parser {
            input: source,
            offset: 0,
        };
        let mut program = Self::default();
        while !parser.rest().is_empty() {
            let probability = parser.probability()?;
            let head = parser.atom()?;
            let mut body = Vec::new();
            if parser.take(":-") {
                loop {
                    let negated = parser.keyword("not");
                    let mut atom = parser.atom()?;
                    atom.negated = negated;
                    body.push(atom);
                    if !parser.take(",") {
                        break;
                    }
                }
            }
            parser.require(".")?;
            if let Some(probability) = probability {
                if !body.is_empty() || head.args.iter().any(|a| !matches!(a, Arg::Value(_))) {
                    return Err("probability annotations require ground facts".into());
                }
                program.choices.push(probability::Choice {
                    probability,
                    fact: Fact {
                        predicate: head.predicate,
                        row: substitute(&head.args, &Bindings::new())?,
                    },
                });
            } else {
                program.clauses.push(Clause { head, body });
            }
        }
        program.strata()?;
        Ok(program)
    }

    /// Predicate strata reject cycles through negation or aggregation.
    pub fn strata(&self) -> Result<BTreeMap<String, usize>> {
        let mut strata = BTreeMap::new();
        for clause in &self.clauses {
            strata.entry(clause.head.predicate.clone()).or_insert(0);
            for atom in &clause.body {
                strata.entry(atom.relation().into()).or_insert(0);
            }
        }
        for round in 0..=strata.len() {
            let mut changed = false;
            for clause in &self.clauses {
                for atom in &clause.body {
                    if builtin(&atom.predicate) {
                        continue;
                    }
                    let dependency =
                        strata[atom.relation()] + usize::from(atom.negated || clause.aggregate());
                    let rank = strata
                        .get_mut(&clause.head.predicate)
                        .ok_or("missing head stratum")?;
                    if dependency > *rank {
                        *rank = dependency;
                        changed = true;
                    }
                }
            }
            if !changed {
                return Ok(strata);
            }
            if round == strata.len() {
                return Err("unstratified dependency cycle through negation or aggregation".into());
            }
        }
        unreachable!()
    }

    pub fn monotone(&self) -> bool {
        self.choices.is_empty() && self.clauses.iter().all(|c| !c.closed())
    }

    #[cfg(feature = "federation")]
    pub(crate) fn relevant(&self, predicate: &str) -> (Self, Vec<usize>) {
        let mut needed = BTreeSet::from([predicate]);
        loop {
            let mut expanded = needed.clone();
            for clause in self
                .clauses
                .iter()
                .filter(|c| needed.contains(c.head.predicate.as_str()))
            {
                expanded.extend(clause.body.iter().map(Atom::relation));
            }
            if expanded == needed {
                break;
            }
            needed = expanded;
        }
        let (indices, clauses) = self
            .clauses
            .iter()
            .enumerate()
            .filter(|(_, c)| needed.contains(c.head.predicate.as_str()))
            .map(|(i, c)| (i, c.clone()))
            .unzip();
        let choices = self
            .choices
            .iter()
            .filter(|c| needed.contains(c.fact.predicate.as_str()))
            .cloned()
            .collect();
        (Self { clauses, choices }, indices)
    }

    pub fn check_comparison(fact: &Fact) -> Result<()> {
        if !builtin(&fact.predicate) {
            return Err("unknown comparison evidence".into());
        }
        let atom = Atom {
            predicate: fact.predicate.clone(),
            args: fact.row.iter().cloned().map(Arg::Value).collect(),
            negated: false,
        };
        if !compare(&atom, &Bindings::new())? {
            return Err("false comparison evidence".into());
        }
        Ok(())
    }

    /// Check positive Horn evidence. Closed-relation evidence requires its snapshots.
    pub fn check_instance(&self, index: usize, head: &Fact, premises: &[Fact]) -> Result<()> {
        let clause = self
            .clauses
            .get(index)
            .ok_or("rule index outside program")?;
        if clause.closed() {
            return Err("negation or aggregation requires completed-relation evidence".into());
        }
        if clause.head.predicate != head.predicate || clause.body.len() != premises.len() {
            return Err("rule head or premise count mismatch".into());
        }
        let mut env =
            bind(&clause.head.args, &head.row, Bindings::new()).ok_or("invalid rule head")?;
        for (atom, fact) in clause.body.iter().zip(premises) {
            if atom.relation() != fact.predicate {
                return Err("rule premise predicate mismatch".into());
            }
            env = bind(&atom.args, &fact.row, env).ok_or("inconsistent rule substitution")?;
            if builtin(&atom.predicate) && !compare(atom, &env)? {
                return Err("comparison premise is false".into());
            }
        }
        Ok(())
    }

    pub fn validate(&self, provider: &impl Provider) -> Result<()> {
        self.strata()?;
        if !self.choices.is_empty() {
            return Err("probabilistic facts require the probability query entry point".into());
        }
        if !self.monotone() && !provider.complete() {
            return Err("negation and aggregation require completed provider relations".into());
        }
        let mut arities = BTreeMap::new();
        for clause in &self.clauses {
            let mut vars = BTreeSet::new();
            if provider.inputs(&clause.head.predicate).is_some()
                || clause.head.predicate.starts_with("recorded_")
                || builtin(&clause.head.predicate)
            {
                return Err(
                    format!("rule writes reserved predicate {}", clause.head.predicate).into(),
                );
            }
            for atom in std::iter::once(&clause.head).chain(&clause.body) {
                if arities
                    .insert(atom.relation(), atom.args.len())
                    .is_some_and(|n| n != atom.args.len())
                {
                    return Err(format!("inconsistent arity for {}", atom.predicate).into());
                }
            }
            for atom in &clause.body {
                if atom.args.iter().any(|a| matches!(a, Arg::Aggregate(..))) {
                    return Err("aggregates are allowed only in rule heads".into());
                }
                if builtin(&atom.predicate) && (atom.args.len() != 2 || atom.negated) {
                    return Err("comparisons require two arguments and positive polarity".into());
                }
                if atom.negated || builtin(&atom.predicate) {
                    if !atom.args.iter().all(|a| bound(a, &vars)) {
                        return Err(format!("unsafe unbound variable in {}", atom.predicate).into());
                    }
                } else {
                    if let Some(n) = provider.inputs(&atom.predicate) {
                        let inputs = atom
                            .args
                            .get(..n)
                            .ok_or("provider input count exceeds arity")?;
                        if !inputs.iter().all(|a| bound(a, &vars)) {
                            return Err(
                                format!("unbound provider input in {}", atom.predicate).into()
                            );
                        }
                    }
                    vars.extend(atom.args.iter().filter_map(|a| {
                        if let Arg::Var(v) = a {
                            Some(v.clone())
                        } else {
                            None
                        }
                    }));
                }
            }
            for arg in &clause.head.args {
                if !bound(arg, &vars) {
                    return Err("unbound head or aggregate variable".into());
                }
                if let Arg::Aggregate(_, inner) = arg
                    && matches!(**inner, Arg::Aggregate(..))
                {
                    return Err("nested aggregates are unsupported".into());
                }
            }
        }
        Ok(())
    }

    pub fn run(
        &self,
        db: &mut Database,
        provider: &mut impl Provider,
        budget: usize,
    ) -> Result<Completion> {
        self.validate(provider)?;
        // Recompute derived relations so a new input can invalidate previous absence.
        for rows in db.relations.values_mut() {
            rows.retain(|_, source| matches!(source, Source::Input));
        }
        let mut working = db.clone();
        let mut evaluator = Evaluator {
            db: &mut working,
            provider,
            calls: BTreeMap::new(),
            budget,
        };
        let result = evaluator.program(self)?;
        if result != Completion::Complete {
            return Ok(result);
        }
        *db = working;
        Ok(Completion::Complete)
    }
}

#[derive(Clone, Default)]
struct Match {
    env: Bindings,
    premises: Vec<Fact>,
    absent: Vec<Fact>,
}
struct Evaluator<'a, P> {
    db: &'a mut Database,
    provider: &'a mut P,
    calls: BTreeMap<(String, Row), Vec<Row>>,
    budget: usize,
}
impl<P: Provider> Evaluator<'_, P> {
    fn program(&mut self, program: &Program) -> Result<Completion> {
        let strata = program.strata()?;
        for rank in 0..=strata.values().copied().max().unwrap_or(0) {
            loop {
                let mut changed = false;
                for (index, clause) in program
                    .clauses
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| strata[&c.head.predicate] == rank)
                {
                    match self.clause(index, clause)? {
                        Some(inserted) => changed |= inserted,
                        None => return Ok(Completion::Budget),
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        Ok(Completion::Complete)
    }

    fn spend(&mut self) -> bool {
        if self.budget == 0 {
            false
        } else {
            self.budget -= 1;
            true
        }
    }
    fn rows(&mut self, atom: &Atom, env: &Bindings) -> Result<Option<Vec<Row>>> {
        let Some(n) = self.provider.inputs(&atom.predicate) else {
            return Ok(Some(self.db.rows(atom.relation()).cloned().collect()));
        };
        let input = substitute(&atom.args[..n], env)?;
        let key = (atom.predicate.clone(), input.clone());
        if let Some(rows) = self.calls.get(&key) {
            return Ok(Some(rows.clone()));
        }
        if !self.spend() {
            return Ok(None);
        }
        let mut full = BTreeSet::new();
        for output in self.provider.invoke(&atom.predicate, &input)? {
            let mut row = input.clone();
            row.extend(output);
            if row.len() != atom.args.len() {
                return Err("wrong provider response arity".into());
            }
            self.db.insert(
                Fact {
                    predicate: atom.predicate.clone(),
                    row: row.clone(),
                },
                Source::Provider {
                    inputs: input.clone(),
                },
            );
            full.insert(row);
        }
        let rows: Vec<_> = full.into_iter().collect();
        self.calls.insert(key, rows.clone());
        Ok(Some(rows))
    }
    fn matches(&mut self, clause: &Clause) -> Result<Option<Vec<Match>>> {
        let mut answers = vec![Match::default()];
        for atom in &clause.body {
            let mut joined = Vec::new();
            for matched in answers {
                if !self.spend() {
                    return Ok(None);
                }
                if builtin(&atom.predicate) {
                    if compare(atom, &matched.env)? {
                        let mut next = matched;
                        let fact = Fact {
                            predicate: atom.predicate.clone(),
                            row: substitute(&atom.args, &next.env)?,
                        };
                        self.db.insert(fact.clone(), Source::Comparison);
                        next.premises.push(fact);
                        joined.push(next);
                    }
                    continue;
                }
                let Some(rows) = self.rows(atom, &matched.env)? else {
                    return Ok(None);
                };
                if atom.negated {
                    let row = substitute(&atom.args, &matched.env)?;
                    if !rows.contains(&row) {
                        let mut next = matched;
                        next.absent.push(Fact {
                            predicate: atom.relation().into(),
                            row,
                        });
                        joined.push(next);
                    }
                } else {
                    for row in rows {
                        if !self.spend() {
                            return Ok(None);
                        }
                        if let Some(env) = bind(&atom.args, &row, matched.env.clone()) {
                            let mut next = matched.clone();
                            next.env = env;
                            next.premises.push(Fact {
                                predicate: atom.relation().into(),
                                row,
                            });
                            joined.push(next);
                        }
                    }
                }
            }
            answers = joined;
        }
        Ok(Some(answers))
    }
    fn closure(&self, clause: &Clause) -> Result<BTreeMap<String, String>> {
        let mut snapshots = BTreeMap::new();
        for atom in &clause.body {
            if (clause.aggregate() || atom.negated) && !builtin(&atom.predicate) {
                let rows: Vec<_> = self.db.rows(atom.relation()).collect();
                snapshots.insert(atom.relation().into(), hex(&id(&rows)?));
            }
        }
        Ok(snapshots)
    }
    fn clause(&mut self, index: usize, clause: &Clause) -> Result<Option<bool>> {
        let Some(matches) = self.matches(clause)? else {
            return Ok(None);
        };
        let mut changed = false;
        if !clause.aggregate() {
            let closures = if clause.closed() {
                self.closure(clause)?
            } else {
                BTreeMap::new()
            };
            for matched in matches {
                if !self.spend() {
                    return Ok(None);
                }
                let row = substitute(&clause.head.args, &matched.env)?;
                let source = if clause.closed() {
                    Source::EvaluatedRule {
                        index,
                        premises: matched.premises,
                        absent: matched.absent,
                        closures: closures.clone(),
                        aggregates: Vec::new(),
                    }
                } else {
                    Source::Rule {
                        index,
                        premises: matched.premises,
                    }
                };
                changed |= self.db.insert(
                    Fact {
                        predicate: clause.head.predicate.clone(),
                        row,
                    },
                    source,
                );
            }
            return Ok(Some(changed));
        }
        // Set semantics over full body substitutions retain equal values from distinct contributors.
        let mut groups = BTreeMap::<Row, BTreeMap<Bindings, Match>>::new();
        let keys: Vec<_> = clause
            .head
            .args
            .iter()
            .filter(|a| !matches!(a, Arg::Aggregate(..)))
            .cloned()
            .collect();
        if keys.iter().all(|key| matches!(key, Arg::Value(_))) {
            groups.insert(substitute(&keys, &Bindings::new())?, BTreeMap::new());
        }
        for matched in matches {
            groups
                .entry(substitute(&keys, &matched.env)?)
                .or_default()
                .entry(matched.env.clone())
                .or_insert(matched);
        }
        let closures = self.closure(clause)?;
        for (key, members) in groups {
            if !self.spend() {
                return Ok(None);
            }
            let mut group = key.into_iter();
            let mut row = Vec::new();
            let mut evidence = Vec::new();
            let mut defined = true;
            for (column, arg) in clause.head.args.iter().enumerate() {
                if let Arg::Aggregate(operation, inner) = arg {
                    let values = members
                        .values()
                        .map(|m| value(inner, &m.env))
                        .collect::<Result<Vec<_>>>()?;
                    let Some(result) = aggregate(*operation, &values)? else {
                        defined = false;
                        break;
                    };
                    row.push(result.clone());
                    evidence.push(AggregateEvidence {
                        column,
                        operation: format!("{operation:?}").to_lowercase(),
                        values,
                        result,
                    });
                } else {
                    row.push(group.next().ok_or("missing aggregate group key")?);
                }
            }
            if !defined {
                continue;
            }
            let premises = members
                .values()
                .flat_map(|m| m.premises.iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let absent = members
                .values()
                .flat_map(|m| m.absent.iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            changed |= self.db.insert(
                Fact {
                    predicate: clause.head.predicate.clone(),
                    row,
                },
                Source::EvaluatedRule {
                    index,
                    premises,
                    absent,
                    closures: closures.clone(),
                    aggregates: evidence,
                },
            );
        }
        Ok(Some(changed))
    }
}
fn aggregate(operation: Aggregate, values: &[String]) -> Result<Option<String>> {
    if operation == Aggregate::Count {
        return Ok(Some(values.len().to_string()));
    }
    if values.is_empty() {
        return Ok(if operation == Aggregate::Sum {
            Some("0".into())
        } else {
            None
        });
    }
    let numbers = values
        .iter()
        .map(|v| numeric(v))
        .collect::<Result<Vec<_>>>()?;
    let result = match operation {
        Aggregate::Sum => numbers.iter().sum(),
        Aggregate::Avg => numbers.iter().sum::<f64>() / numbers.len() as f64,
        Aggregate::Min => numbers.iter().copied().fold(f64::INFINITY, f64::min),
        Aggregate::Max => numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        Aggregate::Count => unreachable!(),
    };
    Ok(Some(number(result)?))
}

struct Parser<'a> {
    input: &'a str,
    offset: usize,
}
impl Parser<'_> {
    fn rest(&mut self) -> &str {
        loop {
            let s = &self.input[self.offset..];
            self.offset += s.len() - s.trim_start().len();
            let s = &self.input[self.offset..];
            if s.starts_with('%') || s.starts_with('#') {
                self.offset += s.find('\n').unwrap_or(s.len());
            } else {
                return s;
            }
        }
    }
    fn take(&mut self, token: &str) -> bool {
        if self.rest().starts_with(token) {
            self.offset += token.len();
            true
        } else {
            false
        }
    }
    fn keyword(&mut self, keyword: &str) -> bool {
        let rest = self.rest();
        if rest
            .strip_prefix(keyword)
            .is_some_and(|tail| tail.starts_with(char::is_whitespace))
        {
            self.offset += keyword.len();
            true
        } else {
            false
        }
    }
    fn require(&mut self, token: &str) -> Result<()> {
        if self.take(token) {
            Ok(())
        } else {
            Err(format!("expected {token:?} at byte {}", self.offset).into())
        }
    }
    fn word(&mut self) -> Result<String> {
        let s = self.rest();
        let n = s
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            .count();
        if n == 0 {
            return Err(format!("expected word at byte {}", self.offset).into());
        }
        let word = s[..n].to_owned();
        self.offset += n;
        Ok(word)
    }
    fn probability(&mut self) -> Result<Option<f64>> {
        let rest = self.rest();
        if !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-') {
            return Ok(None);
        }
        let Some((text, _)) = rest.split_once("::") else {
            return Ok(None);
        };
        let p = numeric(text.trim())?;
        if !(0.0..=1.0).contains(&p) {
            return Err("probability must be between zero and one".into());
        }
        self.offset += text.len() + 2;
        Ok(Some(p))
    }
    fn arg(&mut self) -> Result<Arg> {
        if self.take("?") {
            return Ok(Arg::Var(self.word()?));
        }
        if self.rest().starts_with('"') {
            let mut json = serde_json::Deserializer::from_str(&self.input[self.offset..])
                .into_iter::<String>();
            let string = json.next().ok_or("expected string")??;
            self.offset += json.byte_offset();
            return Ok(Arg::Value(string));
        }
        let token = self.rest();
        if token.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') {
            let len = token
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | ')' | '>'))
                .unwrap_or(token.len());
            let token = token[..len].to_owned();
            if numeric(&token).is_ok() {
                self.offset += len;
                return Ok(Arg::Value(token));
            }
        }
        let word = self.word()?;
        if !self.take("<") {
            return Ok(Arg::Value(word));
        }
        let operation = match word.as_str() {
            "count" => Aggregate::Count,
            "sum" => Aggregate::Sum,
            "min" => Aggregate::Min,
            "max" => Aggregate::Max,
            "avg" => Aggregate::Avg,
            _ => return Err(format!("unknown aggregate {word}").into()),
        };
        let argument = if self.take(">") {
            if operation != Aggregate::Count {
                return Err("only count<> accepts no value argument".into());
            }
            Arg::Value("1".into())
        } else {
            let argument = self.arg()?;
            self.require(">")?;
            argument
        };
        Ok(Arg::Aggregate(operation, Box::new(argument)))
    }
    fn atom(&mut self) -> Result<Atom> {
        let predicate = self.word()?;
        self.require("(")?;
        let mut args = Vec::new();
        if !self.take(")") {
            loop {
                args.push(self.arg()?);
                if self.take(")") {
                    break;
                }
                self.require(",")?;
            }
        }
        Ok(Atom {
            predicate,
            args,
            negated: false,
        })
    }
}
